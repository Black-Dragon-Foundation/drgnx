//! A job's own layer over an idle pool folder (docs/develop/sleipnir.md, "A folder as a lower layer").
//!
//! Where the pool's file system overlays, every job of a pooled output runs over a folder F that no job writes in place (the
//! shared lower, docs/specs/drgnx/2026-12-19-output-folder-life-review.md, section 10): F's `data` is the lower layer, the
//! job's writes go to an upper layer in `F/layers/lK/`, and the layer is on record in F (`Phase::Shared`) for the job's life.
//! At the job's end the layer is closed on record; when no layer of F is open the newest good one is merged into F and the
//! others are removed, or, when none is good, all are removed:
//!
//! - **Merged**: F then holds what the job saw at its end (F's files the job did not touch, and the layer), the one view
//!   cargo's fingerprints took as valid for the job's tree, and F's record of the source it was built from is replaced by the
//!   job's, as one unit.
//! - **Closed**: another layer is still open; nothing is merged yet. A folder with a good layer closed takes no new layer
//!   (`merge-waiting`), so overlapping jobs cannot keep the merge away.
//! - **Discarded** (with a typed reason, [`Why`]) when the job did not end well, wrote nothing, or the merge failed.
//!
//! The merge is renames on one file system, never a copy of bytes and never an unlink: a lower entry that the layer
//! replaces or deletes is renamed into the layer's `old` folder, and at the merge's end every layer folder is renamed to
//! `layers/gone-*` under the partition's lock. Their files are deleted after the folder is free ([`Pool::remove_gone`],
//! at the idle I/O class). Before its first rename F is recorded as `Changing(Merge)` in the register, with the chain it
//! moves (the newest good layer and the layers it stacks on, from the bottom, one `MergeStep` a layer). A merge that
//! yielded, or that the runner's start finds, resumes from that record; a merge that failed is trashed whole
//! ([`trash_whole`]).

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use eitri::LockFile;
use forseti::disk::plan as fplan;
use forseti::share::Method;
use rustix::fs::{FlockOperation, flock};

use super::{Borrow, Lease, Left, Pick, Picked, Pool, Register, epoch_s, io_err, make_writable};
use crate::sync::sources::Source;
use forseti::disk::folder::{Event, Owner};

/// The folder under a pool folder that holds its jobs' layers.
pub(super) const LAYERS: &str = "layers";

/// The name start of a finished layer folder under [`LAYERS`]: its files wait for [`Pool::remove_gone`].
const GONE: &str = "gone-";

/// An output folder the pool lent an attempt, as the container's mount reads it: the output's name, the folder's `data`
/// and, for a job under a layer, the layer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pooled {
    pub name: String,
    pub path: PathBuf,
    pub layer: Option<Layer>,
}

/// A job's layer over a pool folder.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Layer {
    /// What the job writes: the upper layer.
    pub upper: PathBuf,
    /// The kernel's work folder of the mount.
    pub work: PathBuf,
    /// A read-only view stacked on a closed layer (P6 B): where its stack is mounted (`lK`'s upper over the folder's
    /// `data`, [`super::stack`]), the container's lower in place of `data`. None: the job's lower is `data`.
    pub lower: Option<PathBuf>,
    /// The folders under the lower one, the top one first: the parts of a result ([`crate::sync::results`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub below: Vec<PathBuf>,
    dir: PathBuf,
}

/// Why a layer was dropped without a merge, as the attempt's `lend` fact and `jobs why` name it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Why {
    /// The job ended well and wrote nothing in its layer: no merge, the lower stays as it was.
    NoEvidence,
    /// The job did not end well (an eviction, a cancel, an infra end).
    NotFinished,
}

impl Why {
    pub fn text(self) -> &'static str {
        match self {
            Why::NoEvidence => "the job wrote nothing in the folder",
            Why::NotFinished => "the job did not end well",
        }
    }
}

/// How a layer ended at its job's release. A merge is never part of it: the settle after the result merges (P6 step A).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "end", rename_all = "kebab-case")]
pub enum End {
    /// The job's layer is closed and kept until the settle merges it (GOOD: the job ended well and wrote something).
    Closed {
        good: bool,
    },
    Discarded {
        why: Why,
    },
}

impl Pooled {
    /// The output NAME of a job that starts from a result, as START shows it: its own part over the parts of the result, or
    /// its own part alone.
    pub fn of_start(start: &crate::sync::results::Start) -> Pooled {
        let name = start.output.clone();
        let Some(m) = start.mount() else {
            return Pooled {
                name,
                path: start.files(),
                layer: None,
            };
        };
        let mut lowers = m.lowers.into_iter();
        Pooled {
            name,
            path: lowers.next().unwrap_or_else(|| start.files()),
            layer: Some(Layer {
                upper: start.files(),
                dir: m.work.parent().map(Path::to_path_buf).unwrap_or_default(),
                work: m.work,
                lower: None,
                below: lowers.collect(),
            }),
        }
    }
}

impl Layer {
    /// A layer at DIR that is not made (a test of a mount spec).
    #[cfg(test)]
    pub fn at_for_test(dir: &str) -> Layer {
        Layer {
            upper: Path::new(dir).join("upper"),
            work: Path::new(dir).join("work"),
            lower: None,
            below: vec![],
            dir: PathBuf::from(dir),
        }
    }

    /// The layer folder DIR as it is on disk (no stack).
    fn at(dir: PathBuf) -> Layer {
        Layer {
            upper: dir.join("upper"),
            work: dir.join("work"),
            lower: None,
            below: vec![],
            dir,
        }
    }

    /// The file whose shared lock marks the layer live: the lease holds it, and the job's `job-exec` takes it too.
    pub fn lock_path(&self) -> PathBuf {
        self.dir.join("lock")
    }

    /// The layer's folder name (`l1`), for the fact.
    pub fn name(&self) -> String {
        self.dir
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default()
    }

    /// The folder it is under: the pool folder.
    pub fn folder(&self) -> PathBuf {
        self.dir
            .parent()
            .and_then(Path::parent)
            .map(Path::to_path_buf)
            .unwrap_or_default()
    }
}

impl Lease {
    /// The folder as the container's mount reads it: the output's name, its lower (the folder's `data`, or a stacked
    /// view's mount, [`Layer::lower`]) and the layer.
    pub fn pooled(&self) -> Pooled {
        Pooled {
            name: self.output.clone(),
            path: self
                .layer
                .as_ref()
                .and_then(|l| l.lower.clone())
                .unwrap_or_else(|| self.path.clone()),
            layer: self.layer.clone(),
        }
    }
}

/// A new, empty layer under the pool folder F: the smallest unused name.
pub(super) fn make(b: &saman::Blocking, f: &Path) -> villa::Result<Layer> {
    let layers = f.join(LAYERS);
    eitri::fs::create_dir_all(b, &layers).map_err(|e| io_err("a layers folder", e))?;
    let k = (1..)
        .find(|k| !eitri::fs::present(b, layers.join(format!("l{k}"))))
        .unwrap_or(1);
    let dir = layers.join(format!("l{k}"));
    let l = Layer {
        upper: dir.join("upper"),
        work: dir.join("work"),
        lower: None,
        below: vec![],
        dir,
    };
    for d in [&l.upper, &l.work] {
        eitri::fs::create_dir_all(b, d).map_err(|e| io_err("a layer", e))?;
    }
    Ok(l)
}

