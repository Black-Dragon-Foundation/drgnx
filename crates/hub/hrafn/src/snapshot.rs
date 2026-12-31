//! The snapshot owner (one-engine design §3 Layer 0, §3a.5, §5): the one writer of the corpus, and the published
//! snapshot every mode reads.
//!
//! - **What it owns.** The tables that say which bytes each view holds and what was parsed of them: `file`, `tree`,
//!   `chunk` (with `chunk_fts`), `symbol` (with `symbol_fts`), `ref` and `path_key`, and the index's meta keys. No other
//!   module writes them (a test reads the crate's sources for any statement that does). Tier 1's own rows (`dirty`,
//!   the pass's state) are `state.rs`'s; a batch that changes both carries tier 1's as [`Change`]s too, so they commit
//!   in the same transaction.
//! - **One writer.** [`CodeStore::apply`] takes a batch of typed [`Change`]s and makes them in one transaction, all or
//!   none: a row whose content is neither stored nor given refuses the whole batch ([`Applied::NeedsContent`]), and
//!   nothing is written. A batch that changes what a view holds moves the epoch, in the same transaction (`meta`
//!   `epoch`), so a restart reads it back from the store.
//! - **Invariants the writer keeps.** A base row's change moves every tree that is not seeding first (H16 overlay design
//!   §5.1 item 4: a tree's view never moves with the base), and a pair's chunks, symbols and references go when the last
//!   row naming it goes (the reference sweep).
//! - **The snapshot.** [`CodeStore::snapshot`] is the published value of a view at the epoch: path → file entry, so
//!   every mode that takes it sees the same bytes. The base view's value is **write-through** (speed design §2.3): the
//!   writer derives the next value from the batch's own changes and publishes it right after the commit, in the same
//!   store-thread job (`published.rs`), so it is never read back from the rows. A worktree's view is read from the rows
//!   and kept by its epoch (a version key: a write makes it a miss, never a stale answer).
//! - **The index's writes** are in `snapshot/ngram.rs`: they run in the same transaction as the rows they follow.

mod ngram;
mod tier1;
mod unread;

use crate::door::DoorKind;
use crate::index::{META_BUILT_FROM, META_CHUNKER, META_LANGS, META_PARSE, META_REFUSED};
use crate::ngram::merge::MergeStep;
use crate::published::Effects;
use crate::reads::Shared;
use crate::schema::encode_symbol;
use crate::state::{Cause, FailKind, Pass, SkipReason};
use crate::store::{ChunkIn, CodeStore, FileRow, KeyKind, RefIn, StoreError, SymbolIn, path_key};
use crate::tree::{SeedWhy, TreeId, TreeStage, View};
use crate::unread::Unread;
use rusqlite::{Connection, OptionalExtension, params};
use std::collections::HashSet;
use std::sync::{Arc, Mutex};

pub use crate::published::{Entry, Fold, Snapshot, Stat};
pub(crate) use ngram::{drop_building, tier};
pub use tier1::{revive_keys, skip_key};

/// The base's files whose parse is owed. Each question reads them.
pub const OWED_PATHS_SQL: &str = "select path from file where tree = 0 and owed = 1 order by path";

/// The meta row of the epoch.
const META_EPOCH: &str = "epoch";
/// The meta row of the store's instance (a UUID, made by the schema and again by a reset).
const META_INSTANCE: &str = "instance";

/// One file's parsed content: its chunks (with their FTS columns), symbols and references.
#[derive(Clone, Debug, Default)]
pub struct Content {
    pub chunks: Vec<ChunkIn>,
    pub symbols: Vec<SymbolIn>,
    pub refs: Vec<RefIn>,
    /// What the n-gram index keeps of the file's bytes ([`crate::ngram::build_all`]); none: the blob is not indexed, and
    /// the exact scan reads it whatever it asks.
    pub grams: Option<crate::ngram::Grams>,
}

/// One write to the corpus. The writer applies a batch's changes in order, in one transaction.
#[derive(Clone, Debug)]
pub enum Change {
    /// VIEW's row of a file. With CONTENT, the pair's chunks are written unless the pair has them already (FORCE writes
    /// them over: a chunker change, an embed flag that moved). Without, the pair's content must be stored already (a
    /// tombstone has none), or the batch is refused. A base row moves every tree first. EDIT_AT sets the row's edit
    /// stamp (`Some(None)` clears it); none leaves it.
    Put {
        view: View,
        row: FileRow,
        content: Option<Content>,
        force: bool,
        edit_at: Option<Option<i64>>,
    },
    /// VIEW's row of PATH goes (a base row moves every tree first); its pair is swept when no other row names it.
    Remove { view: View, path: String },
    /// TREE's row of PATH goes because the tree equals the base there, as the base held BLOB (none: no row, or a
    /// tombstone) when the diff read it. A base that moved the path since refuses the batch (it comes back in the missed
    /// paths): the tree's row is its old one, and the diff is made again against the base as it is.
    Equal {
        tree: TreeId,
        path: String,
        blob: Option<String>,
    },
    /// The worktree KEY registered at ROOT (or found, its root, git dir and door updated); a new tree is seeding. It is a use
    /// of the tree at AT (strictly after every earlier use): a new tree never stands there as one that nobody used.
    TreeOpen {
        key: String,
        root: String,
        git_dir: String,
        door: DoorKind,
        at: i64,
    },
    /// The tree's rows are being made from the start, for WHY.
    TreeSeeding { tree: TreeId, why: SeedWhy },
    /// A seed or re-diff ended: the tree is seeded, at HEAD (on BRANCH) with its index at INDEX_STAT (the view stamp, read
    /// before the diff began), diffed against the base's SEEDED_FROM.
    TreeSeeded {
        tree: TreeId,
        head: Option<String>,
        branch: Option<String>,
        seeded_from: Option<String>,
        index_stat: Option<String>,
    },
    /// The tree's rows and registry row go, when its last use is still LAST_USED: who chose it judged that use, and a tree
    /// that was used since is refused.
    TreeDrop { tree: TreeId, last_used: i64 },
    /// Every worktree's rows go (the base was rebuilt): each tree seeds again.
    ClearTrees,
    /// Every row and its content go, and the index's own meta keys: the next pass builds everything again.
    Reset,
    /// A meta row.
    Meta { key: String, value: String },
    /// The `path_key` rows of these base paths (and their directories) made what the base's rows call for; none: all.
    PathKeys(Option<Vec<String>>),
    /// Tier 1's: PATH is dirty for CAUSE since AT.
    Dirty { path: String, cause: Cause, at: i64 },
    /// Tier 1's: PASS failed, of KIND, and the error said DETAIL.
    PassFailed {
        pass: Pass,
        kind: FailKind,
        detail: String,
    },
    /// Tier 1's: a pass that has its listing begins to write.
    BeginPass(Pass),
    /// Tier 1's: a pass ended.
    EndPass(Pass),
    /// No row: the epoch alone moves, so a follower of the store hears of what its rows do not hold ([`CodeStore::tell`]).
    Told,
    /// A worktree's saves of PATHS, re-checked into TREE's rows, are an edit at AT.
    EditStamp {
        tree: TreeId,
        paths: Vec<String>,
        at: i64,
    },
    /// One step of the index's merge (`ngram/merge.rs`): at most CHUNK grams of each input copied. The index never
    /// changes what a scan answers, so no epoch moves.
    Merge { chunk: usize, fresh: usize },
    /// The base rows the next changes of the batch write are a pass's, which listed the tree when the watcher's
    /// sequence was MARK: a row whose save is newer (`file.seq` above MARK) is left as the save wrote it.
    Guard { mark: u64 },
    /// The base row of PATH, when it is at BLOB, was read at AT (nanoseconds) with the status STAT: a scan trusts the
    /// bytes whose status is it (git's racy-clean rule; the caller checked the window).
    Stat {
        path: String,
        blob: String,
        stat: Stat,
        at: i64,
    },
    /// A save of PATH (speed design §2.6): VIEW's row written from the bytes the saver read (a blob, a status, the
    /// grams), its parse owed, in one small segment, unless the row already holds a save at or after SEQ (the watcher's
    /// sequence, which only grows).
    Saved {
        view: View,
        row: FileRow,
        grams: Option<crate::ngram::Grams>,
        stat: Option<(Stat, i64)>,
        seq: u64,
        /// The save's time, in milliseconds on the owner's clock: its dirty row settles by it.
        at: i64,
    },
    /// PATH is gone from VIEW (a save found it deleted), unless the row holds a save at or after SEQ.
    Gone { view: View, path: String, seq: u64 },
    /// What a read of VIEW's files up to MARK (the watcher's sequence when it began) says of those that cannot be read
    /// (`unread.rs`): FOUND cannot, seen at AT, and no other path of SCOPE (none: of the view) is in that state any more.
    /// What a save after MARK says of a path stands.
    Unreads {
        view: View,
        scope: Option<Vec<String>>,
        found: Vec<(String, Unread)>,
        at: i64,
        mark: u64,
    },
    /// Tier 1's: a pass over everything is due for CAUSE since AT.
    Due { cause: Cause, at: i64 },
    /// Tier 1's: KEY of KIND is skipped for the fingerprint FP (hex) for REASON at NOW (milliseconds).
    SkipKey {
        fp: String,
        kind: KeyKind,
        key: [u8; 32],
        reason: SkipReason,
        now: i64,
    },
    /// Tier 1's: the skips of FP (hex) whose retry has come by NOW are lifted.
    ReviveKeys { fp: String, now: i64 },
}

