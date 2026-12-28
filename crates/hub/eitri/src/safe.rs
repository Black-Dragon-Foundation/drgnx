//! The safe write: a file of a project is replaced only when it holds the text that the caller saw
//! (docs/develop/standards/files.md, "The safe write").
//!
//! The order of one write: the lock of the path; the new text in a side file in the git folder; the intent record; one
//! look for a program that writes the file and the compare; the atomic exchange of the two names; one look at the
//! displaced file; then the side file and the record go, and the folders are synced. A displaced file with another text,
//! or with a writer, is exchanged back. No step waits for another program. A write that a crash cut short is brought to
//! its end by the next write of the path, or when its checkout is opened, from the record.
//!
//! After the exchange a side file is removed only when it holds the text that the write can spare and nobody writes it.
//! Else the file itself moves to the kept texts.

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
use linux::{mount_of, writers};
#[cfg(not(target_os = "linux"))]
mod other;
#[cfg(not(target_os = "linux"))]
use other::{mount_of, writers};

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
    /// Another program has the file open for writing.
    OpenForWriting,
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
    /// The new text is at the path, and the write did not end.
    pub written: bool,
    detail: String,
}

impl Refused {
    /// Whether the file had the text with the id NEW before this write began and no text was set aside, so the caller's
    /// write is done.
    pub fn is_saved_already(&self, new: Id) -> bool {
        self.why == Why::ChangedBefore && self.kept.is_empty() && self.found == Some(new)
    }
}

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: ", self.path.display())?;
        f.write_str(match (self.written, self.found.is_some()) {
            (false, _) => "not written: ",
            (true, true) => "the new text is in the file, but the write did not end: ",
            (true, false) => "the file is removed, but the write did not end: ",
        })?;
        match self.why {
            Why::ChangedBefore => {
                f.write_str("the file holds another text than the one that was read")?;
            }
            Why::ChangedAtTheWrite => {
                f.write_str("the file got another text as it was written")?;
                if self.kept.is_empty() {
                    f.write_str(", and that text is in the file")?;
                }
            }
            Why::OpenForWriting => f.write_str(
                "another program has the file open for writing; close it there and write again",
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

/// What the recovery of one write did.
#[derive(Debug, PartialEq, Eq)]
pub struct Recovery {
    pub ended: Recovered,
    /// The files that hold a text which is not at the path.
    pub kept: Vec<PathBuf>,
}

/// How the recovery of a write that a crash cut short ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Recovered {
    /// The new text is at the path.
    Done,
    /// Nothing of the write is at the path.
    Refused,
}

/// Where a write is; the unit tests put other programs, crashes and faults there.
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
    /// The displaced text is about to go back.
    Back,
    /// The folders are about to be synced.
    Sync,
    /// The side file is gone and the record is not yet.
    Clean,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Flow {
    Go,
    /// The process dies here: no step is undone.
    #[cfg(test)]
    Crash,
    /// The system refuses what the write does here.
    #[cfg(test)]
    Fail,
}

/// REQUEST written, or why not.
pub fn write(b: &Blocking, request: &Request<'_>) -> Result<Done, Box<Refused>> {
    write_at(b, request, &mut |_| Flow::Go)
}

fn write_at(b: &Blocking, request: &Request<'_>, step: Steps<'_>) -> Result<Done, Box<Refused>> {
    let prepared = prepare_at(b, request, step)?;
    prepared.land_at(step).finish_at(step)
}

/// The write of PATH that a crash cut short brought to its end; none when there is none.
pub fn recover(
    b: &Blocking,
    path: &Path,
    root: Option<&Path>,
) -> Result<Option<Recovery>, Box<Refused>> {
    recover_at(b, path, root, &mut |_| Flow::Go)
}

fn recover_at(
    b: &Blocking,
    path: &Path,
    root: Option<&Path>,
    step: Steps<'_>,
) -> Result<Option<Recovery>, Box<Refused>> {
    let mut kept = Vec::new();
    let mut target = path.to_path_buf();
    let ended = (|| {
        let place = Place::of(path, root)?;
        target.clone_from(&place.target);
        let _held = lock(b, &place, step)?;
        recover_place(&place, &mut kept, step)
    })();
    match ended {
        Ok(ended) => Ok(ended.map(|ended| Recovery { ended, kept })),
        Err(stop) => Err(Box::new(refused(path, &target, None, stop, kept))),
    }
}

/// The writes of the checkout at ROOT that a crash cut short, each brought to its end.
pub fn recover_checkout(b: &Blocking, root: &Path) -> Vec<(PathBuf, Recovery)> {
    let Some(state) = git_dir(root).map(|g| g.join("drgnx")) else {
        return Vec::new();
    };
    let Ok(entries) = std::fs::read_dir(state) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let record = entry.path();
        if record.extension().is_none_or(|x| x != "intent") {
            continue;
        }
        // the second line of a record names the file
        let Ok(text) = std::fs::read_to_string(&record) else {
            continue;
        };
        let Some(target) = text.lines().nth(1).map(PathBuf::from) else {
            continue;
        };
        match recover(b, &target, Some(root)) {
            Ok(Some(ended)) => out.push((target, ended)),
            Ok(None) => {}
            Err(e) => tracing::warn!("an unfinished write is not ended: {e}"),
        }
    }
    out
}

