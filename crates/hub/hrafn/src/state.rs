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
use crate::snapshot::Change;
use crate::store::{CodeStore, KeyKind, StoreError};
use rusqlite::{Connection, OptionalExtension, params};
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
    /// The watcher's sequence when the pass's listing began: a row whose save is newer (`file.seq` above it) is not
    /// overwritten by the pass, which listed the file before that save. `u64::MAX`: no guard.
    pub mark: u64,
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
    // a path whose parse is still owed (a save wrote its row after the pass listed it) stays dirty for the next pass
    c.execute(
        "delete from dirty where seq <= ?1
           and path not in (select path from file where tree = 0 and owed = 1)",
        [served],
    )?;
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
    let changes = paths
        .iter()
        .map(|p| Change::Dirty {
            path: p.clone(),
            cause,
            at,
        })
        .collect();
    store.apply(changes).await?.outcomes().map(drop)
}

/// A pass over everything is due for CAUSE (a git change, an overflow) since AT. A git change after another moves the
/// time on (the gitdir's quiet is counted from the last); any other cause wins over git's.
pub async fn mark_due(store: &CodeStore, cause: Cause, at: i64) -> Result<(), StoreError> {
    Ok(store
        .writer()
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

/// How long from NOW (milliseconds) until [`due`] has something, when nothing is due yet: the quiet period a git change
/// or a save still has to run (a deadline that each new change moves), or a failed pass's retry. None when nothing
/// waits on time: the store is idle with no dirty path, or what is due is due now (or waits on `index.lock`, whose
/// removal the watcher announces).
pub async fn due_in(
    store: &CodeStore,
    now: i64,
    settle: &Settle,
    locked: bool,
) -> Result<Option<i64>, StoreError> {
    let (save, git) = (ms(settle.save), ms(settle.git));
    Ok(store
        .handle()
        .read(move |c| {
            let left = |at: i64| (at.saturating_sub(now)).max(0);
            Ok(match read_state(c)? {
                IndexState::Building { .. } => None,
                IndexState::Failed { retry_at, .. } => Some(left(retry_at)),
                IndexState::Due {
                    cause: Cause::Git,
                    at,
                } => (!locked).then(|| left(at.saturating_add(git))),
                IndexState::Due { .. } => None,
                IndexState::Idle => {
                    let oldest = c.query_row("select min(at) from dirty", [], |r| {
                        r.get::<_, Option<i64>>(0)
                    })?;
                    oldest.map(|at| left(at.saturating_add(save)))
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
        .writer()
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
            let mut st = c.prepare(concat!(
                "select f.path, max(f.edit_at) as at from file f
                 where f.edit_at >= ?1
                   and exists (select 1 from chunk k where k.parse = f.parse and k.embed = 1
                                 and not exists (select 1 from vc.chunk_vec v where v.key = k.key)",
                crate::index::not_skipped!("k.key", "0"),
                ") group by f.path
                 order by at desc, f.path"
            ))?;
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
    if let Err(w) = store.apply(vec![Change::IndexState(failed)]).await {
        tracing::warn!("search: tier 1's failure could not be stored: {w}");
    }
    Err(e)
}

/// A worktree's saves of PATHS, re-checked into TREE's rows, are an edit at AT: they are fresh in its view (a change
/// of the one writer, `snapshot.rs`).
pub async fn stamp_edits(
    store: &CodeStore,
    tree: crate::TreeId,
    paths: &[String],
    at: i64,
) -> Result<(), StoreError> {
    store
        .apply(vec![Change::EditStamp {
            tree,
            paths: paths.to_vec(),
            at,
        }])
        .await?
        .outcomes()
        .map(drop)
}

/// When a key a source failed on alone ([`SkipReason::Poison`]) is tried again: this after its first failure, doubled
/// after each next one, up to [`POISON_MAX`]. A text over the model's tokens or one the rules deny is never tried again
/// for its fingerprint (its key is its text: it cannot change).
pub const POISON_RETRY: Duration = Duration::from_secs(60 * 60);
pub const POISON_MAX: Duration = Duration::from_secs(24 * 60 * 60);

/// KEY of KIND is skipped for the fingerprint FP (hex) for REASON at NOW (milliseconds): a skip in force, its
/// attempts counted. The one writer of `key_state` with [`revive_keys`].
pub async fn skip_key(
    store: &CodeStore,
    fp: &str,
    kind: KeyKind,
    key: [u8; 32],
    reason: SkipReason,
    now: i64,
) -> Result<(), StoreError> {
    let fp = fp.to_string();
    Ok(store
        .writer()
        .write(move |c| {
            let attempts: i64 = c
                .query_row(
                    "select attempts from key_state where fp = ?1 and kind = ?2 and key = ?3",
                    params![fp, kind.as_i64(), key.as_slice()],
                    |r| r.get(0),
                )
                .optional()?
                .unwrap_or(0)
                + 1;
            let next_try: Option<i64> = match reason {
                SkipReason::Poison => {
                    let shift = u32::try_from(attempts - 1).unwrap_or(u32::MAX).min(16);
                    let wait = ms(POISON_RETRY).saturating_mul(1 << shift).min(ms(POISON_MAX));
                    Some(now.saturating_add(wait).max(1))
                }
                SkipReason::TooLong | SkipReason::Denied => None,
            };
            c.execute(
                "insert into key_state(fp, kind, key, reason, attempts, next_try) values (?1, ?2, ?3, ?4, ?5, ?6)
                 on conflict(fp, kind, key) do update set reason = ?4, attempts = ?5, next_try = ?6",
                params![
                    fp,
                    kind.as_i64(),
                    key.as_slice(),
                    reason.as_str(),
                    attempts,
                    next_try
                ],
            )?;
            Ok(())
        })
        .await?)
}

/// The skips of FP (hex) whose `next_try` has come by NOW are lifted: their keys are missing again (their attempts kept,
/// so a next failure waits longer). How many.
pub async fn revive_keys(store: &CodeStore, fp: &str, now: i64) -> Result<u32, StoreError> {
    let fp = fp.to_string();
    Ok(store
        .writer()
        .write(move |c| {
            let n = c.execute(
                "update key_state set next_try = 0 where fp = ?1 and next_try > 0 and next_try <= ?2",
                params![fp, now],
            )?;
            Ok(u32::try_from(n).unwrap_or(u32::MAX))
        })
        .await?)
}

/// The keys skipped for FP (hex) now (the skips in force), in key order.
pub async fn skipped(store: &CodeStore, fp: &str) -> Result<Vec<Skipped>, StoreError> {
    let fp = fp.to_string();
    Ok(store
        .handle()
        .read(move |c| {
            let mut st = c.prepare(
                "select kind, key, reason, attempts, next_try from key_state
                 where fp = ?1 and coalesce(next_try, 1) > 0 order by kind, key",
            )?;
            let rows = st
                .query_map([&fp], |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, Vec<u8>>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, i64>(3)?,
                        r.get::<_, Option<i64>>(4)?,
                    ))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows
                .into_iter()
                .filter_map(|(kind, key, reason, attempts, next_try)| {
                    Some(Skipped {
                        kind: if kind == 0 {
                            KeyKind::Chunk
                        } else {
                            KeyKind::Path
                        },
                        key: <[u8; 32]>::try_from(key.as_slice()).ok()?,
                        // a reason this build cannot read is a failure of the source on the key
                        reason: SkipReason::parse(&reason).unwrap_or(SkipReason::Poison),
                        attempts: u32::try_from(attempts).unwrap_or(u32::MAX),
                        next_try,
                    })
                })
                .collect())
        })
        .await?)
}