/// What one change gave.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    Done,
    /// A `Saved` or `Gone` the row's own save (or a pass's guard) outranks, or a `TreeDrop` of a tree used since: nothing
    /// written.
    Refused,
    /// A `Merge`'s step.
    Merge(MergeStep),
    /// A `TreeOpen`'s id.
    Tree(TreeId),
    /// A `Put`'s chunk ids of the pair, in order (none for a tombstone).
    Chunks(Vec<i64>),
    /// A `ReviveKeys`'s count of skips lifted.
    Revived(u32),
}

/// What a batch did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Applied {
    /// Written, one outcome per change, at EPOCH (the batch's own when it moved it).
    Published { epoch: u64, outcomes: Vec<Outcome> },
    /// Nothing was written: these paths' rows were given without content and their pairs have none stored (swept since
    /// they were looked up). The caller chunks them and applies the batch again.
    NeedsContent(Vec<String>),
}

impl Applied {
    /// The outcomes of a published batch; a refused one is an error here (for batches that give all their content).
    pub fn outcomes(self) -> Result<Vec<Outcome>, StoreError> {
        match self {
            Applied::Published { outcomes, .. } => Ok(outcomes),
            Applied::NeedsContent(p) => Err(StoreError::Io(std::io::Error::other(format!(
                "rows without content: {p:?}"
            )))),
        }
    }
}

/// What a planned read of the index gave (speed design §2.1, §2.5): the snapshot, the candidates of the need at the
/// snapshot's epoch, and the lists the plan read.
#[derive(Clone, Debug)]
pub struct Narrowed {
    pub snap: Arc<Snapshot>,
    pub narrow: Option<crate::ngram::Candidates>,
    pub reads: Vec<PlanRead>,
}

/// One list the plan decoded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlanRead {
    /// The blobs that hold this gram.
    Gram(crate::ngram::Gram),
    /// The blobs that hold a code point a folded match may reach through another byte.
    Wild,
}

/// The store thread's one writer: the connection's transactions. Its methods are private to this module and its children
/// (`ngram`, `tier1`), so nothing else in the crate can write a row; the store holds it as a field.
#[derive(Clone)]
pub(crate) struct Writer(urdr::Handle, urdr::Handle);

impl Writer {
    /// The writer on HANDLE: its requests on the interactive lane, and the same thread's background lane (what a pass
    /// writes yields to what a user waits for, [`lane_of`]).
    pub(crate) fn new(handle: urdr::Handle) -> Writer {
        let background = handle.background();
        Writer(handle, background)
    }

    /// F in a transaction on the store thread, on LANE, then THEN once it ended (see [`urdr::Handle::write_then`]).
    #[track_caller]
    fn write_then<R: Send + 'static>(
        &self,
        lane: urdr::Lane,
        f: impl FnOnce(&Connection) -> urdr::Result<R> + Send + 'static,
        then: impl FnOnce(Option<&R>) + Send + 'static,
    ) -> impl std::future::Future<Output = urdr::Result<R>> + Send {
        match lane {
            urdr::Lane::Interactive => self.0.write_then(f, then),
            urdr::Lane::Background => self.1.write_then(f, then),
        }
    }

    /// F on the store thread outside a transaction (`VACUUM`, a connection's pragma).
    #[track_caller]
    fn outside<R: Send + 'static>(
        &self,
        f: impl FnOnce(&Connection) -> urdr::Result<R> + Send + 'static,
    ) -> impl std::future::Future<Output = urdr::Result<R>> + Send {
        self.0.read(f)
    }
}

/// A write in flight: readers who find a commit not published yet wait for it while this is held.
struct Writing(Arc<Shared>);

impl Writing {
    fn begin(shared: &Arc<Shared>) -> Writing {
        shared.published.begin_write();
        Writing(Arc::clone(shared))
    }
}

impl Drop for Writing {
    fn drop(&mut self) {
        self.0.published.end_write();
    }
}

/// F on the blocking pool (a read of the pool's connections is blocking).
async fn blocking<R: Send + 'static>(
    f: impl FnOnce() -> urdr::Result<R> + Send + 'static,
) -> Result<R, StoreError> {
    match saman::spawn_blocking("hrafn-read", move |_| f()).await {
        Ok(r) => Ok(r?),
        Err(e) => Err(StoreError::Io(std::io::Error::other(e.to_string()))),
    }
}

/// The change of the snapshot just published: the epoch it is at, under INSTANCE. After the commit, never waiting for a
/// subscriber; a reader reads the snapshot at that epoch or later.
impl CodeStore {
    fn transition(bus: &straumr::Bus, store: &straumr::StoreId, instance: &str, epoch: u64) {
        bus.publish(straumr::Change::new(
            store.clone(),
            instance.to_string(),
            epoch,
            None,
            straumr::Delta::Snapshot,
        ));
    }
}