/// The lock of the partition of pool folder DIR, held exclusive (it waits for a holder: each holds it for record steps
/// only). None when it can not be taken.
pub(super) fn partition_lock(b: &saman::Blocking, dir: &Path) -> Option<LockFile> {
    let gate = eitri::open_lock(b, &dir.parent()?.join("lock"), 0o600).ok()?;
    flock(&gate, FlockOperation::LockExclusive).ok()?;
    Some(gate)
}

/// A whiteout: the overlay's record that the job deleted a lower file (a character device 0/0).
fn whiteout(m: &fs::Metadata) -> bool {
    m.file_type().is_char_device() && m.rdev() == 0
}

/// One kind of the merge's file system calls: how many ran and their seconds in all.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Tally {
    pub n: u64,
    pub s: f64,
}

impl Tally {
    /// F run and counted.
    fn time<T>(&mut self, f: impl FnOnce() -> T) -> T {
        let lap = stund::Lap::start();
        let r = f();
        self.n += 1;
        self.s += lap.secs();
        r
    }
}

/// The merge's file system calls by kind, so a slow merge says which call waited (desktop, 2026-12-21: 116 entries took
/// from 4.5 s to 46.5 s, all of it in the renames part).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct MergeCalls {
    pub readdir: Tally,
    pub stat: Tally,
    pub xattr: Tally,
    pub chmod: Tally,
    pub rename: Tally,
    pub set_times: Tally,
    /// The links' texts read by the check before the renames (`check_links`).
    pub readlink: Tally,
    /// The one sync of the file system after the renames (`Pool::finish_layers`).
    pub sync: Tally,
}

impl MergeCalls {
    /// The figures for a log line: `stat 12/0.01 s` for each kind that ran.
    pub(super) fn words(&self) -> String {
        [
            ("readdir", self.readdir),
            ("stat", self.stat),
            ("xattr", self.xattr),
            ("chmod", self.chmod),
            ("rename", self.rename),
            ("set_times", self.set_times),
            ("readlink", self.readlink),
            ("sync", self.sync),
        ]
        .iter()
        .filter(|(_, t)| t.n > 0)
        .map(|(k, t)| format!("{k} {}/{:.2} s", t.n, t.s))
        .collect::<Vec<_>>()
        .join(", ")
    }

    /// The figures as the settle scheduler learns them (`forseti::settle::Tally`).
    pub fn tally(&self) -> forseti::settle::Tally {
        [
            ("readdir", self.readdir),
            ("stat", self.stat),
            ("xattr", self.xattr),
            ("chmod", self.chmod),
            ("rename", self.rename),
            ("set_times", self.set_times),
            ("readlink", self.readlink),
            ("sync", self.sync),
        ]
        .into_iter()
        .filter(|(_, t)| t.n > 0)
        .map(|(k, t)| (k.to_string(), forseti::settle::CallTally { n: t.n, s: t.s }))
        .collect()
    }
}

/// What of LOWER's path is there, and what it is.
fn kind(b: &saman::Blocking, p: &Path, calls: &mut MergeCalls) -> Option<fs::FileType> {
    calls
        .stat
        .time(|| eitri::fs::symlink_metadata(b, p))
        .ok()
        .map(|m| m.file_type())
}

/// DIR made writable and searchable by its owner: one stat, and one change when its mode lacks the bits. The merge needs
/// this of each folder it adds to or removes from, and of no other (a walk of the whole pool folder made a release take
/// minutes, 2026-12-19).
fn ensure_writable(b: &saman::Blocking, dir: &Path, calls: &mut MergeCalls) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let mode = calls
        .stat
        .time(|| eitri::fs::metadata(b, dir))?
        .permissions()
        .mode();
    if mode & 0o700 != 0o700 {
        calls.chmod.time(|| {
            eitri::fs::set_permissions(b, dir, fs::Permissions::from_mode(mode | 0o700))
        })?;
    }
    Ok(())
}

/// Where a merge sets aside the lower entries that the layer replaces or deletes: the folder `old` of the merged layer,
/// one numbered entry each. The merge unlinks nothing (desktop, 2026-12-21: the unlinks of GBs of replaced test binaries
/// held the folder in its merge for 75 to 211 s); the finished layers' removal deletes them after the folder is free.
pub(super) struct SetAside {
    dir: PathBuf,
    next: u64,
    made: bool,
}

impl SetAside {
    /// Entries go into DIR (made at the first one), numbered after the highest that a merge before (one that yielded, or
    /// that a restart found) left there.
    pub(super) fn in_folder(b: &saman::Blocking, dir: PathBuf) -> SetAside {
        let next = eitri::fs::read_dir(b, &dir)
            .map(|rd| {
                rd.flatten()
                    .filter_map(|e| e.file_name().to_str()?.parse::<u64>().ok())
                    .map(|n| n + 1)
                    .max()
                    .unwrap_or(0)
            })
            .unwrap_or(0);
        SetAside {
            dir,
            next,
            made: next > 0,
        }
    }

    /// P, an entry of the lower, moved into the folder, whatever it is; nothing there is fine. A directory that moves to
    /// another parent must be writable by its owner (its `..` changes). The directories a move changes go into DIRS.
    fn take(
        &mut self,
        b: &saman::Blocking,
        p: &Path,
        calls: &mut MergeCalls,
        dirs: &mut Vec<PathBuf>,
    ) -> io::Result<()> {
        let Some(t) = kind(b, p, calls) else {
            return Ok(());
        };
        if let Some(parent) = p.parent() {
            touched(dirs, parent);
        }
        touched(dirs, &self.dir);
        if !self.made {
            eitri::fs::create_dir_all(b, &self.dir)?;
            self.made = true;
        }
        if t.is_dir() {
            ensure_writable(b, p, calls)?;
        }
        let to = self.dir.join(self.next.to_string());
        self.next += 1;
        if t.is_symlink() {
            return move_link(b, p, &to, calls);
        }
        calls.rename.time(|| eitri::fs::rename_unsynced(b, p, &to))
    }
}

