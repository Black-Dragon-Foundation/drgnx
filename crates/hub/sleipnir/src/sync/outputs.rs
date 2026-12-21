//! The output pool: reused build-output folders (docs/develop/sleipnir.md, "The output pool").
//!
//! A stage's preset declares build outputs ([`forseti::OutputDecl`]). Each is a folder `<root>/pool/<project>/<trust>/
//! <role>/<toolchain>[~<lock hash>]/<output>/oK` (K up to the policy's `max-folders`), borrowed by one job at a time and reused by
//! the next, so a tool rebuilds only what differs. A folder holds `data/` (what the job sees), `hold` (its lock) and
//! the folder's record in the register entry (what it holds, who has it, its trim rule); the source it was built from is a
//! record file under `sources/`.
//!
//! - **Locks.** `<partition>/lock` is taken briefly by every borrow and trim, so they take turns. A folder is *held*
//!   while anyone holds a shared lock on its `hold` file: `serve` for the borrow, and the job's `job-exec` ([`hold_for_job`])
//!   for the job's life, so a crashed or restarted `serve` frees nothing a running job still uses. A borrow or a trim
//!   takes only a folder it can lock exclusively.
//! - **Copies.** A new folder starts as a copy of a folder no job holds, and a copy is a read: it takes the folder's `seed`
//!   lock shared (while it still holds `hold`, which it then lets go), so many copies may read one folder at once. A job
//!   that writes in a folder needs `hold` and `seed` free, so it never writes in a folder a copy reads.
//! - **Choice.** [`pick::decide`], one pure function: the folder of the stage closest to the job's tree, unless the folder
//!   of its share (the stage that just built this tree) is closer: then a new folder, a copy of that one. Else a folder no
//!   stage claimed, else a new one while fewer than `max` exist (a copy of the closest folder of the share, else of any),
//!   else the job waits (`OutputBusy`). Several outputs are borrowed in name order, all or none.
//! - **Stale mtimes.** For an output whose tool trusts mtimes, a file of the source that differs from the folder's
//!   manifest (or is new) gets mtime now at borrow, so the tool never takes old output for current; a file equal to the
//!   manifest gets back the mtime the folder was built against (`Meta::times`, recorded at release), whichever checkout
//!   wrote the file since (a new slot instance writes every file with the time of its checkout), so the tool never takes
//!   current output for old either. The manifest and the times are cleared at borrow and written at release: a folder a
//!   crash left is touched whole. A seeded copy takes the seed's manifest and times.
//! - **Value.** Each folder is a register item of kind `output` (`output:<partition>/<output>/oK`): the disk engine
//!   keeps or removes it by its value like any other item (runner disk spec §5.1, §7). A release records the job's
//!   cost in its partition as a cold borrow (a new or empty folder) or a warm one ([`Pool::release_with`]).
//! - **Pruning.** When a job that built in a folder passes, the units it did not use are removed: its tool wrote the keys
//!   of the units it used (fresh ones too) to the file the preset names, and [`Pool::prune_unused`] removes every other
//!   unit under the preset's folders, counting the bytes. It is the job's own end, never an age, a size or an access time;
//!   a job that failed or wrote no list removes nothing, and the list is deleted at every borrow.

use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::sync::sources::Source;
#[cfg(test)]
use forseti::TrimDecl;
use forseti::disk::folder::{Event, Owner};
use forseti::disk::value::Borrow;
use forseti::disk::{DiskItem, ItemKind};
use forseti::share::Method;
use forseti::{JobTrust, OutputDecl, Role, WaitReason};
use rustix::fs::{FlockOperation, flock};
use serde::{Deserialize, Serialize};

use super::cache::component;
use super::guard::remove_beneath;
use super::mtimes::{Stamp, sync_mtimes};
use super::pick::{self, Decision, Folder};
use super::register::{Register, blocks_bytes, epoch_s};
use super::slot::trust_word;

/// The register's ids of pool folders start with this: the guard trims them, never removes one.
pub const ID_PREFIX: &str = "output:";

/// A pin of the hub's that names a toolchain (`toolchain:sha256:<hex>`, the identity a job's pool folders are keyed by:
/// an image artifact's key, or a pulled image's platform digest). It holds no item: it says which folders are warm for a
/// job that runs or waits ([`best_per_stage`]).
pub const TOOLCHAIN_PIN: &str = "toolchain:";

/// The file in an attempt's folder that names the `hold` files its job-exec holds (one path a line).
pub const POOL_HOLD: &str = "pool-hold";

const POOL: &str = "pool";

fn io_err(what: &str, e: impl Into<io::Error>) -> villa::Error {
    let e = e.into();
    villa::Error::io(format!("the output pool: {what}: {e}")).with_source(e)
}

/// What names a partition of the pool: folders are reused only inside one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PoolSlot {
    pub project: String,
    pub trust: JobTrust,
    pub role: Role,
    pub toolchain: String,
    pub output: String,
    pub lock: Option<String>,
}

/// Which rule of [`Pool::borrow_all`] chose a folder (an attempt's fact: `lend` in its result).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Pick {
    /// A folder the same stage built in before: of its free folders, the one whose source differs least from the job's.
    Stage,
    /// No stage's own: a folder that no stage claimed, or one of the same worktree.
    Free,
    /// A new folder of the stage: no free folder of its own, and it holds fewer than `max`. A stage never takes the
    /// folder of another stage (it would lose its own warm one, and build cold in the other's variants); when a free
    /// folder of the partition exists, the new one starts as a reflink copy of the closest ([`LentFolder::seeded_from`]).
    New,
}

/// A folder borrowed for a job's life; dropping it frees the folder.
#[derive(Debug)]
pub struct Lease {
    pub n: u32,
    /// The stage that borrowed it: the folder is this stage's from now on ([`Pick::Stage`]).
    pub stage: String,
    /// Which rule chose the folder.
    pub pick: Pick,
    /// The folder the tool writes (`data/`): where the runner reads the job's results from, never the slot.
    pub path: PathBuf,
    /// The files of the source given mtime now.
    pub touched: usize,
    /// Its disk register id.
    pub id: String,
    /// The output it holds a folder of.
    pub output: String,
    /// A new or empty folder (cold) or one with earlier work in it (warm).
    pub borrow: Borrow,
    /// For a new folder: the folder it was copied from (`o3`, files cloned); none when it started empty.
    pub seeded_from: Option<String>,
    /// The job runs in its own layer over this folder (`o3`, [`layer`]): the folder is the lower layer, and the layer
    /// is merged into it or dropped at the job's end ([`Pool::release_layer`]).
    pub layer: Option<Layer>,
    pub kind: LeaseKind,
    /// The mtime of every source file as the job sees it: the folder records it at release.
    times: BTreeMap<String, Stamp>,
    dir: PathBuf,
    hold: fs::File,
}

impl Lease {
    /// The file whose lock marks the folder (a layer: the layer) held: the job's `job-exec` locks it too ([`hold_for_job`]).
    pub fn hold_path(&self) -> PathBuf {
        match &self.layer {
            Some(l) => l.lock_path(),
            None => self.dir.join("hold"),
        }
    }
}

/// Why a borrow gave no folder.
#[derive(Debug)]
pub enum BorrowError {
    /// Every folder is held (`OutputBusy`): the job waits.
    Busy(WaitReason),
    Io(villa::Error),
}

impl From<villa::Error> for BorrowError {
    fn from(e: villa::Error) -> BorrowError {
        BorrowError::Io(e)
    }
}

/// What the pool reads of a folder's record ([`Pool::meta_of`]: the register's entry and the source record it names). A view
/// for one choice or one borrow; the register's entry is the only record ([`forseti::disk::folder`]).
#[derive(Default)]
struct Meta {
    /// The worktree that last built in it.
    worktree: String,
    /// The stage that last borrowed it (its borrow, a job that did not end well included): a stage borrows its own
    /// folder again, so it builds on what it built before and never on another stage's.
    stage: String,
    /// The share of that stage (`outputs-share`).
    share: String,
    /// The source tree (path to blob id) its content was built from; none: no build is known.
    manifest: Option<BTreeMap<String, String>>,
    /// The mtime each source file of the manifest had when the folder was built (the job saw these): a borrow gives an equal
    /// file this time back, whichever checkout wrote the file since. Empty when the manifest is none.
    times: BTreeMap<String, Stamp>,
}

/// A lock try: whether OP was taken (a lock someone holds is `false`).
fn try_lock(_b: &saman::Blocking, f: &fs::File, op: FlockOperation) -> io::Result<bool> {
    match flock(f, op) {
        Ok(()) => Ok(true),
        Err(rustix::io::Errno::WOULDBLOCK) => Ok(false),
        Err(e) => Err(e.into()),
    }
}

/// The `seed` lock of folder DIR, taken exclusively: none when a copy reads the folder (it holds `seed` shared). A copy takes
/// `seed` shared while it holds `hold`, then lets `hold` go; whoever writes in or removes a folder holds `hold` and takes
/// this, so a folder is never written while a copy reads it.
fn lock_unread(b: &saman::Blocking, dir: &Path) -> villa::Result<Option<fs::File>> {
    let seed = eitri::open_lock(b, std::path::Path::new(&dir.join("seed")), 0o600)
        .map_err(|e| io_err("a folder's seed lock", e))?;
    let free = try_lock(b, &seed, FlockOperation::NonBlockingLockExclusive)
        .map_err(|e| io_err("a folder's seed lock", e))?;
    Ok(free.then_some(seed))
}

/// Whether no copy reads folder DIR (the caller holds its `hold`): a job may write in it.
fn copy_free(b: &saman::Blocking, dir: &Path) -> villa::Result<bool> {
    Ok(lock_unread(b, dir)?.is_some())
}

/// Whether folder F is not lendable now and is when its merge or its walk ends: it merges (`Changing(Merge)`), owes its
/// walk (`Settling`), or has a good layer closed that waits for its merge (`merge-waiting`). A job of its share waits for
/// it and builds nothing cold; the settle's end says `outputs-free` to the hub (an event, no timer).
fn comes_soon(f: &forseti::disk::folder::Folder) -> bool {
    use forseti::disk::folder::{Op, Phase};
    f.phase == Phase::Changing(Op::Merge) || f.phase == Phase::Settling || f.merge_waiting()
}

/// The folders under DIR, by name.
fn subdirs(b: &saman::Blocking, dir: &Path) -> Vec<PathBuf> {
    let Ok(rd) = eitri::fs::read_dir(b, dir) else {
        return vec![];
    };
    let mut v: Vec<PathBuf> = rd
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .map(|e| e.path())
        .collect();
    v.sort();
    v
}

/// The number K of folder `oK`.
fn number(dir: &Path) -> Option<u32> {
    dir.file_name()?.to_str()?.strip_prefix('o')?.parse().ok()
}

/// Every file and folder under DIR made writable by its owner (read and search too, for a folder), never following a
/// link. A tool that copies a read-only input (a vendored crate's file) keeps its mode, and the container has no right to
/// write over a file whose write bit it lacks, so the next build in this folder would end "Permission denied". One that
/// this user can't change is left as it is.
fn make_writable(b: &saman::Blocking, dir: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let Ok(rd) = eitri::fs::read_dir(b, dir) else {
        return;
    };
    for e in rd.flatten() {
        let path = e.path();
        let Ok(m) = eitri::fs::symlink_metadata(b, &path) else {
            continue;
        };
        if m.file_type().is_symlink() {
            continue;
        }
        let want = if m.is_dir() { 0o700 } else { 0o200 };
        let mode = m.permissions().mode();
        if mode & want != want
            && eitri::fs::set_permissions(b, &path, fs::Permissions::from_mode(mode | want))
                .is_err()
        {
            continue;
        }
        if m.is_dir() {
            make_writable(b, &path);
        }
    }
}

/// The pool of runner folder ROOT: at most `max` folders a stage in a partition (`max-folders`; a job with no stage:
/// the partition).
pub struct Pool {
    root: PathBuf,
    max: u32,
    /// A new folder is started as a copy of a free one by cloning files only (`false`, the product); a test on a file
    /// system that cannot clone sets it, so the copy of a few small files is made by bytes.
    #[cfg(test)]
    plain_seed: bool,
    /// The largest folder, in bytes, a plain copy makes where the file system neither clones nor overlays
    /// (`share-copy-cap`, [`forseti::share::COPY_CAP_BYTES`]).
    copy_cap: u64,
    /// A test's way to make a second folder, in place of the probe of the pool's file system.
    #[cfg(test)]
    way: Option<forseti::share::Method>,
    /// A test's look at a copy that is about to start (the folder it makes; an `Err` stops it): what the register holds
    /// then.
    #[cfg(test)]
    on_copy: Option<CopyProbe>,
    /// A test's look at a step that holds no partition lock (a merge's copy, a release's walk), with its folder.
    #[cfg(test)]
    on_unlocked: Option<CopyProbe>,
}

/// A test's seam in [`Pool`]: called with the new folder before its clone starts.
#[cfg(test)]
type CopyProbe = std::sync::Arc<dyn Fn(&saman::Blocking, &Path) -> villa::Result<()> + Send + Sync>;

#[cfg(test)]
mod evidence_tests;
mod folders;
#[cfg(test)]
mod folders_tests;
mod layer;
#[cfg(test)]
mod layer_tests;
#[cfg(test)]
mod lock_hold_tests;
#[cfg(test)]
mod making_tests;
mod record;
#[cfg(test)]
mod record_tests;
#[cfg(test)]
mod release_tests;
mod scratch;
#[cfg(test)]
mod scratch_tests;
mod seed;
#[cfg(test)]
mod share_tests;
pub mod stack;
#[cfg(test)]
mod warm_pick_tests;
#[cfg(test)]
mod writable_tests;
mod writers;
#[cfg(test)]
mod writers_tests;

pub use folders::*;
pub use layer::{End, Layer, Pooled, Why, live_layers, sweep_layers, trash_whole};
pub use scratch::{LeaseKind, trash_unfinished};

/// A folder `select` chose and holds.
struct Picked {
    n: u32,
    dir: PathBuf,
    hold: fs::File,
    meta: Meta,
    pick: Pick,
    /// For a new folder: the free folder it starts as a copy of, held (exclusively) until the copy is made.
    seed: Option<Box<Picked>>,
    /// The folder is the lower layer of the job's own layer ([`layer`]); `hold` is its shared `seed` lock.
    layer: Option<Layer>,
    /// A seed copy may copy bytes ([`forseti::share::Method::Copy`]): the folder is under the cap.
    plain: bool,
}

impl Pool {
    pub fn open(b: &saman::Blocking, root: &Path, max: u32) -> villa::Result<Pool> {
        eitri::fs::create_dir_all(b, root.join(POOL)).map_err(|e| io_err("its folder", e))?;
        Ok(Pool {
            root: root.to_path_buf(),
            max,
            #[cfg(test)]
            plain_seed: false,
            copy_cap: forseti::share::COPY_CAP_BYTES,
            #[cfg(test)]
            way: None,
            #[cfg(test)]
            on_copy: None,
            #[cfg(test)]
            on_unlocked: None,
        })
    }

    /// The pool with a plain copy allowed up to COPY_CAP bytes where the file system neither clones nor overlays
    /// (`share-copy-cap`).
    pub fn with_copy_cap(mut self, copy_cap: u64) -> Pool {
        self.copy_cap = copy_cap;
        self
    }