impl CodeStore {
    /// The one writer: CHANGES made in one transaction, all or none (see the module doc). The base view's next snapshot is
    /// published in the same store-thread job, after the commit.
    pub async fn apply(&self, changes: Vec<Change>) -> Result<Applied, StoreError> {
        let shared = self.shared();
        let _writing = Writing::begin(&shared);
        let bus = self.bus.get().cloned();
        // the instance the batch committed under (a reset makes a new one), read in its own transaction
        let instance = Arc::new(Mutex::new(String::new()));
        let seen = Arc::clone(&instance);
        let lane = lane_of(&changes);
        let (applied, _) = self
            .writer
            .write_then(
                lane,
                move |c| {
                    let done = apply_in(c, &changes)?;
                    *saman::lock(&seen) = urdr::meta(c, META_INSTANCE)?.unwrap_or_default();
                    Ok(done)
                },
                move |done| {
                    if let Some((Applied::Published { epoch, .. }, fx)) = done {
                        shared.published.publish(*epoch, fx);
                        if let Some((bus, store)) = &bus {
                            CodeStore::transition(bus, store, &saman::lock(&instance), *epoch);
                        }
                    }
                },
            )
            .await?;
        Ok(applied)
    }

    /// One change of this store that moves no file: what an answer said of its pass is no longer so, and a follower that
    /// waits for the next change asks again.
    pub async fn tell(&self) -> Result<(), StoreError> {
        self.apply(vec![Change::Told]).await?.outcomes()?;
        Ok(())
    }

    /// `VACUUM` (outside a transaction). Chunk ids are `INTEGER PRIMARY KEY` rowids, so they survive, and so does the
    /// FTS rowid link.
    pub async fn vacuum(&self) -> Result<(), StoreError> {
        Ok(self
            .writer
            .outside(|c| {
                c.execute_batch("vacuum")?;
                Ok(())
            })
            .await?)
    }

    /// Tier 1's pass raises the page cache of the store thread's connection to KIB for its length (a pass reads and
    /// writes a whole tree): what it was, for [`CodeStore::pass_cache_end`]. It tunes the writer's connection, so it is
    /// the writer's, not a read.
    pub(crate) async fn pass_cache(&self, kib: u32) -> Result<i64, StoreError> {
        Ok(self
            .writer
            .outside(move |c| {
                let v = c.query_row("pragma cache_size", [], |r| r.get(0))?;
                c.pragma_update(None, "cache_size", -i64::from(kib))?;
                Ok(v)
            })
            .await?)
    }

    /// The page cache back to BEFORE (what [`CodeStore::pass_cache`] returned), and the memory it held given back.
    pub(crate) async fn pass_cache_end(&self, before: i64) -> Result<(), StoreError> {
        Ok(self
            .writer
            .outside(move |c| {
                c.pragma_update(None, "cache_size", before)?;
                c.execute_batch("pragma shrink_memory")?;
                Ok(())
            })
            .await?)
    }

    /// VIEW's snapshot ([`CodeStore::snapshot`]) and, in the same read of the store, the indexed blobs that can hold a
    /// match of NEED, for [`crate::exact::scan_with`]. One read, so every file the
    /// snapshot calls indexed is in the index the candidates come from. No candidates: the index does not narrow this
    /// query (NEED asks for nothing the grams can say, or too many blobs qualify), and the scan reads every file.
    pub async fn snapshot_narrowed(
        &self,
        view: View,
        need: crate::ngram::Need,
    ) -> Result<(Arc<Snapshot>, Option<crate::ngram::Candidates>), StoreError> {
        let n = self.snapshot_planned(view, need).await?;
        Ok((n.snap, n.narrow))
    }

    /// [`snapshot_narrowed`](Self::snapshot_narrowed) with the lists the plan read. The read runs on a read-only
    /// connection of the store's read lane: it needs the store thread for nothing, so a long
    /// write does not hold a query.
    pub async fn snapshot_planned(
        &self,
        view: View,
        need: crate::ngram::Need,
    ) -> Result<Narrowed, StoreError> {
        Ok(self.shared().planned(view, need).await?)
    }

    /// How many times a view's snapshot was built by reading every file row (at open, and for a view the owner does not
    /// write through).
    pub fn snapshot_reads(&self) -> u64 {
        self.shared().snapshot_reads()
    }

    /// A seam for rows: F runs in each planned read after its transaction began and before it looks for its snapshot.
    pub fn on_read_begin(&self, f: impl Fn() + Send + Sync + 'static) {
        self.shared().set_hook(Some(Arc::new(f)));
    }

    /// Fold VIEW's delta into a new base, computed now; none when the delta is under the fold's threshold (the base
    /// view's only: a worktree's snapshot has no delta).
    pub async fn fold_begin(&self, view: View) -> Result<Option<Fold>, StoreError> {
        if view != View::Base {
            return Ok(None);
        }
        let shared = self.shared();
        let snap = shared.published.current();
        let due = snap.delta_len() >= shared.fold_min().max(snap.len() / 100);
        if !due {
            return Ok(None);
        }
        blocking(move || Ok(Some(snap.fold()))).await
    }

    /// Swap FOLD's base in, keeping the delta entries written after it was computed. The epoch does not move.
    pub async fn fold_swap(&self, fold: Fold) -> Result<(), StoreError> {
        self.shared().published.swap(&fold);
        Ok(())
    }

    /// The delta size from which a fold is due (default: 1,024 paths or 1% of the base, whichever is more).
    pub fn set_fold_min(&self, n: usize) {
        self.shared().set_fold_min(n);
    }

    /// How many grams of each input a merge step reads ([`crate::ngram::merge::CHUNK`] unless set).
    pub fn set_merge_chunk(&self, n: usize) {
        self.shared().set_merge_chunk(n);
    }

    pub(crate) fn merge_chunk(&self) -> usize {
        self.shared().merge_chunk()
    }

    /// How many fresh blobs make a segment ([`crate::ngram::merge::FRESH`] unless set).
    pub fn set_fresh_min(&self, n: usize) {
        self.shared().set_fresh_min(n);
    }

    pub(crate) fn fresh_min(&self) -> usize {
        self.shared().fresh_min()
    }

    /// The paths whose parse is owed (a save wrote their row; the chunks, symbols and references come with the next
    /// pass): the parse modes answer "pending" for them.
    pub async fn owed_paths(&self) -> Result<Vec<String>, StoreError> {
        Ok(self
            .handle()
            .read(|c| {
                Ok(c.prepare(OWED_PATHS_SQL)?
                    .query_map([], |r| r.get(0))?
                    .collect::<Result<_, _>>()?)
            })
            .await?)
    }

    /// The index's size: its segments and the blobs they hold (what `doctor` shows, and the merge rows read).
    pub async fn ngram_stats(&self) -> Result<(u32, u32), StoreError> {
        Ok(self
            .handle()
            .read(|c| {
                let n = |sql: &str| c.query_row(sql, [], |r| r.get::<_, u32>(0));
                Ok((
                    n("select count(*) from ngram_seg")?,
                    n("select count(*) from ngram_blob")?,
                ))
            })
            .await?)
    }

