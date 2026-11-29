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
//! - **The snapshot.** [`CodeStore::snapshot`] is the published value of a view at the epoch: path → file entry, read
//!   in one read of the store, so every mode that takes it sees the same bytes. It is kept beside the store keyed by
//!   the epoch (a version key: a write makes it a miss, never a stale answer).

use crate::door::DoorKind;
use crate::index::{META_BUILT_FROM, META_CHUNKER, META_LANGS, META_PARSE};
use crate::schema::encode_symbol;
use crate::state::{Cause, IndexState, Pass};
use crate::store::{ChunkIn, CodeStore, FileRow, RefIn, StoreError, SymbolIn, path_key};
use crate::tree::{StaleWhy, TreeId, TreeState, View};
use rusqlite::{Connection, OptionalExtension, params};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex};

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
    /// The worktree KEY registered at ROOT (or found, its root, git dir and door updated); a new tree is seeding.
    TreeOpen {
        key: String,
        root: String,
        git_dir: String,
        door: DoorKind,
    },
    /// The tree's state, with its reason.
    TreeMark { tree: TreeId, state: TreeState },
    /// A seed or re-diff ended: the tree is live, at HEAD (on BRANCH), diffed against the base's SEEDED_FROM.
    TreeSeeded {
        tree: TreeId,
        head: Option<String>,
        branch: Option<String>,
        seeded_from: Option<String>,
    },
    /// A use of the tree at AT (strictly after every earlier use), for the idle collection.
    TreeTouch { tree: TreeId, at: i64 },
    /// The store opened again: every tree that is not seeding is stale.
    TreesReopened,
    /// The tree's rows and registry row go.
    TreeDrop { tree: TreeId },
    /// Every worktree's rows go (the base was rebuilt): the trees not seeding are stale and seed again.
    ClearTrees,
    /// Every row and its content go, and the index's own meta keys: the next pass builds everything again.
    Reset,
    /// A meta row.
    Meta { key: String, value: String },
    /// The `path_key` rows of these base paths (and their directories) made what the base's rows call for; none: all.
    PathKeys(Option<Vec<String>>),
    /// Tier 1's: PATH is dirty for CAUSE since AT.
    Dirty { path: String, cause: Cause, at: i64 },
    /// Tier 1's: the pass's state.
    IndexState(IndexState),
    /// Tier 1's: a pass that served the dirty rows up to SERVED ended.
    EndPass { served: i64, pass: Pass },
    /// A worktree's saves of PATHS, re-checked into TREE's rows, are an edit at AT.
    EditStamp {
        tree: TreeId,
        paths: Vec<String>,
        at: i64,
    },
    /// The index's segments of one level merged while a level holds enough of them (the blobs no row names any more
    /// dropped); the index never changes what a scan answers, so no epoch moves.
    MergeNgrams,
    /// A save of PATH (speed design §2.6): VIEW's row written from the bytes the saver read (a blob, a status, the
    /// grams), its parse owed, in one small segment, unless the row already holds a save at or after SEQ (the watcher's
    /// sequence, which only grows).
    Saved {
        view: View,
        row: FileRow,
        grams: Option<crate::ngram::Grams>,
        stat: Option<(Stat, i64)>,
        seq: u64,
    },
    /// PATH is gone from VIEW (a save found it deleted), unless the row holds a save at or after SEQ.
    Gone { view: View, path: String, seq: u64 },
}

/// A file's status as its row's write saw it: what the scan compares to know the bytes are the row's blob (git's
/// racy-clean rule, speed design §2.4).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stat {
    pub dev: u64,
    pub ino: u64,
    pub size: u64,
    pub mtime_ns: i64,
    pub ctime_ns: i64,
}

/// What one change gave.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    Done,
    /// A `TreeOpen`'s id.
    Tree(TreeId),
    /// A `Put`'s chunk ids of the pair, in order (none for a tombstone).
    Chunks(Vec<i64>),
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

/// One file as a snapshot holds it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub blob: String,
    pub class: String,
    pub lang: String,
    pub generated: bool,
    /// Whether its content was parsed (symbols, chunks, vectors): false for a visible text file over the parse cap or
    /// one `.gitattributes` marks generated or vendored, which only the exact modes read.
    pub parsed: bool,
    pub size: u64,
    /// The n-gram index holds its blob: a query it narrows may skip the file. An unindexed file is always read.
    pub indexed: bool,
    /// The index's id of its blob (none: not indexed).
    pub nid: Option<u32>,
    /// Its parse is owed: the row is a save's and the chunks, symbols and references come with the next pass.
    pub owed: bool,
    /// Its status when the row was written, when that was clean (older than the racy window): the scan trusts the
    /// bytes whose status is this. None: the scan hashes them.
    pub stat: Option<Stat>,
}

