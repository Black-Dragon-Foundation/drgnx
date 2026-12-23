//! The tree registry and the per-tree file rows (H16 overlay design §3).
//!
//! The base is one checkout's rows (`file.tree = 0`); each registered worktree has a `tree` row and, in `file`, only
//! the paths where its admitted blob differs from the base's. Chunks and symbols are keyed by `(path, blob)` and
//! shared by every row that names them; the last row to let go of a pair takes its chunks, FTS rows and symbols with
//! it (the reference sweep). Every write is a [`Change`] made by the one writer (`snapshot.rs`); the methods here are
//! its shapes.

use crate::door::DoorKind;
use crate::snapshot::{Change, Content, Outcome};
use crate::store::{ChunkIn, CodeStore, FileRow, RefIn, StoreError, SymbolIn, chunks_of};
use rusqlite::Row;

/// A registered worktree's id (`tree.id`, > 0).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TreeId(pub i64);

/// Which rows a query or a write sees: the base, or a worktree's overlay on the base.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum View {
    Base,
    Tree(TreeId),
}

impl View {
    /// The `file.tree` value of the view's own rows.
    pub fn tree(self) -> i64 {
        match self {
            View::Base => 0,
            View::Tree(t) => t.0,
        }
    }
}

/// A tree's lifecycle state. Every state but `Live` carries why the tree is in it; the store keeps the reason in
/// `tree.why`, written with the state by the one writer ([`crate::snapshot`]).
///
/// The exits: `Seeding` ends in `Live` (the seed's last write) or starts over (a seed cut short seeds again on its
/// next use); `Live` goes `Stale` (events lost, the store reopened, the base rebuilt or reset) or `Unwatched` (the
/// watcher does not serve it), and a re-diff makes either `Live` again. Any state ends in a drop.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TreeState {
    Seeding(SeedWhy),
    Live,
    Stale(StaleWhy),
    Unwatched(UnwatchedWhy),
}

/// Why a tree is seeding.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SeedWhy {
    /// Registered and never seeded.
    New,
    /// A seed was asked again (a re-diff of a tree never seeded, or a seed after one cut short).
    Again,
    /// A seed gave up: the base kept moving paths the seed had found equal to it, for the overlay's
    /// `BASE_ROUNDS` rounds. The next seed starts over.
    BaseMoved,
}

impl SeedWhy {
    pub fn as_str(self) -> &'static str {
        match self {
            SeedWhy::New => "new",
            SeedWhy::Again => "again",
            SeedWhy::BaseMoved => "base-moved",
        }
    }
}

/// How far a tree's rows are made: the part of its state that the store keeps.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TreeStage {
    Seeding(SeedWhy),
    Seeded,
}

/// Why a tree's rows may be behind its checkout.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StaleWhy {
    /// The store opened again: edits may have happened while no one watched.
    Reopened,
    /// The watcher lost events.
    LostEvents,
    /// The base was rebuilt (a new chunker, parse or grammar): the tree's rows were dropped.
    Rebuilt,
    /// The index was reset: every row was dropped.
    Reset,
}

/// Why no watcher serves a tree.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnwatchedWhy {
    /// The watch budget is spent and this was the least recently used tree.
    Evicted,
    /// The watcher does not watch it (none runs, or it refused the tree).
    NotWatched,
    /// The watcher lost the tree's watches ([`crate::WatchEvent::Lost`]): its events are not all seen. The next use
    /// checks it and joins the watcher again.
    Lost,
}

impl TreeState {
    /// The state's name (`tree.state`).
    pub fn as_str(self) -> &'static str {
        match self {
            TreeState::Seeding(_) => "seeding",
            TreeState::Live => "live",
            TreeState::Stale(_) => "stale",
            TreeState::Unwatched(_) => "unwatched",
        }
    }

    /// The reason's name (`tree.why`); none for `Live`.
    pub fn why(self) -> Option<&'static str> {
        Some(match self {
            TreeState::Live => return None,
            TreeState::Seeding(SeedWhy::New) => "new",
            TreeState::Seeding(SeedWhy::Again) => "again",
            TreeState::Seeding(SeedWhy::BaseMoved) => "base-moved",
            TreeState::Stale(StaleWhy::Reopened) => "reopened",
            TreeState::Stale(StaleWhy::LostEvents) => "lost-events",
            TreeState::Stale(StaleWhy::Rebuilt) => "rebuilt",
            TreeState::Stale(StaleWhy::Reset) => "reset",
            TreeState::Unwatched(UnwatchedWhy::Evicted) => "evicted",
            TreeState::Unwatched(UnwatchedWhy::NotWatched) => "not-watched",
            TreeState::Unwatched(UnwatchedWhy::Lost) => "lost",
        })
    }

    /// Whether the tree is seeding.
    pub fn seeding(self) -> bool {
        matches!(self, TreeState::Seeding(_))
    }

    /// The state the columns `state` and `why` name; none for a pair this build does not know (or a reason missing).
    pub fn parse(state: &str, why: Option<&str>) -> Option<TreeState> {
        Some(match (state, why) {
            ("live", None) => TreeState::Live,
            ("seeding", Some("new")) => TreeState::Seeding(SeedWhy::New),
            ("seeding", Some("again")) => TreeState::Seeding(SeedWhy::Again),
            ("seeding", Some("base-moved")) => TreeState::Seeding(SeedWhy::BaseMoved),
            ("stale", Some("reopened")) => TreeState::Stale(StaleWhy::Reopened),
            ("stale", Some("lost-events")) => TreeState::Stale(StaleWhy::LostEvents),
            ("stale", Some("rebuilt")) => TreeState::Stale(StaleWhy::Rebuilt),
            ("stale", Some("reset")) => TreeState::Stale(StaleWhy::Reset),
            ("unwatched", Some("evicted")) => TreeState::Unwatched(UnwatchedWhy::Evicted),
            ("unwatched", Some("not-watched")) => TreeState::Unwatched(UnwatchedWhy::NotWatched),
            ("unwatched", Some("lost")) => TreeState::Unwatched(UnwatchedWhy::Lost),
            _ => return None,
        })
    }
}