    /// Whether a seed copy may copy bytes (a test's seam; the product clones only).
    fn reflink_only(&self) -> bool {
        #[cfg(test)]
        {
            !self.plain_seed
        }
        #[cfg(not(test))]
        {
            true
        }
    }

    /// How far a folder with META is from a job on TREE: the files of the tree whose blob the folder was built from
    /// differs (or that it never saw). A folder that built nothing known (a job did not end well) is as far as can be.
    fn distance(meta: &Meta, tree: &[(String, String)]) -> usize {
        match &meta.manifest {
            Some(m) => tree
                .iter()
                .filter(|(p, blob)| m.get(p) != Some(blob))
                .count(),
            None => usize::MAX,
        }
    }

    fn partition(&self, k: &PoolSlot) -> PathBuf {
        let toolchain = match &k.lock {
            Some(l) => format!("{}~{}", component(&k.toolchain), component(l)),
            None => component(&k.toolchain),
        };
        self.root
            .join(POOL)
            .join(component(&k.project))
            .join(trust_word(k.trust))
            .join(k.role.name())
            .join(toolchain)
            .join(component(&k.output))
    }

    /// The folder of pool item ID.
    fn dir_of(&self, id: &str) -> PathBuf {
        self.root
            .join(POOL)
            .join(id.strip_prefix(ID_PREFIX).unwrap_or(id))
    }

    fn id_of(&self, dir: &Path) -> String {
        let rel = dir.strip_prefix(self.root.join(POOL)).unwrap_or(dir);
        format!("{ID_PREFIX}{}", rel.display())
    }

    /// The folder to borrow in K's partition, held shared; the partition's lock is taken for the choice only.
    fn select(
        &self,
        b: &saman::Blocking,
        k: &PoolSlot,
        worktree: &str,
        (stage, share, kind): (&str, &str, LeaseKind),
        tree: &[(String, String)],
    ) -> Result<Picked, BorrowError> {
        let part = self.partition(k);
        eitri::fs::create_dir_all(b, &part).map_err(|e| io_err("a partition", e))?;
        let gate = eitri::open_lock(b, std::path::Path::new(&part.join("lock")), 0o600)
            .map_err(|e| io_err("its lock", e))?;
        flock(&gate, FlockOperation::LockExclusive).map_err(|e| io_err("its lock", e))?;
        let mut used = BTreeSet::new();
        let mut reg = Register::open(b, &self.root)?;
        // P6 B: a follower's view stacks on the build of its share whose merge waits (its layer over the folder's files);
        // a stack that does not mount leaves a plain view, below
        if kind == LeaseKind::Scratch
            && let Some(s) = self.stackable(b, &reg, &part, share)
            && self.way(b, &s.0) == Method::Overlay
        {
            let owner = Owner {
                stage: stage.to_string(),
                share: share.to_string(),
                worktree: worktree.to_string(),
            };
            match self.stacked(b, &mut reg, owner, s) {
                Ok(p) => return Ok(p),
                Err(e) => annall::eline!("the output pool: no stacked view ({e:?}): a plain one"),
            }
        }
        // the folders no job holds (their `hold` is ours, exclusive), with what `pick::decide` asks of each
        let mut waiting = false;
        // the folders of the stage that wait for their merge: a writer that waits for them says so on their record
        let mut waited: Vec<String> = vec![];
        let (mut unread, mut shared_in): (Vec<bool>, Vec<bool>) = (vec![], vec![]);
        let mut free: Vec<Picked> = vec![];
        let mut facts: Vec<Folder> = vec![];
        // the folders the stage holds in this partition, free or held by a job
        let mut own = 0u32;
        // a folder of the job's share is not lendable now and is when its merge or its walk ends ([`comes_soon`])
        let mut soon = false;
        used.extend(subdirs(b, &part).iter().filter_map(|d| number(d)));
        for dir in scratch::lendable(b, &part) {
            let Some(n) = number(&dir) else { continue };
            // a merge that is not ended: the folder is trashed at the restart, never lent; a folder owed its walk (the write
            // bits of its files) waits for it, so no job meets a read-only folder; a folder with a good layer closed takes no
            // new layer until it is merged (`merge-waiting`)
            let rec = reg.folder(&self.id_of(&dir));
            if let Some(f) = rec.as_ref().filter(|f| comes_soon(f)) {
                soon |= !share.is_empty() && f.owner.share == share;
            }
            if rec.as_ref().is_some_and(|f| {
                f.phase == forseti::disk::folder::Phase::Changing(forseti::disk::folder::Op::Merge)
                    || f.phase == forseti::disk::folder::Phase::Settling
            }) {
                continue;
            }
            if rec.as_ref().is_some_and(|f| f.merge_waiting()) {
                // the folder still counts as the stage's own: it is merged soon, and no new folder may be made for it
                let claimed = Pool::stage_of(&reg, &self.id_of(&dir));
                if !stage.is_empty() && claimed == stage {
                    own += 1;
                }
                if stage.is_empty() || claimed == stage {
                    waited.push(self.id_of(&dir));
                }
                waiting = true;
                continue;
            }
            // layers read a shared folder and no job writes in it in place: its `hold` is nobody's
            let shared = rec.is_some_and(|f| f.phase == forseti::disk::folder::Phase::Shared);
            let hold = eitri::open_lock(b, std::path::Path::new(&dir.join("hold")), 0o600)
                .map_err(|e| io_err("a folder's lock", e))?;
            let meta = self.meta_of(b, &mut reg, &dir);
            let mine = !stage.is_empty() && meta.stage == stage;
            if mine {
                own += 1;
            }
            if shared
                || try_lock(b, &hold, FlockOperation::NonBlockingLockExclusive)
                    .map_err(|e| io_err("a folder's lock", e))?
            {
                let unclaimed = meta.stage.is_empty();
                facts.push(Folder {
                    mine,
                    unclaimed,
                    same_share: !share.is_empty() && !unclaimed && meta.share == share,
                    distance: Self::distance(&meta, tree),
                    same_worktree: !worktree.is_empty() && meta.worktree == worktree,
                    seq: reg.used_seq(&self.id_of(&dir)),
                    takeable: false,
                });
                // what makes it takeable is known once the way of the pool is: a layer needs no free `seed`, a write in place does
                unread.push(shared || copy_free(b, &dir)?);
                shared_in.push(shared);
                free.push(Picked {
                    n,
                    dir,
                    hold,
                    meta,
                    pick: Pick::Free,
                    seed: None,
                    layer: None,
                    plain: false,
                });
            }
        }
        // a pool whose file system overlays runs every job as a layer over a folder no job writes in place: a free folder, or a
        // shared one, takes a layer whatever else reads it
        let overlay = kind == LeaseKind::Keep
            && free
                .first()
                .is_some_and(|f| self.way(b, &f.dir) == Method::Overlay);
        for (i, f) in facts.iter_mut().enumerate() {
            f.takeable = if overlay {
                true
            } else {
                unread[i] && !shared_in[i]
            };
        }
        let staged = !stage.is_empty();
        let room = if staged {
            own < self.max
        } else {
            (used.len() as u32) < self.max
        };
        // the choice is `pick::decide`: a folder to write in (no job and no copy holds it), or a new folder that copies one
        // (a copy is a read: the seed need only be one no job holds); a scratch is always a copy of its share's folder
        let owner = Owner {
            stage: stage.to_string(),
            share: share.to_string(),
            worktree: worktree.to_string(),
        };
        let decision = match kind {
            LeaseKind::Scratch => Decision::Copy(pick::scratch_seed(&facts)),
            LeaseKind::Keep => pick::decide(staged, room, soon, &facts),
        };
        let seed = match decision {
            Decision::Take(i, pick) if overlay => {
                return self.layered(b, &mut reg, owner, free, (i, pick));
            }
            Decision::Take(i, pick) => {
                let mut p = free.swap_remove(i);
                p.pick = pick;
                // exclusive to shared on the same file: the job's own lock joins it
                flock(&p.hold, FlockOperation::LockShared)
                    .map_err(|e| io_err("a folder's lock", e))?;
                return Ok(p);
            }
            Decision::Busy => {
                // P6 B, writers first: no new view stacks on a folder whose merge a writer waits for
                if waiting && kind == LeaseKind::Keep {
                    for id in &waited {
                        if let Err(e) = reg.folder_event(b, id, None, |_| Event::WriterWaits) {
                            annall::eline!("the output pool: {id}: the writer's wait: {e}");
                        }
                    }
                }
                let output = k.output.clone();
                // a wait for a folder of the share that comes soon names its merge, as the wait for the stage's own
                return Err(BorrowError::Busy(if waiting || soon {
                    WaitReason::MergeWaiting { output }
                } else {
                    WaitReason::OutputBusy { output }
                }));
            }
            Decision::Copy(seed) => seed,
        };
        // the way to make the second folder, by what the pool's file system does ([`forseti::share`]): a clone, a layer
        // over the seed, a plain copy under the cap, or a cold folder
        let (way, seed) = match seed {
            Some(i) => {
                let way = self.way(b, &free[i].dir);
                (way, (way != Method::Cold).then_some(i))
            }
            None => (Method::Cold, None),
        };
        if let (Method::Overlay, Some(i)) = (way, seed) {
            return self.layered(b, &mut reg, owner, free, (i, Pick::New));
        }
        let plain = way == Method::Copy;
        // the seed is read-locked (`seed`, shared) and let go of by `hold`: the copy comes after the choice, and a job that
        // writes finds the folder taken for as long as a copy reads it
        let seed = match seed {
            Some(i) => {
                let mut s = free.swap_remove(i);
                let lock = eitri::open_lock(b, std::path::Path::new(&s.dir.join("seed")), 0o600)
                    .map_err(|e| io_err("a folder's seed lock", e))?;
                flock(&lock, FlockOperation::LockShared)
                    .map_err(|e| io_err("a folder's seed lock", e))?;
                s.hold = lock;
                Some(Box::new(s))
            }
            None => None,
        };
        // a number whose item is still registered is not taken again: the folder moved to the trash keeps its item until
        // its removal ends, and the end would drop the register entry of a new folder of that number (the audit, C10)
        let n = (1..)
            .find(|n| {
                !used.contains(n) && reg.get(&self.id_of(&part.join(format!("o{n}")))).is_none()
            })
            .unwrap_or(1);
        let dir = part.join(format!("o{n}"));
        // R1: the entry comes before the folder (`Making` for a clone of a seed): a crash between leaves an entry, never
        // a folder the register does not know
        // the maker's lock comes before the entry, and goes only when the folder's `hold` is taken: the entry is never
        // `Making` with no live claim (a restart pass of another process reads both)
        let maker = super::guard::take_lock(b, &self.root, &self.id_of(&dir), false)?;
        let seed_id = seed.as_ref().map(|s| self.id_of(&s.dir));
        self.register_dir(b, &mut reg, k, &dir, seed_id, epoch_s())?;
        eitri::fs::create_dir_all(b, dir.join("data")).map_err(|e| io_err("a new folder", e))?;
        if kind == LeaseKind::Scratch {
            scratch::mark(b, &dir)?;
        }
        let hold = eitri::open_lock(b, std::path::Path::new(&dir.join("hold")), 0o600)
            .map_err(|e| io_err("a folder's lock", e))?;
        flock(&hold, FlockOperation::LockShared).map_err(|e| io_err("a folder's lock", e))?;
        drop(maker);
        Ok(Picked {
            n,
            dir,
            hold,
            meta: Meta::default(),
            pick: Pick::New,
            seed,
            layer: None,
            plain,
        })
    }

    /// Whether a job of STAGE (none: no stage) and SHARE borrowing in K's partition would wait, as [`pick::decide`] says
    /// at the borrow: every folder it could take is held and it may not make a new one, or its share has no free folder
    /// while one of the share's folders comes soon ([`comes_soon`]). A stage may take a free folder of its own or one no
    /// stage claimed, and make a new folder while it holds fewer than `max`; a job with no stage counts the whole
    /// partition.
    pub fn busy(&self, b: &saman::Blocking, k: &PoolSlot, stage: &str, share: &str) -> bool {
        let part = self.partition(k);
        let Ok(gate) = eitri::open_lock(b, std::path::Path::new(&part.join("lock")), 0o600) else {
            return false;
        };
        if flock(&gate, FlockOperation::LockExclusive).is_err() {
            return false;
        }
        let Ok(reg) = Register::open(b, &self.root) else {
            return false;
        };
        let staged = !stage.is_empty();
        let (mut n, mut own) = (0u32, 0u32);
        // a free folder no stage claimed, a free folder of the share (a seed), a folder of the share that comes soon
        let (mut unclaimed, mut seed, mut soon) = (false, false, false);
        for dir in scratch::lendable(b, &part) {
            n += 1;
            let id = self.id_of(&dir);
            let rec = reg.folder(&id);
            let claimed_by = Pool::stage_of(&reg, &id);
            let mine = staged && claimed_by == stage;
            let of_share = staged && rec.as_ref().is_some_and(|f| f.owner.share == share);
            if mine {
                own += 1;
            }
            // a folder that merges or owes its walk is lent when that ends, and one with a good layer closed takes a layer
            // when it is merged: it is busy until then
            if rec.as_ref().is_some_and(comes_soon) {
                soon |= of_share;
                continue;
            }
            // layers read a shared folder and no job writes in it in place: its `hold` is nobody's
            let shared = rec.is_some_and(|f| f.phase == forseti::disk::folder::Phase::Shared);
            let held_not = eitri::open_lock(b, std::path::Path::new(&dir.join("hold")), 0o600)
                .ok()
                .is_some_and(|h| {
                    try_lock(b, &h, FlockOperation::NonBlockingLockExclusive).unwrap_or(true)
                });
            seed |= of_share && (shared || held_not);
            if held_not && copy_free(b, &dir).unwrap_or(true) {
                if !staged || mine {
                    return false;
                }
                unclaimed |= claimed_by.is_empty();
            }
        }
        if soon && !seed {
            return true;
        }
        let room = if staged { own < self.max } else { n < self.max };
        !(room || unclaimed)
    }

    /// Whether a job of SHARE that waits at K's partition waits for a merge or a walk: a folder there has a good layer
    /// closed and waits for its merge, or a folder of SHARE comes soon ([`comes_soon`]).
    pub fn merge_waits(&self, b: &saman::Blocking, k: &PoolSlot, share: &str) -> bool {
        let Ok(reg) = Register::open(b, &self.root) else {
            return false;
        };
        scratch::lendable(b, &self.partition(k)).iter().any(|d| {
            reg.folder(&self.id_of(d)).is_some_and(|f| {
                f.merge_waiting() || (!share.is_empty() && f.owner.share == share && comes_soon(&f))
            })
        })
    }

