//! The safe write: a file of a project is replaced only when it holds the text that the caller saw
//! (docs/develop/standards/files.md, "The safe write").
//!
//! The order of one write: the lock of the path; the new text in a side file in the git folder; the intent record; the
//! compare; the atomic exchange of the two names; the check of the displaced file, once no program has it open for
//! writing; then the side file and the record go. Another text in the displaced file is exchanged back. A write that a
//! crash cut short is brought to its end by the next write of the path, from the record.

use std::fs::File;
use std::io::{self, Read, Write as _};
use std::os::fd::AsFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use rustix::fs::XattrFlags;
use saman::Blocking;
use sha2::Digest;

use crate::FsError;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
use linux::writers_gone;
#[cfg(not(target_os = "linux"))]
mod other;
#[cfg(not(target_os = "linux"))]
use other::writers_gone;

/// The SHA-256 of a file's bytes.
pub type Id = [u8; 32];

/// The [`Id`] of BYTES.
pub fn id(bytes: &[u8]) -> Id {
    sha2::Sha256::digest(bytes).into()
}

/// One write of one file.
#[derive(Clone, Copy, Debug)]
pub struct Request<'a> {
    /// The file, by its absolute path. A link at the path is followed only when its target is inside [`Request::root`].
    pub path: &'a Path,
    /// What the file must hold: the id of the text the caller saw; none when there must be no file.
    pub expected: Option<Id>,
    /// The new bytes; none removes the file.
    pub new: Option<&'a [u8]>,
    /// The permission bits of the written file; none keeps the old file's.
    pub mode: Option<u32>,
    /// The id of the operation that writes, kept in the intent record.
    pub op: &'a str,
    /// The folder a link's target must be inside; none takes the checkout of the path.
    pub root: Option<&'a Path>,
}

/// A write that was done.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Done {
    /// The extended attributes that the new file does not have.
    pub lost: Vec<String>,
    /// The files that hold a text which came at the write and is not at the path.
    pub kept: Vec<PathBuf>,
}

/// Why nothing was written over the file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Why {
    /// The file held another text before the write.
    ChangedBefore,
    /// The file got another text while it was written; that text is back at the path.
    ChangedAtTheWrite,
    /// The file that the caller saw is not there.
    Gone,
    /// The system refused.
    Io(io::ErrorKind),
}

/// A write that was refused: the path, and the two texts by their ids.
#[derive(Debug)]
pub struct Refused {
    pub path: PathBuf,
    pub why: Why,
    /// The text the caller saw ([`Request::expected`]).
    pub expected: Option<Id>,
    /// The text at the path now; none when there is no file.
    pub found: Option<Id>,
    /// The files that hold a text which is not at the path.
    pub kept: Vec<PathBuf>,
    detail: String,
}

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: not written: ", self.path.display())?;
        match self.why {
            Why::ChangedBefore => {
                f.write_str("the file holds another text than the one that was read")?;
            }
            Why::ChangedAtTheWrite => f.write_str(
                "the file got another text as it was written, and that text is in the file",
            )?,
            Why::Gone => f.write_str("the file is not there")?,
            Why::Io(_) => f.write_str(&self.detail)?,
        }
        for kept in &self.kept {
            write!(f, "; a text is also kept in {}", kept.display())?;
        }
        Ok(())
    }
}

impl std::error::Error for Refused {}

impl From<Refused> for villa::Error {
    fn from(r: Refused) -> villa::Error {
        match r.why {
            Why::Io(_) => villa::Error::io(r.to_string()),
            _ => villa::Error::refused(r.to_string()),
        }
    }
}

impl From<Box<Refused>> for villa::Error {
    fn from(r: Box<Refused>) -> villa::Error {
        villa::Error::from(*r)
    }
}

/// What the recovery of a write that a crash cut short found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Recovered {
    /// The new text is at the path.
    Done,
    /// Nothing of the write is at the path.
    Refused,
}

/// Where a write is; the unit tests put other programs and crashes there.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum At {
    /// The lock is held.
    Lock,
    /// Another write of the path holds the lock.
    Busy,
    /// The side file is written.
    Side,
    /// The intent record is written.
    Intent,
    /// The compare passed.
    Compare,
    /// The names are exchanged.
    Swap,
    /// The displaced file holds the expected text.
    Check,
    /// A program still has the displaced file open for writing.
    Waiting,
    /// The displaced text is about to go back.
    Back,
    /// The side file is gone and the record is not yet.
    Clean,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Flow {
    Go,
    /// The process dies here: no step is undone.
    #[cfg(test)]
    Crash,
}