/// Why a write stopped.
enum Stop {
    /// A test ended the write at a step, where it was.
    #[cfg(test)]
    Crash,
    Refuse(Why),
    Fs(FsError),
}

impl Stop {
    /// Whether a test ended the process here: nothing is undone then.
    #[cfg(test)]
    fn died(&self) -> bool {
        matches!(self, Stop::Crash)
    }

    /// Outside a test no step ends the process.
    #[cfg(not(test))]
    fn died(&self) -> bool {
        false
    }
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
#[derive(Clone)]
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
        // an exchange of names works in one mount of one file system only
        let same = std::fs::metadata(&state)?.dev() == std::fs::metadata(&parent)?.dev()
            && mount_of(&state) == mount_of(&parent);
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

/// Whether a program has the file at PATH open for writing now, so that a change of the name at PATH would send what it
/// writes into a file that is no longer there. False where the system cannot tell.
pub fn has_writer(path: &Path) -> bool {
    matches!(writers(path), Writers::Busy)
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

/// Whether a program has a file open for writing, by one look.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Writers {
    /// None has, now.
    Gone,
    /// One has.
    Busy,
    /// The system does not say.
    Unknown,
}

/// One write of one path: what it is, what it did, and the texts that it set aside.
struct Job {
    place: Place,
    expected: Option<Id>,
    new: Option<Id>,
    /// The names are exchanged: from here, a side file goes only when it holds this write's new text.
    swapped: bool,
    lost: Vec<String>,
    kept: Vec<PathBuf>,
}

/// A write that is ready to be put in place: the new text and the record are on disk, and the path is locked.
pub struct Prepared {
    job: Job,
    path: PathBuf,
    _lock: Held,
}

/// A write after its exchange, or after the refusal of it: [`Landed::finish`] syncs and removes what the write left.
pub struct Landed {
    prepared: Prepared,
    end: Result<End, Stop>,
}

/// How the exchange of a write ended.
struct End {
    /// The text that the side file can hold and be of no more use.
    allowed: Option<Id>,
    /// Why the path does not have the new text.
    why: Option<Why>,
}

/// The steps of a write as the unit tests see them.
type Steps<'a> = &'a mut dyn FnMut(At) -> Flow;

fn at(step: Steps<'_>, at: At) -> Result<(), Stop> {
    match step(at) {
        Flow::Go => Ok(()),
        #[cfg(test)]
        Flow::Crash => Err(Stop::Crash),
        #[cfg(test)]
        Flow::Fail => Err(Stop::Fs(io::Error::other("a fault at this step").into())),
    }
}

/// The lock of the path: it waits for another safe write of it, and for no other program.
fn lock(b: &Blocking, place: &Place, step: Steps<'_>) -> Result<Held, Stop> {
    let held = match &place.lock {
        Some(file) => Held::File(crate::open_lock(b, file, 0o600)?),
        None => {
            let parent = place.target.parent().ok_or_else(no_file)?;
            Held::Dir(File::open(parent)?)
        }
    };
    match held.file().try_lock() {
        Ok(()) => {}
        Err(std::fs::TryLockError::WouldBlock) => {
            at(step, At::Busy)?;
            held.file().lock()?;
        }
        Err(std::fs::TryLockError::Error(e)) => return Err(e.into()),
    }
    Ok(held)
}

fn refused(
    path: &Path,
    target: &Path,
    expected: Option<Id>,
    stop: Stop,
    kept: Vec<PathBuf>,
) -> Refused {
    let (why, detail) = match stop {
        #[cfg(test)]
        Stop::Crash => (
            Why::Io(io::ErrorKind::Interrupted),
            "the write was cut short".to_owned(),
        ),
        Stop::Refuse(why) => (why, String::new()),
        Stop::Fs(FsError::Unsupported(_)) => (
            Why::Io(io::ErrorKind::Unsupported),
            "this file system cannot exchange two files in one step, so drgnx does not save over a file here"
                .to_owned(),
        ),
        Stop::Fs(FsError::Io(e)) => (Why::Io(e.kind()), e.to_string()),
        Stop::Fs(e) => (Why::Io(io::ErrorKind::Other), e.to_string()),
    };
    Refused {
        path: path.to_path_buf(),
        why,
        expected,
        found: id_of(target).ok().flatten(),
        kept,
        written: false,
        detail,
    }
}

impl Job {
    /// The new text at the path and the old one at the side file's name, in one step of the file system. An error says
    /// that no name moved.
    fn swap(&mut self) -> Result<(), Stop> {
        let place = &self.place;
        match (self.expected.is_some(), self.new.is_some()) {
            (true, true) => {
                if let Err(e) = crate::write::exchange_unsynced(&place.side, &place.target) {
                    return Err(match id_of(&place.target)? {
                        None => Stop::Refuse(Why::Gone),
                        Some(_) => e.into(),
                    });
                }
            }
            (false, true) => {
                if !crate::write::rename_new_unsynced(&place.side, &place.target)? {
                    return Err(Stop::Refuse(Why::ChangedBefore));
                }
            }
            (true, false) => {
                // no side file was written: the file itself moves there
                if !crate::write::rename_new_unsynced(&place.target, &place.side)? {
                    return Err(io::Error::other("the side file's name is taken").into());
                }
            }
            (false, false) => return Ok(()),
        }
        self.swapped = true;
        Ok(())
    }

