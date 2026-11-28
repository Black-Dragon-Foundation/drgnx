//! Tier 1's state, one owner: the code store. Its writer is tier 1 alone ([`mark_dirty`], [`mark_due`], [`apply`]), and
//! everything else here is a query over the store.
//!
//! - **The dirty set** is the `dirty` table: a path the watcher saw change (or the catch-up at open found changed), its
//!   [`Cause`], when (`at`, milliseconds) and an edit stamp (`seq`). A pass that writes the path's rows removes its row in
//!   the same transaction; a pass that fails leaves it.
//! - **The pass** is [`IndexState`], one meta row (`tier1_state`): `Idle`, `Due{cause, at}` (a git change or an
//!   overflow waits), `Building{since}` (a pass runs; one that a kill ends resumes at the next open) or
//!   `Failed{failure, retry_at}`.
//! - **Fresh** is a query too: the files an edit's pass wrote (`file.edit_at`, within [`FRESH_WINDOW`]) whose keys a
//!   cache still lacks ([`fresh_of`]). Each cache answers for itself, so one fingerprint filled leaves the others' fresh.
//! - **A key's failures** are `key_state`: a key a source refused alone ([`SkipReason`]) is not missing again until its
//!   `next_try` (never, for a text over the model's tokens or one the rules deny).

use crate::cache::VectorCache;
use crate::files::Listed;
use crate::index::Refresh;
use crate::store::{CodeStore, KeyKind, StoreError};
use std::io;
use std::time::Duration;

/// How long an edit's files stay fresh (embedded first, past the battery and typing holds) after their pass.
pub const FRESH_WINDOW: Duration = Duration::from_secs(15 * 60);

/// Why a file is dirty, or why a pass runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Cause {
    /// A save the watcher saw (or a query's diff found, with git where it was).
    Edit,
    /// Git moved: a checkout, a commit, a reset.
    Git,
    /// The watcher lost events: everything is diffed.
    Overflow,
    /// A rule changed (`.drgnx/search.toml`, `search.rules`).
    Rule,
    /// A new chunker, parse or grammar: the rows are written again.
    Parse,
    /// The catch-up at open, or a first build.
    Startup,
}

impl Cause {
    pub fn as_str(self) -> &'static str {
        match self {
            Cause::Edit => "edit",
            Cause::Git => "git",
            Cause::Overflow => "overflow",
            Cause::Rule => "rule",
            Cause::Parse => "parse",
            Cause::Startup => "startup",
        }
    }

    pub fn parse(s: &str) -> Option<Cause> {
        Some(match s {
            "edit" => Cause::Edit,
            "git" => Cause::Git,
            "overflow" => Cause::Overflow,
            "rule" => Cause::Rule,
            "parse" => Cause::Parse,
            "startup" => Cause::Startup,
            _ => return None,
        })
    }
}

/// What failed a pass.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FailKind {
    /// The file list (git, the root) could not be read.
    List,
    /// The store refused a write.
    Store,
}

impl FailKind {
    pub fn as_str(self) -> &'static str {
        match self {
            FailKind::List => "list",
            FailKind::Store => "store",
        }
    }
}

/// A failed pass: its kind, and what the error said.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Failure {
    pub kind: FailKind,
    pub detail: String,
}

/// Tier 1's pass (the module's doc). Times are milliseconds since the epoch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IndexState {
    Idle,
    Due { cause: Cause, at: i64 },
    Building { since: i64 },
    Failed { failure: Failure, retry_at: i64 },
}

/// One row of the dirty set.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DirtyRow {
    pub path: String,
    pub cause: Cause,
    pub at: i64,
    pub seq: i64,
}

/// What is due now ([`due`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Due {
    /// A pass over everything, for this cause.
    All(Cause),
    /// These dirty paths have settled.
    Files(Vec<String>),
}

/// How long a change settles before its pass: a save, and the gitdir's quiet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Settle {
    pub save: Duration,
    pub git: Duration,
}

/// What a pass is: its cause (a file's dirty row says its own), the commit it builds from and its time.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pass {
    pub cause: Cause,
    pub head: Option<String>,
    pub at: i64,
}