/// REQUEST written, or why not.
pub fn write(b: &Blocking, request: &Request<'_>) -> Result<Done, Box<Refused>> {
    write_at(b, request, &mut |_| Flow::Go)
}

fn write_at(
    b: &Blocking,
    request: &Request<'_>,
    step: &mut dyn FnMut(At) -> Flow,
) -> Result<Done, Box<Refused>> {
    // it syncs: a sync waits behind every other write of the disk
    saman::plane::check("eitri::safe::write");
    let mut w = Writing::new(b, step);
    match w.write(request) {
        Ok(()) => Ok(Done {
            lost: w.lost,
            kept: w.kept,
        }),
        Err(stop) => Err(Box::new(w.refused(request.path, request.expected, stop))),
    }
}

/// The write of PATH that a crash cut short brought to its end; none when there is none.
pub fn recover(
    b: &Blocking,
    path: &Path,
    root: Option<&Path>,
) -> Result<Option<Recovered>, Box<Refused>> {
    let mut step = |_| Flow::Go;
    let mut w = Writing::new(b, &mut step);
    w.recover_path(path, root)
        .map_err(|stop| Box::new(w.refused(path, None, stop)))
}

/// Why a write stopped.
enum Stop {
    /// The step or the wait ended the write where it was.
    Crash,
    Refuse(Why),
    Fs(FsError),
}

impl From<FsError> for Stop {
    fn from(e: FsError) -> Stop {
        Stop::Fs(e)
    }
}

impl From<io::Error> for Stop {
    fn from(e: io::Error) -> Stop {
        Stop::Fs(e.into())
    }
}

/// The files of the writes of one path.
struct Place {
    target: PathBuf,
    side: PathBuf,
    intent: PathBuf,
    /// The lock file; none locks the parent folder (there is no git folder).
    lock: Option<PathBuf>,
    kept_dir: PathBuf,
    kept_prefix: String,
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The checkout of PATH: the nearest folder above it with a `.git`.
fn checkout_of(path: &Path) -> Option<&Path> {
    path.ancestors()
        .skip(1)
        .find(|a| std::fs::symlink_metadata(a.join(".git")).is_ok())
}

/// The git folder of the checkout at ROOT: its `.git`, or the folder a `.git` file names.
fn git_dir(root: &Path) -> Option<PathBuf> {
    let dot = root.join(".git");
    if std::fs::metadata(&dot).ok()?.is_dir() {
        return std::fs::canonicalize(dot).ok();
    }
    let text = std::fs::read_to_string(&dot).ok()?;
    let at = text.strip_prefix("gitdir:")?.trim();
    std::fs::canonicalize(root.join(at)).ok()
}

fn no_file() -> Stop {
    Stop::Fs(FsError::Io(io::Error::other("the path names no file")))
}

impl Place {
    fn of(path: &Path, root: Option<&Path>) -> Result<Place, Stop> {
        let mut target = path.to_path_buf();
        if std::fs::symlink_metadata(path).is_ok_and(|m| m.is_symlink()) {
            let inside = root
                .or_else(|| checkout_of(path))
                .or_else(|| path.parent())
                .ok_or_else(no_file)?;
            let inside = std::fs::canonicalize(inside)?;
            target = std::fs::canonicalize(path)?;
            if !target.starts_with(&inside) {
                return Err(FsError::Escapes.into());
            }
        }
        let (Some(parent), Some(name)) = (target.parent(), target.file_name()) else {
            return Err(no_file());
        };
        let (parent, name) = (parent.to_path_buf(), name.to_string_lossy().into_owned());
        let hash = hex(&id(target.as_os_str().as_bytes())[..16]);
        let beside = |what: &str| parent.join(format!(".{name}.drgnx-{what}"));
        let kept_beside = format!(".{name}.drgnx-kept-");
        let state = checkout_of(&target)
            .and_then(git_dir)
            .map(|g| g.join("drgnx"));
        let Some(state) = state else {
            return Ok(Place {
                side: beside("save"),
                intent: beside("intent"),
                lock: None,
                kept_dir: parent.clone(),
                kept_prefix: kept_beside,
                target,
            });
        };
        std::fs::create_dir_all(&state)?;
        // an exchange of names works on one file system only
        let same = std::fs::metadata(&state)?.dev() == std::fs::metadata(&parent)?.dev();
        Ok(Place {
            side: if same {
                state.join(format!("{hash}.side"))
            } else {
                beside("save")
            },
            intent: state.join(format!("{hash}.intent")),
            lock: Some(state.join(format!("{hash}.lock"))),
            kept_dir: if same {
                state.join("kept")
            } else {
                parent.clone()
            },
            kept_prefix: if same {
                format!("{hash}-")
            } else {
                kept_beside
            },
            target,
        })
    }

