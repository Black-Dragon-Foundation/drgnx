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
    /// The base was rebuilt (a new chunker, parse or grammar): the tree's rows were dropped.
    Rebuilt,
    /// The index was reset: every row was dropped.
    Reset,
}

impl SeedWhy {
    const ALL: [SeedWhy; 5] = [
        SeedWhy::New,
        SeedWhy::Again,
        SeedWhy::BaseMoved,
        SeedWhy::Rebuilt,
        SeedWhy::Reset,
    ];

    /// The reason's name (`tree.why`).
    pub fn as_str(self) -> &'static str {
        match self {
            SeedWhy::New => "new",
            SeedWhy::Again => "again",
            SeedWhy::BaseMoved => "base-moved",
            SeedWhy::Rebuilt => "rebuilt",
            SeedWhy::Reset => "reset",
        }
    }
}

/// How far a tree's rows are made: the part of its state that the store keeps, written by the one writer
/// ([`crate::snapshot`]). Whether they are as new as the tree's files is not a fact of the store: the hub that watches the
/// tree knows it, and a hub that starts again knows it of no tree.
///
/// The exits: `Seeding` ends in `Seeded` (the seed's last write) or starts over (a seed cut short seeds again on the
/// tree's next use); `Seeded` goes back to `Seeding` when the rows are dropped. Each ends in a drop of the tree.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TreeStage {
    Seeding(SeedWhy),
    Seeded,
}

impl TreeStage {
    /// The stage's name (`tree.state`).
    pub fn as_str(self) -> &'static str {
        match self {
            TreeStage::Seeding(_) => "seeding",
            TreeStage::Seeded => "seeded",
        }
    }

    /// The reason's name (`tree.why`); none for `Seeded`.
    pub fn why(self) -> Option<&'static str> {
        match self {
            TreeStage::Seeding(why) => Some(why.as_str()),
            TreeStage::Seeded => None,
        }
    }

    /// The stage that the columns `state` and `why` name; none for a pair this build does not know (or a reason missing).
    pub fn parse(state: &str, why: Option<&str>) -> Option<TreeStage> {
        match (state, why) {
            ("seeded", None) => Some(TreeStage::Seeded),
            ("seeding", Some(why)) => SeedWhy::ALL
                .into_iter()
                .find(|w| w.as_str() == why)
                .map(TreeStage::Seeding),
            _ => None,
        }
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
    pub stage: TreeStage,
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
        stage: TreeStage::parse(&state, why.as_deref())
            .unwrap_or(TreeStage::Seeding(SeedWhy::Again)),
        last_used: r.get(9)?,
    })
}

impl CodeStore {
    /// Register the worktree KEY at ROOT (or find it, its root, git dir and door updated). A new tree starts in
    /// `seeding`. It is a use of the tree now, for the idle collection, in the same write. Its id.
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
                at: crate::index::now_secs().saturating_mul(1000),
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

    /// The tree's rows are being made from the start, for WHY (its seed's last write makes it `seeded`).
    pub async fn tree_seeding(&self, t: TreeId, why: SeedWhy) -> Result<(), StoreError> {
        self.apply(vec![Change::TreeSeeding { tree: t, why }])
            .await?
            .outcomes()
            .map(drop)
    }

    /// Drop the tree that ROW names: its rows (each sweeping what only it named) and its registry row, in one transaction.
    /// False, and nothing is dropped, when it was used (or dropped) since ROW was read.
    pub async fn tree_drop(&self, row: &TreeRow) -> Result<bool, StoreError> {
        let out = self
            .apply(vec![Change::TreeDrop {
                tree: row.id,
                last_used: row.last_used,
            }])
            .await?
            .outcomes()?;
        Ok(!out.contains(&Outcome::Refused))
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