    /// Whether a follower of SHARE (a scratch view, which runs what its share's stage built) must wait at K's partition: a
    /// folder of that share runs its merge, owes its walk, or waits for its merge while a writer waits for it too (no view
    /// stacks on it then, P6 B). A view taken now would read the folder without the build it follows, or an older folder of
    /// the share. A folder whose merge waits with no writer waiting keeps no view waiting: the view stacks on its closed
    /// layer ([`Pool::stacked`]). The settle's end reads the offers again (an event). A view of no share follows no stage
    /// and never waits.
    pub fn view_waits(&self, b: &saman::Blocking, k: &PoolSlot, share: &str) -> bool {
        use forseti::disk::folder::{Op, Phase};
        if share.is_empty() {
            return false;
        }
        let Ok(reg) = Register::open(b, &self.root) else {
            return false;
        };
        scratch::lendable(b, &self.partition(k)).iter().any(|d| {
            reg.folder(&self.id_of(d)).is_some_and(|f| {
                f.owner.share == share
                    && ((f.merge_waiting() && f.writer_waits)
                        || f.phase == Phase::Changing(Op::Merge)
                        || f.phase == Phase::Settling)
            })
        })
    }

    /// A folder for output K, which DECL declares, of the job on worktree WORKTREE whose source SRC holds TREE (path
    /// and blob id of every file).
    pub fn borrow(
        &mut self,
        b: &saman::Blocking,
        k: &PoolSlot,
        decl: &OutputDecl,
        src: &Path,
        worktree: &str,
        tree: &[(String, String)],
    ) -> Result<Lease, BorrowError> {
        let wants = [(k.clone(), decl.clone())];
        Ok(self
            .borrow_all(b, &wants, src, (worktree, "", ""), tree)?
            .remove(0))
    }

    /// A folder for every output of WANTS, in name order, all or none: when one is busy none stays held and the
    /// source is not touched. FOR is the job's worktree and its stage (a stage borrows the folder it built in before,
    /// [`Pick`]); the stage may be empty.
    pub fn borrow_all(
        &mut self,
        b2: &saman::Blocking,
        wants: &[(PoolSlot, OutputDecl)],
        src: &Path,
        names: (&str, &str, &str),
        tree: &[(String, String)],
    ) -> Result<Vec<Lease>, BorrowError> {
        self.borrow_all_as(b2, wants, src, names, LeaseKind::Keep, tree)
    }

    /// [`Pool::borrow_all`] for leases of KIND: a [`LeaseKind::Scratch`] lease is a disposable view of the share's folder:
    /// it never takes a folder, and it leaves no record in the folder or the register ([`Pool::release_scratch`]).
    pub fn borrow_all_as(
        &mut self,
        b2: &saman::Blocking,
        wants: &[(PoolSlot, OutputDecl)],
        src: &Path,
        (worktree, stage, share): (&str, &str, &str),
        kind: LeaseKind,
        tree: &[(String, String)],
    ) -> Result<Vec<Lease>, BorrowError> {
        // a stage that names no share is its own share
        let share = if share.is_empty() { stage } else { share };
        let mut order: Vec<&(PoolSlot, OutputDecl)> = wants.iter().collect();
        order.sort_by(|a, b| a.0.output.cmp(&b.0.output));
        let mut picked = vec![];
        for (k, d) in order {
            picked.push((
                k,
                d,
                self.select(b2, k, worktree, (stage, share, kind), tree)?,
            ));
        }
        let now = epoch_s();
        let mut reg = Register::open(b2, &self.root)?;
        let mut leases = vec![];
        for (k, d, mut p) in picked {
            // the register knows the folder before its clone starts; a new folder starts as a copy of the closest free
            // one: its record of the source comes with the files
            let at = self.register_new(b2, &mut reg, k, &p, now)?;
            let seeded_from = self.seed_from(b2, &mut reg, &mut p, &at)?;
            let data = p.dir.join("data");
            let has_files = eitri::fs::read_dir(b2, &data).is_ok_and(|mut r| r.next().is_some());
            // a folder under a layer is only read: it is written at the merge
            let layered = p.layer.is_some();
            if let Some(rule) = d.trim.prune.as_ref().filter(|_| !layered) {
                // a list an earlier job left is no word of this one: only a list this job writes may remove a unit
                self.remove_rel(b2, &data.join(&rule.used))?;
            }
            let (touched, times) = if d.mtime {
                sync_mtimes(
                    b2,
                    src,
                    tree,
                    (p.meta.manifest.as_ref(), &p.meta.times),
                    has_files,
                )
            } else {
                (0, BTreeMap::new())
            };
            // warm: files, the record of the source they came from, and a folder of this share (a job that did not end, or a
            // folder of another share, left files that this job's cost record must not call warm)
            let warm = has_files && p.meta.manifest.is_some() && p.meta.share == share;
            // a folder under a layer stays as it is until the merge, and a scratch folder is nobody's: the record, the stage
            // and the source are not the job's
            if !layered && kind == LeaseKind::Keep {
                // a record that says a job or a change holds the folder, while we hold it: a runner that stopped left it
                // (the restart pass of a runner that started again ends it the same way)
                if reg
                    .folder(&at.id)
                    .is_some_and(|f| f.phase != forseti::disk::folder::Phase::Free)
                {
                    reg.folder_event(b2, &at.id, None, |_| Event::Restart {
                        hold_live: false,
                        live_layers: vec![],
                    })?;
                }
                // lent: the content is unknown until the job ends well, so a crash leaves a folder the next borrow touches whole
                let owner = Owner {
                    stage: stage.to_string(),
                    share: share.to_string(),
                    worktree: p.meta.worktree.clone(),
                };
                let trim = d.trim.clone();
                reg.folder_event(b2, &at.id, None, |_| Event::Lend { owner, trim })?;
            }
            leases.push(Lease {
                n: p.n,
                stage: stage.to_string(),
                pick: p.pick,
                path: data,
                touched,
                id: at.id,
                output: k.output.clone(),
                // a new or empty folder builds everything: a cold borrow
                borrow: if layered || warm {
                    Borrow::Warm
                } else {
                    Borrow::Cold
                },
                seeded_from: seeded_from.filter(|_| !layered),
                layer: p.layer,
                kind,
                times,
                dir: p.dir,
                hold: p.hold,
            });
        }
        Ok(leases)
    }

    /// L's job did not end well (an eviction, a cancel, an infra end): the folder keeps what the job built in it, its
    /// manifest stays unknown (the next borrow touches the source whole), and it counts as used now, by its stage and
    /// worktree, so the next borrow of the same stage finds it. The folder is never reset, and no cost is recorded.
    pub fn release_unfinished(
        &mut self,
        b: &saman::Blocking,
        l: Lease,
        worktree: &str,
    ) -> villa::Result<()> {
        if l.layer.is_some() {
            return self.release_layer(b, l, &[], (false, None)).map(|_| ());
        }
        let now = epoch_s();
        let mut reg = Register::open(b, &self.root)?;
        let worktree = worktree.to_string();
        reg.folder_event(b, &l.id, None, |_| Event::Unfinished { worktree })?;
        reg.touch(b, &l.id, now)?;
        Ok(())
    }

    /// L's job passed and built in its folder: the units under the preset's `prune` folders whose key the job's list
    /// (the file the preset names, which the job wrote in the folder) does not name are removed, and the bytes they
    /// took are returned. Nothing is removed when the output has no `prune` rule, the job wrote no list or an empty one,
    /// or a job still holds the folder (its list stays). A list that was read is deleted.
    pub fn prune_unused(&mut self, b: &saman::Blocking, l: &Lease) -> villa::Result<u64> {
        // a folder under a layer is read only: its units are pruned by a job that writes in it
        if l.layer.is_some() {
            return Ok(0);
        }
        let mut reg = Register::open(b, &self.root)?;
        let Some(rule) = Pool::prune_of(&reg, &l.id) else {
            return Ok(0);
        };
        let part = l.dir.parent().unwrap_or(&l.dir).to_path_buf();
        let gate = eitri::open_lock(b, std::path::Path::new(&part.join("lock")), 0o600)
            .map_err(|e| io_err("its lock", e))?;
        flock(&gate, FlockOperation::LockExclusive).map_err(|e| io_err("its lock", e))?;
        // a job that still holds the folder keeps it as it is, and its list for the pass that can
        if !try_lock(b, &l.hold, FlockOperation::NonBlockingLockExclusive)
            .map_err(|e| io_err("a folder's lock", e))?
        {
            return Ok(0);
        }
        // a layer or a copy that reads the folder keeps it as it is (the writers' rule: `hold`, then `seed` exclusive)
        let Some(_unread) = lock_unread(b, &l.dir)? else {
            return Ok(0);
        };
        drop(gate);
        let list = l.path.join(&rule.used);
        let Ok(text) = eitri::fs::read_to_string(b, &list) else {
            return Ok(0);
        };
        self.remove_rel(b, &list)?;
        let used: BTreeSet<&str> = text
            .lines()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect();
        if used.is_empty() {
            return Ok(0);
        }
        let key = regex::Regex::new(&rule.key)
            .map_err(|e| villa::Error::invalid(format!("a prune key: {e}")))?;
        let mut seen = 0;
        // the intent is recorded first: a runner that stops in the middle leaves a folder the next borrow sees as interrupted
        reg.folder_event(b, &l.id, None, |_| Event::PruneBegin)?;
        let freed = match self.remove_units(b, l, (&rule.dirs, &key, &used), &mut seen) {
            Ok(f) => {
                reg.folder_event(b, &l.id, None, |_| Event::PruneEnd)?;
                f
            }
            Err(e) => {
                reg.folder_event(b, &l.id, None, |_| Event::PruneFailed)?;
                return Err(e);
            }
        };
        // a list that names units, and not one entry of the rule's folders that carries a unit key: the rule does not fit
        // the tool's layout, and prune has never removed anything (cache audit A2)
        if seen == 0 && blocks_bytes(b, &l.path) > 0 {
            tracing::warn!(
                "the output pool: prune found no unit key under {:?} of {}: its rule does not fit the tool's layout",
                rule.dirs,
                l.path.display()
            );
        }
        Ok(freed)
    }

    /// Removes PATH (a file or a folder under the pool); one that is gone is fine.
    fn remove_rel(&self, b: &saman::Blocking, path: &Path) -> villa::Result<()> {
        let Ok(rel) = path.strip_prefix(&self.root) else {
            return Err(villa::Error::refused("a path outside the runner folder"));
        };
        match remove_beneath(b, &self.root, rel) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(io_err("an entry to remove", e)),
            _ => Ok(()),
        }
    }

    /// The released folder ID (no layer) is owed the walk that gives its files their write bits (a tool may copy a
    /// read-only input, and a job that meets one ends "Permission denied"): one record event, so the release stays short.
    /// The walk runs after the job's result is sent ([`Pool::settle_writable`]); no job takes the folder before it ends.
    /// The serve calls this for each folder it released, after the release and the prune.
    pub fn owe_writable(&self, b: &saman::Blocking, id: &str) -> villa::Result<()> {
        Register::open(b, &self.root)?.folder_event(b, id, None, |_| Event::SettleBegin)
    }

    /// The walks owed by released folders (the folders in `Settling`), one after the other: each makes its files writable
    /// by their owner and ends as free, its content as it was. A folder some job holds is left. Returns the folder ids and
    /// the seconds each walk took (the phase row `outputs-writable`).
    pub fn settle_writable(&mut self, b: &saman::Blocking) -> Vec<(String, f64)> {
        let Ok(mut reg) = Register::open(b, &self.root) else {
            return vec![];
        };
        let owed: Vec<String> = reg
            .states()
            .into_iter()
            .map(|(id, _)| id)
            .filter(|id| id.starts_with(ID_PREFIX))
            .filter(|id| {
                reg.folder(id)
                    .is_some_and(|f| f.phase == forseti::disk::folder::Phase::Settling)
            })
            .collect();
        let mut done = vec![];
        for id in owed {
            let dir = self
                .root
                .join(POOL)
                .join(id.strip_prefix(ID_PREFIX).unwrap_or(&id));
            // the folder's lock keeps a job off it while its files change
            let Ok(hold) = eitri::open_lock(b, std::path::Path::new(&dir.join("hold")), 0o600)
            else {
                continue;
            };
            if !try_lock(b, &hold, FlockOperation::NonBlockingLockExclusive).unwrap_or(false) {
                continue;
            }
            let lap = stund::Lap::start();
            make_writable(b, &dir.join("data"));
            match reg.folder_event(b, &id, None, |_| Event::SettleEnd) {
                Ok(()) => done.push((id, lap.secs())),
                Err(e) => {
                    tracing::warn!(id, error = %e, "the output pool: a folder's walk could not end")
                }
            }
        }
        done
    }

    /// [`Pool::release_with`] with no cost measured.
    pub fn release(
        &mut self,
        b: &saman::Blocking,
        l: Lease,
        worktree: &str,
        tree: &[(String, String)],
    ) -> villa::Result<bool> {
        self.release_with(b, l, worktree, tree, None)
    }

    /// L's job ended at TREE on WORKTREE, costing COST_S (`max(cpu_s, wall_s)`; none: not measured): the folder records
    /// what it was built from and is free again; the partition records the cost as a cold or a warm borrow (runner disk
    /// spec §5.1).
    pub fn release_with(
        &mut self,
        b: &saman::Blocking,
        l: Lease,
        worktree: &str,
        tree: &[(String, String)],
        cost_s: Option<f64>,
    ) -> villa::Result<bool> {
        if l.layer.is_some() {
            return self.release_layer(b, l, tree, (true, cost_s)).map(|_| true);
        }
        self.record_release(b, &l, worktree, tree, cost_s)
    }

    /// [`Pool::release_with`] of a job that passed, then [`Pool::prune_unused`] on the folder, which is free in the register
    /// and still held by L: a prune is a change of a free folder (output-folder review, 6.3), recorded as an intent first.
    /// Returns whether the job built in the folder and the bytes the prune freed.
    pub fn release_pruned(
        &mut self,
        b: &saman::Blocking,
        l: Lease,
        worktree: &str,
        tree: &[(String, String)],
        cost_s: Option<f64>,
    ) -> villa::Result<(bool, villa::Result<u64>)> {
        if l.layer.is_some() {
            return self
                .release_layer(b, l, tree, (true, cost_s))
                .map(|_| (true, Ok(0)));
        }
        let built = self.record_release(b, &l, worktree, tree, cost_s)?;
        Ok((built, self.prune_unused(b, &l)))
    }

    /// The release of the folder of L (no layer): its record is free and names the source, in one transition.
    fn record_release(
        &mut self,
        b: &saman::Blocking,
        l: &Lease,
        worktree: &str,
        tree: &[(String, String)],
        cost_s: Option<f64>,
    ) -> villa::Result<bool> {
        let part = l.dir.parent().unwrap_or(&l.dir).to_path_buf();
        let now = epoch_s();
        let mut reg = Register::open(b, &self.root)?;
        // the evidence that the job built here (6.4 of the output-folder review): a folder with nothing the job wrote in it
        // records no source, whatever the verdict, so the next borrow never counts it as built or as close
        let rule = Pool::prune_of(&reg, &l.id);
        let built = writers::built_here(b, &l.dir.join("data"), rule.as_ref());
        let source = built.then(|| Source {
            manifest: tree.iter().cloned().collect(),
            times: l.times.clone(),
        });
        let worktree = worktree.to_string();
        // one transition: the folder is free, and its record names the source (written whole before the register names it)
        reg.folder_event(b, &l.id, source.as_ref(), |source| Event::Release {
            worktree,
            source,
        })?;
        reg.touch(b, &l.id, now)?;
        if let Some(cost) = cost_s
            && let Ok(rel) = part.strip_prefix(&self.root)
        {
            reg.record_borrow(b, &rel.display().to_string(), l.borrow, cost)?;
        }
        Ok(built)
    }
}

