//! A job's own layer over an idle pool folder (docs/develop/sleipnir.md, "A folder as a lower layer").
//!
//! Where the pool's file system cannot clone but can overlay, a job that needs a new folder runs over an idle folder F:
//! F's `data` is the lower layer, the job's writes go to an upper layer in `F/layers/lK/`, and F is held shared (its
//! `seed` lock) for the job's life. At the job's end the layer is merged into F or discarded:
//!
//! - **Merged** when no other job reads F: F then holds what the job saw at its end (F's files the job did not touch, and
//!   the layer), the one view cargo's fingerprints took as valid for the job's tree, and F's record of the source it was
//!   built from is replaced by the job's, as one unit.
//! - **Discarded** (with a typed reason, [`Why`]) when another job reads F, when the job did not end well, or when the
//!   merge failed.
//!
//! The merge is renames on one file system, never a copy of bytes. Before its first rename F is marked `merging` (an
//! atomic write); a folder with that mark at the runner's start, or after a failed merge, is trashed whole
//! ([`mark_failed`], `guard::restart`).

use std::fs;
use std::io;
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use forseti::disk::plan as fplan;
use forseti::share::Method;
use rustix::fs::{FlockOperation, flock};

use super::{
    Borrow, Lease, Pick, Picked, Pool, Register, epoch_s, io_err, lock_unread, make_writable,
};
use crate::sync::sources::Source;
use forseti::disk::folder::Event;

/// The file in a folder that says a merge into it began and did not end.
pub const MERGING: &str = "merging";

/// The folder under a pool folder that holds its jobs' layers.
const LAYERS: &str = "layers";

/// An output folder the pool lent an attempt, as the container's mount reads it: the output's name, the folder's `data`
/// and, for a job under a layer, the layer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pooled {
    pub name: String,
    pub path: PathBuf,
    pub layer: Option<Layer>,
}

/// A job's layer over a pool folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Layer {
    /// What the job writes: the upper layer.
    pub upper: PathBuf,
    /// The kernel's work folder of the mount.
    pub work: PathBuf,
    dir: PathBuf,
}

/// Why a layer was dropped without a merge, as the attempt's `lend` fact and `jobs why` name it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Why {
    /// Another job's layer reads the folder: a merge would change what it sees.
    ReadByOthers,
    /// The job did not end well (an eviction, a cancel, an infra end).
    NotFinished,
    /// The merge began and failed: the folder is trashed.
    MergeFailed,
}

impl Why {
    pub fn text(self) -> &'static str {
        match self {
            Why::ReadByOthers => "another job reads the folder",
            Why::NotFinished => "the job did not end well",
            Why::MergeFailed => "the merge failed and the folder was trashed",
        }
    }
}

/// How a layer ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "end", rename_all = "kebab-case")]
pub enum End {
    /// Merged into the folder: this many entries moved or removed.
    Merged {
        entries: u64,
    },
    Discarded {
        why: Why,
    },
}

impl Layer {
    /// A layer at DIR that is not made (a test of a mount spec).
    #[cfg(test)]
    pub fn at_for_test(dir: &str) -> Layer {
        Layer {
            upper: Path::new(dir).join("upper"),
            work: Path::new(dir).join("work"),
            dir: PathBuf::from(dir),
        }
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
        dir,
    };
    for d in [&l.upper, &l.work] {
        eitri::fs::create_dir_all(b, d).map_err(|e| io_err("a layer", e))?;
    }
    Ok(l)
}

/// Whether the pool folder F carries the mark of a merge that did not end.
pub fn merging(b: &saman::Blocking, f: &Path) -> bool {
    eitri::fs::present(b, f.join(MERGING))
}

/// A whiteout: the overlay's record that the job deleted a lower file (a character device 0/0).
fn whiteout(m: &fs::Metadata) -> bool {
    m.file_type().is_char_device() && m.rdev() == 0
}