/// The layer UPPER merged into LOWER (the pool folder's `data`): a whiteout deletes, an opaque directory replaces, a
/// directory that is not in LOWER moves whole, a directory that is merges into it, a file or a link replaces (a link moves
/// as a link with its text; every link of UPPER is checked first, and one that does not resolve inside the folder fails
/// the merge with [`LinkRefused`] before anything moves). Renames
/// only, so each entry is on the file system of LOWER; what a layer entry replaces or deletes goes into OLD, never
/// unlinked here. Returns the entries it moved or set aside and the directories its renames changed; CALLS counts each
/// file system call by kind. No call here syncs: the renames are unsynced (the caller commits the directories they
/// changed once, after them: `eitri::commit_metadata`), and no rename replaces a file (the lower entry is set aside
/// first, so each rename's target is free).
///
/// STOP is asked before each entry: true ends the merge there (a yield), and `stopped` says so. The merge is resumable:
/// after each rename an entry is in one place, so a second run moves only what is still in UPPER (a whiteout and a
/// directory merged in part are visited again, and their moves are no-ops for what already went).
pub(super) fn merge_into(
    b: &saman::Blocking,
    lower: &Path,
    upper: &Path,
    old: &mut SetAside,
    calls: &mut MergeCalls,
    stop: &dyn Fn() -> bool,
) -> io::Result<Moved> {
    let mut dirs = vec![];
    check_links(b, upper, calls)?;
    let (entries, stopped) = merge_rec(b, lower, upper, old, calls, stop, &mut dirs)?;
    Ok(Moved {
        entries,
        stopped,
        dirs,
    })
}

/// Why a merge refused a link of a job's output: it does not resolve inside the folder.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum LinkOut {
    /// Its target is an absolute path.
    Absolute,
    /// Its relative target climbs out of the folder (`..` past its top).
    Climbs,
}

/// A link that a merge refused (the error's inner value): the link, its target and why. The merge fails, so the output
/// stays the job's own and is never shared.
#[derive(Debug)]
pub(super) struct LinkRefused {
    pub path: PathBuf,
    pub target: PathBuf,
    pub why: LinkOut,
}

impl std::fmt::Display for LinkRefused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let why = match self.why {
            LinkOut::Absolute => "its target is absolute",
            LinkOut::Climbs => "its target climbs out of the folder",
        };
        write!(
            f,
            "{}: a link to {}: {why}: not shared",
            self.path.display(),
            self.target.display()
        )
    }
}

impl std::error::Error for LinkRefused {}

/// Every link in UPPER checked before any rename, so a bad one fails the whole merge and nothing of the layer moves (the
/// symlink merge, option 1): a link must resolve inside the folder by its text alone, never followed. A walk of each
/// directory of the layer, by the entries' own types (`d_type`; a `stat` only where the file system gives none), no link
/// followed, no sync; one `readlink` for each link. There is no earlier walk of a job's output to do this in.
fn check_links(b: &saman::Blocking, upper: &Path, calls: &mut MergeCalls) -> io::Result<()> {
    let mut todo = vec![(upper.to_path_buf(), 0usize)];
    while let Some((dir, depth)) = todo.pop() {
        let entries = calls.readdir.time(|| {
            eitri::fs::read_dir(b, &dir).and_then(|rd| rd.collect::<io::Result<Vec<_>>>())
        })?;
        for e in entries {
            let t = e.file_type()?;
            if t.is_dir() {
                todo.push((e.path(), depth + 1));
            } else if t.is_symlink() {
                let path = e.path();
                let target = calls.readlink.time(|| eitri::fs::read_link(b, &path))?;
                if let Some(why) = link_out(depth, &target) {
                    let rel = path.strip_prefix(upper).unwrap_or(&path).to_path_buf();
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        LinkRefused {
                            path: rel,
                            target,
                            why,
                        },
                    ));
                }
            }
        }
    }
    Ok(())
}

/// Why a link DEPTH folders under the top with text TARGET does not resolve inside the folder, by its text alone (each
/// other link of the folder is checked on its own, so a link in its path resolves inside too).
fn link_out(depth: usize, target: &Path) -> Option<LinkOut> {
    use std::path::Component;
    let mut at = depth;
    for c in target.components() {
        match c {
            Component::RootDir | Component::Prefix(_) => return Some(LinkOut::Absolute),
            Component::CurDir => {}
            Component::ParentDir => match at.checked_sub(1) {
                Some(up) => at = up,
                None => return Some(LinkOut::Climbs),
            },
            Component::Normal(_) => at += 1,
        }
    }
    None
}

/// The link FROM moved to TO as a link (eitri's one rename of a link, after `check_links`): its text is read again and
/// must not have changed; TO is free.
fn move_link(
    b: &saman::Blocking,
    from: &Path,
    to: &Path,
    calls: &mut MergeCalls,
) -> io::Result<()> {
    let target = calls.readlink.time(|| eitri::fs::read_link(b, from))?;
    calls
        .rename
        .time(|| eitri::fs::place_link_unsynced(b, from, to, &target))
}

/// DIR in DIRS, once, at its first change.
fn touched(dirs: &mut Vec<PathBuf>, dir: &Path) {
    if !dirs.iter().any(|d| d == dir) {
        dirs.push(dir.to_path_buf());
    }
}

/// [`merge_into`]'s walk: the entries moved and whether STOP ended it; the directories changed go into DIRS.
fn merge_rec(
    b: &saman::Blocking,
    lower: &Path,
    upper: &Path,
    old: &mut SetAside,
    calls: &mut MergeCalls,
    stop: &dyn Fn() -> bool,
    dirs: &mut Vec<PathBuf>,
) -> io::Result<(u64, bool)> {
    let mut moved = 0;
    // an entry is added to LOWER or removed from it: it needs this mode, and only the folders the merge visits are changed
    ensure_writable(b, lower, calls)?;
    let entries = calls
        .readdir
        .time(|| eitri::fs::read_dir(b, upper).and_then(|rd| rd.collect::<io::Result<Vec<_>>>()))?;
    for e in entries {
        if stop() {
            return Ok((moved, true));
        }
        let (from, to) = (e.path(), lower.join(e.file_name()));
        let m = calls.stat.time(|| eitri::fs::symlink_metadata(b, &from))?;
        if whiteout(&m) {
            old.take(b, &to, calls, dirs)?;
            moved += 1;
            continue;
        }
        if m.is_dir() {
            let there = kind(b, &to, calls);
            if there.is_some_and(|t| t.is_dir())
                && !calls.xattr.time(|| crate::platform::opaque_dir(b, &from))
            {
                let (inner, stopped) = merge_rec(b, &to, &from, old, calls, stop, dirs)?;
                moved += inner;
                if stopped {
                    return Ok((moved, true));
                }
                calls
                    .chmod
                    .time(|| eitri::fs::set_permissions(b, &to, m.permissions()))?;
                calls.set_times.time(|| set_times(b, &to, &m))?;
                touched(dirs, &to);
                continue;
            }
        }
        old.take(b, &to, calls, dirs)?;
        touched(dirs, upper);
        touched(dirs, lower);
        if m.file_type().is_symlink() {
            move_link(b, &from, &to, calls)?;
        } else {
            calls
                .rename
                .time(|| eitri::fs::rename_unsynced(b, &from, &to))?;
        }
        moved += 1;
    }
    Ok((moved, false))
}

/// What [`merge_into`] did: the entries it moved or set aside, and whether its STOP ended it before the last. DIRS: the
/// directories its renames changed, each once, in the order of its first change (the barrier commits them).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Moved {
    pub entries: u64,
    pub stopped: bool,
    pub dirs: Vec<PathBuf>,
}