/// Whether a job of TRUST with DERIVED fields has pooled outputs: it declares some, did not opt out
/// (`outputs-pool = false`), is not a `private+keys` job (its outputs are always fresh,
/// [`super::cache::mounts_for`]) and has no network (an entry with `hosts` keeps nothing for another job).
pub fn pooled(derived: &forseti::Derived, trust: JobTrust) -> bool {
    not_pooled(derived, trust).is_none()
}

/// Whether the job's source must be a private clone of its slot: a pooled output whose tool trusts mtimes
/// ([`OutputDecl::mtime`]) makes each borrow set the mtimes of the source against that folder ([`sync_mtimes`]). The slot
/// is shared by every job of one tree, and two folders disagree about a file (equal to the one's manifest, differing from
/// the other's), so one source cannot have both times: the job whose sync ran first was given the other's, and its tool took
/// another tree's output for current (F15, 2026-12-17). Each such job has its own source, so its times are its own.
pub fn needs_own_source(derived: &forseti::Derived, trust: JobTrust) -> bool {
    pooled(derived, trust) && derived.outputs.iter().any(|d| d.mtime)
}

/// Why an attempt's outputs are not pooled (none: they are).
pub fn not_pooled(derived: &forseti::Derived, trust: JobTrust) -> Option<NotPooled> {
    if derived.outputs.is_empty() {
        Some(NotPooled::NoOutputs)
    } else if derived.unpooled {
        Some(NotPooled::OptedOut)
    } else if !derived.hosts.is_empty() {
        Some(NotPooled::Network)
    } else if trust == JobTrust::PrivateKeys {
        Some(NotPooled::Keys)
    } else {
        None
    }
}

/// Why an attempt's outputs are not pooled.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum NotPooled {
    NoOutputs,
    /// The stage says `outputs-pool = false`.
    OptedOut,
    /// A job with a network keeps nothing for another job.
    Network,
    /// A `private+keys` job's outputs are always fresh.
    Keys,
}

/// Why an attempt builds in folders of its own although its outputs are pooled.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Private {
    /// Every folder of an output's partition is held and no new one may be made.
    Busy,
    /// The pool could not be opened.
    PoolOpen,
    /// The pool failed on a file.
    Io,
}

impl Private {
    /// The reason E gave no folder.
    pub fn of(e: &BorrowError) -> Private {
        match e {
            BorrowError::Busy(_) => Private::Busy,
            BorrowError::Io(_) => Private::Io,
        }
    }
}

/// One folder an attempt was lent.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LentFolder {
    pub output: String,
    /// The folder, `o1`.
    pub folder: String,
    /// It held earlier work (warm) or was new or empty (cold).
    pub warm: bool,
    /// Which rule chose it.
    pub pick: Pick,
    /// A new folder started as a copy of this one (`o3`); none: it started empty, or it is not new.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seeded_from: Option<String>,
    /// The job ran in its own layer over this folder (`o3`); [`note_layer`] adds how the layer ended.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub layered_over: Option<String>,
}

/// What the runner did for an attempt's outputs: its fact, kept in the attempt's folder (`lend.json`) and returned in its
/// result as `lend`, so that a cold build always has its reason.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "kebab-case")]
pub enum Lend {
    Lent { folders: Vec<LentFolder> },
    NotPooled { reason: NotPooled },
    Private { reason: Private },
}

impl Lend {
    /// The fact for LEASES, just borrowed.
    pub fn of(leases: &[Lease]) -> Lend {
        Lend::Lent {
            folders: leases
                .iter()
                .map(|l| LentFolder {
                    output: l.output.clone(),
                    folder: format!("o{}", l.n),
                    warm: l.borrow == Borrow::Warm,
                    pick: l.pick,
                    seeded_from: l.seeded_from.clone(),
                    layered_over: l.layer.as_ref().map(|_| format!("o{}", l.n)),
                })
                .collect(),
        }
    }
}

/// The file in an attempt's folder that holds its [`Lend`].
pub const LEND_FILE: &str = "lend.json";

/// Adds to LEND (the attempt's fact as JSON, as `lend.json` holds it) the bytes the removal of unused units freed in each
/// output's folder: `pruned_bytes` on that output's entry of `folders`, only where bytes went.
pub fn note_pruned(lend: &mut serde_json::Value, pruned: &[(String, u64)]) {
    // `get_mut`, never an index: an index into an object adds a null entry where there is none (a private outcome has no
    // `folders`, and stays as it is)
    let Some(folders) = lend.get_mut("folders").and_then(|f| f.as_array_mut()) else {
        return;
    };
    for f in folders {
        let bytes = pruned
            .iter()
            .find(|(o, _)| f["output"].as_str() == Some(o.as_str()))
            .map(|(_, n)| *n);
        if let (Some(n), Some(o)) = (bytes, f.as_object_mut()) {
            o.insert("pruned_bytes".into(), serde_json::json!(n));
        }
    }
}

/// What a pooled attempt's release did: the bytes the removal of unused units freed, by output name, and how each layer
/// ended, by output name.
#[derive(Debug, Default)]
pub struct Released {
    pub pruned: Vec<(String, u64)>,
    pub ends: Vec<(String, End)>,
    /// The outputs whose folder the job left with nothing it built in it (no evidence, so no record of a build).
    pub unbuilt: Vec<String>,
}

/// The phase row of the release of a job's folders: the whole release from LAP's start (`outputs-release`). A layer merge
/// is no part of it: the settle after the result runs it, and the serve's log names its time (`outputs-merge`).
pub fn release_rows(lap: &stund::Lap) -> Vec<forseti::phase_row::PhaseRow> {
    use forseti::phase_row::{PhaseRow, name};
    vec![PhaseRow {
        phase: name::OUTPUTS_RELEASE.into(),
        start: lap.start_s(),
        secs: lap.secs(),
    }]
}

pub use writers::note_unbuilt;

/// Adds to LEND how each layer ended at the release (`layer_end` on the output's entry of `folders`: `closed`, whose merge
/// the settle after the result runs, or `discarded` with its reason named in `layer_why`), for the outputs in ENDS.
pub fn note_layer(lend: &mut serde_json::Value, ends: &[(String, End)]) {
    let Some(folders) = lend.get_mut("folders").and_then(|f| f.as_array_mut()) else {
        return;
    };
    for f in folders {
        let end = ends
            .iter()
            .find(|(o, _)| f["output"].as_str() == Some(o.as_str()))
            .map(|(_, e)| *e);
        if let (Some(e), Some(o)) = (end, f.as_object_mut()) {
            match e {
                End::Closed { .. } => o.insert("layer_end".into(), "closed".into()),
                End::Discarded { why } => {
                    o.insert("layer_why".into(), why.text().into());
                    o.insert("layer_end".into(), "discarded".into())
                }
            };
        }
    }
}

/// The key of output D of SPEC's job: its project, trust, role, toolchain, and, for an output reused only with the same
/// lock files, the hash of those files' blob ids in TREE ([`lock_hash`]).
pub fn key_of(spec: &forseti::JobSpec, d: &OutputDecl, tree: &[(String, String)]) -> PoolSlot {
    PoolSlot {
        project: spec.project.as_str().to_string(),
        trust: spec.trust,
        role: spec.role,
        toolchain: spec.derived.toolchain.clone().unwrap_or_default(),
        output: d.name.clone(),
        lock: match &d.reuse {
            forseti::Reuse::Always => None,
            forseti::Reuse::Lock(files) => Some(lock_hash(files, tree)),
        },
    }
}

/// The hash of the blob ids of FILES in TREE, in the order of FILES (a file the tree lacks counts as absent): the
/// folders of an output tied to its lock files are partitioned by it.
pub fn lock_hash(files: &[String], tree: &[(String, String)]) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    for f in files {
        let blob = tree.iter().find(|(p, _)| p == f).map_or("-", |(_, b)| b);
        h.update(format!("{f}\0{blob}\n"));
    }
    h.finalize()[..8]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Takes the shared lock on every `hold` file DIR's [`POOL_HOLD`] names, for the job-exec that runs the job: the
/// folders stay held for the job's life, whatever happens to `serve`. None named: nothing held.
pub fn hold_for_job(b: &saman::Blocking, dir: &Path) -> villa::Result<Vec<fs::File>> {
    let text = match eitri::read_string(
        b,
        std::path::Path::new(&dir.join(POOL_HOLD)),
        eitri::SMALL_FILE,
    ) {
        Err(eitri::FsError::Io(e)) if e.kind() == io::ErrorKind::NotFound => return Ok(vec![]),
        r => r.map_err(|e| io_err(POOL_HOLD, e))?,
    };
    let mut held = vec![];
    for line in text.lines().filter(|l| !l.is_empty()) {
        let f = eitri::open_lock(b, std::path::Path::new(&line), 0o600)
            .map_err(|e| io_err("a folder's lock", e))?;
        flock(&f, FlockOperation::LockShared).map_err(|e| io_err("a folder's lock", e))?;
        held.push(f);
    }
    Ok(held)
}

/// Writes DIR's [`POOL_HOLD`]: the `hold` files of LEASES.
pub fn write_hold(b: &saman::Blocking, dir: &Path, leases: &[Lease]) -> villa::Result<()> {
    let body: String = leases
        .iter()
        .map(|l| format!("{}\n", l.hold_path().display()))
        .collect();
    eitri::replace_file(
        b,
        std::path::Path::new(&dir.join(POOL_HOLD)),
        AsRef::<[u8]>::as_ref(&body),
    )
    .map_err(|e| io_err(POOL_HOLD, e))
}

/// Registers every `slots-target/<id>` the register does not know as an idle build dir (last used at the epoch: the
/// guard may take it at once); returns their ids. Build output is a stage's declared outputs now: these are what
/// slots left from before.
pub fn register_legacy_targets(
    b: &saman::Blocking,
    reg: &mut Register,
    now: u64,
) -> villa::Result<Vec<String>> {
    let mut ids = vec![];
    for dir in subdirs(b, &reg.root().join("slots-target")) {
        let Some(name) = dir.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let id = format!("build:{name}");
        if reg.get(&id).is_some() {
            continue;
        }
        reg.add(
            b,
            DiskItem {
                id: id.clone(),
                kind: ItemKind::BuildDir,
                owner: String::new(),
                machine: String::new(),
                bytes: 0,
                last_used: 0,
                created: now,
                name: None,
                budget_bytes: None,
                shared: 0,
                family: None,
                sizing: Default::default(),
                trust: JobTrust::Private,
            },
            &Path::new("slots-target").join(name),
        )?;
        ids.push(id);
    }
    Ok(ids)
}

#[cfg(test)]
mod tests {
    use super::share_tests::pick_of;
    use super::*;
    use crate::sync::register::epoch_s;
    use forseti::disk::{DiskRules, ItemKind, ItemState, state_of};
    use forseti::{Point, Reuse};
    use rustix::fs::{AtFlags, CWD, Timestamps, utimensat};
    use std::collections::BTreeSet;
    use std::os::unix::fs::MetadataExt;
    use std::path::Path;

    const DAY: u64 = 86_400;
    const GB: u64 = 1_000_000_000;

    pub(super) fn key(role: Role, lock: Option<&str>) -> PoolSlot {
        PoolSlot {
            project: "p".into(),
            trust: JobTrust::Private,
            role,
            toolchain: "tc1".into(),
            output: "target".into(),
            lock: lock.map(Into::into),
        }
    }

    fn named(output: &str) -> PoolSlot {
        PoolSlot {
            output: output.into(),
            ..key(Role::Author, None)
        }
    }

    pub(super) fn decl(name: &str, mtime: bool, trim: TrimDecl) -> OutputDecl {
        OutputDecl {
            name: name.into(),
            path: name.into(),
            point: Point::Env("OUT_DIR".into()),
            mtime,
            reuse: Reuse::Always,
            trim,
        }
    }

    pub(super) fn target() -> OutputDecl {
        decl("target", true, TrimDecl::default())
    }

    pub(super) fn write(b: &saman::Blocking, root: &Path, rel: &str, body: &str) {
        let p = root.join(rel);
        eitri::fs::create_dir_all(b, p.parent().unwrap()).unwrap();
        eitri::replace_file(b, std::path::Path::new(&p), AsRef::<[u8]>::as_ref(&body)).unwrap();
    }

    fn set_times(p: &Path, secs: i64) {
        let t = rustix::fs::Timespec {
            tv_sec: secs,
            tv_nsec: 0,
        };
        let ts = Timestamps {
            last_access: t,
            last_modification: t,
        };
        utimensat(CWD, p, &ts, AtFlags::empty()).unwrap();
    }

    fn mtime(b: &saman::Blocking, p: &Path) -> i64 {
        eitri::fs::metadata(b, p).unwrap().mtime()
    }

    /// A source tree of FILES (path, content), every file backdated to second 1000; its tree as the hub freezes it
    /// (the content stands for the blob id).
    pub(super) fn source(
        b: &saman::Blocking,
        files: &[(&str, &str)],
    ) -> (tempfile::TempDir, Vec<(String, String)>) {
        let d = tempfile::tempdir().unwrap();
        let mut tree = vec![];
        for (p, c) in files {
            write(b, d.path(), p, c);
            set_times(&d.path().join(p), 1000);
            tree.push(((*p).to_string(), format!("blob-{c}")));
        }
        (d, tree)
    }

    pub(super) fn pool(b: &saman::Blocking, root: &Path, max: u32) -> Pool {
        Pool::open(b, root, max).unwrap()
    }

    fn lease(b: &saman::Blocking, p: &mut Pool, k: &PoolSlot, wt: &str) -> Lease {
        let (src, tree) = source(b, &[("a.rs", "1")]);
        p.borrow(b, k, &target(), src.path(), wt, &tree).unwrap()
    }

    /// A folder for the job of STAGE on worktree WT, with a file built in it.
    pub(super) fn staged(
        b: &saman::Blocking,
        p: &mut Pool,
        k: &PoolSlot,
        wt: &str,
        stage: &str,
    ) -> Lease {
        let (src, tree) = source(b, &[("a.rs", "1")]);
        // `lint` writes metadata; `compile`, `suite` and `docs` write objects alike; any other stage names no share
        let share = match stage {
            "lint" => "meta",
            "compile" | "suite" | "docs" => "objects",
            _ => "",
        };
        let l = p
            .borrow_all(
                b,
                &[(k.clone(), target())],
                src.path(),
                (wt, stage, share),
                &tree,
            )
            .unwrap()
            .remove(0);
        write(b, &l.path, "built", "object file");
        l
    }