    /// The index's bytes: the postings and the blob rows (the speed gate's "index size ≤ 1.5× the source").
    pub async fn ngram_bytes(&self) -> Result<u64, StoreError> {
        Ok(self
            .handle()
            .read(|c| {
                let n = |sql: &str| c.query_row(sql, [], |r| r.get::<_, i64>(0));
                let post = n("select coalesce(sum(length(ids) + 8), 0) from ngram_post")?;
                let blobs = n("select coalesce(sum(length(blob) + 16), 0) from ngram_blob")?;
                let fresh = n("select coalesce(sum(length(grams) + 8), 0) from ngram_fresh")?;
                Ok((post + blobs + fresh).max(0) as u64)
            })
            .await?)
    }

    /// The epoch now.
    pub async fn epoch(&self) -> Result<u64, StoreError> {
        Ok(self.handle().read(read_epoch).await?)
    }

    /// The store's instance: a UUID made with the store and again at each rebuild ([`Change::Reset`]). With the epoch
    /// it is a reader's cursor `(store, instance, epoch)`.
    pub async fn instance_id(&self) -> Result<String, StoreError> {
        Ok(self
            .handle()
            .read(|c| urdr::meta(c, META_INSTANCE))
            .await?
            .unwrap_or_default())
    }

    /// VIEW's snapshot at the epoch now. The base view's is the one the writer published (no read of the rows); a
    /// worktree's is read in a transaction of the pool and kept by its epoch (a write moves the epoch, so an older one is
    /// a miss, never a stale answer).
    pub async fn snapshot(&self, view: View) -> Result<Arc<Snapshot>, StoreError> {
        let shared = self.shared();
        match view {
            View::Base => Ok(shared.published.current()),
            View::Tree(_) => Ok(shared.snapshot(view).await?),
        }
    }
}

/// The lane a batch is written on: a batch of metadata only (the user's pause or stop bit, a setting) is what someone
/// waits for, so it goes on the interactive lane; every other batch is a pass of tier 1 or a sweep, whose answer no query
/// waits for (a query reads the files that changed at query time), so it yields to the interactive requests.
fn lane_of(changes: &[Change]) -> urdr::Lane {
    if changes.iter().all(|c| matches!(c, Change::Meta { .. })) {
        urdr::Lane::Interactive
    } else {
        urdr::Lane::Background
    }
}

/// Whether a change can move what some view holds (and so the epoch).
fn moves_files(ch: &Change) -> bool {
    matches!(
        ch,
        Change::Put { .. }
            | Change::Remove { .. }
            | Change::Equal { .. }
            | Change::TreeDrop { .. }
            | Change::ClearTrees
            | Change::Reset
    )
}

/// What the batch's changes share as they are made: the effects on the base view's files, the pass's guard and
/// the edit stamps.
struct Ctx {
    fx: Effects,
    /// A base row whose save is newer than this is not written by a `Put` (a pass's).
    guard: u64,
    stamps: tier1::Stamps,
}

/// The batch in the caller's transaction: every change in order, inside a savepoint that a refused batch rolls back. The
/// effects on the base view's files travel with the result to the publish.
fn apply_in(c: &Connection, changes: &[Change]) -> urdr::Result<(Applied, Effects)> {
    c.execute_batch("savepoint batch")?;
    let mut ctx = Ctx {
        fx: Effects::default(),
        guard: u64::MAX,
        stamps: tier1::Stamps::default(),
    };
    let mut outcomes = Vec::with_capacity(changes.len());
    let mut missed = Vec::new();
    // the batch's parsed blobs are one segment of the index, in this transaction (all or none, as their rows)
    let grams: Vec<(&str, &crate::ngram::Grams)> = changes
        .iter()
        .filter_map(|ch| match ch {
            Change::Put {
                row,
                content: Some(Content { grams: Some(g), .. }),
                ..
            } if row.parsed => row.blob.as_deref().map(|b| (b, g)),
            _ => None,
        })
        .collect();
    ngram::write_segment(c, &grams)?;
    for ch in changes {
        outcomes.push(change(c, ch, &mut missed, &mut ctx)?);
    }
    if !missed.is_empty() {
        c.execute_batch("rollback to batch; release batch")?;
        return Ok((Applied::NeedsContent(missed), Effects::default()));
    }
    // the one publish point: the epoch is durable (meta, in this transaction) and only ever moves up, a reset included
    let mut epoch = read_epoch(c)?;
    if changes.iter().any(moves_files) || ctx.fx.moved {
        epoch += 1;
        c.execute(
            "insert or replace into meta(key, value) values (?1, ?2)",
            params![META_EPOCH, epoch.to_string()],
        )?;
    }
    c.execute_batch("release batch")?;
    Ok((Applied::Published { epoch, outcomes }, ctx.fx))
}