    /// The compare and the exchange. It reads and renames; it syncs nothing and waits for no program.
    fn land(&mut self, step: Steps<'_>) -> Result<End, Stop> {
        // the look before the read: a writer that closes between the two shows in the text
        let open = self.expected.is_some() && writers(&self.place.target) == Writers::Busy;
        let now = id_of(&self.place.target)?;
        if now != self.expected {
            return Err(Stop::Refuse(if now.is_none() {
                Why::Gone
            } else {
                Why::ChangedBefore
            }));
        }
        if open {
            return Err(Stop::Refuse(Why::OpenForWriting));
        }
        at(step, At::Compare)?;
        self.swap()?;
        at(step, At::Swap)?;
        match self.expected {
            Some(expected) => self.settle(expected, step),
            None => {
                at(step, At::Check)?;
                Ok(End {
                    allowed: None,
                    why: None,
                })
            }
        }
    }

    /// The displaced file looked at one time: it holds EXPECTED and nobody writes it, or it goes back to the path.
    fn settle(&mut self, expected: Id, step: Steps<'_>) -> Result<End, Stop> {
        let open = writers(&self.place.side) == Writers::Busy;
        let held = id_of(&self.place.side)?;
        if held.is_none() {
            return Err(io::Error::other("the displaced file is gone").into());
        }
        if !open && held == Some(expected) {
            at(step, At::Check)?;
            return Ok(End {
                allowed: held,
                why: None,
            });
        }
        self.put_back(step)?;
        Ok(End {
            allowed: self.new,
            why: Some(if open {
                Why::OpenForWriting
            } else {
                Why::ChangedAtTheWrite
            }),
        })
    }