    // [D] (the user, 2026-12-14: jobs took another stage's folder and built cold in it) A stage with no folder of its own
    // gets a new folder that starts as a copy of the closest free one (the one of its share first), and never the folder
    // of another stage: that stage keeps its warm folder.
    #[test]
    fn a_stage_without_a_folder_gets_a_copy_of_the_closest_one_never_the_folder_of_another_stage() {
        saman::entry(|b| {
            let root = tempfile::tempdir().unwrap();
            let mut p = pool(b, root.path(), 4);
            p.plain_seed = true;
            let k = key(Role::Author, None);
            let clippy = staged(b, &mut p, &k, "w", "lint");
            let build = staged(b, &mut p, &k, "w", "compile");
            let (cn, bn) = (clippy.n, build.n);
            done(b, &mut p, clippy, "w");
            done(b, &mut p, build, "w");
            let nextest = staged(b, &mut p, &k, "w", "suite");
            assert_eq!(nextest.pick, Pick::New);
            assert_ne!(nextest.n, bn, "not compile's folder");
            assert_ne!(nextest.n, cn, "not lint's");
            assert_eq!(
                nextest.seeded_from,
                Some(format!("o{bn}")),
                "a copy of the folder of its share"
            );
            assert_eq!(nextest.borrow, Borrow::Warm);
            assert!(
                eitri::fs::present(b, nextest.path.join("built")),
                "what build built is in the copy"
            );
            // build's folder is still build's
            let again = staged(b, &mut p, &k, "w", "compile");
            assert_eq!(again.n, bn);
            assert_eq!(again.pick, Pick::Stage);
        })
        .unwrap();
    }

    // [D] A stage holds at most `max` folders (the jobs of one stage that run together); the folders of other stages do
    // not count, and no stage takes one of them.
    #[test]
    fn a_stage_holds_at_most_max_folders_and_the_others_do_not_count() {
        saman::entry(|b| {
            let root = tempfile::tempdir().unwrap();
            let mut p = pool(b, root.path(), 2);
            let k = key(Role::Author, None);
            let a = staged(b, &mut p, &k, "w1", "compile");
            let c = staged(b, &mut p, &k, "w2", "compile");
            assert!(
                p.busy(b, &k, "compile", "objects"),
                "compile holds two of two"
            );
            assert!(!p.busy(b, &k, "tool", "tool"), "tool holds none");
            let (src, tree) = source(b, &[("a.rs", "1")]);
            let third = p
                .borrow_all(
                    b,
                    &[(k.clone(), target())],
                    src.path(),
                    ("w3", "compile", ""),
                    &tree,
                )
                .unwrap_err();
            assert_eq!(Private::of(&third), Private::Busy);
            let x = staged(b, &mut p, &k, "w3", "tool");
            assert_eq!(x.pick, Pick::New, "past two folders in the partition");
            assert!(x.n > 2);
            drop((a, c));
        })
        .unwrap();
    }