fn set_times(b: &saman::Blocking, p: &Path, m: &fs::Metadata) -> io::Result<()> {
    let f = eitri::fs::open(b, p)?;
    f.set_times(fs::FileTimes::new().set_modified(m.modified()?))
}

impl Pool {
    /// The layer L of folder F removed, whatever the job left in it (a rootless overlay's work folder is another uid's:
    /// `remove_beneath` goes through the user's namespace for it).
    pub(super) fn remove_layer(&self, b: &saman::Blocking, l: &Layer) {
        remove_layer_dir(b, &self.root, &l.dir);
    }

    /// Every layer folder of pool folder DIR that is not yet finished renamed to `layers/gone-<name>-<k>`, under the
    /// partition's lock and after the record let them go: renames only, so the folder is free at once, and
    /// [`Pool::remove_gone`] deletes their files later. [`make`] never takes a `gone-` name; a restart's
    /// [`sweep_layers`] removes every layer folder the record does not name, so a crash leaves nothing behind.
    fn finish_layer_dirs(&self, b: &saman::Blocking, dir: &Path) {
        let layers = dir.join(LAYERS);
        for sub in super::subdirs(b, &layers) {
            let Some(name) = sub.file_name().and_then(|n| n.to_str()).map(str::to_owned) else {
                continue;
            };
            if name.starts_with(GONE) {
                continue;
            }
            let to = (0u32..)
                .map(|k| layers.join(format!("{GONE}{name}-{k}")))
                .find(|p| !eitri::fs::present(b, p))
                .unwrap_or_else(|| layers.join(format!("{GONE}{name}")));
            // unsynced: it runs under the partition's lock, and a crash that loses it leaves a layer folder that no record
            // names, which the restart's `sweep_layers` removes
            if let Err(e) = eitri::fs::rename_unsynced(b, &sub, &to) {
                annall::eline!(
                    "the output pool: layer {}: not set aside: {e}",
                    sub.display()
                );
                self.remove_layer(b, &Layer::at(sub));
            }
        }
    }

    /// The end of the layers of folder ID once none of them is open, under the partition's lock GATE: the newest good
    /// layer is merged into the folder and the other layers are finished, or, when none is good, the layers are finished
    /// and the lower stays as it was. A merged folder is owed its walk (a tool's read-only files came with the layer).
    /// None: the folder is not shared, or a layer is open.
    ///
    /// GATE is held for the record steps only, never across the files (the control plane never waits on a disk act:
    /// an offer's check or a borrow in the partition would wait for the whole merge). The record keeps the folder: while
    /// it says `Changing(Merge)` no borrower takes it and no layer opens on it, so the renames need no lock; the end
    /// (`MergeEnd`, which owes the walk, and the layer folders renamed to `gone-*`, as one unit for a borrower) takes the lock
    /// again. Nothing is unlinked here: the merge sets the replaced lower entries aside in the layer's `old`, and
    /// [`Pool::remove_gone`] deletes the finished layers after the folder is free (desktop, 2026-12-21: the unlinks of
    /// GBs held every job of the share for 75 to 211 s).
    ///
    /// The merge moves the chain of the newest good layer (that layer and the layers it stacks on) from the bottom, one
    /// layer after the other, with one sync of the file system after each and a `MergeStep` for each layer under the top
    /// (the docs' "A merge of a chain, resumable"). A folder that is `Changing(Merge)` already (a merge that yielded, or
    /// that a restart found) goes on from its record. STOP is asked before each entry: true ends the merge there, synced,
    /// and the folder stays `Changing(Merge)` ([`Finish::Yielded`]). A step that cannot be recorded, or a full disk, leaves
    /// the folder as its record says ([`Finish::Owed`]). Returns how it ended and the merge's calls by kind.
    pub(super) fn finish_layers(
        &self,
        b: &saman::Blocking,
        reg: &mut Register,
        (id, worktree): (&str, &str),
        gate: LockFile,
        stop: &dyn Fn() -> bool,
    ) -> Option<(Finish, forseti::settle::Tally)> {
        use forseti::disk::folder::{LayerState, Op, Phase};
        let owed = |words: String| Some((Finish::Owed(words), Default::default()));
        let rec = reg.folder(id)?;
        let dir = self.dir_of(id);
        let top = match rec.phase {
            Phase::Changing(Op::Merge) => match &rec.merge {
                Some(top) => top.clone(),
                None => return owed("its record names no layer of its merge".to_string()),
            },
            Phase::Shared if !rec.layer_open() => {
                let Some(newest) = rec.newest_good() else {
                    if let Err(e) = reg.folder_event(b, id, None, |_| Event::LayersDropped) {
                        return owed(format!("the drop of its layers is not recorded: {e}"));
                    }
                    // the record forgot them under the lock; their folders are renamed under it too (no layer opens
                    // meanwhile), and their files go after the folder is free
                    self.finish_layer_dirs(b, &dir);
                    drop(gate);
                    return Some((Finish::Dropped, Default::default()));
                };
                newest.id.clone()
            }
            _ => return None,
        };
        // the intent is in the register first: a crash from here on leaves a merge that the restart resumes. A merge that goes
        // on says it too: a sync that reads the folder now covers nothing of it
        if let Err(e) = reg.folder_event(b, id, None, |_| Event::MergeBegin { id: top.clone() }) {
            return owed(format!("the begin of its merge is not recorded: {e}"));
        }
        let rec = reg.folder(id)?;
        drop(gate);
        let chain = rec.chain(&top);
        let source = rec
            .layers
            .iter()
            .find(|l| l.id == top)
            .and_then(|l| match &l.state {
                LayerState::Closed { source, .. } => source.clone(),
                LayerState::Open { .. } => None,
            });
        let counted = rec.chain_entries();
        #[cfg(test)]
        if let Some(probe) = &self.on_unlocked
            && let Err(e) = probe(b, &dir)
        {
            annall::eline!("the output pool: {id}: a test's probe: {e}");
        }
        // each part of the merge is timed, so a slow merge says which part was slow (the renames, the lock, the record);
        // the IO pressure at its begin and its end is the owner's to say (one reader of the signal: the controller's look)
        let lap = stund::Lap::start();
        let mut calls = MergeCalls::default();
        let mut entries = 0;
        // never a partial merge: the links of every layer of the chain are checked before the first rename. The first
        // layer's are checked by its own `merge_into`, before its renames; the layers above it here, each once
        for lid in chain.iter().skip(1) {
            if let Err(e) = check_links(b, &dir.join(LAYERS).join(lid).join("upper"), &mut calls) {
                let end = Finish::of_error(format!("layer {lid}: the merge failed: {e}"), &e);
                annall::eline!("the output pool: {id}: layer {lid}: the merge failed: {e}");
                return Some((end, calls.tally()));
            }
        }
        for lid in &chain {
            let layer_dir = dir.join(LAYERS).join(lid);
            let mut old = SetAside::in_folder(b, layer_dir.join("old"));
            let moved = match merge_into(
                b,
                &dir.join("data"),
                &layer_dir.join("upper"),
                &mut old,
                &mut calls,
                stop,
            ) {
                Ok(moved) => moved,
                Err(e) => {
                    let end = Finish::of_error(format!("layer {lid}: the merge failed: {e}"), &e);
                    annall::eline!("the output pool: {id}: layer {lid}: the merge failed: {e}");
                    return Some((end, calls.tally()));
                }
            };
            entries += moved.entries;
            // the renames do not sync (on btrfs each directory sync waits for the tree log and a device flush: 238 s for
            // 1,059 entries, desktop 2026-12-21); one commit of the directories they changed makes them all durable
            // (never a `syncfs`, whose time follows the other jobs' dirty pages: 0.04 to 90 s, desktop 2026-12-22), and
            // only after it returns is a step or the end recorded. A crash before it leaves `Changing(Merge)`, which the
            // restart resumes
            let commit_lap = stund::Lap::start();
            let synced = calls.sync.time(|| {
                #[cfg(test)]
                if let Some(probe) = &self.on_sync {
                    probe(b, &dir)?;
                }
                eitri::commit_metadata(b, &moved.dirs).map_err(villa::Error::from)
            });
            match synced {
                Ok(way) => annall::eline!(
                    "the output pool: {id}: layer {lid}: {} directories committed ({way:?}) in {:.3} s",
                    moved.dirs.len(),
                    commit_lap.secs()
                ),
                Err(e) => {
                    let end = Finish::of_error(format!("the merge's commit failed: {e}"), &e);
                    annall::eline!("the output pool: {id}: the merge's commit failed: {e}");
                    return Some((end, calls.tally()));
                }
            }
            if moved.stopped {
                annall::eline!(
                    "the output pool: {id}: the merge of layer {lid} yielded ({entries} entries moved, {:.1} s; calls: {})",
                    lap.secs(),
                    calls.words()
                );
                return Some((Finish::Yielded, calls.tally()));
            }
            if *lid != top {
                // the layer is in the folder and its record is not: the next try starts at this layer again, and moves nothing
                // twice (`merge_into`). The layer above it waits, so what it deletes or replaces comes after this one
                let Some(_gate) = partition_lock(b, &dir) else {
                    return owed(NO_LOCK.to_string());
                };
                let name = lid.clone();
                if let Err(e) = reg.folder_event(b, id, None, |_| Event::MergeStep { id: name }) {
                    return owed(format!("layer {lid}: the merge step is not recorded: {e}"));
                }
            }
        }
        let renames_s = lap.secs();
        // what the merge loses: good layers beside its chain. Sized here, before the lock (the walk is a disk act, and no
        // layer opens in a folder that merges), and said once the end is on record
        let left_out: Vec<(String, u64)> = rec
            .left_out(&top)
            .into_iter()
            .map(|l| {
                let bytes = crate::sync::register::blocks_bytes(b, &dir.join(LAYERS).join(&l));
                (l, bytes)
            })
            .collect();
        let lap = stund::Lap::start();
        let Some(_gate) = partition_lock(b, &dir) else {
            return owed(NO_LOCK.to_string());
        };
        let lock_s = lap.secs();
        let lap = stund::Lap::start();
        let worktree = worktree.to_string();
        // the folder's rates learn this merge, against the entries its releases counted (the cost's own unit)
        let tally = calls.tally();
        let rates = Some(
            rec.rates
                .clone()
                .unwrap_or_default()
                .learned(&tally, if counted > 0 { counted } else { entries }),
        );
        // the layer's files keep the modes the job's tool gave them: the end owes the walk, which runs after the result
        if let Err(e) = reg.folder_event(b, id, None, |_| Event::MergeEnd {
            worktree,
            source,
            rates,
        }) {
            return owed(format!("the end of its merge is not recorded: {e}"));
        }
        // every layer is closed and none opens while the lock is held: all are finished, by renames
        self.finish_layer_dirs(b, &dir);
        annall::eline!(
            "the output pool: {id}: layer {top} merged ({} layer(s), {entries} entries; renames {renames_s:.1} s, lock \
             {lock_s:.1} s, end {:.1} s; calls: {})",
            chain.len(),
            lap.secs(),
            calls.words()
        );
        for (l, bytes) in left_out {
            annall::eline!(
                "the output pool: {id}: good layer {l} dropped ({} MiB): the merge of {top} does not hold it",
                bytes.div_ceil(1024 * 1024)
            );
        }
        Some((Finish::Merged, tally))
    }