    /// The displaced file itself back at the path, while the path still has what this write put there. A text that came
    /// between the look and the exchange is newer and goes back in turn, up to four exchanges in all. What stays in the
    /// side file is kept by the cleaning.
    fn put_back(&mut self, step: Steps<'_>) -> Result<(), Stop> {
        let (side, target) = (&self.place.side, &self.place.target);
        let mut last = self.new;
        for _ in 1..4 {
            at(step, At::Back)?;
            let now = id_of(target)?;
            if now != last {
                break;
            }
            if now.is_none() {
                // a removal of this write is undone only while no other file has the name
                crate::write::rename_new_unsynced(side, target)?;
                break;
            }
            if let Err(e) = crate::write::exchange_unsynced(side, target) {
                tracing::warn!("a text cannot go back to {}: {e}", target.display());
                break;
            }
            if id_of(side)? == last {
                break;
            }
            last = id_of(target)?;
        }
        Ok(())
    }

    /// The side file goes when it holds ALLOWED and nobody writes it. Else the file itself moves to the kept texts.
    fn discard(&mut self, allowed: Option<Id>) -> Result<(), Stop> {
        let Some(text) = id_of(&self.place.side)? else {
            return Ok(());
        };
        let writers = writers(&self.place.side);
        let spent = Some(text) == allowed;
        if spent && writers == Writers::Gone {
            return remove(&self.place.side);
        }
        std::fs::create_dir_all(&self.place.kept_dir)?;
        let kept = self.place.free_kept(&text);
        std::fs::rename(&self.place.side, &kept)?;
        // where the system does not say who writes a file, a text that was seen is set aside and is no news
        if !(spent && writers == Writers::Unknown) {
            tracing::warn!(
                "{} holds a text that is not at {}",
                kept.display(),
                self.place.target.display()
            );
            self.kept.push(kept);
        }
        Ok(())
    }

    /// The side file, then the syncs of the folders, then the record. A sync that fails is told after the rest is done.
    fn clean(&mut self, allowed: Option<Id>, step: Steps<'_>) -> Result<(), Stop> {
        self.discard(allowed)?;
        let synced = at(step, At::Sync)
            .and_then(|()| sync_parent(&self.place.target))
            .and_then(|()| sync_parent(&self.place.side));
        at(step, At::Clean)?;
        remove(&self.place.intent)?;
        let recorded = sync_parent(&self.place.intent);
        synced.and(recorded)
    }