    // [D] Of a stage's free folders the one built from the source closest to the job's is taken, though another is
    // newer or the same worktree's: cargo rebuilds the files that differ, so the closest one rebuilds the least.
    #[test]
    fn the_folder_closest_to_the_jobs_source_comes_first() {
        saman::entry(|b| {
            let root = tempfile::tempdir().unwrap();
            let mut p = pool(b, root.path(), 3);
            let k = key(Role::Author, None);
            let files = |a: &'static str, bb: &'static str, c: &'static str| {
                source(b, &[("a.rs", a), ("b.rs", bb), ("c.rs", c)])
            };
            let ((s1, far), (s2, mid), (s3, near)) = (
                files("x", "x", "x"),
                files("1", "1", "x"),
                files("1", "1", "1"),
            );
            let borrow = |p: &mut Pool, wt: &str, src: &Path, tree: &[(String, String)]| {
                p.borrow_all(b, &[(k.clone(), target())], src, (wt, "compile", ""), tree)
                    .unwrap()
                    .remove(0)
            };
            let l_near = borrow(&mut p, "w", s3.path(), &near);
            let l_mid = borrow(&mut p, "w", s2.path(), &mid);
            let l_far = borrow(&mut p, "w", s1.path(), &far);
            let near_n = l_near.n;
            for l in [&l_near, &l_mid, &l_far] {
                write(b, &l.path, "built", "object file");
            }
            // released: the near one first, the far one last (the newest, and the same worktree's)
            p.release(b, l_near, "w2", &near).unwrap();
            p.release(b, l_mid, "w3", &mid).unwrap();
            p.release(b, l_far, "w", &far).unwrap();
            let l = borrow(&mut p, "w", s3.path(), &near);
            assert_eq!(l.n, near_n, "the folder built from this source");
            assert_eq!(l.pick, Pick::Stage);
            assert_eq!(l.touched, 0, "nothing differs from what it was built from");
        })
        .unwrap();
    }

    // [D] A new folder starts as a copy of a free one: its files (with their times) and its record of the source they were
    // built from, so the borrow touches only the files that differ, and cargo's fingerprints decide what builds again.
    // The copy is the folder `jobs why` names.
    #[test]
    fn a_new_folder_keeps_the_times_and_the_source_record_of_the_folder_it_copies() {
        saman::entry(|b| {
            let root = tempfile::tempdir().unwrap();
            let mut p = pool(b, root.path(), 4);
            p.plain_seed = true;
            let k = key(Role::Author, None);
            let build = staged(b, &mut p, &k, "w", "compile");
            let (bn, built) = (build.n, build.path.join("built"));
            set_times(&built, 5000);
            done(b, &mut p, build, "w");
            // the same source: nothing is touched
            let (src, tree) = source(b, &[("a.rs", "1")]);
            let same = p
                .borrow_all(
                    b,
                    &[(k.clone(), target())],
                    src.path(),
                    ("w", "lint", "objects"),
                    &tree,
                )
                .unwrap()
                .remove(0);
            assert_eq!(same.seeded_from, Some(format!("o{bn}")));
            assert_eq!(same.touched, 0);
            assert_eq!(
                mtime(b, &same.path.join("built")),
                5000,
                "the file time is kept"
            );
            // a source with one file that differs: one file is touched
            let (src2, tree2) = source(b, &[("a.rs", "2")]);
            let other = p
                .borrow_all(
                    b,
                    &[(k.clone(), target())],
                    src2.path(),
                    ("w", "tool", "objects"),
                    &tree2,
                )
                .unwrap()
                .remove(0);
            assert_eq!(other.touched, 1);
            // the folder copied is as it was
            assert!(
                eitri::fs::present(b, &built),
                "the folder copied keeps its files"
            );
        })
        .unwrap();
    }

    pub(super) fn done(b: &saman::Blocking, p: &mut Pool, l: Lease, wt: &str) {
        let (_src, tree) = source(b, &[("a.rs", "1")]);
        p.release(b, l, wt, &tree).unwrap();
    }

    // [D] (the manager, 2026-12-15: in proof run ipf4 the conformance job copied clippy's folder, which holds metadata only,
    // because the nextest job held build's folder for its own copy in the same second) A copy is a read: two new folders
    // may copy one folder at once, and both choose the folder of their share, never the folder of another one.
    #[test]
    fn two_new_folders_may_copy_one_seed_at_once() {
        saman::entry(|b| {
            let root = tempfile::tempdir().unwrap();
            let mut p = pool(b, root.path(), 6);
            p.plain_seed = true;
            let k = key(Role::Author, None);
            let clippy = staged(b, &mut p, &k, "w", "lint");
            let build = staged(b, &mut p, &k, "w", "compile");
            let bn = build.n;
            done(b, &mut p, clippy, "w");
            done(b, &mut p, build, "w");
            let (_src, tree) = source(b, &[("a.rs", "1")]);
            // both choose before either copies: the copy comes after the choice
            let first = pick_of((b, &p, &k), "suite", &tree);
            let second = pick_of((b, &p, &k), "docs", &tree);
            assert_eq!(first.seed.as_ref().map(|s| s.n), Some(bn));
            assert_eq!(
                second.seed.as_ref().map(|s| s.n),
                Some(bn),
                "the second job copies build's folder too, not clippy's"
            );
        })
        .unwrap();
    }

    // [D] A folder that a copy reads is not free for a job that writes: the stage's own job copies it, and waits for no one.
    #[test]
    fn a_folder_a_copy_reads_is_not_taken_by_a_job_that_writes() {
        saman::entry(|b| {
            let root = tempfile::tempdir().unwrap();
            let mut p = pool(b, root.path(), 6);
            p.plain_seed = true;
            let k = key(Role::Author, None);
            let build = staged(b, &mut p, &k, "w", "compile");
            let bn = build.n;
            done(b, &mut p, build, "w");
            let (_src, tree) = source(b, &[("a.rs", "1")]);
            let copy = pick_of((b, &p, &k), "suite", &tree);
            assert_eq!(copy.seed.as_ref().map(|s| s.n), Some(bn));
            // build's own next job finds its folder read by the copy: it makes a folder of its own, a copy of the same one
            let again = pick_of((b, &p, &k), "compile", &tree);
            assert_eq!(again.pick, Pick::New);
            assert_eq!(again.seed.as_ref().map(|s| s.n), Some(bn));
        })
        .unwrap();
    }

    // [D] (the manager, 2026-12-15: after an edit nextest and each conformance job compiled again what build had just
    // compiled) A stage whose own folder is older than the folder of its share that built this tree starts a copy of that
    // folder, and compiles only what its own stage adds.
    #[test]
    fn a_stage_copies_the_folder_that_built_its_tree_instead_of_its_own_older_one() {
        saman::entry(|b| {
            let root = tempfile::tempdir().unwrap();
            let mut p = pool(b, root.path(), 6);
            p.plain_seed = true;
            let k = key(Role::Author, None);
            // the run at the first tree: build and nextest each built in a folder of their own
            let build = staged(b, &mut p, &k, "w", "compile");
            let suite = staged(b, &mut p, &k, "w", "suite");
            let bn = build.n;
            done(b, &mut p, build, "w");
            done(b, &mut p, suite, "w");
            // an edit: build builds the second tree
            let (src2, tree2) = source(b, &[("a.rs", "2")]);
            let want = [(k.clone(), target())];
            let build2 = p
                .borrow_all(b, &want, src2.path(), ("w", "compile", "objects"), &tree2)
                .unwrap()
                .remove(0);
            assert_eq!(build2.n, bn, "build's own folder");
            p.release(b, build2, "w", &tree2).unwrap();
            // nextest at the second tree: its own folder is a tree behind, build's is at this one
            let suite2 = p
                .borrow_all(b, &want, src2.path(), ("w", "suite", "objects"), &tree2)
                .unwrap()
                .remove(0);
            assert_eq!(suite2.pick, Pick::New, "a copy, not its own old folder");
            assert_eq!(suite2.seeded_from, Some(format!("o{bn}")));
        })
        .unwrap();
    }

    // [D] (the proof run of 2026-12-13: six folders of one key, every concurrent stage in a folder of its own that
    // changed from run to run, so a `build` stage compiled all its crates again) A stage borrows the folder it built in
    // before, not the least recently used one.
    #[test]
    fn a_stage_borrows_its_own_folder_again() {
        saman::entry(|b| {
            let root = tempfile::tempdir().unwrap();
            let mut p = pool(b, root.path(), 3);
            let k = key(Role::Author, None);
            let clippy = staged(b, &mut p, &k, "w", "lint");
            let build = staged(b, &mut p, &k, "w", "compile");
            let (cn, bn) = (clippy.n, build.n);
            assert_ne!(cn, bn);
            // clippy is released first: it is the least recently used
            done(b, &mut p, clippy, "w");
            done(b, &mut p, build, "w");
            let again = staged(b, &mut p, &k, "w", "compile");
            assert_eq!(again.n, bn, "build's own folder, not the oldest");
            assert_eq!(again.pick, Pick::Stage);
            assert_eq!(again.borrow, Borrow::Warm);
            done(b, &mut p, again, "w");
            let again = staged(b, &mut p, &k, "w", "lint");
            assert_eq!(again.n, cn);
            assert_eq!(again.pick, Pick::Stage);
        })
        .unwrap();
    }

    // [D] A stage with no folder yet gets a folder no stage claimed, or a new one while fewer than `max` exist: never
    // another stage's warm folder.
    #[test]
    fn a_stage_never_takes_another_stages_folder_while_a_new_one_may_be_made() {
        saman::entry(|b| {
            let root = tempfile::tempdir().unwrap();
            let mut p = pool(b, root.path(), 3);
            let k = key(Role::Author, None);
            let clippy = staged(b, &mut p, &k, "w", "lint");
            let cn = clippy.n;
            done(b, &mut p, clippy, "w");
            let build = staged(b, &mut p, &k, "w", "compile");
            assert_ne!(build.n, cn, "clippy's folder is clippy's");
            assert_eq!(build.pick, Pick::New);
        })
        .unwrap();
    }

    // [D] The partition's `max` is not a limit on the stages: with two folders of two other stages, a third stage gets a
    // folder of its own, and the two stay as they were.
    #[test]
    fn a_full_partition_gives_a_third_stage_a_folder_of_its_own() {
        saman::entry(|b| {
            let root = tempfile::tempdir().unwrap();
            let mut p = pool(b, root.path(), 2);
            let k = key(Role::Author, None);
            let clippy = staged(b, &mut p, &k, "w", "lint");
            let build = staged(b, &mut p, &k, "w", "compile");
            let (cn, bn) = (clippy.n, build.n);
            done(b, &mut p, clippy, "w");
            done(b, &mut p, build, "w");
            let xtask = staged(b, &mut p, &k, "w", "tool");
            assert_eq!(xtask.pick, Pick::New);
            assert!(xtask.n != cn && xtask.n != bn);
            done(b, &mut p, xtask, "w");
            assert_eq!(staged(b, &mut p, &k, "w", "lint").n, cn);
            assert_eq!(staged(b, &mut p, &k, "w", "compile").n, bn);
        })
        .unwrap();
    }

    // [D] An attempt that did not end well (an eviction) keeps its folder as the job left it; the folder counts as used
    // by its stage then, so the next borrow of the stage finds it warm, and another stage's borrow takes the older one.
    #[test]
    fn an_evicted_attempts_folder_is_kept_and_counts_as_used() {
        saman::entry(|b| {
            let root = tempfile::tempdir().unwrap();
            let mut p = pool(b, root.path(), 2);
            let k = key(Role::Author, None);
            let old = staged(b, &mut p, &k, "", "");
            let evicted = staged(b, &mut p, &k, "", "");
            let (on, en) = (old.n, evicted.n);
            let built = evicted.path.join("built");
            done(b, &mut p, old, "w1");
            p.release_unfinished(b, evicted, "w2").unwrap();
            assert!(eitri::fs::present(b, &built), "what the job built stays");
            // a worktree no folder built takes the least recently used: the evicted folder is the newer
            let next = staged(b, &mut p, &k, "", "");
            assert_eq!(next.n, on);
            assert_ne!(next.n, en);
        })
        .unwrap();
    }

    // [D] The fact of an attempt names each folder, warm or cold, and the rule that chose it; the reasons it has none
    // are typed.
    #[test]
    fn the_lend_fact_names_each_folder_warm_or_cold_and_its_rule() {
        saman::entry(|b| {
            let root = tempfile::tempdir().unwrap();
            let mut p = pool(b, root.path(), 1);
            let k = key(Role::Author, None);
            let first = staged(b, &mut p, &k, "w", "compile");
            let Lend::Lent { folders } = Lend::of(std::slice::from_ref(&first)) else {
                panic!("a lease is a Lent fact");
            };
            assert_eq!(
                folders,
                vec![LentFolder {
                    output: "target".into(),
                    folder: "o1".into(),
                    warm: false,
                    pick: Pick::New,
                    seeded_from: None,
                    layered_over: None,
                }]
            );
            // every folder of the stage is held and it may hold one: the borrow is busy, and that is the typed reason
            let (src, tree) = source(b, &[("a.rs", "1")]);
            let busy = p
                .borrow_all(
                    b,
                    &[(k.clone(), target())],
                    src.path(),
                    ("w", "compile", ""),
                    &tree,
                )
                .unwrap_err();
            assert_eq!(Private::of(&busy), Private::Busy);
            let text = serde_json::to_string(&Lend::Private {
                reason: Private::Busy,
            })
            .unwrap();
            assert_eq!(text, r#"{"outcome":"private","reason":"busy"}"#);
            let d = forseti::Derived {
                outputs: vec![target()],
                unpooled: true,
                ..Default::default()
            };
            assert_eq!(not_pooled(&d, JobTrust::Private), Some(NotPooled::OptedOut));
        })
        .unwrap();
    }

    // [D] (the proof run of 2026-12-13: the guard took the warm gate folder under the quota while the stages ran) The
    // newest folder of each stage is kept by the plan until the stop floor; the others go first, and each says why.
    #[test]
    fn the_guard_keeps_each_stages_newest_folder_and_names_the_rest() {
        saman::entry(|b| {
            let root = tempfile::tempdir().unwrap();
            let mut p = pool(b, root.path(), 4);
            let k = key(Role::Author, None);
            let clippy = staged(b, &mut p, &k, "w", "lint");
            let build_a = staged(b, &mut p, &k, "w", "compile");
            // build twice at once: a second folder of the stage
            let build_b = staged(b, &mut p, &k, "w", "compile");
            let nobody = staged(b, &mut p, &k, "w", "");
            let (a, bb) = (build_a.id.clone(), build_b.id.clone());
            let (c, n) = (clippy.id.clone(), nobody.id.clone());
            for l in [clippy, build_a, build_b, nobody] {
                done(b, &mut p, l, "w");
            }
            let ids = [a.as_str(), bb.as_str(), c.as_str(), n.as_str()];
            let live: BTreeSet<String> = ["tc1".to_string()].into();
            let reg = Register::open(b, root.path()).unwrap();
            let kept = best_per_stage(root.path(), &reg, ids, &live);
            assert!(kept.contains(&c), "clippy's only folder");
            assert!(kept.contains(&bb), "build's newest");
            assert!(!kept.contains(&a), "build's older folder goes first");
            assert!(!kept.contains(&n), "a folder no stage borrowed goes first");
            use forseti::disk::FolderRule;
            assert_eq!(removal_class(b, &reg, &a), Some(FolderRule::NotNewest));
            assert_eq!(removal_class(b, &reg, &n), Some(FolderRule::NoStage));
            assert_eq!(removal_class(b, &reg, "image:abc"), None);
        })
        .unwrap();
    }

    // [D] (the proof run 10g of 2026-12-13: 109 GB of warm folders of the OLD ci-rust-image, whose key no job names any
    // more, were the newest of their stage and so a queued pin: the quota could never be met, and the guard removed the
    // running proof's own folders every five minutes instead) A folder of a toolchain that no running or queued job
    // names is no stage's newest: the quota takes it, alone, and the folder of the live toolchain stays.
    #[test]
    fn a_folder_of_a_dead_toolchain_is_no_stages_newest_and_the_quota_takes_it_alone() {
        saman::entry(|b| {
            let root = tempfile::tempdir().unwrap();
            let mut p = pool(b, root.path(), 4);
            let (old_hex, new_hex) = ("6a".repeat(32), "c3".repeat(32));
            let on = |hex: &str| PoolSlot {
                toolchain: format!("sha256:{hex}"),
                ..key(Role::Author, None)
            };
            let dead = staged(b, &mut p, &on(&old_hex), "w", "compile");
            let alive = staged(b, &mut p, &on(&new_hex), "w", "compile");
            let (dead_id, alive_id) = (dead.id.clone(), alive.id.clone());
            done(b, &mut p, dead, "w");
            done(b, &mut p, alive, "w");
            assert_eq!(toolchain_of_id(&dead_id).as_deref(), Some(old_hex.as_str()));
            // the hub's pin names the toolchain key the folders use: a queued job on a pulled image names its platform
            // digest, one on an image artifact its key; no artifact id is needed to keep the folders warm
            let named = forseti::disk::plan::PlanPins {
                queued: [format!("{TOOLCHAIN_PIN}sha256:{new_hex}")].into(),
                ..Default::default()
            };
            let live = toolchains_named(&named);
            assert_eq!(live, BTreeSet::from([new_hex.clone()]));
            let mut reg = Register::open(b, root.path()).unwrap();
            reg.measure(b, std::time::Duration::from_secs(5));
            let items = reg.items();
            let ids = || items.iter().map(|i| i.id.as_str());
            let kept = best_per_stage(root.path(), &reg, ids(), &live);
            assert_eq!(
                kept,
                BTreeSet::from([alive_id.clone()]),
                "only the live toolchain's"
            );
            // both over a quota that one of them meets: the dead one goes, alone
            let mut pol = policy();
            pol.quota = Some(items.iter().map(|i| i.bytes).max().unwrap() + 1);
            let pass = forseti::disk::plan::Pass {
                df: forseti::disk::plan::Df {
                    total: 1000 * GB,
                    avail: 900 * GB,
                },
                trash_pending: 0,
                idle: true,
                now: epoch_s() + 400 * DAY,
            };
            let pins = forseti::disk::plan::PlanPins {
                queued: kept,
                ..Default::default()
            };
            let (plan, short) = crate::sync::guard::plan_pass_noted(&reg, &pol, &pass, &pins);
            let planned: Vec<&str> = plan.iter().map(|e| e.id.as_str()).collect();
            assert_eq!(planned, [dead_id.as_str()], "{plan:?}");
            assert_eq!(short, None);
            // a quota below even the live folder: the newest folder of a stage never goes, no live item goes for a quota
            // that stays unmet, and the shortfall names the live one; a user's pin holds it the same
            pol.quota = Some(1);
            let (plan, short) = crate::sync::guard::plan_pass_noted(&reg, &pol, &pass, &pins);
            let planned: Vec<&str> = plan.iter().map(|e| e.id.as_str()).collect();
            assert!(!planned.contains(&alive_id.as_str()), "{plan:?}");
            assert_eq!(
                short.and_then(|s| s.holder).map(|h| h.id),
                Some(alive_id.clone())
            );
            let pins = forseti::disk::plan::PlanPins {
                user: pins.queued.clone(),
                ..Default::default()
            };
            let (plan, short) = crate::sync::guard::plan_pass_noted(&reg, &pol, &pass, &pins);
            let planned: Vec<&str> = plan.iter().map(|e| e.id.as_str()).collect();
            assert!(!planned.contains(&alive_id.as_str()), "{plan:?}");
            assert_eq!(short.and_then(|s| s.holder).map(|h| h.id), Some(alive_id));
        })
        .unwrap();
    }

    // [D] (proof run 10j: a new image key; the old image's folders were still planned by value with the live ones) The
    // toolchain each output's pool used last is live whoever names it, so an idle runner keeps its newest folders; the
    // folders of every other toolchain are dead, and a quota that needs one removal takes a dead folder before a live
    // one, though the dead one cost more to make; the next run of the stage borrows its warm folder.
    #[test]
    fn a_superseded_toolchains_folders_are_dead_and_the_quota_takes_them_first() {
        saman::entry(|b| {
            let root = tempfile::tempdir().unwrap();
            let mut p = pool(b, root.path(), 4);
            let (old_hex, new_hex) = ("6a".repeat(32), "c3".repeat(32));
            let on = |hex: &str| PoolSlot {
                toolchain: format!("sha256:{hex}"),
                ..key(Role::Author, None)
            };
            let dead = staged(b, &mut p, &on(&old_hex), "w", "compile");
            let alive = staged(b, &mut p, &on(&new_hex), "w", "compile");
            let spare = staged(b, &mut p, &on(&new_hex), "w", "suite");
            let (dead_id, alive_id, spare_id) =
                (dead.id.clone(), alive.id.clone(), spare.id.clone());
            for l in [dead, alive, spare] {
                done(b, &mut p, l, "w");
            }
            let mut reg = Register::open(b, root.path()).unwrap();
            reg.measure(b, std::time::Duration::from_secs(5));
            let items = reg.items();
            let ids = || items.iter().map(|i| i.id.as_str());
            assert_eq!(
                newest_toolchains(&reg, ids()),
                BTreeSet::from([new_hex.clone()])
            );
            // nothing runs or waits: no pin names a toolchain
            let idle = forseti::disk::plan::PlanPins::default();
            let folders = pool_folders(root.path(), &reg, ids(), &idle);
            assert_eq!(
                folders.dead,
                BTreeSet::from([dead_id.clone()]),
                "{folders:?}"
            );
            assert!(folders.kept.contains(&alive_id), "{folders:?}");
            assert!(!folders.kept.contains(&dead_id), "{folders:?}");
            // a quota that one removal meets: the dead folder goes, the live ones stay, though the dead one was worth more
            let mut pol = policy();
            pol.quota = Some(items.iter().map(|i| i.bytes).sum::<u64>() - 1);
            let pass = forseti::disk::plan::Pass {
                df: forseti::disk::plan::Df {
                    total: 1000 * GB,
                    avail: 900 * GB,
                },
                trash_pending: 0,
                idle: true,
                now: epoch_s() + 400 * DAY,
            };
            let pins = forseti::disk::plan::PlanPins {
                queued: folders.kept.clone(),
                dead: folders.dead.clone(),
                ..Default::default()
            };
            let (plan, short) = crate::sync::guard::plan_pass_noted(&reg, &pol, &pass, &pins);
            let planned: Vec<&str> = plan.iter().map(|e| e.id.as_str()).collect();
            assert_eq!(planned, [dead_id.as_str()], "{plan:?}");
            assert_eq!(short, None);
            assert!(!planned.contains(&spare_id.as_str()));
            // the guard's pass done, the stage's next run borrows its own folder, and it holds what was built
            for e in &plan {
                let rel = e.id.strip_prefix(ID_PREFIX).unwrap();
                remove_beneath(b, root.path(), &Path::new(POOL).join(rel)).unwrap();
            }
            let again = staged(b, &mut p, &on(&new_hex), "w", "compile");
            assert_eq!((again.pick, again.borrow), (Pick::Stage, Borrow::Warm));
            assert_eq!(again.id, alive_id);
        })
        .unwrap();
    }

    #[test]
    fn two_jobs_never_hold_one_folder() {
        saman::entry(|b2| {
            let root = tempfile::tempdir().unwrap();
            let mut p = pool(b2, root.path(), 2);
            let a = lease(b2, &mut p, &key(Role::Author, None), "w1");
            let b = lease(b2, &mut p, &key(Role::Author, None), "w2");
            assert_ne!(a.n, b.n, "both jobs got folder o{}", a.n);
            assert_ne!(a.path, b.path);
        })
        .unwrap();
    }

    #[test]
    fn the_folder_that_built_this_worktree_comes_first_then_the_least_recently_used() {
        saman::entry(|b2| {
            let root = tempfile::tempdir().unwrap();
            let mut p = pool(b2, root.path(), 3);
            let k = key(Role::Author, None);
            let (src, tree) = source(b2, &[("a.rs", "1")]);
            let a = p
                .borrow(b2, &k, &target(), src.path(), "wa", &tree)
                .unwrap();
            let b = p
                .borrow(b2, &k, &target(), src.path(), "wb", &tree)
                .unwrap();
            let c = p
                .borrow(b2, &k, &target(), src.path(), "wc", &tree)
                .unwrap();
            let (an, bn, cn) = (a.n, b.n, c.n);
            // released in the order a, b, c: a is the least recently used
            p.release(b2, a, "wa", &tree).unwrap();
            p.release(b2, b, "wb", &tree).unwrap();
            p.release(b2, c, "wc", &tree).unwrap();
            let again = p
                .borrow(b2, &k, &target(), src.path(), "wb", &tree)
                .unwrap();
            assert_eq!(again.n, bn, "the folder that built wb comes first");
            p.release(b2, again, "wb", &tree).unwrap();
            // wb's folder is now the most recent; a worktree no folder built takes the least recently used
            let other = p
                .borrow(b2, &k, &target(), src.path(), "wx", &tree)
                .unwrap();
            assert_eq!(other.n, an, "then the least recently used");
            assert_ne!(other.n, cn);
        })
        .unwrap();
    }

    #[test]
    fn a_new_folder_is_made_only_when_every_one_is_held_and_never_past_the_max() {
        saman::entry(|b2| {
            let root = tempfile::tempdir().unwrap();
            let mut p = pool(b2, root.path(), 2);
            let k = key(Role::Author, None);
            let (src, tree) = source(b2, &[("a.rs", "1")]);
            let a = p
                .borrow(b2, &k, &target(), src.path(), "w1", &tree)
                .unwrap();
            let b = p
                .borrow(b2, &k, &target(), src.path(), "w2", &tree)
                .unwrap();
            assert_ne!(a.n, b.n);
            p.release(b2, a, "w1", &tree).unwrap();
            let c = p
                .borrow(b2, &k, &target(), src.path(), "w3", &tree)
                .unwrap();
            assert!(c.n <= 2, "o{} is past the max", c.n);
            let folders = eitri::fs::read_dir(b2, c.path.parent().unwrap().parent().unwrap())
                .unwrap()
                .flatten()
                .filter(|e| e.file_type().unwrap().is_dir())
                .count();
            assert_eq!(folders, 2, "a free folder was there: no third is made");
        })
        .unwrap();
    }

    #[test]
    fn all_held_the_job_waits_with_output_busy() {
        saman::entry(|b| {
            let root = tempfile::tempdir().unwrap();
            let mut p = pool(b, root.path(), 1);
            let k = key(Role::Author, None);
            let _held = lease(b, &mut p, &k, "w1");
            let (src, tree) = source(b, &[("a.rs", "1")]);
            match p.borrow(b, &k, &target(), src.path(), "w2", &tree) {
                Err(BorrowError::Busy(WaitReason::OutputBusy { output })) => {
                    assert_eq!(output, "target");
                }
                other => panic!("every folder is held: {other:?}"),
            }
        })
        .unwrap();
    }

    #[test]
    fn two_outputs_are_borrowed_all_or_none() {
        saman::entry(|b| {
            let root = tempfile::tempdir().unwrap();
            let mut p = pool(b, root.path(), 1);
            // another job holds the only `target` folder
            let _other = lease(b, &mut p, &named("target"), "w0");
            let (src, tree) = source(b, &[("a.rs", "1")]);
            // given out of name order: they are borrowed in name order, `deps` first, which succeeds
            let wants = vec![
                (named("target"), target()),
                (named("deps"), decl("deps", true, TrimDecl::default())),
            ];
            match p.borrow_all(b, &wants, src.path(), ("w1", "", ""), &tree) {
                Err(BorrowError::Busy(WaitReason::OutputBusy { output })) => {
                    assert_eq!(output, "target");
                }
                other => panic!("target is held: {other:?}"),
            }
            // `deps` was borrowed before `target` failed and must not stay held
            let again = p.borrow(
                b,
                &named("deps"),
                &decl("deps", true, TrimDecl::default()),
                src.path(),
                "w1",
                &tree,
            );
            assert!(again.is_ok(), "deps stayed held: {again:?}");
        })
        .unwrap();
    }

    // [D] pure (the switch proof run of 2026-12-12: a build script copied a vendored file, read-only, into `target`; the
    // container has no right to write over what it does not own the write bit of, so the run that built `target` again in
    // the same folder ended "Permission denied"). A folder lent again is writable by its owner, down to its files: the walk a released folder owes
    // (`Pool::settle_writable`) does it, and the lend itself walks nothing.
    #[test]
    fn a_folder_lent_again_is_writable_by_its_owner_down_to_its_files() {
        use std::os::unix::fs::PermissionsExt;
        saman::entry(|b| {
            let root = tempfile::tempdir().unwrap();
            let mut p = pool(b, root.path(), 1);
            let k = key(Role::Author, None);
            let (src, tree) = source(b, &[("a.rs", "1")]);
            let l = p.borrow(b, &k, &target(), src.path(), "w1", &tree).unwrap();
            let dir = l.path.join("debug/build/x/out");
            eitri::fs::create_dir_all(b, &dir).unwrap();
            let file = dir.join("stdlib-symbols.txt");
            eitri::fs::write(b, &file, "x").unwrap();
            eitri::fs::set_permissions(b, &file, std::fs::Permissions::from_mode(0o444)).unwrap();
            eitri::fs::set_permissions(b, &dir, std::fs::Permissions::from_mode(0o555)).unwrap();
            let id = l.id.clone();
            p.release(b, l, "w1", &tree).unwrap();
            p.owe_writable(b, &id).unwrap();
            p.settle_writable(b);
            let again = p.borrow(b, &k, &target(), src.path(), "w2", &tree).unwrap();
            let mode = |p: &Path| eitri::fs::metadata(b, p).unwrap().permissions().mode();
            assert_eq!(mode(&file) & 0o200, 0o200, "the file is read-only");
            assert_eq!(
                mode(&dir) & 0o700,
                0o700,
                "the folder is closed to its owner"
            );
            drop(again);
        })
        .unwrap();
    }

    // [D] (the probes of 2026-12-15: a folder seeded from a folder of the same tree, and run in another checkout of that
    // tree, built the 92 workspace crates again: cargo found each source newer than its output, the checkout having
    // written the unchanged file later) A folder keeps the times its sources had when it was built, and a borrow gives an
    // equal file those times back, whichever checkout wrote it and whether the folder is its own or a seeded copy. A
    // file that differs is touched, as before.
    #[test]
    fn an_equal_file_gets_back_the_time_the_folder_was_built_against_in_any_checkout() {
        saman::entry(|b| {
            let root = tempfile::tempdir().unwrap();
            let mut p = pool(b, root.path(), 4);
            p.plain_seed = true;
            let k = key(Role::Author, None);
            let (src, tree) = source(b, &[("a.rs", "1"), ("b.rs", "1")]);
            let l = p
                .borrow_all(
                    b,
                    &[(k.clone(), target())],
                    src.path(),
                    ("w", "compile", "objects"),
                    &tree,
                )
                .unwrap()
                .remove(0);
            write(b, &l.path, "debug/out", "built");
            p.release(b, l, "w", &tree).unwrap();
            // the same tree in a new checkout (a new slot instance): the files are equal and newer, and b.rs differs now
            let (src2, tree2) = source(b, &[("a.rs", "1"), ("b.rs", "2")]);
            for f in ["a.rs", "b.rs"] {
                set_times(&src2.path().join(f), 5000);
            }
            let own = p
                .borrow_all(
                    b,
                    &[(k.clone(), target())],
                    src2.path(),
                    ("w", "compile", "objects"),
                    &tree2,
                )
                .unwrap()
                .remove(0);
            assert_eq!(own.touched, 1, "b.rs differs");
            assert_eq!(
                mtime(b, &src2.path().join("a.rs")),
                1000,
                "the equal file has the time the folder was built against"
            );
            let b_time = mtime(b, &src2.path().join("b.rs"));
            assert!(b_time > 5000, "the differing file");
            p.release(b, own, "w", &tree2).unwrap();
            // a third checkout of the second tree, and a stage that starts a copy of the folder
            let (src3, tree3) = source(b, &[("a.rs", "1"), ("b.rs", "2")]);
            for f in ["a.rs", "b.rs"] {
                set_times(&src3.path().join(f), 9000);
            }
            let copy = p
                .borrow_all(
                    b,
                    &[(k.clone(), target())],
                    src3.path(),
                    ("w", "suite", "objects"),
                    &tree3,
                )
                .unwrap()
                .remove(0);
            assert_eq!(copy.pick, Pick::New);
            assert!(copy.seeded_from.is_some());
            assert_eq!(
                copy.touched, 0,
                "the copy knows the tree its files come from"
            );
            assert_eq!(
                mtime(b, &src3.path().join("a.rs")),
                1000,
                "a.rs: the time of the folder it was built against"
            );
            assert_eq!(
                mtime(b, &src3.path().join("b.rs")),
                b_time,
                "b.rs: the time the seed's own job gave it"
            );
        })
        .unwrap();
    }

    // [D] pure (F15): a job whose pooled output trusts mtimes reads its own clone of the source, never the shared slot: two
    // folders disagree about a file's time, and one source cannot have both
    #[test]
    fn a_pooled_mtime_output_needs_its_own_source() {
        let with = |mtime: bool, unpooled: bool| forseti::Derived {
            outputs: vec![decl("target", mtime, TrimDecl::default())],
            unpooled,
            ..Default::default()
        };
        assert!(needs_own_source(&with(true, false), JobTrust::Private));
        assert!(!needs_own_source(&with(false, false), JobTrust::Private));
        assert!(!needs_own_source(&with(true, true), JobTrust::Private));
        assert!(!needs_own_source(
            &forseti::Derived::default(),
            JobTrust::Private
        ));
    }

    #[test]
    fn a_differing_file_is_touched_and_the_others_keep_their_mtime() {
        saman::entry(|b| {
            let root = tempfile::tempdir().unwrap();
            let mut p = pool(b, root.path(), 1);
            let k = key(Role::Author, None);
            let (src, tree) = source(b, &[("a.rs", "1"), ("b.rs", "1")]);
            let l = p.borrow(b, &k, &target(), src.path(), "w1", &tree).unwrap();
            write(b, &l.path, "built", "object file");
            p.release(b, l, "w1", &tree).unwrap();
            // the next worktree: a.rs differs, c.rs is new, b.rs is as it was
            let (src2, tree2) = source(b, &[("a.rs", "2"), ("b.rs", "1"), ("c.rs", "1")]);
            let l = p
                .borrow(b, &k, &target(), src2.path(), "w2", &tree2)
                .unwrap();
            assert_eq!(l.touched, 2);
            assert!(
                mtime(b, &src2.path().join("a.rs")) > 1000,
                "the differing file"
            );
            assert!(mtime(b, &src2.path().join("c.rs")) > 1000, "the new file");
            assert_eq!(
                mtime(b, &src2.path().join("b.rs")),
                1000,
                "an equal file keeps its mtime"
            );
        })
        .unwrap();
    }

    #[test]
    fn no_mtime_preset_touches_nothing() {
        saman::entry(|b| {
            let root = tempfile::tempdir().unwrap();
            let mut p = pool(b, root.path(), 1);
            let k = key(Role::Author, None);
            let d = decl("target", false, TrimDecl::default());
            let (src, tree) = source(b, &[("a.rs", "1")]);
            let l = p.borrow(b, &k, &d, src.path(), "w1", &tree).unwrap();
            p.release(b, l, "w1", &tree).unwrap();
            let (src2, tree2) = source(b, &[("a.rs", "2")]);
            let l = p.borrow(b, &k, &d, src2.path(), "w2", &tree2).unwrap();
            assert_eq!(l.touched, 0);
            assert_eq!(mtime(b, &src2.path().join("a.rs")), 1000);
        })
        .unwrap();
    }

    #[test]
    fn no_manifest_but_files_touches_every_file() {
        saman::entry(|b| {
            let root = tempfile::tempdir().unwrap();
            let mut p = pool(b, root.path(), 1);
            let k = key(Role::Author, None);
            // a folder a crashed job left: files in it, no manifest
            let (src, tree) = source(b, &[("a.rs", "1"), ("b.rs", "1")]);
            let l = p.borrow(b, &k, &target(), src.path(), "w1", &tree).unwrap();
            assert_eq!(
                l.touched, 0,
                "a fresh folder has nothing to be stale against"
            );
            write(b, &l.path, "debug/x", "built");
            drop(l);
            let (src2, tree2) = source(b, &[("a.rs", "1"), ("b.rs", "1")]);
            let l = p
                .borrow(b, &k, &target(), src2.path(), "w2", &tree2)
                .unwrap();
            assert_eq!(l.touched, 2);
            assert!(mtime(b, &src2.path().join("b.rs")) > 1000);
        })
        .unwrap();
    }

    #[test]
    fn a_gate_job_never_borrows_an_author_folder() {
        saman::entry(|b| {
            let root = tempfile::tempdir().unwrap();
            let mut p = pool(b, root.path(), 2);
            let (src, tree) = source(b, &[("a.rs", "1")]);
            let a = p
                .borrow(
                    b,
                    &key(Role::Author, None),
                    &target(),
                    src.path(),
                    "w1",
                    &tree,
                )
                .unwrap();
            let author_path = a.path.clone();
            p.release(b, a, "w1", &tree).unwrap();
            let g = p
                .borrow(
                    b,
                    &key(Role::Gate, None),
                    &target(),
                    src.path(),
                    "w1",
                    &tree,
                )
                .unwrap();
            assert_ne!(g.path, author_path, "a gate took the author's folder");
        })
        .unwrap();
    }

    #[test]
    fn another_lock_hash_takes_another_folder() {
        saman::entry(|b| {
            let root = tempfile::tempdir().unwrap();
            let mut p = pool(b, root.path(), 2);
            let (src, tree) = source(b, &[("a.rs", "1")]);
            let a = p
                .borrow(
                    b,
                    &key(Role::Author, Some("lock-1")),
                    &target(),
                    src.path(),
                    "w1",
                    &tree,
                )
                .unwrap();
            let first = a.path.clone();
            p.release(b, a, "w1", &tree).unwrap();
            let same = p
                .borrow(
                    b,
                    &key(Role::Author, Some("lock-1")),
                    &target(),
                    src.path(),
                    "w2",
                    &tree,
                )
                .unwrap();
            assert_eq!(same.path, first, "the same lock files reuse the folder");
            p.release(b, same, "w2", &tree).unwrap();
            let other = p
                .borrow(
                    b,
                    &key(Role::Author, Some("lock-2")),
                    &target(),
                    src.path(),
                    "w3",
                    &tree,
                )
                .unwrap();
            assert_ne!(other.path, first, "other lock files take their own folder");
        })
        .unwrap();
    }

    /// A folder with a `deps` directory of one old file and one fresh one, released.
    fn aged_folder(
        b: &saman::Blocking,
        p: &mut Pool,
        t: &TrimDecl,
        now: u64,
    ) -> (PoolSlot, u32, PathBuf) {
        let k = key(Role::Author, None);
        let d = decl("target", true, t.clone());
        let (src, tree) = source(b, &[("a.rs", "1")]);
        let l = p.borrow(b, &k, &d, src.path(), "w1", &tree).unwrap();
        write(b, &l.path, "deps/old", "x");
        write(b, &l.path, "deps/new", "y");
        set_times(&l.path.join("deps/old"), (now - 30 * DAY) as i64);
        set_times(&l.path.join("deps/new"), now as i64);
        let (n, path) = (l.n, l.path.clone());
        p.release(b, l, "w1", &tree).unwrap();
        (k, n, path)
    }

    /// The policy of a dedicated 1000 GB disk.
    fn policy() -> forseti::disk::policy::DiskPolicy {
        forseti::disk::policy::resolve(
            1000 * GB,
            forseti::MachineRole::Dedicated,
            &Default::default(),
            Default::default(),
        )
        .0
    }

    // [D] tmpfs root (runner disk spec §5.1, §7): a pool folder is an `output` item like any other: below the stop floor
    // the plan names it once no job holds it (it was trimmed and never removed before)
    #[test]
    fn a_pool_folder_is_planned_by_value_like_any_item() {
        saman::entry(|b| {
            let root = tempfile::tempdir().unwrap();
            let mut p = pool(b, root.path(), 1);
            let now = epoch_s();
            let t = TrimDecl::default();
            let (_, _, path) = aged_folder(b, &mut p, &t, now);
            let mut reg = Register::open(b, root.path()).unwrap();
            reg.measure(b, std::time::Duration::from_secs(60));
            let item = reg
                .items()
                .into_iter()
                .find(|i| i.id.starts_with(ID_PREFIX))
                .expect("registered");
            assert_eq!(item.kind, ItemKind::Output);
            let pass = forseti::disk::plan::Pass {
                df: forseti::disk::plan::Df {
                    total: 1000 * GB,
                    avail: GB,
                },
                trash_pending: 0,
                idle: false,
                now: now + 400 * DAY,
            };
            let plan = crate::sync::guard::plan_pass(&reg, &policy(), &pass, &Default::default());
            assert!(
                plan.iter().any(|e| e.id == item.id),
                "below the stop floor the folder may go: {plan:?}"
            );
            assert!(eitri::fs::present(b, &path), "a plan moves nothing");
        })
        .unwrap();
    }

    // [D] tmpfs root (spec §5.1): the release records the job's cost per partition: a new or empty folder's job as
    // cold, a folder with earlier work in it as warm
    #[test]
    fn release_records_cold_and_warm() {
        saman::entry(|b| {
            let root = tempfile::tempdir().unwrap();
            let mut p = pool(b, root.path(), 1);
            let k = key(Role::Author, None);
            let (src, tree) = source(b, &[("a.rs", "1")]);
            let l = p.borrow(b, &k, &target(), src.path(), "w1", &tree).unwrap();
            assert_eq!(l.borrow, Borrow::Cold, "a new folder");
            write(b, &l.path, "deps/a", "built");
            p.release_with(b, l, "w1", &tree, Some(100.0)).unwrap();
            let l = p.borrow(b, &k, &target(), src.path(), "w1", &tree).unwrap();
            assert_eq!(l.borrow, Borrow::Warm, "its earlier work is there");
            p.release_with(b, l, "w1", &tree, Some(10.0)).unwrap();
            let part = "pool/p/private/author/tc1/target";
            let c = Register::open(b, root.path()).unwrap().partition(part);
            assert_eq!((c.cold, c.warm), (vec![100.0], vec![10.0]));
            // a release with no cost measured records nothing
            let l = p.borrow(b, &k, &target(), src.path(), "w1", &tree).unwrap();
            p.release(b, l, "w1", &tree).unwrap();
            let c = Register::open(b, root.path()).unwrap().partition(part);
            assert_eq!((c.cold.len(), c.warm.len()), (1, 1));
        })
        .unwrap();
    }

    // [D] A stage at its `max` folders waits while a copy reads its one folder (a job that writes may not take it).
    #[test]
    fn a_stage_waits_while_a_copy_reads_its_only_folder() {
        saman::entry(|b| {
            let root = tempfile::tempdir().unwrap();
            let mut p = pool(b, root.path(), 1);
            p.plain_seed = true;
            let k = key(Role::Author, None);
            let build = staged(b, &mut p, &k, "w", "compile");
            done(b, &mut p, build, "w");
            assert!(!p.busy(b, &k, "compile", "objects"), "its folder is free");
            let (_src, tree) = source(b, &[("a.rs", "1")]);
            // a stage with room reads it: one more folder of the share, and its own folder is not free for a writer
            let copy = pick_of((b, &p, &k), "suite", &tree);
            assert!(
                p.busy(b, &k, "compile", "objects"),
                "a copy reads its folder"
            );
            drop(copy);
            assert!(!p.busy(b, &k, "compile", "objects"), "no copy reads it");
        })
        .unwrap();
    }

    /// A rule that removes the units under `debug/deps` and `debug/.fingerprint` that the list `used-units` does not name.
    pub(super) fn pruning() -> TrimDecl {
        TrimDecl {
            prune: Some(forseti::PruneDecl {
                used: "used-units".into(),
                key: "-[0-9a-f]{16}".into(),
                dirs: vec!["debug/deps".into(), "debug/.fingerprint".into()],
            }),
        }
    }

    /// A folder for a job of worktree WT under the rule [`pruning`], with the files a build of two units leaves: one the
    /// next job still uses (`b`s) and one it does not (`a`s), a file with no unit key, and a folder the rule does not name.
    /// A prune of L's folder as the release does it: the folder is free in the register first (a prune is a change of a
    /// free folder), once.
    fn prune(b: &saman::Blocking, p: &mut Pool, l: &Lease) -> villa::Result<u64> {
        let mut reg = Register::open(b, &p.root)?;
        if reg
            .folder(&l.id)
            .is_some_and(|f| f.phase == forseti::disk::folder::Phase::Lent)
        {
            reg.folder_event(b, &l.id, None, |_| Event::Unfinished {
                worktree: "w1".into(),
            })?;
        }
        p.prune_unused(b, l)
    }

    fn built_two_units(
        b: &saman::Blocking,
        p: &mut Pool,
        wt: &str,
    ) -> (Lease, Vec<(String, String)>, tempfile::TempDir) {
        let (src, tree) = source(b, &[("a.rs", "1")]);
        let d = decl("target", true, pruning());
        let l = p
            .borrow(b, &key(Role::Author, None), &d, src.path(), wt, &tree)
            .unwrap();
        let big = "x".repeat(8192);
        write(b, &l.path, "debug/deps/libold-aaaaaaaaaaaaaaaa.rlib", &big);
        write(b, &l.path, "debug/deps/libnew-bbbbbbbbbbbbbbbb.rlib", &big);
        write(b, &l.path, "debug/deps/libnew-bbbbbbbbbbbbbbbb.d", "d");
        write(b, &l.path, "debug/deps/libplain.so", &big);
        write(
            b,
            &l.path,
            "debug/.fingerprint/old-aaaaaaaaaaaaaaaa/lib",
            &big,
        );
        write(
            b,
            &l.path,
            "debug/.fingerprint/new-bbbbbbbbbbbbbbbb/lib",
            "f",
        );
        write(b, &l.path, "debug/build/old-aaaaaaaaaaaaaaaa/out", &big);
        (l, tree, src)
    }

    // [D] (the user, 2026-12-14: "also do the unused units removal in this batch") A job that passed and wrote the list of
    // the units it used leaves in its folder those units only: every other entry with a unit key under the rule's folders
    // goes, with the bytes counted; an entry with no key, and a folder the rule does not name, stay.
    #[test]
    fn a_pass_removes_the_units_the_job_did_not_use_and_counts_the_bytes() {
        saman::entry(|b| {
            let root = tempfile::tempdir().unwrap();
            let mut p = pool(b, root.path(), 1);
            let (l, _, _src) = built_two_units(b, &mut p, "w1");
            write(b, &l.path, "used-units", "-bbbbbbbbbbbbbbbb\n");
            let freed = prune(b, &mut p, &l).unwrap();
            let at = |rel: &str| eitri::fs::present(b, l.path.join(rel));
            assert!(
                !at("debug/deps/libold-aaaaaaaaaaaaaaaa.rlib"),
                "an unused unit goes"
            );
            assert!(
                !at("debug/.fingerprint/old-aaaaaaaaaaaaaaaa"),
                "its fingerprint folder goes"
            );
            assert!(
                at("debug/deps/libnew-bbbbbbbbbbbbbbbb.rlib"),
                "a used unit stays"
            );
            assert!(at("debug/deps/libnew-bbbbbbbbbbbbbbbb.d"));
            assert!(at("debug/.fingerprint/new-bbbbbbbbbbbbbbbb/lib"));
            assert!(at("debug/deps/libplain.so"), "no unit key: it stays");
            assert!(
                at("debug/build/old-aaaaaaaaaaaaaaaa/out"),
                "a folder the rule does not name stays"
            );
            assert!(!at("used-units"), "the list is spent");
            assert!(freed >= 16384, "the bytes of both removed entries: {freed}");
            assert!(freed < 4 * 16384, "no more than they: {freed}");
        })
        .unwrap();
    }

    // [D] (cache audit A2: cargo 1.100's per-unit layout, `debug/build/<package>/<hash>/`, has no `-hash` in any folder
    // name, so the rule never matched and prune never removed a unit) a unit folder named by its bare hash under a package
    // folder goes when the list does not name it, and a used one stays with its package folder
    #[test]
    fn a_pass_removes_the_unused_units_of_the_per_unit_build_layout() {
        saman::entry(|b| {
            let root = tempfile::tempdir().unwrap();
            let mut p = pool(b, root.path(), 1);
            let (src, tree) = source(b, &[("a.rs", "1")]);
            let mut rule = pruning();
            rule.prune.as_mut().unwrap().dirs = vec!["debug/build".into()];
            let l = p
                .borrow(
                    b,
                    &key(Role::Author, None),
                    &decl("target", true, rule),
                    src.path(),
                    "w1",
                    &tree,
                )
                .unwrap();
            let big = "x".repeat(8192);
            write(b, &l.path, "debug/build/pkg/aaaaaaaaaaaaaaaa/out/o", &big);
            write(b, &l.path, "debug/build/pkg/bbbbbbbbbbbbbbbb/out/o", "f");
            write(b, &l.path, "used-units", "-bbbbbbbbbbbbbbbb\n");
            let freed = prune(b, &mut p, &l).unwrap();
            let at = |rel: &str| eitri::fs::present(b, l.path.join(rel));
            assert!(
                !at("debug/build/pkg/aaaaaaaaaaaaaaaa"),
                "an unused unit goes"
            );
            assert!(
                at("debug/build/pkg/bbbbbbbbbbbbbbbb/out/o"),
                "a used one stays"
            );
            assert!(freed >= 8192, "its bytes are counted: {freed}");
            drop(src);
        })
        .unwrap();
    }

    // [D] A job that wrote no list (nextest, a failed build) removes nothing, and neither does an empty one: a unit is
    // never taken on a guess.
    #[test]
    fn no_list_or_an_empty_one_removes_nothing() {
        saman::entry(|b| {
            let root = tempfile::tempdir().unwrap();
            let mut p = pool(b, root.path(), 1);
            let (l, _, _src) = built_two_units(b, &mut p, "w1");
            assert_eq!(prune(b, &mut p, &l).unwrap(), 0);
            write(b, &l.path, "used-units", "\n");
            assert_eq!(prune(b, &mut p, &l).unwrap(), 0);
            assert!(eitri::fs::present(
                b,
                l.path.join("debug/deps/libold-aaaaaaaaaaaaaaaa.rlib")
            ));
            assert!(
                !eitri::fs::present(b, l.path.join("used-units")),
                "an empty list is spent too"
            );
        })
        .unwrap();
    }

    // [D] A list that an earlier job left (it failed before its end) is no word of the next job: the borrow deletes it.
    #[test]
    fn a_borrow_deletes_the_list_an_earlier_job_left() {
        saman::entry(|b| {
            let root = tempfile::tempdir().unwrap();
            let mut p = pool(b, root.path(), 1);
            let (l, _, _src) = built_two_units(b, &mut p, "w1");
            write(b, &l.path, "used-units", "-bbbbbbbbbbbbbbbb\n");
            p.release_unfinished(b, l, "w1").unwrap();
            let (l, _, _src) = {
                let (src, tree) = source(b, &[("a.rs", "1")]);
                let d = decl("target", true, pruning());
                let l = p
                    .borrow(b, &key(Role::Author, None), &d, src.path(), "w1", &tree)
                    .unwrap();
                (l, tree, src)
            };
            assert!(
                !eitri::fs::present(b, l.path.join("used-units")),
                "the new job starts with no list"
            );
            assert_eq!(prune(b, &mut p, &l).unwrap(), 0);
            assert!(eitri::fs::present(
                b,
                l.path.join("debug/deps/libold-aaaaaaaaaaaaaaaa.rlib")
            ));
        })
        .unwrap();
    }

    // [D] A folder that a job still holds is never pruned (its list stays for the pass that can); the next pass, with the
    // hold gone, removes the units.
    #[test]
    fn a_folder_another_job_holds_is_not_pruned() {
        saman::entry(|b| {
            let root = tempfile::tempdir().unwrap();
            let mut p = pool(b, root.path(), 1);
            let (l, _, _src) = built_two_units(b, &mut p, "w1");
            write(b, &l.path, "used-units", "-bbbbbbbbbbbbbbbb\n");
            let other = eitri::open_lock(b, std::path::Path::new(&l.hold_path()), 0o600).unwrap();
            flock(&other, FlockOperation::LockShared).unwrap();
            assert_eq!(prune(b, &mut p, &l).unwrap(), 0);
            assert!(eitri::fs::present(
                b,
                l.path.join("debug/deps/libold-aaaaaaaaaaaaaaaa.rlib")
            ));
            drop(other);
            assert!(prune(b, &mut p, &l).unwrap() > 0);
            assert!(!eitri::fs::present(
                b,
                l.path.join("debug/deps/libold-aaaaaaaaaaaaaaaa.rlib")
            ));
        })
        .unwrap();
    }

    // [D] The bytes a pass freed are in the attempt's lend fact, on the folder of the output they came from, and nowhere else.
    #[test]
    fn the_bytes_freed_go_into_the_lend_fact_of_their_output() {
        let folder = |o: &str| LentFolder {
            output: o.into(),
            folder: "o1".into(),
            warm: true,
            pick: Pick::Stage,
            seeded_from: None,
            layered_over: None,
        };
        let mut lend = serde_json::to_value(Lend::Lent {
            folders: vec![folder("target"), folder("doc")],
        })
        .unwrap();
        note_pruned(&mut lend, &[("target".into(), 123)]);
        assert_eq!(lend["folders"][0]["pruned_bytes"], 123);
        assert!(lend["folders"][1].get("pruned_bytes").is_none());
        // a fact that lent nothing stays as it is
        let mut none = serde_json::to_value(Lend::Private {
            reason: Private::PoolOpen,
        })
        .unwrap();
        let before = none.clone();
        note_pruned(&mut none, &[("target".into(), 5)]);
        assert_eq!(none, before);
    }

    #[test]
    fn a_legacy_slot_target_is_registered_idle() {
        saman::entry(|b| {
            let root = tempfile::tempdir().unwrap();
            write(b, root.path(), "slots-target/abc-0/f", "built");
            let mut reg = Register::open(b, root.path()).unwrap();
            let now = epoch_s();
            let ids = register_legacy_targets(b, &mut reg, now).unwrap();
            assert_eq!(ids, ["build:abc-0"]);
            let (item, rel) = reg.get("build:abc-0").expect("registered");
            assert_eq!(item.kind, ItemKind::BuildDir);
            assert_eq!(rel, Path::new("slots-target/abc-0"));
            let none = BTreeSet::new();
            assert_eq!(
                state_of(&item, now, &none, &none, &DiskRules::standard()),
                ItemState::Evictable,
                "idle: evictable at once"
            );
            // a second call adds nothing
            assert!(
                register_legacy_targets(b, &mut reg, now)
                    .unwrap()
                    .is_empty()
            );
        })
        .unwrap();
    }

    #[test]
    fn a_partition_is_busy_only_when_every_folder_is_held_and_no_new_one_may_be_made() {
        saman::entry(|b2| {
            let root = tempfile::tempdir().unwrap();
            let mut p = pool(b2, root.path(), 2);
            let k = key(Role::Author, None);
            assert!(
                !p.busy(b2, &k, "", ""),
                "nothing made yet: a new folder may be"
            );
            let a = lease(b2, &mut p, &k, "w1");
            assert!(!p.busy(b2, &k, "", ""), "one of two held");
            let b = lease(b2, &mut p, &k, "w2");
            assert!(p.busy(b2, &k, "", ""), "both held, none may be added");
            drop(a);
            assert!(!p.busy(b2, &k, "", ""), "one is free again");
            drop(b);
        })
        .unwrap();
    }

    #[test]
    fn the_lock_hash_follows_the_lock_files_blobs_only() {
        let t1 = vec![
            ("Cargo.lock".to_string(), "b1".to_string()),
            ("a.rs".to_string(), "x".to_string()),
        ];
        let t2 = vec![
            ("Cargo.lock".to_string(), "b1".to_string()),
            ("a.rs".to_string(), "y".to_string()),
        ];
        let t3 = vec![
            ("Cargo.lock".to_string(), "b2".to_string()),
            ("a.rs".to_string(), "x".to_string()),
        ];
        let files = vec!["Cargo.lock".to_string()];
        assert_eq!(
            lock_hash(&files, &t1),
            lock_hash(&files, &t2),
            "other files do not count"
        );
        assert_ne!(
            lock_hash(&files, &t1),
            lock_hash(&files, &t3),
            "a changed lock file does"
        );
    }

    #[test]
    fn a_stage_that_opts_out_or_holds_keys_is_not_pooled() {
        let mut d = forseti::Derived {
            outputs: vec![target()],
            ..Default::default()
        };
        assert!(pooled(&d, JobTrust::Private));
        d.unpooled = true;
        assert!(!pooled(&d, JobTrust::Private), "outputs-pool = false");
        d.unpooled = false;
        assert!(
            !pooled(&d, JobTrust::PrivateKeys),
            "a keyed job's outputs are fresh"
        );
        d.outputs.clear();
        assert!(
            !pooled(&d, JobTrust::Private),
            "no declared output, nothing to pool"
        );
    }

    /// [D] A stage with a network (an entry with `hosts`) leases no pooled output: what it writes is its attempt's own,
    /// and nothing of a networked run is kept for another job.
    #[test]
    fn a_networked_stage_leases_no_pooled_output() {
        let mut d = forseti::Derived {
            outputs: vec![target()],
            ..Default::default()
        };
        assert!(pooled(&d, JobTrust::Private));
        d.hosts = vec!["crates.io:443".into()];
        assert!(!pooled(&d, JobTrust::Private));
        assert!(!pooled(&d, JobTrust::Public));
    }
}
