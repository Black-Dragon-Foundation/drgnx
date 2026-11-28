//! Tier 1's state, one owner: the code store. Its writer is tier 1 alone ([`mark_dirty`], [`mark_due`], [`apply`]), and
//! everything else here is a query over the store.
//!
//! - **The dirty set** is the `dirty` table: a path the watcher saw change (or the catch-up at open found changed), its
//!   [`Cause`], when (`at`, milliseconds) and an edit stamp (`seq`). A pass that writes the path's rows removes its row in
//!   the same transaction; a pass that fails leaves it.
//! - **The pass** is [`IndexState`], one meta row (`tier1_state`): `Idle`, `Due{cause, at}` (a git change or an
//!   overflow waits), `Building{since}` (a pass runs; one that a kill ends resumes at the next open) or
//!   `Failed{failure, retry_at}`. A pass writes its files in batches, each one transaction holding whole files (the row,
//!   its chunks, symbols, references and path keys), so a kill between two leaves whole files and `Building`; the next
//!   pass over the same listing ends where an uncut one ends. The dirty rows a pass served go in its last transaction.
//! - **The restart story:** `Idle` and `Due` stay; `Building` is due at once (the pass resumes); `Failed` is due at its
//!   `retry_at`. The catch-up at open ([`catch_up`]) marks what changed while the hub was down; a second marks nothing.
//! - **Fresh** is a query too: the files an edit's pass wrote (`file.edit_at`, within [`FRESH_WINDOW`]) whose keys a
//!   cache still lacks ([`fresh_of`]). Each cache answers for itself, so one fingerprint filled leaves the others' fresh.
//! - **A key's failures** are `key_state`: a key a source refused alone ([`SkipReason`]) is not missing again until its
//!   `next_try` (never, for a text over the model's tokens or one the rules deny).

use crate::cache::VectorCache;
use crate::files::Listed;
use crate::index::Refresh;
use crate::store::{CodeStore, KeyKind, StoreError};
use rusqlite::{Connection, params};
use std::collections::{HashMap, HashSet};
use std::io;
use std::time::Duration;

/// How long an edit's files stay fresh (embedded first, past the battery and typing holds) after their pass.
pub const FRESH_WINDOW: Duration = Duration::from_secs(15 * 60);

/// How long a failed pass waits before it is tried again.
pub const RETRY: Duration = Duration::from_secs(30);

/// The meta row of [`IndexState`].
const META_STATE: &str = "tier1_state";