/// A directory the job made anew over a lower one of the same name: nothing of the lower one shows through.
#[cfg(target_os = "linux")]
fn opaque(_b: &saman::Blocking, path: &Path) -> bool {
    ["user.overlay.opaque", "trusted.overlay.opaque"]
        .iter()
        .any(|name| {
            let mut v = [0u8; 1];
            rustix::fs::lgetxattr(path, *name, &mut v).is_ok_and(|n| n == 1 && v[0] == b'y')
        })
}

#[cfg(not(target_os = "linux"))]
fn opaque(_: &saman::Blocking, _: &Path) -> bool {
    false
}

/// What of LOWER's path is there, and what it is.
fn kind(b: &saman::Blocking, p: &Path) -> Option<fs::FileType> {
    eitri::fs::symlink_metadata(b, p)
        .ok()
        .map(|m| m.file_type())
}

/// DIR made writable and searchable by its owner: one stat, and one change when its mode lacks the bits. The merge needs
/// this of each folder it adds to or removes from, and of no other (a walk of the whole pool folder made a release take
/// minutes, 2026-12-19).
fn ensure_writable(b: &saman::Blocking, dir: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let mode = eitri::fs::metadata(b, dir)?.permissions().mode();
    if mode & 0o700 != 0o700 {
        eitri::fs::set_permissions(b, dir, fs::Permissions::from_mode(mode | 0o700))?;
    }
    Ok(())
}

/// P removed, whatever it is. A folder a tool left read-only inside is made writable (that folder's own files and folders
/// only) when the first removal is refused.
fn remove_any(b: &saman::Blocking, p: &Path) -> io::Result<()> {
    match kind(b, p) {
        None => Ok(()),
        Some(t) if t.is_dir() => match eitri::fs::remove_dir_all(b, p) {
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
                ensure_writable(b, p)?;
                make_writable(b, p);
                eitri::fs::remove_dir_all(b, p)
            }
            r => r,
        },
        Some(_) => eitri::fs::remove_file(b, p),
    }
}

/// The layer UPPER merged into LOWER (the pool folder's `data`): a whiteout deletes, an opaque directory replaces, a
/// directory that is not in LOWER moves whole, a directory that is merges into it, a file or a link replaces. Renames
/// only, so each entry is on the file system of LOWER. Returns the entries it moved or removed.
pub(super) fn merge_into(b: &saman::Blocking, lower: &Path, upper: &Path) -> io::Result<u64> {
    let mut moved = 0;
    // an entry is added to LOWER or removed from it: it needs this mode, and only the folders the merge visits are changed
    ensure_writable(b, lower)?;
    for e in eitri::fs::read_dir(b, upper)? {
        let e = e?;
        let (from, to) = (e.path(), lower.join(e.file_name()));
        let m = eitri::fs::symlink_metadata(b, &from)?;
        if whiteout(&m) {
            remove_any(b, &to)?;
            moved += 1;
        } else if m.is_dir() {
            let there = kind(b, &to);
            if there.is_some_and(|t| t.is_dir()) && !opaque(b, &from) {
                moved += merge_into(b, &to, &from)?;
                eitri::fs::set_permissions(b, &to, m.permissions())?;
                set_times(b, &to, &m)?;
                continue;
            }
            remove_any(b, &to)?;
            eitri::fs::rename(b, &from, &to)?;
            moved += 1;
        } else {
            remove_any(b, &to)?;
            eitri::fs::rename(b, &from, &to)?;
            moved += 1;
        }
    }
    Ok(moved)
}

fn set_times(b: &saman::Blocking, p: &Path, m: &fs::Metadata) -> io::Result<()> {
    let f = eitri::fs::open(b, p)?;
    f.set_times(fs::FileTimes::new().set_modified(m.modified()?))
}

impl Pool {
    /// The layer L of folder F removed, whatever the job left in it (a rootless overlay's work folder is another uid's:
    /// `remove_beneath` goes through the user's namespace for it).
    pub(super) fn remove_layer(&self, b: &saman::Blocking, l: &Layer) {
        let Ok(rel) = l.dir.strip_prefix(&self.root) else {
            return;
        };
        if let Err(e) = super::remove_beneath(b, &self.root, rel)
            && e.kind() != io::ErrorKind::NotFound
        {
            annall::eline!("the output pool: layer {}: {e}", l.dir.display());
        }
    }