    /// Where a text with the id TEXT is kept.
    fn kept(&self, text: &Id) -> PathBuf {
        let name = format!("{}{}", self.kept_prefix, hex(&text[..8]));
        self.kept_dir.join(name)
    }

    /// A name for TEXT that no kept file has: a kept file is never written over, as a program may still write into it.
    fn free_kept(&self, text: &Id) -> PathBuf {
        let first = self.kept(text);
        let mut at = first.clone();
        let mut n = 1u32;
        while std::fs::symlink_metadata(&at).is_ok() {
            let mut name = first.clone().into_os_string();
            name.push(format!("-{n}"));
            at = name.into();
            n += 1;
        }
        at
    }
}

/// Whether PATH names a side file of a safe write that is beside its file: a write under way, never a file of the
/// project.
pub fn is_side(path: &Path) -> bool {
    path.file_name().is_some_and(|n| {
        let n = n.as_bytes();
        n.first() == Some(&b'.') && n.windows(7).any(|w| w == b".drgnx-")
    })
}

/// The regular file at PATH open for reading; none when there is none.
fn open_regular(path: &Path) -> Result<Option<File>, Stop> {
    match crate::write::open_read(path) {
        Ok(f) => Ok(Some(f)),
        Err(FsError::Io(e)) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// The id of the file at PATH; none when there is none.
fn id_of(path: &Path) -> Result<Option<Id>, Stop> {
    let Some(mut f) = open_regular(path)? else {
        return Ok(None);
    };
    let mut hash = sha2::Sha256::new();
    let mut part = vec![0; crate::PART];
    loop {
        match f.read(&mut part) {
            Ok(0) => return Ok(Some(hash.finalize().into())),
            Ok(n) => hash.update(&part[..n]),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e.into()),
        }
    }
}

fn remove(path: &Path) -> Result<(), Stop> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }
}

fn sync_parent(path: &Path) -> Result<(), Stop> {
    if let Some(parent) = path.parent() {
        File::open(parent)?.sync_all()?;
    }
    Ok(())
}

/// Every extended attribute of FROM (ACLs and the SELinux context among them) set on TO: the names of those TO ends up
/// without. One that cannot be set but that TO already holds with FROM's value is not lost.
fn copy_xattrs(from: &File, to: &impl AsFd) -> Vec<String> {
    // the kernel's bounds: a name list and a value hold at most 64 KiB
    let mut list = vec![0u8; 1 << 16];
    let Ok(n) = rustix::fs::flistxattr(from, &mut list[..]) else {
        return Vec::new();
    };
    let mut value = vec![0u8; 1 << 16];
    let mut theirs = vec![0u8; 1 << 16];
    let mut lost = Vec::new();
    for name in list[..n].split(|b| *b == 0).filter(|s| !s.is_empty()) {
        let name = std::ffi::OsStr::from_bytes(name);
        let Ok(len) = rustix::fs::fgetxattr(from, name, &mut value[..]) else {
            continue;
        };
        if rustix::fs::fsetxattr(to, name, &value[..len], XattrFlags::empty()).is_err()
            && rustix::fs::fgetxattr(to, name, &mut theirs[..])
                .map_or(true, |l| theirs[..l] != value[..len])
        {
            lost.push(name.to_string_lossy().into_owned());
        }
    }
    lost
}

fn id_text(id: Option<Id>) -> String {
    id.map_or_else(|| "-".to_owned(), |id| hex(&id))
}