    /// The new text in the side file, with the mode, the owner and the attributes of the file, on disk.
    fn write_side(&mut self, bytes: &[u8], mode: Option<u32>) -> Result<(), Stop> {
        remove(&self.place.side)?;
        let old = open_regular(&self.place.target)?;
        let st = old.as_ref().map(File::metadata).transpose()?;
        let mode = mode.or(st.as_ref().map(|s| s.mode() & 0o7777));
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(mode.unwrap_or(0o666) & 0o777)
            .open(&self.place.side)?;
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

    /// The side file and the record on disk, before anything is exchanged.
    fn prepare(&mut self, request: &Request<'_>, step: Steps<'_>) -> Result<(), Stop> {
        if let Some(bytes) = request.new {
            self.write_side(bytes, request.mode)?;
            at(step, At::Side)?;
        }
        let record = format!(
            "{}\n{}\n{}\n{}\n{}\n",
            request.op,
            self.place.target.display(),
            branch_of(&self.place.target),
            id_text(self.expected),
            id_text(self.new),
        );
        crate::write::replace_file_mode(&self.place.intent, record.as_bytes(), 0o600)?;
        sync_parent(&self.place.intent)?;
        at(step, At::Intent)
    }
}

/// The write of PLACE that a crash cut short, brought to its end from its record; none when there is none.
fn recover_place(
    place: &Place,
    kept: &mut Vec<PathBuf>,
    step: Steps<'_>,
) -> Result<Option<Recovered>, Stop> {
    let record = match std::fs::read_to_string(&place.intent) {
        Ok(record) => record,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            // the record is on disk before any exchange: a side file without one holds its write's own text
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
    let mut job = Job {
        place: place.clone(),
        expected,
        new,
        swapped: true,
        lost: Vec::new(),
        kept: Vec::new(),
    };
    let side = id_of(&place.side)?;
    let now = id_of(&place.target)?;
    let ended = if now == new {
        Recovered::Done
    } else {
        Recovered::Refused
    };
    let done = (|| {
        let (ended, allowed) = match expected {
            // the exchange happened and the displaced file was not looked at, or was not put back
            Some(expected) if side.is_some() && side != new && now == new => {
                let end = job.settle(expected, step)?;
                match end.why {
                    None => (Recovered::Done, end.allowed),
                    Some(_) => (Recovered::Refused, end.allowed),
                }
            }
            _ => (ended, new),
        };
        job.clean(allowed, step)?;
        Ok(Some(ended))
    })();
    kept.append(&mut job.kept);
    done
}

/// The checks and the files of REQUEST up to its record, under the lock of the path.
pub fn prepare(b: &Blocking, request: &Request<'_>) -> Result<Prepared, Box<Refused>> {
    prepare_at(b, request, &mut |_| Flow::Go)
}

fn prepare_at(
    b: &Blocking,
    request: &Request<'_>,
    step: Steps<'_>,
) -> Result<Prepared, Box<Refused>> {
    // it syncs: a sync waits behind every other write of the disk
    saman::plane::check("eitri::safe::prepare");
    let mut kept = Vec::new();
    let mut target = request.path.to_path_buf();
    let ready = (|| {
        let place = Place::of(request.path, request.root)?;
        target.clone_from(&place.target);
        let held = lock(b, &place, step)?;
        at(step, At::Lock)?;
        recover_place(&place, &mut kept, step)?;
        Ok((place, held))
    })();
    let (place, held) = match ready {
        Ok(ready) => ready,
        Err(stop) => {
            return Err(Box::new(refused(
                request.path,
                &target,
                request.expected,
                stop,
                kept,
            )));
        }
    };
    let mut job = Job {
        place,
        expected: request.expected,
        new: request.new.map(id),
        swapped: false,
        lost: Vec::new(),
        kept,
    };
    if let Err(stop) = job.prepare(request, step) {
        if !stop.died() {
            for of_this in [&job.place.side, &job.place.intent] {
                if let Err(Stop::Fs(e)) = remove(of_this) {
                    tracing::warn!("a safe write leaves {}: {e}", of_this.display());
                }
            }
        }
        return Err(Box::new(refused(
            request.path,
            &target,
            request.expected,
            stop,
            job.kept,
        )));
    }
    Ok(Prepared {
        job,
        path: request.path.to_path_buf(),
        _lock: held,
    })
}

impl Prepared {
    /// The compare and the exchange of the write. It syncs nothing and waits for no program, so a thread that others
    /// need can run it.
    pub fn land(self) -> Landed {
        self.land_at(&mut |_| Flow::Go)
    }

    fn land_at(mut self, step: Steps<'_>) -> Landed {
        let end = self.job.land(step);
        Landed {
            prepared: self,
            end,
        }
    }
}

impl Landed {
    /// Whether the path has the new text now.
    pub fn is_written(&self) -> bool {
        matches!(&self.end, Ok(End { why: None, .. }))
    }

    /// The write brought to its end: the side file and the record gone, the folders synced.
    pub fn finish(self) -> Result<Done, Box<Refused>> {
        self.finish_at(&mut |_| Flow::Go)
    }

    fn finish_at(self, step: Steps<'_>) -> Result<Done, Box<Refused>> {
        let Prepared {
            mut job,
            path,
            _lock,
        } = self.prepared;
        let stop = match self.end {
            // the process died: nothing is undone
            Err(stop) if stop.died() => stop,
            Ok(End { allowed, why }) => match (why, job.clean(allowed, step)) {
                (Some(why), cleaned) => {
                    if let Err(Stop::Fs(e)) = cleaned {
                        tracing::warn!("a safe write of {} did not end: {e}", path.display());
                    }
                    Stop::Refuse(why)
                }
                (None, Err(stop)) => stop,
                (None, Ok(())) => {
                    return Ok(Done {
                        lost: job.lost,
                        kept: job.kept,
                    });
                }
            },
            Err(stop) => {
                let cleaned = if job.swapped {
                    job.clean(job.new, step)
                } else {
                    remove(&job.place.side).and_then(|()| remove(&job.place.intent))
                };
                if let Err(Stop::Fs(e)) = cleaned {
                    tracing::warn!("a safe write of {} did not end: {e}", path.display());
                }
                stop
            }
        };
        let put_back = matches!(stop, Stop::Refuse(_));
        let mut out = refused(&path, &job.place.target, job.expected, stop, job.kept);
        out.written = job.swapped && !put_back && out.found == job.new;
        Err(Box::new(out))
    }
}

#[cfg(test)]
mod tests;