/// Why a key is skipped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SkipReason {
    /// The rules deny its text to the source.
    Denied,
    /// Its text is over the model's tokens.
    TooLong,
    /// The source failed on it alone, while it answered the others.
    Poison,
}

impl SkipReason {
    pub fn as_str(self) -> &'static str {
        match self {
            SkipReason::Denied => "denied",
            SkipReason::TooLong => "too-long",
            SkipReason::Poison => "poison",
        }
    }

    pub fn parse(s: &str) -> Option<SkipReason> {
        Some(match s {
            "denied" => SkipReason::Denied,
            "too-long" => SkipReason::TooLong,
            "poison" => SkipReason::Poison,
            _ => return None,
        })
    }
}

/// One skipped key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Skipped {
    pub kind: KeyKind,
    pub key: [u8; 32],
    pub reason: SkipReason,
    pub attempts: u32,
    /// When it is missing again (milliseconds); none: never, for this fingerprint.
    pub next_try: Option<i64>,
}

/// PATHS are dirty for CAUSE since AT (milliseconds): one transaction.
pub async fn mark_dirty(
    _store: &CodeStore,
    _paths: &[String],
    _cause: Cause,
    _at: i64,
) -> Result<(), StoreError> {
    Ok(())
}

/// A pass over everything is due for CAUSE (a git change, an overflow) since AT.
pub async fn mark_due(_store: &CodeStore, _cause: Cause, _at: i64) -> Result<(), StoreError> {
    Ok(())
}

/// The dirty set, oldest first.
pub async fn dirty(_store: &CodeStore) -> Result<Vec<DirtyRow>, StoreError> {
    Ok(Vec::new())
}

/// The pass's state.
pub async fn index_state(_store: &CodeStore) -> Result<IndexState, StoreError> {
    Ok(IndexState::Idle)
}

/// What is due at NOW (milliseconds) under SETTLE: a pass over everything once a git change has been quiet for its
/// period with `index.lock` gone (LOCKED: it is there), an overflow or a startup at once; else the dirty paths whose last
/// change is a save's period old.
pub async fn due(
    _store: &CodeStore,
    _now: i64,
    _settle: &Settle,
    _locked: bool,
) -> Result<Option<Due>, StoreError> {
    Ok(None)
}

/// The catch-up at open: every path where LISTED and the base's rows differ (new, changed or gone) is marked dirty for
/// [`Cause::Startup`] at AT. A path dirty already keeps its row, so a second catch-up changes nothing. How many it marked.
pub async fn catch_up(_store: &CodeStore, _listed: &[Listed], _at: i64) -> Result<u32, StoreError> {
    Ok(0)
}

/// The files an edit's pass wrote since SINCE (milliseconds), newest first, whose keys CACHE lacks.
pub async fn fresh_of(
    _store: &CodeStore,
    _cache: &VectorCache,
    _since: i64,
) -> Result<Vec<String>, StoreError> {
    Ok(Vec::new())
}

/// Tier 1's pass over LISTED (the file list, or why it could not be read). See [`crate::index::refresh`].
pub async fn apply(
    store: &CodeStore,
    listed: io::Result<Vec<Listed>>,
    read: &(dyn Fn(&str) -> io::Result<Vec<u8>> + Sync),
    caches: &[&VectorCache],
    _pass: &Pass,
) -> Result<Refresh, StoreError> {
    let listed = listed?;
    crate::index::refresh(store, &listed, read, caches).await
}

/// KEY of KIND is skipped for the fingerprint FP (hex) for REASON at NOW (milliseconds).
pub async fn skip_key(
    _store: &CodeStore,
    _fp: &str,
    _kind: KeyKind,
    _key: [u8; 32],
    _reason: SkipReason,
    _now: i64,
) -> Result<(), StoreError> {
    Ok(())
}

/// The keys skipped for FP (hex).
pub async fn skipped(_store: &CodeStore, _fp: &str) -> Result<Vec<Skipped>, StoreError> {
    Ok(Vec::new())
}