/// An id as a record holds it; none for a text that is no id.
fn id_from(text: &str) -> Option<Option<Id>> {
    if text == "-" {
        return Some(None);
    }
    let mut id = [0; 32];
    if text.len() != 64 {
        return None;
    }
    for (i, byte) in id.iter_mut().enumerate() {
        *byte = u8::from_str_radix(text.get(2 * i..2 * i + 2)?, 16).ok()?;
    }
    Some(Some(id))
}

/// The branch of the checkout of PATH, for the record; empty outside a checkout.
fn branch_of(path: &Path) -> String {
    checkout_of(path)
        .and_then(git_dir)
        .and_then(|g| std::fs::read_to_string(g.join("HEAD")).ok())
        .map(|head| head.trim().to_owned())
        .unwrap_or_default()
}

/// The lock of a path, until it is dropped.
enum Held {
    File(crate::LockFile),
    Dir(File),
}

impl Held {
    fn file(&self) -> &File {
        match self {
            Held::File(f) => f,
            Held::Dir(f) => f,
        }
    }
}

/// How the displaced file ended, with the id of what the side file holds.
enum Settled {
    /// It held the expected text.
    Done(Option<Id>),
    /// Another text went back to the path.
    PutBack(Option<Id>),
}

/// Whether a program still has a file open for writing.
enum Writers {
    /// None has, now.
    Gone,
    /// The system does not say.
    Unknown,
    /// The wait was ended.
    #[cfg(target_os = "linux")]
    Stopped,
}

struct Writing<'a> {
    b: &'a Blocking,
    step: &'a mut dyn FnMut(At) -> Flow,
    /// The file that is written, once it is known.
    target: Option<PathBuf>,
    /// The side file and the record are this write's own and nothing was exchanged: a refusal removes them.
    own: bool,
    /// Whether another program has the displaced file open cannot be known: it is kept.
    unknown: bool,
    lost: Vec<String>,
    kept: Vec<PathBuf>,
}