    /// The open layers of folder ID whose job is gone closed as not good, under the partition's lock the caller holds: the
    /// one end of a layer that its job's release did not close (a cancel, a stop, a launch that failed, an end given up,
    /// an attempt a restarted `serve` took back with no lease). A layer's owner is its `lock`: the lease holds it, and the
    /// job's `job-exec` holds it too, and the kernel lets it go at every end, so no end kind is missed. The lock is taken
    /// before the layer is on record ([`Pool::layered`]), under the same partition lock, so a layer that is opening is
    /// never read as gone. Returns the layers that stay open: the locks whose process still runs (its end closes the
    /// layer), and the ends that could not be recorded.
    fn close_gone_layers(&self, b: &saman::Blocking, reg: &mut Register, id: &str) -> Vec<Left> {
        let mut left = vec![];
        let Some(rec) = reg.folder(id) else {
            return left;
        };
        if !rec.layer_open() {
            return left;
        }
        let live = live_layers(b, &self.root, id, &rec);
        // the stacks of the views it closes go first: no mount stays over a layer the merge moves
        super::stack::unmount_dead_views(b, &self.root, id, &rec, &live);
        let gone: Vec<String> = rec
            .layers
            .iter()
            .filter(|l| matches!(l.state, forseti::disk::folder::LayerState::Open { .. }))
            .map(|l| l.id.clone())
            .filter(|l| !live.contains(l))
            .collect();
        for lid in gone {
            let name = lid.clone();
            match reg.folder_event(b, id, None, |_| Event::LayerClose {
                id: name,
                source: None,
                good: false,
                entries: 0,
            }) {
                Ok(()) => {
                    annall::eline!("the output pool: {id}: layer {lid}: its job is gone: closed")
                }
                Err(e) => {
                    annall::eline!("the output pool: {id}: layer {lid}: not closed: {e}");
                    let words = format!("the end of its layer {lid} could not be recorded: {e}");
                    left.push(Left::Failed(words));
                }
            }
        }
        let layers = self.dir_of(id).join(LAYERS);
        left.extend(live.iter().map(|l| Left::Held(layers.join(l).join("lock"))));
        left
    }

    /// The layers that end now: in each `Shared` folder, the open layers whose job is gone are closed
    /// ([`Pool::close_gone_layers`]); then each such folder with no layer open (a release closed its last, a restart left
    /// it, or a gone job's layer was its last) gets its merge, or its layers are dropped when none is good, one folder
    /// after the other. Returns the folder ids whose layers merged, with the seconds each took.
    pub fn settle_layers(&mut self, b: &saman::Blocking) -> Vec<(String, f64)> {
        self.end_layers(b).merged
    }