/// VIEW's files: the base's rows, under a worktree's own (its tombstones hide the base's), with the index's id of each
/// blob and the status each row was written with.
pub(crate) fn read_rows(c: &Connection, view: View) -> urdr::Result<Vec<(String, Entry)>> {
    let mut st = c.prepare(
        "select f.path, f.blob, f.class, f.lang, f.generated, f.parsed, f.size, f.owed,
                f.dev, f.ino, f.stat_size, f.mtime_ns, f.ctime_ns,
                (select n.id from ngram_blob n where n.blob = f.blob) from file f
         where f.tree = (select max(o.tree) from file o where o.tree in (0, ?1) and o.path = f.path)
           and f.blob is not null",
    )?;
    let rows = st.query_map([view.tree()], |r| {
        let stat = match (
            r.get::<_, Option<i64>>(8)?,
            r.get::<_, Option<i64>>(9)?,
            r.get::<_, Option<i64>>(10)?,
            r.get::<_, Option<i64>>(11)?,
            r.get::<_, Option<i64>>(12)?,
        ) {
            (Some(dev), Some(ino), Some(size), Some(mtime_ns), Some(ctime_ns)) => Some(Stat {
                dev: dev as u64,
                ino: ino as u64,
                size: size as u64,
                mtime_ns,
                ctime_ns,
            }),
            _ => None,
        };
        let nid = r
            .get::<_, Option<i64>>(13)?
            .and_then(|i| u32::try_from(i).ok());
        Ok((
            r.get::<_, String>(0)?,
            Entry {
                blob: r.get(1)?,
                class: r.get(2)?,
                lang: r.get(3)?,
                generated: r.get(4)?,
                parsed: r.get(5)?,
                size: u64::try_from(r.get::<_, i64>(6)?).unwrap_or(0),
                indexed: nid.is_some(),
                nid,
                owed: r.get(7)?,
                stat,
            },
        ))
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// The entry a base row of ROW makes (its blob's index id looked up now), OWED while its parse is owed, STAT as written.
fn entry_of(
    c: &Connection,
    row: &FileRow,
    owed: bool,
    stat: Option<Stat>,
) -> urdr::Result<Option<Entry>> {
    let Some(blob) = row.blob.as_deref() else {
        return Ok(None);
    };
    let nid = crate::ngram::seg::id_of(c, blob)?;
    Ok(Some(Entry {
        blob: blob.to_string(),
        class: row.class.clone(),
        lang: row.lang.clone(),
        generated: row.generated,
        parsed: row.parsed,
        size: row.size,
        indexed: nid.is_some(),
        nid,
        owed,
        stat,
    }))
}

/// The epoch the store holds (0: no batch has moved a file yet).
pub(crate) fn read_epoch(c: &Connection) -> urdr::Result<u64> {
    Ok(urdr::meta(c, META_EPOCH)?
        .and_then(|v| v.parse().ok())
        .unwrap_or(0))
}

/// One change; a `Put` whose pair has no content and none given adds its path to MISSED and writes nothing.
fn change(
    c: &Connection,
    ch: &Change,
    missed: &mut Vec<String>,
    ctx: &mut Ctx,
) -> urdr::Result<Outcome> {
    match ch {
        Change::Put {
            view,
            row,
            content,
            force,
            edit_at,
        } => {
            let tree = view.tree();
            // a pass listed this path before a save wrote it: the save stands
            if tree == 0
                && ctx.guard != u64::MAX
                && row_seq(c, 0, &row.path)? > i64::try_from(ctx.guard).unwrap_or(i64::MAX)
            {
                return Ok(Outcome::Refused);
            }
            if tree == 0 {
                transition(c, &row.path, row.blob.as_deref())?;
            }
            let built = content
                .as_ref()
                .map(|b| (b.chunks.as_slice(), b.symbols.as_slice(), b.refs.as_slice()));
            let Some(ids) = write_version(c, tree, row, built, *force)? else {
                missed.push(row.path.clone());
                return Ok(Outcome::Done);
            };
            if let Some(at) = edit_at {
                c.prepare("update file set edit_at = ?3 where tree = ?1 and path = ?2")?
                    .execute(params![tree, row.path, at])?;
            }
            if tree == 0 {
                ctx.fx.put(row.path.clone(), entry_of(c, row, false, None)?);
            }
            Ok(Outcome::Chunks(ids))
        }
        Change::Remove { view, path } => {
            if view.tree() == 0 {
                transition(c, path, None)?;
                ctx.fx.put(path.clone(), None);
            }
            remove_file_row(c, view.tree(), path)?;
            Ok(Outcome::Done)
        }
        Change::Equal { tree, path, blob } => {
            let base = row_blob(c, 0, path)?.flatten();
            if base != *blob {
                missed.push(path.clone());
                return Ok(Outcome::Refused);
            }
            remove_file_row(c, tree.0, path)?;
            Ok(Outcome::Done)
        }
        Change::Guard { mark } => {
            ctx.guard = *mark;
            Ok(Outcome::Done)
        }
        Change::Stat {
            path,
            blob,
            stat,
            at,
        } => {
            let n = c
                .prepare(
                    "update file set dev = ?3, ino = ?4, stat_size = ?5, mtime_ns = ?6, ctime_ns = ?7, stat_at = ?8
                     where tree = 0 and path = ?1 and blob = ?2",
                )?
                .execute(params![
                    path,
                    blob,
                    stat.dev as i64,
                    stat.ino as i64,
                    stat.size as i64,
                    stat.mtime_ns,
                    stat.ctime_ns,
                    at
                ])?;
            if n > 0 {
                ctx.fx.stamp(path, blob, Some(*stat));
            }
            Ok(Outcome::Done)
        }
        Change::Saved {
            view,
            row,
            grams,
            stat,
            seq,
            at: save_at,
        } => {
            let tree = view.tree();
            if row_seq(c, tree, &row.path)? >= *seq as i64 {
                return Ok(Outcome::Refused);
            }
            if tree == 0 {
                transition(c, &row.path, row.blob.as_deref())?;
                c.prepare("delete from gone where path = ?1")?
                    .execute([&row.path])?;
            }
            if let (true, Some(g), Some(blob)) = (row.parsed, grams.as_ref(), row.blob.as_deref()) {
                ngram::write_segment(c, &[(blob, g)])?;
            }
            // the parse is owed unless the pair has its chunks already (a revert to content stored)
            let have = match row.parse_key() {
                Some(k) => !content_ids(c, &k)?.is_empty(),
                None => true,
            };
            write_file_row(c, tree, row)?;
            let owed = !have;
            let (s, at) = (stat.map(|s| s.0), stat.map(|s| s.1));
            c.prepare(
                "update file set seq = ?3, owed = ?4, edit_at = ?5, dev = ?6, ino = ?7, stat_size = ?8,
                   mtime_ns = ?9, ctime_ns = ?10, stat_at = ?11 where tree = ?1 and path = ?2",
            )?
            .execute(params![
                tree,
                row.path,
                *seq as i64,
                owed,
                save_at,
                s.map(|s| s.dev as i64),
                s.map(|s| s.ino as i64),
                s.map(|s| s.size as i64),
                s.map(|s| s.mtime_ns),
                s.map(|s| s.ctime_ns),
                at
            ])?;
            unread::read_again(c, tree, &row.path, *seq as i64)?;
            tier1::mark(c, &mut ctx.stamps, &row.path, Cause::Edit, *save_at)?;
            if tree == 0 {
                ctx.fx.put(row.path.clone(), entry_of(c, row, owed, s)?);
            }
            ctx.fx.moved = true;
            Ok(Outcome::Done)
        }
        Change::Gone { view, path, seq } => {
            let tree = view.tree();
            if row_seq(c, tree, path)? >= *seq as i64 {
                return Ok(Outcome::Refused);
            }
            if tree == 0 {
                transition(c, path, None)?;
                ctx.fx.put(path.clone(), None);
                c.prepare("insert or replace into gone(path, seq) values (?1, ?2)")?
                    .execute(params![path, *seq as i64])?;
            }
            remove_file_row(c, tree, path)?;
            unread::read_again(c, tree, path, *seq as i64)?;
            ctx.fx.moved = true;
            Ok(Outcome::Done)
        }
        Change::Unreads {
            view,
            scope,
            found,
            at,
            mark,
        } => {
            unread::write(c, *view, scope.as_deref(), found, *at, *mark)?;
            Ok(Outcome::Done)
        }
        Change::Merge { chunk, fresh } => Ok(Outcome::Merge(ngram::merge_step(c, *chunk, *fresh)?)),
        Change::TreeOpen {
            key,
            root,
            git_dir,
            door,
            at,
        } => {
            let new = TreeStage::Seeding(SeedWhy::New);
            c.execute(
                "insert into tree(key, root, git_dir, door, state, why, last_used)
                 values (?1, ?2, ?3, ?4, ?5, ?6, max(?7, (select coalesce(max(last_used), 0) + 1 from tree)))
                 on conflict(key) do update set root = excluded.root, git_dir = excluded.git_dir,
                   door = excluded.door, last_used = excluded.last_used",
                params![
                    key,
                    root,
                    git_dir,
                    door.as_str(),
                    new.as_str(),
                    new.why(),
                    at
                ],
            )?;
            Ok(Outcome::Tree(TreeId(c.query_row(
                "select id from tree where key = ?1",
                [key],
                |r| r.get(0),
            )?)))
        }
        Change::TreeSeeding { tree, why } => {
            let stage = TreeStage::Seeding(*why);
            c.execute(
                "update tree set state = ?2, why = ?3 where id = ?1",
                params![tree.0, stage.as_str(), stage.why()],
            )?;
            Ok(Outcome::Done)
        }
        Change::TreeSeeded {
            tree,
            head,
            branch,
            seeded_from,
            index_stat,
        } => {
            c.execute(
                "update tree set head = ?2, branch = ?3, seeded_from = ?4, index_stat = ?5, state = ?6, why = null
                 where id = ?1",
                params![
                    tree.0,
                    head,
                    branch,
                    seeded_from,
                    index_stat,
                    TreeStage::Seeded.as_str()
                ],
            )?;
            Ok(Outcome::Done)
        }
        Change::TreeDrop { tree, last_used } => {
            let as_judged = c
                .prepare("select 1 from tree where id = ?1 and last_used = ?2")?
                .exists(params![tree.0, last_used])?;
            if !as_judged {
                return Ok(Outcome::Refused);
            }
            let paths: Vec<String> = c
                .prepare("select path from file where tree = ?1")?
                .query_map([tree.0], |r| r.get(0))?
                .collect::<Result<_, _>>()?;
            for p in &paths {
                remove_file_row(c, tree.0, p)?;
            }
            c.execute("delete from unreadable where tree = ?1", [tree.0])?;
            c.execute("delete from tree where id = ?1", [tree.0])?;
            Ok(Outcome::Done)
        }
        Change::ClearTrees => {
            c.execute("delete from file where tree > 0", [])?;
            c.execute("delete from unreadable where tree > 0", [])?;
            sweep_all(c)?;
            seed_all(c, SeedWhy::Rebuilt)?;
            Ok(Outcome::Done)
        }
        Change::Reset => {
            c.execute("delete from chunk", [])?;
            c.execute("delete from ref", [])?;
            c.execute("delete from file", [])?;
            c.execute("delete from path_key", [])?;
            ngram::clear(c)?;
            c.execute("delete from gone", [])?;
            c.execute("delete from unreadable", [])?;
            ctx.fx.reset();
            seed_all(c, SeedWhy::Reset)?;
            c.execute(
                "delete from meta where key in (?1, ?2, ?3, ?4, ?5)",
                [
                    META_CHUNKER,
                    META_BUILT_FROM,
                    META_PARSE,
                    META_LANGS,
                    META_REFUSED,
                ],
            )?;
            // a rebuilt store is another instance: a reader's cursor of the old one is not continued (its epoch is)
            c.execute(
                concat!(
                    "insert or replace into meta(key, value) values ('instance', ",
                    crate::schema::new_instance!(),
                    ")"
                ),
                [],
            )?;
            Ok(Outcome::Done)
        }
        Change::Meta { key, value } => {
            c.execute(
                "insert or replace into meta(key, value) values (?1, ?2)",
                [key, value],
            )?;
            Ok(Outcome::Done)
        }
        Change::PathKeys(None) => {
            sync_path_keys(c)?;
            Ok(Outcome::Done)
        }
        Change::PathKeys(Some(paths)) => {
            sync_keys_of(c, paths)?;
            Ok(Outcome::Done)
        }
        Change::Dirty { path, cause, at } => {
            tier1::mark(c, &mut ctx.stamps, path, *cause, *at)?;
            Ok(Outcome::Done)
        }
        Change::PassFailed { pass, kind, detail } => {
            tier1::pass_failed(c, pass, *kind, detail)?;
            Ok(Outcome::Done)
        }
        Change::Due { cause, at } => {
            tier1::due(c, &mut ctx.stamps, *cause, *at)?;
            Ok(Outcome::Done)
        }
        Change::SkipKey {
            fp,
            kind,
            key,
            reason,
            now,
        } => {
            tier1::skip_key(c, fp, *kind, key, *reason, *now)?;
            Ok(Outcome::Done)
        }
        Change::ReviveKeys { fp, now } => Ok(Outcome::Revived(tier1::revive_keys(c, fp, *now)?)),
        Change::BeginPass(pass) => {
            tier1::begin_pass(c, pass)?;
            drop_secret_content(c)?;
            Ok(Outcome::Done)
        }
        Change::EndPass(pass) => {
            tier1::end_pass(c, pass)?;
            // the pass listed the tree after every save up to its mark: a deleted path's sequence is no longer needed
            c.execute(
                "delete from gone where seq <= ?1",
                [i64::try_from(pass.mark).unwrap_or(i64::MAX)],
            )?;
            Ok(Outcome::Done)
        }
        Change::Told => {
            ctx.fx.moved = true;
            Ok(Outcome::Done)
        }
        Change::EditStamp { tree, paths, at } => {
            let mut st = c.prepare("update file set edit_at = ?3 where tree = ?1 and path = ?2")?;
            for p in paths {
                st.execute(params![tree.0, p, at])?;
            }
            Ok(Outcome::Done)
        }
    }
}

/// The save sequence TREE's row of PATH holds (0: none, or never saved).
fn row_seq(c: &Connection, tree: i64, path: &str) -> urdr::Result<i64> {
    let row: i64 = c
        .prepare("select seq from file where tree = ?1 and path = ?2")?
        .query_row(params![tree, path], |r| r.get(0))
        .optional()?
        .unwrap_or(0);
    if tree != 0 {
        return Ok(row);
    }
    // a path a save found deleted keeps the sequence of that save, so an older one that arrives later is refused
    let gone: i64 = c
        .prepare("select seq from gone where path = ?1")?
        .query_row([path], |r| r.get(0))
        .optional()?
        .unwrap_or(0);
    Ok(row.max(gone))
}

/// The rows of every tree are gone: each one that was seeded seeds again, for WHY (one that is seeding keeps its reason).
fn seed_all(c: &Connection, why: SeedWhy) -> urdr::Result<()> {
    let stage = TreeStage::Seeding(why);
    c.execute(
        "update tree set state = ?1, why = ?2 where state != ?1",
        params![stage.as_str(), stage.why()],
    )?;
    Ok(())
}

/// The base's PATH moves to NEW (none: gone or no longer admitted), before the base row is written (H16 overlay design
/// §5.1 item 4). Every tree follows (a tree being seeded too), with no read of its files: a tree whose row names NEW now
/// equals the base, so its row goes; a tree with no row was equal to the old base content, so it gets a row naming
/// that content (a tombstone when the base had none), which keeps that content from the sweep.
fn transition(c: &Connection, path: &str, new: Option<&str>) -> urdr::Result<()> {
    let old: Option<FileRow> = c
        .prepare(
            "select blob, class, lang, generated, size, indexed_at, parsed from file where tree = 0 and path = ?1",
        )?
        .query_row([path], |r| {
            Ok(FileRow {
                path: path.to_string(),
                blob: r.get(0)?,
                class: r.get(1)?,
                lang: r.get(2)?,
                generated: r.get::<_, i64>(3)? != 0,
                size: r.get::<_, i64>(4)?.try_into().unwrap_or(0),
                indexed_at: r.get(5)?,
                parsed: r.get::<_, i64>(6)? != 0,
            })
        })
        .optional()?;
    if old.as_ref().and_then(|o| o.blob.as_deref()) == new {
        return Ok(());
    }
    // a tree being seeded follows too: its seed read the base before this move, and a path the seed finds equal to the
    // base has no row of its own, so the tree would see the base's new content as its own
    let trees: Vec<i64> = c
        .prepare("select id from tree")?
        .query_map([], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    for t in trees {
        match row_blob(c, t, path)? {
            Some(z) if z.as_deref() == new => {
                // no sweep: the base's row names the content next
                c.prepare("delete from file where tree = ?1 and path = ?2")?
                    .execute(params![t, path])?;
            }
            Some(_) => {}
            None => {
                let row = old.clone().unwrap_or_else(|| FileRow::tombstone(path));
                insert_row(c, t, &row)?;
            }
        }
    }
    Ok(())
}

/// TREE's row of a file, as it is: written over the row there, which keeps its save sequence (`seq`) and has no edit
/// stamp, no owed parse and no status any more (they belonged to the bytes it named before).
fn insert_row(c: &Connection, tree: i64, f: &FileRow) -> urdr::Result<()> {
    c.prepare(
        "insert into file(tree, path, blob, class, lang, generated, size, indexed_at, parsed, parse)
         values (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
         on conflict(tree, path) do update set blob = excluded.blob, class = excluded.class, lang = excluded.lang,
           generated = excluded.generated, size = excluded.size, indexed_at = excluded.indexed_at,
           parsed = excluded.parsed, parse = excluded.parse, edit_at = null, owed = 0, dev = null, ino = null,
           stat_size = null, mtime_ns = null, ctime_ns = null, stat_at = null",
    )?
    .execute(params![
        tree,
        f.path,
        f.blob,
        f.class,
        f.lang,
        f.generated,
        f.size as i64,
        f.indexed_at,
        f.parsed,
        f.parse_key()
    ])?;
    Ok(())
}

/// TREE's blob of PATH: none when TREE has no row, `Some(None)` for a tombstone. A read.
pub(crate) fn row_blob(
    c: &Connection,
    tree: i64,
    path: &str,
) -> urdr::Result<Option<Option<String>>> {
    let mut st = c.prepare("select blob from file where tree = ?1 and path = ?2")?;
    let mut rows = st.query(params![tree, path])?;
    Ok(match rows.next()? {
        Some(r) => Some(r.get(0)?),
        None => None,
    })
}

/// TREE's parse key of PATH: none when TREE has no row, or its row has none (a tombstone, an unparsed file). A read.
fn row_parse(c: &Connection, tree: i64, path: &str) -> urdr::Result<Option<String>> {
    Ok(
        c.prepare("select parse from file where tree = ?1 and path = ?2")?
            .query_row(params![tree, path], |r| r.get::<_, Option<String>>(0))
            .optional()?
            .flatten(),
    )
}

/// The meta key of the list of secret names ([`stig::secret::version`]) that the store's content was last held to.
const META_SECRET_NAMES: &str = "secret_names";

/// The reference sweep of one parse key: its chunks (their FTS rows and symbols go by trigger) and references are
/// deleted when no `file` row names the key any more. Whether they went.
fn sweep(c: &Connection, parse: &str) -> urdr::Result<bool> {
    let named: bool = c
        .prepare("select exists(select 1 from file where parse = ?1)")?
        .query_row([parse], |r| r.get(0))?;
    if named {
        return Ok(false);
    }
    c.prepare("delete from chunk where parse = ?1")?
        .execute([parse])?;
    c.prepare("delete from ref where parse = ?1")?
        .execute([parse])?;
    Ok(true)
}

/// A file whose name is one of a secret file ([`stig::secret`]) has its row and no content, in every tree. A store
/// that was made before its name was on the list holds its chunks and symbols: the first pass with the new list takes
/// them out as it begins.
fn drop_secret_content(c: &Connection) -> urdr::Result<()> {
    let version = stig::secret::version();
    if urdr::meta(c, META_SECRET_NAMES)?.as_ref() == Some(&version) {
        return Ok(());
    }
    c.execute(
        "insert or replace into meta(key, value) values (?1, ?2)",
        [META_SECRET_NAMES, &version],
    )?;
    let held: Vec<(i64, String, String)> = c
        .prepare("select tree, path, parse from file where parse is not null")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<Result<_, _>>()?;
    let mut paths = Vec::new();
    for (tree, path, parse) in held {
        if !stig::secret::named(&path) {
            continue;
        }
        // as the listing now gives it: unparsed, and no vectors wanted
        c.prepare(
            "update file set parsed = 0, generated = 1, parse = null where tree = ?1 and path = ?2",
        )?
        .execute(params![tree, path])?;
        sweep(c, &parse)?;
        if tree == 0 {
            paths.push(path);
        }
    }
    sync_keys_of(c, &paths)
}

/// Every parse key no `file` row names, swept at once (after a bulk delete of rows).
fn sweep_all(c: &Connection) -> urdr::Result<()> {
    c.execute(
        "delete from chunk where not exists (select 1 from file f where f.parse = chunk.parse)",
        [],
    )?;
    c.execute(
        "delete from ref where not exists (select 1 from file f where f.parse = ref.parse)",
        [],
    )?;
    Ok(())
}

/// PARSE's chunk ids, in order (empty: the key has no content stored). A read.
pub(crate) fn content_ids(c: &Connection, parse: &str) -> urdr::Result<Vec<i64>> {
    let mut st = c.prepare("select id from chunk where parse = ?1 order by id")?;
    let ids = st
        .query_map([parse], |r| r.get(0))?
        .collect::<Result<Vec<i64>, _>>()?;
    Ok(ids)
}

/// TREE's row of a file; the parse key the row named before is swept.
fn write_file_row(c: &Connection, tree: i64, f: &FileRow) -> urdr::Result<()> {
    let old = row_parse(c, tree, &f.path)?;
    insert_row(c, tree, f)?;
    if let Some(o) = old.filter(|o| Some(o) != f.parse_key().as_ref()) {
        sweep(c, &o)?;
    }
    Ok(())
}

/// TREE's row of PATH removed, and its parse key swept.
fn remove_file_row(c: &Connection, tree: i64, path: &str) -> urdr::Result<()> {
    let old = row_parse(c, tree, path)?;
    c.prepare("delete from file where tree = ?1 and path = ?2")?
        .execute(params![tree, path])?;
    if let Some(o) = old {
        sweep(c, &o)?;
    }
    Ok(())
}

/// PARSE's chunks, FTS rows, symbols and references in place of what the key had. The new chunk ids, in order.
fn write_chunks(
    c: &Connection,
    parse: &str,
    chunks: &[ChunkIn],
    symbols: &[SymbolIn],
    refs: &[RefIn],
) -> urdr::Result<Vec<i64>> {
    c.prepare("delete from chunk where parse = ?1")?
        .execute([parse])?;
    c.prepare("delete from ref where parse = ?1")?
        .execute([parse])?;
    let mut insert = c.prepare("insert into ref(parse, name, n, lines) values (?1, ?2, ?3, ?4)")?;
    for r in refs {
        let lines: Vec<String> = r.lines.iter().map(u32::to_string).collect();
        insert.execute(params![parse, r.name, r.n, lines.join(" ")])?;
    }
    let mut ids = Vec::with_capacity(chunks.len());
    let mut chunk_insert = c.prepare(
        "insert into chunk(parse, start, end, line_start, line_end, symbol, key, embed, embed_text)
         values (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
    )?;
    let mut fts_insert =
        c.prepare("insert into chunk_fts(rowid, symbols, doc, body) values (?1, ?2, ?3, ?4)")?;
    for ch in chunks {
        chunk_insert.execute(params![
            parse,
            ch.start,
            ch.end,
            ch.line_start,
            ch.line_end,
            ch.symbol,
            ch.key.as_slice(),
            ch.embed,
            ch.embed_text
        ])?;
        let id = c.last_insert_rowid();
        fts_insert.execute(params![id, encode_symbol(&ch.symbols), ch.doc, ch.body])?;
        ids.push(id);
    }
    let mut symbol_insert = c.prepare(
        "insert into symbol(name, kind, parse, start, end, chunk, definer, doc1, line_start, line_end, sig)
         values (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
    )?;
    for s in symbols {
        let chunk = ids.get(s.chunk).copied().ok_or(urdr::Error::Aborted)?;
        symbol_insert.execute(params![
            s.name,
            s.kind,
            parse,
            s.start,
            s.end,
            chunk,
            s.definer,
            s.doc1,
            s.line_start,
            s.line_end,
            s.sig
        ])?;
    }
    Ok(ids)
}

/// TREE's row of a file and, unless its pair already has content (shared with another row; FORCE rewrites it), the
/// pair's chunks and symbols from BUILT. The pair's chunk ids; none, with nothing written, when the pair has no content
/// and BUILT is none. A tombstone, and a row whose content is not parsed ([`crate::files::Listed::parsed`]), write
/// their row only.
fn write_version(
    c: &Connection,
    tree: i64,
    f: &FileRow,
    built: Option<(&[ChunkIn], &[SymbolIn], &[RefIn])>,
    force: bool,
) -> urdr::Result<Option<Vec<i64>>> {
    let Some(parse) = f.parse_key() else {
        write_file_row(c, tree, f)?;
        return Ok(Some(vec![]));
    };
    let have = content_ids(c, &parse)?;
    if !have.is_empty() && !force {
        write_file_row(c, tree, f)?;
        return Ok(Some(have));
    }
    let Some((chunks, symbols, refs)) = built else {
        return Ok(None);
    };
    write_file_row(c, tree, f)?;
    write_chunks(c, &parse, chunks, symbols, refs).map(Some)
}

/// The base's `path_key` rows made the set its file rows name: each parsed path whose content wants vectors
/// (`generated = 0`, which a `no-embed` rule sets too) and each of its directories (`dir/`).
fn sync_path_keys(c: &Connection) -> urdr::Result<()> {
    let mut want: HashSet<String> = HashSet::new();
    {
        let mut st = c.prepare(
            "select path from file where tree = 0 and blob is not null and generated = 0 and parsed = 1",
        )?;
        let paths = st.query_map([], |r| r.get::<_, String>(0))?;
        for p in paths {
            let p = p?;
            for (i, _) in p.match_indices('/') {
                want.insert(p[..=i].to_string());
            }
            want.insert(p);
        }
    }
    let have: HashSet<String> = {
        let mut st = c.prepare("select path from path_key")?;
        st.query_map([], |r| r.get::<_, String>(0))?
            .collect::<Result<_, _>>()?
    };
    let mut delete = c.prepare("delete from path_key where path = ?1")?;
    for p in have.difference(&want) {
        delete.execute([p])?;
    }
    let mut insert = c.prepare("insert into path_key(path, key) values (?1, ?2)")?;
    for p in want.difference(&have) {
        insert.execute(params![p, path_key(p).as_slice()])?;
    }
    Ok(())
}

/// The `path_key` rows of PATHS (and their directories) made what the base's file rows call for: [`sync_path_keys`]
/// for the paths a batch touched.
fn sync_keys_of(c: &Connection, paths: &[String]) -> urdr::Result<()> {
    if paths.is_empty() {
        return Ok(());
    }
    let mut wants_file = c.prepare(
        "select exists(select 1 from file where tree = 0 and path = ?1 and blob is not null and generated = 0
                         and parsed = 1)",
    )?;
    // a directory is wanted while a wanted file is below it (the paths between `dir/` and `dir0`, '0' following '/')
    let mut wants_dir = c.prepare(
        "select exists(select 1 from file where tree = 0 and path > ?1 and path < ?2
                         and blob is not null and generated = 0 and parsed = 1)",
    )?;
    let mut insert = c.prepare("insert or ignore into path_key(path, key) values (?1, ?2)")?;
    let mut delete = c.prepare("delete from path_key where path = ?1")?;
    let mut dirs: HashSet<String> = HashSet::new();
    for p in paths {
        if wants_file.query_row([p], |r| r.get::<_, bool>(0))? {
            insert.execute(params![p, path_key(p).as_slice()])?;
        } else {
            delete.execute([p])?;
        }
        for (i, _) in p.match_indices('/') {
            dirs.insert(p[..=i].to_string());
        }
    }
    for d in dirs {
        let end = format!("{}0", &d[..d.len() - 1]);
        if wants_dir.query_row(params![d, end], |r| r.get::<_, bool>(0))? {
            insert.execute(params![d, path_key(&d).as_slice()])?;
        } else {
            delete.execute([&d])?;
        }
    }
    Ok(())
}

/// One chunk row for each key of KEYS with the embed text TEXT, for a test of a read over the corpus: its rows are
/// written here, by their owner.
#[cfg(test)]
pub(crate) fn seed_chunks(c: &Connection, keys: &[[u8; 32]], text: &str) -> rusqlite::Result<()> {
    for key in keys {
        c.execute(
            "insert into chunk(start, end, line_start, line_end, key, embed_text, parse)
             values (0, 0, 0, 0, ?1, ?2, 'p')",
            params![key.as_slice(), text],
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod lane_tests {
    //! test-pattern: pure (no store, no clock): which lane a batch is written on.
    use super::*;

    /// A batch of metadata is the interactive lane's; a pass's batch and a mixed one are the background's.
    #[test]
    fn a_meta_batch_is_interactive_and_every_other_batch_is_background() {
        let meta = || Change::Meta {
            key: "index_state".into(),
            value: "paused".into(),
        };
        let remove = || Change::Remove {
            view: View::Base,
            path: "a.rs".into(),
        };
        assert_eq!(lane_of(&[meta()]), urdr::Lane::Interactive);
        assert_eq!(lane_of(&[meta(), meta()]), urdr::Lane::Interactive);
        assert_eq!(lane_of(&[remove()]), urdr::Lane::Background);
        assert_eq!(lane_of(&[meta(), remove()]), urdr::Lane::Background);
    }
}