impl<'a> Writing<'a> {
    fn new(b: &'a Blocking, step: &'a mut dyn FnMut(At) -> Flow) -> Writing<'a> {
        Writing {
            b,
            step,
            target: None,
            own: false,
            unknown: false,
            lost: Vec::new(),
            kept: Vec::new(),
        }
    }

    fn at(&mut self, at: At) -> Result<(), Stop> {
        match (self.step)(at) {
            Flow::Go => Ok(()),
            #[cfg(test)]
            Flow::Crash => Err(Stop::Crash),
        }
    }

    fn lock(&mut self, place: &Place) -> Result<Held, Stop> {
        self.target = Some(place.target.clone());
        let held = match &place.lock {
            Some(file) => Held::File(crate::open_lock(self.b, file, 0o600)?),
            None => {
                let parent = place.target.parent().ok_or_else(no_file)?;
                Held::Dir(File::open(parent)?)
            }
        };
        match held.file().try_lock() {
            Ok(()) => {}
            Err(std::fs::TryLockError::WouldBlock) => {
                self.at(At::Busy)?;
                held.file().lock()?;
            }
            Err(std::fs::TryLockError::Error(e)) => return Err(e.into()),
        }
        Ok(held)
    }

    fn recover_path(
        &mut self,
        path: &Path,
        root: Option<&Path>,
    ) -> Result<Option<Recovered>, Stop> {
        let place = Place::of(path, root)?;
        let _held = self.lock(&place)?;
        self.recover(&place)
    }

    fn write(&mut self, request: &Request<'_>) -> Result<(), Stop> {
        let place = Place::of(request.path, request.root)?;
        let _held = self.lock(&place)?;
        let done = self.locked(request, &place);
        if let Err(stop) = &done
            && !matches!(stop, Stop::Crash)
            && self.own
        {
            for of_this in [&place.side, &place.intent] {
                if let Err(Stop::Fs(e)) = remove(of_this) {
                    tracing::warn!("a safe write leaves {}: {e}", of_this.display());
                }
            }
        }
        done
    }

    fn locked(&mut self, request: &Request<'_>, place: &Place) -> Result<(), Stop> {
        self.at(At::Lock)?;
        self.recover(place)?;
        self.unknown = false;
        self.own = true;
        let Request { expected, new, .. } = *request;
        if let Some(bytes) = new {
            self.write_side(place, bytes, request.mode)?;
            self.at(At::Side)?;
        }
        let new_id = new.map(id);
        let record = format!(
            "{}\n{}\n{}\n{}\n{}\n",
            request.op,
            place.target.display(),
            branch_of(&place.target),
            id_text(expected),
            id_text(new_id),
        );
        crate::write::replace_file_mode(&place.intent, record.as_bytes(), 0o600)?;
        sync_parent(&place.intent)?;
        self.at(At::Intent)?;
        let now = id_of(&place.target)?;
        if now != expected {
            return Err(Stop::Refuse(if now.is_none() {
                Why::Gone
            } else {
                Why::ChangedBefore
            }));
        }
        self.at(At::Compare)?;
        self.swap(place, expected.is_some(), new.is_some())?;
        self.own = false;
        self.at(At::Swap)?;
        let settled = match expected {
            Some(expected) => self.settle(place, expected, new_id)?,
            None => {
                self.at(At::Check)?;
                Settled::Done(None)
            }
        };
        match settled {
            Settled::Done(side) => self.clean(place, side),
            Settled::PutBack(side) => {
                self.clean(place, side)?;
                Err(Stop::Refuse(Why::ChangedAtTheWrite))
            }
        }
    }

    /// The new text at the path and the old one at the side file's name, in one step of the file system.
    fn swap(&mut self, place: &Place, old: bool, new: bool) -> Result<(), Stop> {
        match (old, new) {
            (true, true) => {
                if let Err(e) = crate::write::exchange(&place.side, &place.target) {
                    return Err(match id_of(&place.target)? {
                        None => Stop::Refuse(Why::Gone),
                        Some(_) => e.into(),
                    });
                }
            }
            (false, true) => {
                if !crate::write::rename_new(&place.side, &place.target)? {
                    return Err(Stop::Refuse(Why::ChangedBefore));
                }
            }
            (true, false) => {
                // no side file was written: the file itself moves there
                if !crate::write::rename_new(&place.target, &place.side)? {
                    return Err(io::Error::other("the side file's name is taken").into());
                }
            }
            (false, false) => {}
        }
        Ok(())
    }

    /// The new text in the side file, with the mode, the owner and the attributes of the file, on disk.
    fn write_side(&mut self, place: &Place, bytes: &[u8], mode: Option<u32>) -> Result<(), Stop> {
        remove(&place.side)?;
        let old = open_regular(&place.target)?;
        let st = old.as_ref().map(File::metadata).transpose()?;
        let mode = mode.or(st.as_ref().map(|s| s.mode() & 0o7777));
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(mode.unwrap_or(0o666) & 0o777)
            .open(&place.side)?;
        file.write_all(bytes)?;
        if let (Some(st), Some(old)) = (&st, &old) {
            if let Err(e) = std::os::unix::fs::fchown(&file, Some(st.uid()), Some(st.gid())) {
                tracing::info!("a written file keeps this process's owner: {e}");
            }
            self.lost = copy_xattrs(old, &file);
        }
        if let Some(mode) = mode {
            file.set_permissions(std::fs::Permissions::from_mode(mode))?;
        }
        file.sync_all()?;
        Ok(())
    }

    /// The displaced file checked, once no program has it open for writing; another text than EXPECTED goes back, up to
    /// four exchanges in all. NEW is what the first exchange put at the path.
    fn settle(&mut self, place: &Place, expected: Id, new: Option<Id>) -> Result<Settled, Stop> {
        self.wait(place)?;
        let held = id_of(&place.side)?;
        if held == Some(expected) {
            self.at(At::Check)?;
            return Ok(Settled::Done(held));
        }
        if held.is_none() {
            return Err(io::Error::other("the displaced file is gone").into());
        }
        self.keep(place)?;
        let mut last = new;
        let mut out = held;
        for _ in 1..4 {
            self.wait(place)?;
            let held = id_of(&place.side)?;
            self.at(At::Back)?;
            if id_of(&place.target)?.is_none() {
                // removed since: a removal of this write is undone, another program's is not
                if last.is_none() {
                    crate::write::rename_new(&place.side, &place.target)?;
                }
                out = id_of(&place.side)?;
                break;
            }
            crate::write::exchange(&place.side, &place.target)?;
            self.wait(place)?;
            out = id_of(&place.side)?;
            if out == last {
                break;
            }
            self.keep(place)?;
            last = held;
        }
        Ok(Settled::PutBack(out))
    }

    fn wait(&mut self, place: &Place) -> Result<(), Stop> {
        // a removal has no side file to wait for until the file moved there
        if std::fs::symlink_metadata(&place.side).is_err() {
            return Ok(());
        }
        let step = &mut *self.step;
        match writers_gone(self.b, &place.side, &mut || step(At::Waiting) == Flow::Go) {
            Writers::Gone => Ok(()),
            Writers::Unknown => {
                self.unknown = true;
                Ok(())
            }
            #[cfg(target_os = "linux")]
            Writers::Stopped => Err(Stop::Crash),
        }
    }

    /// The side file's text copied to a kept file.
    fn keep(&mut self, place: &Place) -> Result<(), Stop> {
        let Some(mut from) = open_regular(&place.side)? else {
            return Ok(());
        };
        let mut bytes = Vec::new();
        from.read_to_end(&mut bytes)?;
        std::fs::create_dir_all(&place.kept_dir)?;
        let at = place.free_kept(&id(&bytes));
        crate::write::replace_file_mode(&at, &bytes, 0o600)?;
        if !self.kept.contains(&at) {
            self.kept.push(at);
        }
        Ok(())
    }

    /// The side file and the record go. ALLOWED is the text the side file may hold and still be of no use.
    fn clean(&mut self, place: &Place, allowed: Option<Id>) -> Result<(), Stop> {
        let side = id_of(&place.side)?;
        match side {
            // a program may still write into it: the file itself is kept
            Some(text) if self.unknown => {
                std::fs::create_dir_all(&place.kept_dir)?;
                let at = place.free_kept(&text);
                std::fs::rename(&place.side, &at)?;
                self.kept.push(at);
            }
            _ => {
                if side.is_some() && side != allowed {
                    self.keep(place)?;
                }
                remove(&place.side)?;
                // a kept text that is at the path again need not be kept
                if let Some(at_path) = id_of(&place.target)? {
                    let same = place.kept(&at_path);
                    if self.kept.contains(&same) {
                        remove(&same)?;
                        self.kept.retain(|k| k != &same);
                    }
                }
            }
        }
        sync_parent(&place.target)?;
        self.at(At::Clean)?;
        remove(&place.intent)?;
        sync_parent(&place.intent)
    }

    /// The write that a crash cut short, from its record.
    fn recover(&mut self, place: &Place) -> Result<Option<Recovered>, Stop> {
        let record = match std::fs::read_to_string(&place.intent) {
            Ok(record) => record,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                // a side file with no record is from before the record: that write's own text
                remove(&place.side)?;
                return Ok(None);
            }
            Err(e) => return Err(e.into()),
        };
        let mut lines = record.lines().rev();
        let (Some(new), Some(expected)) = (
            lines.next().and_then(id_from),
            lines.next().and_then(id_from),
        ) else {
            return Err(io::Error::other(format!(
                "the record of an unfinished write cannot be read: {}",
                place.intent.display()
            ))
            .into());
        };
        let side = id_of(&place.side)?;
        let now = id_of(&place.target)?;
        let (ended, allowed) = match (side, expected) {
            (None, _) if now == new => (Recovered::Done, None),
            (None, _) => (Recovered::Refused, None),
            (Some(_), Some(expected)) if now == new => match self.settle(place, expected, new)? {
                Settled::Done(side) => (Recovered::Done, side),
                Settled::PutBack(side) => (Recovered::Refused, side),
            },
            // the side file holds that write's own text, or one that the path has moved past
            (Some(_), _) => (Recovered::Refused, new),
        };
        self.clean(place, allowed)?;
        Ok(Some(ended))
    }

    fn refused(&mut self, path: &Path, expected: Option<Id>, stop: Stop) -> Refused {
        let (why, detail) = match stop {
            Stop::Crash => (
                Why::Io(io::ErrorKind::Interrupted),
                "the write was cut short".to_owned(),
            ),
            Stop::Refuse(why) => (why, String::new()),
            Stop::Fs(FsError::Io(e)) => (Why::Io(e.kind()), e.to_string()),
            Stop::Fs(e) => (Why::Io(io::ErrorKind::Other), e.to_string()),
        };
        let target = self.target.as_deref().unwrap_or(path);
        let found = id_of(target).ok().flatten();
        Refused {
            path: path.to_path_buf(),
            why,
            expected,
            found,
            kept: std::mem::take(&mut self.kept),
            detail,
        }
    }
}

#[cfg(test)]
mod tests;