    /// L's job ended; F is its lower folder (L's own): merge or discard as the module says. The caller holds the
    /// partition's lock and has dropped the lease's shared `seed` lock; FINISHED says the job ended well. MERGEABLE:
    /// no other layer reads F (the exclusive `seed` lock was taken). Returns how the layer ended; a failed merge marks
    /// F, which the caller trashes ([`mark_failed`]).
    pub(super) fn end_layer(
        &self,
        b: &saman::Blocking,
        reg: &mut Register,
        id: &str,
        layer: &Layer,
        finished: bool,
        mergeable: bool,
    ) -> End {
        let why = if !finished {
            Some(Why::NotFinished)
        } else if !mergeable {
            Some(Why::ReadByOthers)
        } else {
            None
        };
        if let Some(why) = why {
            self.remove_layer(b, layer);
            return End::Discarded { why };
        }
        let f = layer.folder();
        let data = f.join("data");
        // the intent is in the register first: a crash from here on leaves a folder recorded as interrupted
        if let Err(e) = reg.folder_event(b, id, None, |_| Event::MergeBegin) {
            annall::eline!("the output pool: {id}: the merge is not recorded: {e}");
            self.remove_layer(b, layer);
            return End::Discarded {
                why: Why::MergeFailed,
            };
        }
        // the mark first: a crash from here on is finished at start by trashing the folder whole
        if let Err(e) = eitri::fs::write_atomic(b, &f.join(MERGING), &layer.name()) {
            annall::eline!("the output pool: {id}: the merge mark: {e}");
            self.remove_layer(b, layer);
            return End::Discarded {
                why: Why::MergeFailed,
            };
        }
        match merge_into(b, &data, &layer.upper) {
            Ok(entries) => {
                self.remove_layer(b, layer);
                if let Err(e) = eitri::fs::remove_file(b, f.join(MERGING)) {
                    annall::eline!("the output pool: {id}: the merge mark stays: {e}");
                }
                End::Merged { entries }
            }
            Err(e) => {
                annall::eline!("the output pool: {id}: the merge failed: {e}");
                End::Discarded {
                    why: Why::MergeFailed,
                }
            }
        }
    }
}

impl Pool {
    /// The way to make a second folder from the free folder SEED, by what the pool's file system does.
    pub(super) fn way(&self, b: &saman::Blocking, seed: &Path) -> Method {
        // a test that sets no way copies as before: by clone, or by bytes where the test's file system cannot
        #[cfg(test)]
        {
            let (_b, _seed, _cap) = (b, seed, self.copy_cap);
            self.way.unwrap_or(Method::Reflink)
        }
        #[cfg(not(test))]
        crate::sync::share::way(b, &self.root, &seed.join("data"), self.copy_cap)
    }

    /// The job's layer over the free folder at index I of FREE: the folder's exclusive `hold` becomes the shared `seed`
    /// lock (as a copy's seed does), so no job writes in it and other layers may read it, for as long as the lease lives.
    pub(super) fn layered(
        &self,
        b: &saman::Blocking,
        mut free: Vec<Picked>,
        i: usize,
    ) -> Result<Picked, super::BorrowError> {
        let mut f = free.swap_remove(i);
        let lock = eitri::open_lock(b, &f.dir.join("seed"), 0o600)
            .map_err(|e| io_err("a folder's seed lock", e))?;
        flock(&lock, FlockOperation::LockShared).map_err(|e| io_err("a folder's seed lock", e))?;
        f.hold = lock;
        f.layer = Some(make(b, &f.dir)?);
        f.pick = Pick::New;
        Ok(f)
    }