    /// [`Pool::settle_layers`], with the folders whose layers were dropped (no good layer: the folder takes jobs again,
    /// so the `serve` says `outputs-free` for them too).
    pub fn end_layers(&mut self, b: &saman::Blocking) -> Ended {
        use forseti::disk::folder::{Op, Phase};
        let mut done = Ended::default();
        let Ok(reg) = Register::open(b, &self.root) else {
            return done;
        };
        let ending: Vec<String> = reg
            .states()
            .into_iter()
            .map(|(id, _)| id)
            .filter(|id| id.starts_with(super::ID_PREFIX))
            .filter(|id| {
                reg.folder(id)
                    .is_some_and(|f| matches!(f.phase, Phase::Shared | Phase::Changing(Op::Merge)))
            })
            .collect();
        drop(reg);
        for id in ending {
            let lap = stund::Lap::start();
            match self.merge_folder(b, &id, &|| false) {
                Some((Finish::Merged, _)) => done.merged.push((id, lap.secs())),
                Some((Finish::Dropped, _)) => done.dropped.push(id),
                Some((Finish::Failed | Finish::Yielded | Finish::Owed(_), _)) | None => {}
            }
        }
        done
    }

    /// The end of folder ID's layers run on this thread (the settle scheduler's executor calls it, one call a folder):
    /// the open layers whose job is gone are closed ([`Pool::close_gone_layers`]); then, with no layer open, the chain of
    /// the newest good layer is merged, or resumed where a `Changing(Merge)` folder's merge stopped, or the layers are
    /// dropped when none is good. STOP is asked before each entry: true ends the merge there (a yield). A merge that failed
    /// is trashed whole; one that could not be recorded stays ([`Finish::Owed`]). None: nothing to end (a layer is open, or
    /// the folder is neither shared nor merging).
    pub fn merge_folder(
        &mut self,
        b: &saman::Blocking,
        id: &str,
        stop: &dyn Fn() -> bool,
    ) -> Option<(Finish, forseti::settle::Tally)> {
        let mut reg = match Register::open(b, &self.root) {
            Ok(reg) => reg,
            Err(e) => {
                let words = format!("the record of the folders cannot be read: {e}");
                return Some((Finish::Owed(words), Default::default()));
            }
        };
        let Some(gate) = partition_lock(b, &self.dir_of(id)) else {
            return Some((Finish::Owed(NO_LOCK.to_string()), Default::default()));
        };
        self.close_gone_layers(b, &mut reg, id);
        let worktree = reg.folder(id).map(|f| f.owner.worktree).unwrap_or_default();
        let end = self.finish_layers(b, &mut reg, (id, &worktree), gate, stop);
        if let Some((Finish::Failed, _)) = &end {
            // with the failure not on record the folder still says that it merges: the next try meets the same error, and
            // its end is recorded then
            if let Err(e) = reg.folder_event(b, id, None, |_| Event::MergeFailed) {
                let words = format!("its merge failed, and that is not recorded: {e}");
                return Some((Finish::Owed(words), Default::default()));
            }
            trash_whole(b, &mut reg, id);
        }
        end
    }

    /// The settle scheduler's facts of the pool folders (docs/develop/sleipnir.md, "The settle scheduler"), read from the
    /// register in one look: in each `Shared` folder the open layers whose job is gone are closed first
    /// ([`Pool::close_gone_layers`]), then each folder that has layers or a merge says its kind, the depth and the entries
    /// of its newest good chain, and its rates. RUNNING: the folders a merge call runs now (the executor's calls, their one
    /// owner), each with whether a job waited for it at its start. A folder with nothing to merge is left out. With the
    /// folders comes the deepest stack the file system mounts ([`Pool::share_facts`], probed only when a folder is there;
    /// none: not probed, or the probe failed).
    pub fn settle_facts(
        &mut self,
        b: &saman::Blocking,
        running: &BTreeMap<String, bool>,
    ) -> (Vec<forseti::settle::FolderFact>, Option<u32>, Vec<String>) {
        let folders = self.settle_folders(b, running);
        let probe = if folders.is_empty() {
            None
        } else {
            self.share_facts(b).stack
        };
        // the reboot rule: the folders that keep what no sync covered (read after the look closed the gone layers)
        let undurable =
            Register::open(b, &self.root).map_or(vec![], |reg| super::durable::undurable(&reg));
        (folders, probe, undurable)
    }

    fn settle_folders(
        &mut self,
        b: &saman::Blocking,
        running: &BTreeMap<String, bool>,
    ) -> Vec<forseti::settle::FolderFact> {
        use forseti::disk::folder::{Op, Phase};
        use forseti::settle::{FolderFact, Kind};
        let mut reg = match Register::open(b, &self.root) {
            Ok(reg) => reg,
            Err(e) => {
                self.left.push((super::NO_RECORD.into(), Left::unread(&e)));
                return vec![];
            }
        };
        let ids: Vec<String> = reg
            .states()
            .into_iter()
            .map(|(id, _)| id)
            .filter(|id| id.starts_with(super::ID_PREFIX))
            .collect();
        let mut out = vec![];
        for id in ids {
            let kind = if let Some(&demanded) = running.get(&id) {
                Kind::Running { demanded }
            } else {
                let Some(rec) = reg.folder(&id) else { continue };
                match rec.phase {
                    Phase::Changing(Op::Merge) => Kind::Paused,
                    Phase::Shared => {
                        if rec.layer_open() {
                            match partition_lock(b, &self.dir_of(&id)) {
                                Some(gate) => {
                                    let left = self.close_gone_layers(b, &mut reg, &id);
                                    drop(gate);
                                    self.left.extend(left.into_iter().map(|l| (id.clone(), l)));
                                }
                                None => self
                                    .left
                                    .push((id.clone(), Left::Failed(NO_LOCK.to_string()))),
                            }
                        }
                        match reg.folder(&id) {
                            Some(r) if r.layer_open() => Kind::Busy,
                            Some(r) if r.newest_good().is_some() => Kind::Waiting,
                            Some(r) if !r.layers.is_empty() => Kind::BadOnly,
                            _ => continue,
                        }
                    }
                    _ => continue,
                }
            };
            let Some(rec) = reg.folder(&id) else { continue };
            out.push(FolderFact {
                id,
                kind,
                depth: rec.depth(),
                entries: rec.chain_entries(),
                rates: rec.rates.clone(),
            });
        }
        out
    }

    /// The finished layers (`layers/gone-*` of each pool folder) removed: the end of a merge or of a drop renamed them
    /// there. It runs after the merges and the walks (the folders are free by then) and at the idle I/O class, so the
    /// jobs' reads and writes go first (`draugr::ioclass`; no effect under the block scheduler `none`). No lock: nothing
    /// else names a `gone-` folder. Returns how many it removed.
    pub fn remove_gone(&mut self, b: &saman::Blocking) -> usize {
        let _idle = match draugr::ioclass::IoIdle::enter() {
            Ok(g) => Some(g),
            Err(e) => {
                annall::eline!("the output pool: the idle I/O class: {e}");
                None
            }
        };
        let Ok(reg) = Register::open(b, &self.root) else {
            return 0;
        };
        let mut removed = 0;
        for (id, _) in reg.states() {
            if !id.starts_with(super::ID_PREFIX) {
                continue;
            }
            for sub in super::subdirs(b, &self.dir_of(&id).join(LAYERS)) {
                if sub
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with(GONE))
                {
                    remove_gone_dir(b, &self.root, &sub);
                    removed += 1;
                }
            }
        }
        removed
    }
}