fn ms(d: Duration) -> i64 {
    i64::try_from(d.as_millis()).unwrap_or(i64::MAX)
}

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

    pub fn parse(s: &str) -> Option<FailKind> {
        Some(match s {
            "list" => FailKind::List,
            "store" => FailKind::Store,
            _ => return None,
        })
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

/// The pass's state as its meta row has it.
fn encode(s: &IndexState) -> String {
    match s {
        IndexState::Idle => "idle".into(),
        IndexState::Due { cause, at } => format!("due {} {at}", cause.as_str()),
        IndexState::Building { since } => format!("building {since}"),
        IndexState::Failed { failure, retry_at } => {
            format!(
                "failed {} {retry_at} {}",
                failure.kind.as_str(),
                failure.detail
            )
        }
    }
}

/// The meta row's state. A row this build cannot read is a pass to run again (`Building`), never a silent `Idle`.
fn decode(v: Option<&str>) -> IndexState {
    let Some(v) = v else {
        return IndexState::Idle;
    };
    let mut w = v.splitn(4, ' ');
    let num = |s: Option<&str>| s.and_then(|s| s.parse::<i64>().ok());
    let s = match w.next() {
        Some("idle") => Some(IndexState::Idle),
        Some("due") => w
            .next()
            .and_then(Cause::parse)
            .zip(num(w.next()))
            .map(|(cause, at)| IndexState::Due { cause, at }),
        Some("building") => num(w.next()).map(|since| IndexState::Building { since }),
        Some("failed") => {
            let kind = w.next().and_then(FailKind::parse);
            let retry_at = num(w.next());
            kind.zip(retry_at)
                .map(|(kind, retry_at)| IndexState::Failed {
                    failure: Failure {
                        kind,
                        detail: w.next().unwrap_or_default().to_string(),
                    },
                    retry_at,
                })
        }
        _ => None,
    };
    s.unwrap_or(IndexState::Building { since: 0 })
}

pub(crate) fn read_state(c: &Connection) -> urdr::Result<IndexState> {
    Ok(decode(urdr::meta(c, META_STATE)?.as_deref()))
}

pub(crate) fn write_state(c: &Connection, s: &IndexState) -> urdr::Result<()> {
    c.execute(
        "insert or replace into meta(key, value) values (?1, ?2)",
        params![META_STATE, encode(s)],
    )?;
    Ok(())
}

/// The next edit stamp.
fn next_seq(c: &Connection) -> urdr::Result<i64> {
    Ok(
        c.query_row("select coalesce(max(seq), 0) + 1 from dirty", [], |r| {
            r.get(0)
        })?,
    )
}

/// PATH is dirty for CAUSE since AT, inside the caller's transaction (its stamp is the newest).
pub(crate) fn mark(c: &Connection, path: &str, cause: Cause, at: i64) -> urdr::Result<()> {
    let seq = next_seq(c)?;
    c.prepare(
        "insert into dirty(path, cause, at, seq) values (?1, ?2, ?3, ?4)
         on conflict(path) do update set cause = excluded.cause, at = excluded.at, seq = excluded.seq",
    )?
    .execute(params![path, cause.as_str(), at, seq])?;
    Ok(())
}

/// The dirty rows: path to cause, and the newest stamp.
pub(crate) fn dirty_causes(c: &Connection) -> urdr::Result<(HashMap<String, Cause>, i64)> {
    let mut st = c.prepare("select path, cause from dirty")?;
    let rows = st
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
        .collect::<Result<Vec<_>, _>>()?;
    let max: i64 = c.query_row("select coalesce(max(seq), 0) from dirty", [], |r| r.get(0))?;
    Ok((
        rows.into_iter()
            .map(|(p, k)| (p, Cause::parse(&k).unwrap_or(Cause::Startup)))
            .collect(),
        max,
    ))
}

/// The end of a pass that served the dirty rows up to stamp SERVED, inside its last transaction: those rows go, and the
/// pass is `Idle`, unless a change came while it ran (a `Due` newer than the pass stays).
pub(crate) fn end_pass(c: &Connection, served: i64, pass: &Pass) -> urdr::Result<()> {
    c.execute("delete from dirty where seq <= ?1", [served])?;
    let next = match read_state(c)? {
        s @ IndexState::Due { at, .. } if at > pass.at => s,
        _ => IndexState::Idle,
    };
    write_state(c, &next)
}

/// PATHS are dirty for CAUSE since AT (milliseconds): one transaction.
pub async fn mark_dirty(
    store: &CodeStore,
    paths: &[String],
    cause: Cause,
    at: i64,
) -> Result<(), StoreError> {
    let paths = paths.to_vec();
    Ok(store
        .handle()
        .write(move |c| {
            for p in &paths {
                mark(c, p, cause, at)?;
            }
            Ok(())
        })
        .await?)
}

/// A pass over everything is due for CAUSE (a git change, an overflow) since AT. A git change after another moves the
/// time on (the gitdir's quiet is counted from the last); any other cause wins over git's.
pub async fn mark_due(store: &CodeStore, cause: Cause, at: i64) -> Result<(), StoreError> {
    Ok(store
        .handle()
        .write(move |c| {
            let next = match read_state(c)? {
                IndexState::Due {
                    cause: was,
                    at: then,
                } => IndexState::Due {
                    cause: if cause == Cause::Git { was } else { cause },
                    at: then.max(at),
                },
                _ => IndexState::Due { cause, at },
            };
            write_state(c, &next)
        })
        .await?)
}

/// The dirty set, oldest first.
pub async fn dirty(store: &CodeStore) -> Result<Vec<DirtyRow>, StoreError> {
    Ok(store
        .handle()
        .read(|c| {
            let mut st = c.prepare("select path, cause, at, seq from dirty order by at, seq")?;
            let rows = st
                .query_map([], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, i64>(2)?,
                        r.get::<_, i64>(3)?,
                    ))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows
                .into_iter()
                .map(|(path, cause, at, seq)| DirtyRow {
                    path,
                    cause: Cause::parse(&cause).unwrap_or(Cause::Startup),
                    at,
                    seq,
                })
                .collect())
        })
        .await?)
}

/// The pass's state.
pub async fn index_state(store: &CodeStore) -> Result<IndexState, StoreError> {
    Ok(store.handle().read(read_state).await?)
}

/// What is due at NOW (milliseconds) under SETTLE: a pass over everything once a git change has been quiet for its
/// period with `index.lock` gone (LOCKED: it is there), an overflow or a startup at once, a pass a kill cut at once, a
/// failed one at its retry; else the dirty paths whose last change is a save's period old.
pub async fn due(
    store: &CodeStore,
    now: i64,
    settle: &Settle,
    locked: bool,
) -> Result<Option<Due>, StoreError> {
    let (save, git) = (ms(settle.save), ms(settle.git));
    Ok(store
        .handle()
        .read(move |c| {
            Ok(match read_state(c)? {
                IndexState::Building { .. } => Some(Due::All(Cause::Startup)),
                IndexState::Failed { retry_at, .. } => {
                    (now >= retry_at).then_some(Due::All(Cause::Startup))
                }
                IndexState::Due {
                    cause: Cause::Git,
                    at,
                } => (!locked && now >= at.saturating_add(git)).then_some(Due::All(Cause::Git)),
                IndexState::Due { cause, .. } => Some(Due::All(cause)),
                IndexState::Idle => {
                    let mut st =
                        c.prepare("select path from dirty where at <= ?1 order by at, seq")?;
                    let paths = st
                        .query_map([now.saturating_sub(save)], |r| r.get::<_, String>(0))?
                        .collect::<Result<Vec<_>, _>>()?;
                    (!paths.is_empty()).then_some(Due::Files(paths))
                }
            })
        })
        .await?)
}