/// One row of `tree`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TreeRow {
    pub id: TreeId,
    /// History's `WorktreeId`.
    pub key: String,
    pub root: String,
    pub git_dir: String,
    /// HEAD's symref target, none when detached.
    pub branch: Option<String>,
    pub head: Option<String>,
    /// The base's `built_from` the overlay was last diffed against.
    pub seeded_from: Option<String>,
    pub door: DoorKind,
    pub state: TreeState,
    pub last_used: i64,
    /// The status of the tree's index file when its rows were made ([`crate::stamp::Stamp::index`]).
    pub index_stat: Option<String>,
}

fn tree_row(r: &Row<'_>) -> rusqlite::Result<TreeRow> {
    let door: String = r.get(7)?;
    let state: String = r.get(8)?;
    let why: Option<String> = r.get(10)?;
    Ok(TreeRow {
        index_stat: r.get(11)?,
        id: TreeId(r.get(0)?),
        key: r.get(1)?,
        root: r.get(2)?,
        git_dir: r.get(3)?,
        branch: r.get(4)?,
        head: r.get(5)?,
        seeded_from: r.get(6)?,
        // the schema's checks hold these to the known names; a pair this build cannot read seeds again
        door: DoorKind::parse(&door).unwrap_or(DoorKind::Cli),
        state: TreeState::parse(&state, why.as_deref())
            .unwrap_or(TreeState::Seeding(SeedWhy::Again)),
        last_used: r.get(9)?,
    })
}

impl CodeStore {
    /// Register the worktree KEY at ROOT (or find it, its root, git dir and door updated). A new tree starts in
    /// `seeding`. Its id.
    pub async fn tree_open(
        &self,
        key: &str,
        root: &str,
        git_dir: &str,
        door: DoorKind,
    ) -> Result<TreeId, StoreError> {
        let out = self
            .apply(vec![Change::TreeOpen {
                key: key.to_string(),
                root: root.to_string(),
                git_dir: git_dir.to_string(),
                door,
            }])
            .await?
            .outcomes()?;
        out.into_iter()
            .find_map(|o| match o {
                Outcome::Tree(t) => Some(t),
                _ => None,
            })
            .ok_or(StoreError::Store(urdr::Error::Aborted))
    }

    /// Every registered tree, by id.
    pub async fn trees(&self) -> Result<Vec<TreeRow>, StoreError> {
        Ok(self
            .handle()
            .read(|c| {
                let mut st = c.prepare(
                    "select id, key, root, git_dir, branch, head, seeded_from, door, state, last_used, why, index_stat
                     from tree order by id",
                )?;
                Ok(st.query_map([], tree_row)?.collect::<Result<_, _>>()?)
            })
            .await?)
    }

    /// Note a use of the tree (a query, an event, a buffer) at AT, for the idle collection.
    pub async fn tree_touch(&self, t: TreeId, at: i64) -> Result<(), StoreError> {
        self.apply(vec![Change::TreeTouch { tree: t, at }])
            .await?
            .outcomes()
            .map(drop)
    }

    /// The store opened again: every tree that is not seeding becomes `stale` (edits may have happened while no one
    /// watched); a seeding one seeds again on its next use.
    pub async fn trees_reopened(&self) -> Result<(), StoreError> {
        self.apply(vec![Change::TreesReopened])
            .await?
            .outcomes()
            .map(drop)
    }

    /// Set the tree's lifecycle state, with its reason.
    pub async fn tree_mark(&self, t: TreeId, state: TreeState) -> Result<(), StoreError> {
        self.apply(vec![Change::TreeMark { tree: t, state }])
            .await?
            .outcomes()
            .map(drop)
    }

    /// Drop the tree: its rows (each sweeping what only it named) and its registry row, in one transaction.
    pub async fn tree_drop(&self, t: TreeId) -> Result<(), StoreError> {
        self.apply(vec![Change::TreeDrop { tree: t }])
            .await?
            .outcomes()
            .map(drop)
    }

    /// Set VIEW's row of a file and, when no row named its `(path, blob)` yet, write that content's chunks and
    /// symbols; the pair the row named before is swept. The chunk ids of the content.
    pub async fn write_file(
        &self,
        view: View,
        row: FileRow,
        chunks: Vec<ChunkIn>,
        symbols: Vec<SymbolIn>,
    ) -> Result<Vec<i64>, StoreError> {
        self.write_file_with_refs(view, row, chunks, symbols, Vec::new())
            .await
    }

    /// [`CodeStore::write_file`] with the content's references.
    pub async fn write_file_with_refs(
        &self,
        view: View,
        row: FileRow,
        chunks: Vec<ChunkIn>,
        symbols: Vec<SymbolIn>,
        refs: Vec<RefIn>,
    ) -> Result<Vec<i64>, StoreError> {
        let out = self
            .apply(vec![Change::Put {
                view,
                row,
                content: Some(Content {
                    chunks,
                    symbols,
                    refs,
                    grams: None,
                }),
                force: false,
                edit_at: None,
            }])
            .await?
            .outcomes()?;
        Ok(chunks_of(out))
    }

    /// Remove VIEW's row of PATH; its content goes when no other row names it.
    pub async fn remove_file(&self, view: View, path: &str) -> Result<(), StoreError> {
        self.apply(vec![Change::Remove {
            view,
            path: path.to_string(),
        }])
        .await?
        .outcomes()
        .map(drop)
    }
}