impl Pool {
    /// What the pool's file system does (a real clone and a real overlay mount, [`crate::sync::share::probe`]): asked
    /// once per borrow, before the partition's lock, so no borrow of the partition waits for the probe (audit, `select`).
    pub(super) fn share_facts(&self, b: &saman::Blocking) -> crate::sync::share::Probed {
        // a test notes whether the partition's lock is free when the probe runs
        #[cfg(test)]
        {
            if let Some(probe) = &self.on_unlocked
                && let Err(e) = probe(b, &self.root)
            {
                annall::eline!("the output pool: a test's probe: {e}");
            }
            crate::sync::share::Probed {
                stack: self.stack_probe,
                ..Default::default()
            }
        }
        #[cfg(not(test))]
        crate::sync::share::probe(b, &self.root)
    }

    /// The way to make a second folder from the free folder SEED, by FACTS (what the pool's file system does).
    pub(super) fn way(
        &self,
        b: &saman::Blocking,
        facts: forseti::share::ShareFacts,
        seed: &Path,
    ) -> Method {
        // a test that sets no way copies as before: by clone, or by bytes where the test's file system cannot
        #[cfg(test)]
        {
            let (_b, _facts, _seed, _cap) = (b, facts, seed, self.copy_cap);
            self.way.unwrap_or(Method::Reflink)
        }
        #[cfg(not(test))]
        crate::sync::share::way(b, facts, &seed.join("data"), self.copy_cap)
    }

    /// The job's layer over the folder DIR (number N, META of its record; a `Free` or a `Shared` folder, no job writes in it
    /// in place): the layer's own `lock` is taken shared for the lease's life (the job's `job-exec` takes it too), and the
    /// layer is opened in the folder's record, under the partition's lock the caller holds, so no release merges the folder
    /// before this layer is on record. The folder keeps its owner and content.
    pub(super) fn layered(
        &self,
        b: &saman::Blocking,
        reg: &mut Register,
        owner: Owner,
        (dir, n, meta): (std::path::PathBuf, u32, super::Meta),
        pick: Pick,
    ) -> Result<Picked, super::BorrowError> {
        let layer = make(b, &dir)?;
        let lock = eitri::open_lock(b, &layer.lock_path(), 0o600)
            .map_err(|e| io_err("a layer's lock", e))?;
        flock(&lock, FlockOperation::LockShared).map_err(|e| io_err("a layer's lock", e))?;
        let id = self.id_of(&dir);
        let name = layer.name();
        if let Err(e) = reg.folder_event(b, &id, None, |_| Event::LayerOpen {
            id: name,
            owner,
            over: None,
        }) {
            self.remove_layer(b, &layer);
            return Err(e.into());
        }
        Ok(Picked {
            n,
            dir,
            hold: lock,
            meta,
            pick,
            seed: None,
            layer: Some(layer),
            plain: false,
        })
    }

    /// L's job ended (FINISHED: it ended well) at TREE: its layer is closed in the folder's record, with the record of its
    /// source when the layer holds what the job wrote (the evidence rule), under the partition's lock. Nothing is merged
    /// here, so the job's result goes to the hub with no merge in its time (P6 step A): the settle after the result
    /// ([`Pool::settle_layers`]) merges the newest good closed layer when no layer is open, or drops the layers when none is
    /// good. Meanwhile the folder takes no new layer over its files (`merge-waiting`): a job stacks on the closed layer or
    /// waits. Returns how L's own layer ended.
    pub fn release_layer(
        &mut self,
        b: &saman::Blocking,
        l: Lease,
        tree: &[(String, String)],
        (finished, cost_s): (bool, Option<f64>),
    ) -> villa::Result<End> {
        let Some(layer) = l.layer.clone() else {
            return Err(villa::Error::internal("a lease with no layer"));
        };
        // a job that did not end well may have lost its job-exec before the unmount of the runner's own mount of its
        // layer (a stop of its unit): the layer's owner unmounts it here (no sync: `volatile`), before the layer closes.
        // A pass or a red: job-exec unmounted it before it wrote the result
        if !finished {
            super::stack::unmount_own(b, &layer.work);
        }
        let part = l.dir.parent().unwrap_or(&l.dir).to_path_buf();
        let mut reg = Register::open(b, &self.root)?;
        let rule = Pool::prune_of(&reg, &l.id);
        #[cfg(test)]
        if let Some(probe) = &self.on_unlocked
            && let Err(e) = probe(b, &l.dir)
        {
            annall::eline!("the output pool: {}: a test's probe: {e}", l.id);
        }
        // evidence: the job wrote something besides its used list; a prune folder it replaced or removed in its layer leaves
        // no warm build, so no source is recorded (the layer is merged all the same). The walk reads only this lease's own
        // upper, which nothing else writes, so it runs before the partition's lock: the lock is for the record steps, and
        // an offer's check or a borrow in the partition never waits for a walk
        let wrote = finished && super::writers::built_here(b, &layer.upper, rule.as_ref());
        let replaced = rule
            .iter()
            .flat_map(|r| &r.dirs)
            .any(|d| replaced_in(b, &layer.upper, d));
        let source = (wrote && !replaced).then(|| Source {
            manifest: tree.iter().cloned().collect(),
            times: l.times.clone(),
        });
        // the entries of a good upper, the unit of its merge's cost (the settle scheduler's order): a walk of this lease's
        // own upper, before the lock, as the evidence's read
        let entries = if wrote {
            // the next job may stack on this layer before its merge, and the walk that the merged folder is owed is later
            make_writable(b, &layer.upper);
            count_entries(b, &layer.upper)
        } else {
            0
        };
        let gate =
            eitri::open_lock(b, &part.join("lock"), 0o600).map_err(|e| io_err("its lock", e))?;
        flock(&gate, FlockOperation::LockExclusive).map_err(|e| io_err("its lock", e))?;
        // a view's stack goes before its close: the merge that the close may let begin moves no layer under a mount
        if let Some(at) = &layer.lower {
            super::stack::unmount(b, at);
        }
        // this lease's own lock goes first: a restart that finds the layer closed does not read it as a live job
        flock(&l.hold, FlockOperation::Unlock).map_err(|e| io_err("a layer's lock", e))?;
        let name = layer.name();
        reg.folder_event(b, &l.id, source.as_ref(), |source| Event::LayerClose {
            id: name,
            source,
            good: wrote,
            entries,
        })?;
        let now = epoch_s();
        reg.touch(b, &l.id, now)?;
        drop(gate);
        if !wrote {
            return Ok(End::Discarded {
                why: if finished {
                    Why::NoEvidence
                } else {
                    Why::NotFinished
                },
            });
        }
        // a warm borrow's cost is the job's: the folder is warm for the next job once the settle merges this layer
        if let Some(cost) = cost_s
            && let Ok(rel) = part.strip_prefix(&self.root)
        {
            reg.record_borrow(b, &rel.display().to_string(), Borrow::Warm, cost)?;
        }
        Ok(End::Closed { good: true })
    }
}