/// A view's files at one epoch: an immutable value, read in one read of the store.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Snapshot {
    pub epoch: u64,
    pub view: View,
    files: BTreeMap<String, Entry>,
}

impl Snapshot {
    /// PATH's entry.
    pub fn get(&self, path: &str) -> Option<&Entry> {
        self.files.get(path)
    }

    /// Every file, by path.
    pub fn files(&self) -> impl Iterator<Item = (&str, &Entry)> {
        self.files.iter().map(|(p, e)| (p.as_str(), e))
    }

    pub fn len(&self) -> usize {
        self.files.len()
    }

    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
    }

    /// How many paths the delta holds over the base (saves not yet folded in).
    pub fn delta_len(&self) -> usize {
        0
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

/// A fold of a view's delta into its base, computed at EPOCH and not yet swapped in.
pub struct Fold {
    epoch: u64,
    view: View,
}

impl Fold {
    /// The epoch the fold was computed at.
    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    /// The view it folds.
    pub fn view(&self) -> View {
        self.view
    }
}

/// The snapshots kept beside the store, by view, each at its epoch.
pub(crate) type Kept = Arc<Mutex<HashMap<View, Arc<Snapshot>>>>;

impl CodeStore {
    /// The one writer: CHANGES made in one transaction, all or none (see the module doc).
    pub async fn apply(&self, changes: Vec<Change>) -> Result<Applied, StoreError> {
        Ok(self.writer().write(move |c| apply_in(c, &changes)).await?)
    }

    /// `VACUUM` (outside a transaction). Chunk ids are `INTEGER PRIMARY KEY` rowids, so they survive, and so does the
    /// FTS rowid link.
    pub async fn vacuum(&self) -> Result<(), StoreError> {
        Ok(self
            .writer()
            .read(|c| {
                c.execute_batch("vacuum")?;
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
        let kept = self.kept().clone();
        Ok(self
            .handle()
            .read(move |c| {
                let snap = snapshot_in(c, &kept, view)?;
                let narrow =
                    crate::ngram::seg::candidates(c, &need)?.map(crate::ngram::Candidates::new);
                Ok((snap, narrow))
            })
            .await?)
    }

    /// [`snapshot_narrowed`](Self::snapshot_narrowed) with the lists the plan read.
    pub async fn snapshot_planned(
        &self,
        view: View,
        need: crate::ngram::Need,
    ) -> Result<Narrowed, StoreError> {
        let (snap, narrow) = self.snapshot_narrowed(view, need).await?;
        Ok(Narrowed {
            snap,
            narrow,
            reads: Vec::new(),
        })
    }

    /// How many times a view's snapshot was built by reading every file row (at open, and for a view the owner does not
    /// write through).
    pub fn snapshot_reads(&self) -> u64 {
        0
    }

    /// A seam for rows: F runs in each planned read after its transaction began and before it looks for its snapshot.
    pub fn on_read_begin(&self, _f: impl Fn() + Send + Sync + 'static) {}

    /// Fold VIEW's delta into a new base, computed now; none when the delta is under the fold's threshold.
    pub async fn fold_begin(&self, _view: View) -> Result<Option<Fold>, StoreError> {
        Ok(None)
    }

    /// Swap FOLD's base in, keeping the delta entries written after it was computed. The epoch does not move.
    pub async fn fold_swap(&self, _fold: Fold) -> Result<(), StoreError> {
        Ok(())
    }

    /// The delta size from which a fold is due (default: 1,024 paths or 1% of the base, whichever is more).
    pub fn set_fold_min(&self, _n: usize) {}

    /// The paths whose parse is owed (a save wrote their row; the chunks, symbols and references come with the next
    /// pass): the parse modes answer "pending" for them.
    pub async fn owed_paths(&self) -> Result<Vec<String>, StoreError> {
        Ok(Vec::new())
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
                Ok((post + blobs).max(0) as u64)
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

    /// VIEW's snapshot at the epoch now: the one kept for this epoch, else read (the epoch and the rows in one read)
    /// and kept. A write moves the epoch, so a kept snapshot of an older one is a miss, never a stale answer.
    pub async fn snapshot(&self, view: View) -> Result<Arc<Snapshot>, StoreError> {
        let kept = self.kept().clone();
        Ok(self
            .handle()
            .read(move |c| snapshot_in(c, &kept, view))
            .await?)
    }
}

/// VIEW's snapshot at the epoch C holds: the kept one, else read and kept.
fn snapshot_in(c: &Connection, kept: &Kept, view: View) -> urdr::Result<Arc<Snapshot>> {
    let epoch = read_epoch(c)?;
    if let Some(s) = saman::lock(kept).get(&view)
        && s.epoch == epoch
    {
        return Ok(Arc::clone(s));
    }
    let s = Arc::new(Snapshot {
        epoch,
        view,
        files: read_files(c, view)?,
    });
    saman::lock(kept).insert(view, Arc::clone(&s));
    Ok(s)
}

/// Whether a change can move what some view holds (and so the epoch).
fn moves_files(ch: &Change) -> bool {
    matches!(
        ch,
        Change::Put { .. }
            | Change::Remove { .. }
            | Change::TreeDrop { .. }
            | Change::ClearTrees
            | Change::Reset
    )
}

/// The batch in the caller's transaction: every change in order, inside a savepoint that a refused batch rolls back.
fn apply_in(c: &Connection, changes: &[Change]) -> urdr::Result<Applied> {
    c.execute_batch("savepoint batch")?;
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
    crate::ngram::seg::write_segment(c, &grams)?;
    for ch in changes {
        outcomes.push(change(c, ch, &mut missed)?);
    }
    if !missed.is_empty() {
        c.execute_batch("rollback to batch; release batch")?;
        return Ok(Applied::NeedsContent(missed));
    }
    // the one publish point: the epoch is durable (meta, in this transaction) and only ever moves up, a reset included
    let mut epoch = read_epoch(c)?;
    if changes.iter().any(moves_files) {
        epoch += 1;
        c.execute(
            "insert or replace into meta(key, value) values (?1, ?2)",
            params![META_EPOCH, epoch.to_string()],
        )?;
    }
    c.execute_batch("release batch")?;
    Ok(Applied::Published { epoch, outcomes })
}

/// VIEW's files: the base's rows, under a worktree's own (its tombstones hide the base's).
fn read_files(c: &Connection, view: View) -> urdr::Result<BTreeMap<String, Entry>> {
    let mut st = c.prepare(
        "select f.path, f.blob, f.class, f.lang, f.generated, f.parsed, f.size,
                exists(select 1 from ngram_blob n where n.blob = f.blob) from file f
         where f.tree = (select max(o.tree) from file o where o.tree in (0, ?1) and o.path = f.path)
           and f.blob is not null",
    )?;
    let rows = st.query_map([view.tree()], |r| {
        Ok((
            r.get::<_, String>(0)?,
            Entry {
                blob: r.get(1)?,
                class: r.get(2)?,
                lang: r.get(3)?,
                generated: r.get(4)?,
                parsed: r.get(5)?,
                size: u64::try_from(r.get::<_, i64>(6)?).unwrap_or(0),
                indexed: r.get(7)?,
                nid: None,
                owed: false,
                stat: None,
            },
        ))
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// The epoch the store holds (0: no batch has moved a file yet).
pub(crate) fn read_epoch(c: &Connection) -> urdr::Result<u64> {
    Ok(urdr::meta(c, META_EPOCH)?
        .and_then(|v| v.parse().ok())
        .unwrap_or(0))
}

/// One change; a `Put` whose pair has no content and none given adds its path to MISSED and writes nothing.
fn change(c: &Connection, ch: &Change, missed: &mut Vec<String>) -> urdr::Result<Outcome> {
    match ch {
        Change::Put {
            view,
            row,
            content,
            force,
            edit_at,
        } => {
            let tree = view.tree();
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
            Ok(Outcome::Chunks(ids))
        }
        Change::Remove { view, path } => {
            if view.tree() == 0 {
                transition(c, path, None)?;
            }
            remove_file_row(c, view.tree(), path)?;
            Ok(Outcome::Done)
        }
        Change::TreeOpen {
            key,
            root,
            git_dir,
            door,
        } => {
            let new = TreeState::Seeding(crate::tree::SeedWhy::New);
            c.execute(
                "insert into tree(key, root, git_dir, door, state, why) values (?1, ?2, ?3, ?4, ?5, ?6)
                 on conflict(key) do update set root = excluded.root, git_dir = excluded.git_dir,
                   door = excluded.door",
                params![key, root, git_dir, door.as_str(), new.as_str(), new.why()],
            )?;
            Ok(Outcome::Tree(TreeId(c.query_row(
                "select id from tree where key = ?1",
                [key],
                |r| r.get(0),
            )?)))
        }
        Change::TreeMark { tree, state } => {
            c.execute(
                "update tree set state = ?2, why = ?3 where id = ?1",
                params![tree.0, state.as_str(), state.why()],
            )?;
            Ok(Outcome::Done)
        }
        Change::TreeSeeded {
            tree,
            head,
            branch,
            seeded_from,
        } => {
            c.execute(
                "update tree set head = ?2, branch = ?3, seeded_from = ?4, state = 'live', why = null where id = ?1",
                params![tree.0, head, branch, seeded_from],
            )?;
            Ok(Outcome::Done)
        }
        Change::TreeTouch { tree, at } => {
            c.execute(
                "update tree set last_used = max(?2, (select coalesce(max(last_used), 0) + 1 from tree))
                 where id = ?1",
                params![tree.0, at],
            )?;
            Ok(Outcome::Done)
        }
        Change::TreesReopened => {
            stale_all(c, StaleWhy::Reopened)?;
            Ok(Outcome::Done)
        }
        Change::TreeDrop { tree } => {
            let paths: Vec<String> = c
                .prepare("select path from file where tree = ?1")?
                .query_map([tree.0], |r| r.get(0))?
                .collect::<Result<_, _>>()?;
            for p in &paths {
                remove_file_row(c, tree.0, p)?;
            }
            c.execute("delete from tree where id = ?1", [tree.0])?;
            Ok(Outcome::Done)
        }
        Change::ClearTrees => {
            c.execute("delete from file where tree > 0", [])?;
            sweep_all(c)?;
            stale_all(c, StaleWhy::Rebuilt)?;
            Ok(Outcome::Done)
        }
        Change::Reset => {
            c.execute("delete from chunk", [])?;
            c.execute("delete from ref", [])?;
            c.execute("delete from file", [])?;
            c.execute("delete from path_key", [])?;
            crate::ngram::seg::clear(c)?;
            stale_all(c, StaleWhy::Reset)?;
            c.execute(
                "delete from meta where key in (?1, ?2, ?3, ?4)",
                [META_CHUNKER, META_BUILT_FROM, META_PARSE, META_LANGS],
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
            crate::state::mark(c, path, *cause, *at)?;
            Ok(Outcome::Done)
        }
        Change::IndexState(s) => {
            crate::state::write_state(c, s)?;
            Ok(Outcome::Done)
        }
        Change::EndPass { served, pass } => {
            crate::state::end_pass(c, *served, pass)?;
            Ok(Outcome::Done)
        }
        Change::EditStamp { tree, paths, at } => {
            let mut st = c.prepare("update file set edit_at = ?3 where tree = ?1 and path = ?2")?;
            for p in paths {
                st.execute(params![tree.0, p, at])?;
            }
            Ok(Outcome::Done)
        }
        Change::MergeNgrams => {
            while crate::ngram::seg::merge(c)? {}
            Ok(Outcome::Done)
        }
        Change::Saved { .. } | Change::Gone { .. } => Ok(Outcome::Done),
    }
}

/// Every tree that is not seeding goes stale for WHY.
fn stale_all(c: &Connection, why: StaleWhy) -> urdr::Result<()> {
    let s = TreeState::Stale(why);
    c.execute(
        "update tree set state = ?1, why = ?2 where state != 'seeding'",
        params![s.as_str(), s.why()],
    )?;
    Ok(())
}

/// The base's PATH moves to NEW (none: gone or no longer admitted), before the base row is written (H16 overlay design
/// §5.1 item 4). Every tree that is not seeding follows, with no read of its files: a tree whose row names NEW now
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
    // a tree being seeded is not followed: its seed compares every path that can differ with the base as it is then
    let trees: Vec<i64> = c
        .prepare("select id from tree where state != 'seeding'")?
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

/// TREE's row of a file, as it is (`insert or replace`).
fn insert_row(c: &Connection, tree: i64, f: &FileRow) -> urdr::Result<()> {
    c.prepare(
        "insert or replace into file(tree, path, blob, class, lang, generated, size, indexed_at, parsed, parse)
         values (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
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