/// The catch-up at open: every path where LISTED and the base's rows differ (new, changed or gone) is marked dirty for
/// [`Cause::Startup`] at AT. A path dirty already keeps its row, so a second catch-up changes nothing. How many it marked.
pub async fn catch_up(store: &CodeStore, listed: &[Listed], at: i64) -> Result<u32, StoreError> {
    let now: HashMap<String, String> = listed
        .iter()
        .map(|l| (l.path.clone(), l.blob.clone()))
        .collect();
    Ok(store
        .handle()
        .write(move |c| {
            let known = crate::index::known_blobs(c)?;
            let (dirty, _) = dirty_causes(c)?;
            let mut changed: Vec<&String> = now
                .iter()
                .filter(|(p, b)| known.get(*p) != Some(*b))
                .map(|(p, _)| p)
                .chain(known.keys().filter(|p| !now.contains_key(*p)))
                .filter(|p| !dirty.contains_key(*p))
                .collect::<HashSet<_>>()
                .into_iter()
                .collect();
            changed.sort();
            for p in &changed {
                mark(c, p, Cause::Startup, at)?;
            }
            Ok(u32::try_from(changed.len()).unwrap_or(u32::MAX))
        })
        .await?)
}

/// The files an edit wrote since SINCE (milliseconds), newest first, whose keys CACHE lacks: the base's that an edit's
/// pass wrote, and a worktree's that its saves re-checked ([`stamp_edits`]).
pub async fn fresh_of(
    store: &CodeStore,
    cache: &VectorCache,
    since: i64,
) -> Result<Vec<String>, StoreError> {
    store
        .attach_cache(cache.path(), move |c| {
            let mut st = c.prepare(
                "select f.path, max(f.edit_at) as at from file f
                 where f.edit_at >= ?1
                   and exists (select 1 from chunk k where k.path = f.path and k.blob = f.blob and k.embed = 1
                                 and not exists (select 1 from vc.chunk_vec v where v.key = k.key))
                 group by f.path
                 order by at desc, f.path",
            )?;
            let rows = st
                .query_map([since], |r| r.get::<_, String>(0))?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })
        .await
}

/// Tier 1's pass over LISTED (the file list, or why it could not be read), the one writer of the base's rows: see
/// [`crate::index::refresh`] for what it writes. A file whose bytes read now are not those its listing hashed
/// (`Listed::digest`) is left as it was and stays dirty. A pass that fails is `Failed`, typed, with its retry; the
/// dirty rows stay.
pub async fn apply(
    store: &CodeStore,
    listed: io::Result<Vec<Listed>>,
    read: &(dyn Fn(&str) -> io::Result<Vec<u8>> + Sync),
    caches: &[&VectorCache],
    pass: &Pass,
) -> Result<Refresh, StoreError> {
    let out = match listed {
        Ok(listed) => crate::index::pass(store, &listed, read, caches, pass)
            .await
            .map(|(r, _)| r)
            .map_err(|e| (FailKind::Store, e)),
        Err(e) => Err((FailKind::List, StoreError::from(e))),
    };
    let Err((kind, e)) = out else {
        return out.map_err(|(_, e)| e);
    };
    let failed = IndexState::Failed {
        failure: Failure {
            kind,
            detail: e.to_string(),
        },
        retry_at: pass.at.saturating_add(ms(RETRY)),
    };
    if let Err(w) = store.handle().write(move |c| write_state(c, &failed)).await {
        tracing::warn!("search: tier 1's failure could not be stored: {w}");
    }
    Err(e)
}

/// A worktree's saves of PATHS, re-checked into TREE's rows, are an edit at AT: they are fresh in its view. (Its
/// overlay's freshness is its own batch: the overlay's writer takes this over.)
pub async fn stamp_edits(
    store: &CodeStore,
    tree: crate::TreeId,
    paths: &[String],
    at: i64,
) -> Result<(), StoreError> {
    let paths = paths.to_vec();
    Ok(store
        .handle()
        .write(move |c| {
            let mut st = c.prepare("update file set edit_at = ?3 where tree = ?1 and path = ?2")?;
            for p in &paths {
                st.execute(params![tree.0, p, at])?;
            }
            Ok(())
        })
        .await?)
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