/// The entries under DIR, at every depth (a link is one entry, never followed); what cannot be read counts nothing.
fn count_entries(b: &saman::Blocking, dir: &Path) -> u64 {
    let mut n = 0;
    let mut todo = vec![dir.to_path_buf()];
    while let Some(d) = todo.pop() {
        let Ok(rd) = eitri::fs::read_dir(b, &d) else {
            continue;
        };
        for e in rd.flatten() {
            n += 1;
            if e.file_type().is_ok_and(|t| t.is_dir()) {
                todo.push(e.path());
            }
        }
    }
    n
}

/// The layer folder DIR under the runner folder ROOT removed.
fn remove_layer_dir(b: &saman::Blocking, root: &Path, dir: &Path) {
    let Ok(rel) = dir.strip_prefix(root) else {
        return;
    };
    if let Err(e) = super::remove_beneath(b, root, rel)
        && e.kind() != io::ErrorKind::NotFound
    {
        annall::eline!("the output pool: layer {}: {e}", dir.display());
    }
}

/// The finished layer folder DIR under the runner folder ROOT removed. A folder a tool left read-only inside (an entry
/// the merge set aside) refuses the first removal: its files are made writable by their owner, and it is removed again.
fn remove_gone_dir(b: &saman::Blocking, root: &Path, dir: &Path) {
    let Ok(rel) = dir.strip_prefix(root) else {
        return;
    };
    let first = super::remove_beneath(b, root, rel);
    let Err(e) = first else {
        return;
    };
    if e.kind() == io::ErrorKind::NotFound {
        return;
    }
    make_writable(b, dir);
    if let Err(e) = super::remove_beneath(b, root, rel)
        && e.kind() != io::ErrorKind::NotFound
    {
        annall::eline!("the output pool: layer {}: {e}", dir.display());
    }
}

/// The lock file of the layer L of the pool folder DIR.
pub fn layer_lock(dir: &Path, l: &str) -> PathBuf {
    dir.join(LAYERS).join(l).join("lock")
}

/// The layers of folder F (record REC, folder ID) whose job is alive: an open layer whose `lock` some process holds (the
/// serve of the lease, or the job's `job-exec`). The restart reads this and nothing else of the files (10.3).
pub fn live_layers(
    b: &saman::Blocking,
    root: &Path,
    id: &str,
    rec: &forseti::disk::folder::Folder,
) -> Vec<String> {
    use forseti::disk::folder::LayerState;
    let dir = super::folder_of(root, id);
    rec.layers
        .iter()
        .filter(|l| matches!(l.state, LayerState::Open { .. }))
        .filter(|l| {
            let lock = layer_lock(&dir, &l.id);
            eitri::fs::present(b, &lock)
                && eitri::open_lock(b, &lock, 0o600).ok().is_some_and(|f| {
                    !super::try_lock(b, &f, FlockOperation::NonBlockingLockExclusive)
                        .unwrap_or(false)
                })
        })
        .map(|l| l.id.clone())
        .collect()
}

/// The layer folders of folder ID that its record does not name removed: what a restart left of layers that were dropped
/// or merged.
pub fn sweep_layers(
    b: &saman::Blocking,
    root: &Path,
    id: &str,
    rec: &forseti::disk::folder::Folder,
) {
    let layers = root
        .join(super::POOL)
        .join(id.strip_prefix(super::ID_PREFIX).unwrap_or(id))
        .join(LAYERS);
    for sub in super::subdirs(b, &layers) {
        let named = sub
            .file_name()
            .is_some_and(|n| rec.layers.iter().any(|l| n == l.id.as_str()));
        if !named {
            remove_layer_dir(b, root, &sub);
        }
    }
}

/// What one settle of the layers ended ([`Pool::end_layers`]).
#[derive(Debug, Default)]
pub struct Ended {
    /// The folders whose newest good layer merged, with the seconds each took.
    pub merged: Vec<(String, f64)>,
    /// The folders whose layers were all dropped (none was good).
    pub dropped: Vec<String>,
}

/// How the layers of a folder ended once none was open.
#[derive(Debug, PartialEq, Eq)]
pub enum Finish {
    /// The newest good layer is in the folder; the others are removed.
    Merged,
    /// No layer was good: all removed, the lower as it was.
    Dropped,
    /// The merge began and failed: the folder is trashed by the caller.
    Failed,
    /// The merge stopped between two entries when asked (a yield): the folder stays `Changing(Merge)`, and the next
    /// merge of it goes on where this one stopped.
    Yielded,
    /// A step could not be made for an error that is the machine's and not the folder's: its record or a lock could not be
    /// written or taken, or the disk is full or read-only. The folder is as its record says (a half merged one stays
    /// `Changing(Merge)`), and the same call later goes on from there. The words say what could not be done.
    Owed(String),
}

/// Why a merge's step waits when the partition's lock file cannot be opened or locked.
pub(super) const NO_LOCK: &str = "the lock of its partition could not be taken";

impl Finish {
    /// How file error E ends a merge: the folder is trashed, unless E says that the whole disk is full, over its quota or
    /// read-only. Then it is no fault of this folder, and a trash could not run either: WORDS say what waits.
    fn of_error(words: String, e: &(dyn std::error::Error + 'static)) -> Finish {
        let mut at = Some(e);
        while let Some(e) = at {
            let kind = e.downcast_ref::<io::Error>().map(io::Error::kind);
            if matches!(
                kind,
                Some(
                    io::ErrorKind::StorageFull
                        | io::ErrorKind::QuotaExceeded
                        | io::ErrorKind::ReadOnlyFilesystem
                )
            ) {
                return Finish::Owed(words);
            }
            at = e.source();
        }
        Finish::Failed
    }
}

/// Whether the job replaced or removed the folder D in its layer UPPER: a whiteout, a file in its place, or a directory
/// made anew over it.
fn replaced_in(b: &saman::Blocking, upper: &Path, d: &str) -> bool {
    let p = upper.join(d);
    eitri::fs::symlink_metadata(b, &p)
        .is_ok_and(|m| whiteout(&m) || !m.is_dir() || crate::platform::opaque_dir(b, &p))
}

/// The folder ID, whose merge began and did not end, trashed whole.
pub fn trash_whole(b: &saman::Blocking, reg: &mut Register, id: &str) {
    let evict = fplan::Evict {
        id: id.to_string(),
        step: 0,
        why: fplan::Why::Ordered("a merge that did not end".into()),
        score: None,
        rule: "merge".into(),
    };
    if let Err(e) = crate::sync::guard::remove_one(b, reg, id, &evict, &|_| Ok(())) {
        annall::eline!("the output pool: {id}: the folder of a failed merge stays marked: {e}");
    }
}