    /// L's job ended (FINISHED: it ended well) at TREE on WORKTREE: its layer is merged into the folder or dropped. The
    /// partition's lock is held through the decision, so no job joins the layers that read the folder meanwhile; the merge
    /// takes the folder's `seed` lock exclusive, so it runs only when no other layer reads it. A merged folder takes the
    /// job's record of its source as one unit (the folder is now the view the job saw at its end, which its tool judged
    /// valid for TREE) and its stage stays; a folder whose merge failed is trashed.
    pub fn release_layer(
        &mut self,
        b: &saman::Blocking,
        l: Lease,
        (worktree, tree): (&str, &[(String, String)]),
        (finished, cost_s): (bool, Option<f64>),
    ) -> villa::Result<End> {
        let Some(layer) = l.layer.clone() else {
            return Err(villa::Error::internal("a lease with no layer"));
        };
        let part = l.dir.parent().unwrap_or(&l.dir).to_path_buf();
        let gate =
            eitri::open_lock(b, &part.join("lock"), 0o600).map_err(|e| io_err("its lock", e))?;
        flock(&gate, FlockOperation::LockExclusive).map_err(|e| io_err("its lock", e))?;
        // this lease's own shared lock goes first: the folder is free for a merge when no other layer holds it
        flock(&l.hold, FlockOperation::Unlock).map_err(|e| io_err("a folder's seed lock", e))?;
        let alone = if finished {
            lock_unread(b, &l.dir)?
        } else {
            None
        };
        // the prune rule's folders the folder has now: a job that replaced or removed one in its layer leaves no warm build
        let data = l.dir.join("data");
        let is_dir = |d: &String| eitri::fs::metadata(b, data.join(d)).is_ok_and(|m| m.is_dir());
        let mut reg = Register::open(b, &self.root)?;
        let rule = Pool::prune_of(&reg, &l.id);
        let had: Vec<&String> = rule
            .iter()
            .flat_map(|r| &r.dirs)
            .filter(|d| is_dir(d))
            .collect();
        let end = self.end_layer(b, &mut reg, &l.id, &layer, finished, alone.is_some());
        drop(alone);
        let hollow = matches!(end, End::Merged { .. }) && had.iter().any(|d| !is_dir(d));
        let now = epoch_s();
        match end {
            End::Merged { .. } => {
                // no evidence in the merged folder (a job that wrote nothing at the contract path built nothing), or a
                // prune folder the job removed: no source is recorded
                let built = super::writers::built_here(b, &data, rule.as_ref());
                let source = (built && !hollow).then(|| Source {
                    manifest: tree.iter().cloned().collect(),
                    times: l.times.clone(),
                });
                let worktree = worktree.to_string();
                reg.folder_event(b, &l.id, source.as_ref(), |source| Event::MergeEnd {
                    worktree,
                    source,
                })?;
                reg.touch(b, &l.id, now)?;
                if let Some(cost) = cost_s
                    && let Ok(rel) = part.strip_prefix(&self.root)
                {
                    reg.record_borrow(b, &rel.display().to_string(), Borrow::Warm, cost)?;
                }
            }
            End::Discarded {
                why: Why::MergeFailed,
            } => {
                drop(gate);
                // a folder that is not changing (the merge was never recorded) takes no end
                if let Err(e) = reg.folder_event(b, &l.id, None, |_| Event::MergeFailed) {
                    annall::eline!("the output pool: {}: the failed merge: {e}", l.id);
                }
                mark_failed(b, &mut reg, &l.id);
            }
            End::Discarded { .. } => {
                reg.touch(b, &l.id, now)?;
            }
        }
        Ok(end)
    }
}

/// The folder ID, whose merge began and did not end, trashed whole.
fn mark_failed(b: &saman::Blocking, reg: &mut Register, id: &str) {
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

/// At the runner's start: every pool folder marked `merging` (a merge that did not end) is trashed whole, as a folder
/// that cannot be trusted. Returns how many.
pub fn trash_merging(b: &saman::Blocking, reg: &mut Register) -> usize {
    let marked: Vec<String> = reg
        .states()
        .into_iter()
        .filter_map(|(id, _)| {
            let (_, rel) = reg.get(&id)?;
            merging(b, &reg.root().join(rel)).then_some(id)
        })
        .collect();
    for id in &marked {
        mark_failed(b, reg, id);
    }
    marked.len()
}
