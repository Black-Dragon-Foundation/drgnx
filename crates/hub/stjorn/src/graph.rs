//! The graph store's methods the front serves (docs/develop/store.md; docs/develop/hub.md, "The store").
//!
//! - **The tracker scan's door** (Urdr Task 15a): `graph/put-parsed` and `graph/record`, each one request of the graph
//!   writer, applied by [`norn::parsed`] with the deny-list in force at the call. Projects are resolved before the
//!   write (git, on a blocking thread, never under the writer's lock); a put is `scan:<root>` (class `system`), a
//!   record the caller's, keyed by its `collected` key.
//! - **The store's methods for the user** (Urdr Task 15b; storage §6.6): reads (`graph/entity`, `neighbors`, `path`,
//!   `history`, `sql`), history's writes (`graph/revert`, `graph/proposed`), `graph/excise`, `graph/grants`, the
//!   copies (`export`, `import`, `backup`), the settings (`graph/settings`, `graph/privacy`) and the tracker for the
//!   editor (`tasks/*`). Every one is user class at the registry; the writes are the caller's tx (`coord::tx_meta`:
//!   the editor's `user`), so the store's own class rules (grants and `setting:*` keys are the user's) apply again.
//! - **The settings' history** (unified-settings Task 24): `settings/record`, the editor's report of a settings file's
//!   write, one tx of kind `option` per call ([`norn::write::options`]).
//! - **Cards** ([`settle`]): an `access` card settles into a grant (`session`, `project`, `profile`) or nothing
//!   (`refuse`, `resolved`), a `close` card into done (`accept`, at the version the card names) or a notice
//!   (`reject`, `resolved`). The requester hears either way.
//! - **Errors** as the front's other writes: a refusal is `invalid-params` with its text, a newer file `schema`, the
//!   rest `internal`; what only the user may do, asked by another class, is `not-allowed`.

mod copies;
mod follow_ups;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use crate::coord::{self, Writer};
use crate::dispatch::Caller;
use norn::deny::{DenyList, may_export, may_import};
use norn::grants::{self, Access, What, Who};
use norn::parsed;
use norn::project::{self, ProjectCache};
use norn::scope::{self, Caller as StoreCaller};
use norn::store::{CoordError, WTx};
use norn::tools::{Coord, GraphStore, ToolSets};
use norn::tracker::{self, TaskAnswer, TaskOp};
use norn::write::options as write_options;
use norn::write::{cards, messages, notices};
use runstav::methods::Params;
use runstav::methods::coord::Settled;
use runstav::methods::graph as api;
use runstav::methods::settings as settings_api;
use runstav::methods::tasks as tasks_api;
use runstav::wire::{Error, ErrorCode};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use urdr::Connection;
use urdr::graph::entity::{self, Ent};
use urdr::graph::schema::SENTINEL;
use urdr::graph::walk::{self, Seen};
use urdr::graph::writer::Blocker;
use urdr::graph::{
    Class as TxClass, Tx, TxMeta, WriteError, WriterHandle, Written, backup, compact, excise,
    export, hist, link, search, sqlro,
};

/// Where the store's other files are (set by the server once the store is open).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoreDirs {
    /// The user's home (the personal-notes deny-list).
    pub home: PathBuf,
    /// drgnx's config folder (`personal-notes-allow.json`).
    pub config: PathBuf,
    /// `<state>/hub` (the session transcripts in `sessions/`).
    pub hub: PathBuf,
}

fn error(code: ErrorCode, message: impl ToString, path: Option<&str>) -> Error {
    Error {
        code,
        message: message.to_string(),
        path: path.map(str::to_owned),
    }
}

fn internal(message: impl ToString) -> Error {
    error(ErrorCode::Internal, message, None)
}

fn invalid(path: &str, message: impl ToString) -> Error {
    error(ErrorCode::InvalidParams, message, Some(path))
}

fn not_allowed(path: &str, message: impl ToString) -> Error {
    error(ErrorCode::NotAllowed, message, Some(path))
}

fn refused(text: impl Into<String>) -> CoordError {
    CoordError::Refused(text.into())
}

/// A graph writer's error as the method answers it.
fn fail(e: WriteError) -> Error {
    let (code, message) = match &e {
        WriteError::Refused(text) => (ErrorCode::InvalidParams, text.clone()),
        WriteError::Conflict(_) => (ErrorCode::InvalidParams, e.to_string()),
        WriteError::ReadOnly { .. } => (ErrorCode::Schema, e.to_string()),
        WriteError::Retryable(_) => (ErrorCode::Internal, "work.db is busy; retry".into()),
        WriteError::NotReady(text) => (ErrorCode::Internal, text.clone()),
        WriteError::Closed | WriteError::Sql(_) => {
            tracing::warn!("a graph write failed: {e}");
            (ErrorCode::Internal, e.to_string())
        }
    };
    error(code, message, None)
}

/// Seconds since the epoch.
fn now() -> f64 {
    crate::clock::wall_secs()
}

/// A wire number as the store's integer.
fn int(n: u64) -> i64 {
    i64::try_from(n).unwrap_or(i64::MAX)
}

fn show(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    saman::lock(m)
}

fn opt<T>(r: Result<T, urdr::SqliteError>) -> Result<Option<T>, urdr::SqliteError> {
    match r {
        Ok(v) => Ok(Some(v)),
        Err(urdr::SqliteError::QueryReturnedNoRows) => Ok(None),
        Err(e) => Err(e),
    }
}

/// The hub's graph store and the deny-list in force now.
fn store(tools: &Coord) -> Result<(GraphStore, Arc<DenyList>), Error> {
    let g = tools
        .graph()
        .cloned()
        .ok_or_else(|| internal("the graph store is not open"))?;
    let deny = tools
        .deny()
        .ok_or_else(|| internal("the graph store is not open"))?;
    Ok((g, deny))
}

/// `<data>`: work.db's folder.
fn data_dir(g: &GraphStore) -> PathBuf {
    g.writer
        .path()
        .parent()
        .map_or_else(|| PathBuf::from("."), Path::to_path_buf)
}

/// DIRS resolved to projects (git), on a blocking thread; an error naming git when it cannot answer for one.
async fn resolve(dirs: Vec<PathBuf>) -> Result<ProjectCache, Error> {
    if dirs.is_empty() {
        return Ok(ProjectCache::default());
    }
    crate::clock::blocking(move || {
        let mut cache = ProjectCache::default();
        for d in &dirs {
            cache.fill(d).map_err(|e| e.to_string())?;
        }
        Ok::<_, String>(cache)
    })
    .await
    .map_err(|e| internal(e.to_string()))?
    .map_err(internal)
}

/// The project of DIR, its error as the sentence the callers carry (`eykt::project::project_of`).
pub(crate) async fn project_of(dir: &Path) -> Result<Option<project::ProjectRef>, String> {
    eykt::project::project_of(dir)
        .await
        .map_err(|e| e.to_string())
}

/// F in one request of WRITER after its `tx` row from META; a writer that is not open runs its tick (the opening
/// rule again) first, as the coordination store does.
async fn write<R, F>(writer: &WriterHandle, meta: TxMeta, f: F) -> Result<Written<R>, Error>
where
    R: Serialize + DeserializeOwned + Send + 'static,
    F: for<'t, 'c> FnOnce(&'t mut Tx<'c>) -> Result<R, WriteError> + Send + 'static,
{
    if !writer.status().open {
        writer.tick().await;
    }
    writer.write(meta, f).await.map_err(fail)
}

/// F on the store's read connection.
async fn read<R: Send + 'static>(
    w: &Writer,
    f: impl FnOnce(&Connection) -> Result<R, CoordError> + Send + 'static,
) -> Result<R, Error> {
    w.db.read(f).await.map_err(coord::fail)
}

/// What a write that is taken back answers to its writer (the caller never sees it).
const UNDONE: &str = "taken back: nothing written";

/// F in one transaction of CALLER's: kept when F says so, else rolled back (a revert that is blocked, a `cascade`
/// look) with F's answer all the same.
async fn write_or_undo<R: Send + 'static>(
    w: &Writer,
    caller: &Caller,
    method: &'static str,
    f: impl FnOnce(&mut WTx<'_>) -> Result<(R, bool), CoordError> + Send + 'static,
) -> Result<R, Error> {
    let slot: Arc<Mutex<Option<R>>> = Arc::new(Mutex::new(None));
    let theirs = slot.clone();
    let r = w
        .write(caller, method, move |tx| {
            let (v, keep) = f(tx)?;
            if keep {
                return Ok(v);
            }
            *lock(&theirs) = Some(v);
            Err(refused(UNDONE))
        })
        .await;
    match r {
        Ok(v) => Ok(v),
        Err(e) => lock(&slot).take().ok_or_else(|| coord::fail(e)),
    }
}

/// The store's methods (`graph/*`, `tasks/*`) when PARAMS is one; any other method's params come back.
pub async fn serve(
    w: &Writer,
    tools: &Coord,
    dirs: Option<&StoreDirs>,
    hub: &Arc<hattr::Settings>,
    caller: &Caller,
    params: Params,
) -> Result<Result<Value, Error>, Box<Params>> {
    Ok(match params {
        Params::GraphPutParsed(p) => put_parsed(w, tools, p).await,
        Params::GraphRecord(p) => record(w, tools, caller, p).await,
        Params::GraphEntity(p) => entity_of(w, p).await,
        Params::GraphNeighbors(p) => neighbors(w, tools, p).await,
        Params::GraphPath(p) => path(w, tools, p).await,
        Params::GraphHistory(p) => history(w, p).await,
        Params::GraphRevert(p) => revert(w, caller, p).await,
        Params::GraphExcise(p) => excise_of(w, dirs, caller, p).await,
        Params::GraphGrants(p) => grants_of(w, caller, p).await,
        Params::GraphProposed(p) => proposed(w, caller, p).await,
        Params::GraphSql(p) => sql(tools, p).await,
        Params::GraphExport(p) => export_of(w, tools, p).await,
        Params::GraphImport(p) => import(w, tools, p).await,
        Params::GraphBackup(_) => backup_now(tools, dirs).await,
        Params::GraphCompact(p) => compact_of(w, tools, caller, p).await,
        Params::GraphScrub(_) => scrub_of(w).await,
        Params::GraphSettings(p) => settings(hub, caller, p).await,
        Params::GraphPrivacy(p) => privacy(w, tools, dirs, p).await,
        Params::SettingsRecord(p) => settings_record(w, tools, caller, p).await,
        // here rather than in crate::coord: a settings card's allowed change is proposed through the tools
        Params::CardsSettle(p) => {
            let choice = p.choice.as_str().to_owned();
            settle_with(w, Some(tools), caller, int(p.card), choice, now()).await
        }
        Params::TasksReady(p) => tasks_ready(w, p).await,
        Params::TasksFind(p) => tasks_find(w, p).await,
        Params::TasksWrite(p) => tasks_write(w, caller, p).await,
        other => return Err(Box::new(other)),
    })
}

// ------------------------------------------------------------------------------------- the tracker scan's door

/// `graph/put-parsed`.
pub async fn put_parsed(
    w: &Writer,
    tools: &Coord,
    p: api::PutParsedParams,
) -> Result<Value, Error> {
    let (g, deny) = store(tools)?;
    let req = Arc::new(p);
    let (d, r) = (deny, req.clone());
    let dirs = g
        .pool
        .with(move |conn| parsed::dirs(conn, &d, &r))
        .await
        .map_err(|e| internal(e.to_string()))?
        .map_err(|e| internal(e.to_string()))?;
    let mut projects = resolve(dirs.into_iter().collect()).await?;
    #[cfg(test)]
    hooks::between_resolve_and_write(g.writer.path()).await;
    let req = Arc::try_unwrap(req).unwrap_or_else(|r| (*r).clone());
    let actor = match &req.root {
        Some(root) => format!("scan:{}", root.as_str()),
        None => "scan".into(),
    };
    let meta = TxMeta::new(actor, TxClass::System, "scan");
    // The list in force when the write runs, not the one read before the resolve: the one writer orders this write
    // after a revoke's excise, which a list read earlier would undo (call 8).
    let now = g.deny.clone();
    let written = write(&g.writer, meta, move |tx| {
        let deny = now.read().unwrap_or_else(PoisonError::into_inner).clone();
        parsed::put_with(tx, &deny, &mut projects, req)
    })
    .await?;
    w.signals.wrote();
    Ok(json!(written.value))
}

/// `graph/record`.
pub async fn record(
    w: &Writer,
    tools: &Coord,
    caller: &Caller,
    p: api::RecordParams,
) -> Result<Value, Error> {
    let (g, deny) = store(tools)?;
    let mut projects = resolve(parsed::record_dir(&deny, &p).into_iter().collect()).await?;
    #[cfg(test)]
    hooks::between_resolve_and_write(g.writer.path()).await;
    let mut meta = coord::tx_meta(caller, "graph/record");
    meta.req = p.collected.as_ref().map(|k| k.to_string());
    // As in `put_parsed`: the list in force when the write runs.
    let now = g.deny.clone();
    let written = write(&g.writer, meta, move |tx| {
        let deny = now.read().unwrap_or_else(PoisonError::into_inner).clone();
        parsed::record(tx, &deny, &mut projects, p)
    })
    .await?;
    if !written.replayed {
        w.signals.wrote();
    }
    Ok(json!(written.value))
}

/// `settings/record` (unified-settings Task 24; design §12): one write of a settings file as one tx of the editor's on
/// kind `option` (`norn::write::options`), keyed by the call's `req`, in the project its ids name (read before the
/// write, checked again in it).
async fn settings_record(
    w: &Writer,
    tools: &Coord,
    caller: &Caller,
    p: settings_api::RecordParams,
) -> Result<Value, Error> {
    for (i, c) in p.changes.iter().enumerate() {
        if let Err(e) = norn::options::parse_id(&c.id) {
            return Err(invalid(
                &format!("changes[{i}].id"),
                format!("not an option id ({e})"),
            ));
        }
    }
    let (g, _) = store(tools)?;
    let changes = p.changes.clone();
    let project = g
        .pool
        .with(move |conn| write_options::project_of(conn, &changes))
        .await
        .map_err(|e| internal(e.to_string()))?
        .map_err(fail)?;
    let meta = write_options::meta(coord::tx_meta(caller, "settings/record"), &p, project);
    let written = write(&g.writer, meta, move |tx| {
        write_options::record(tx, &p.changes)
    })
    .await?;
    if !written.replayed {
        w.signals.wrote();
    }
    Ok(json!(settings_api::RecordAnswer { tx: written.tx }))
}

/// `settings/confirm` (unified-settings Task 32; design §13): the editor's answer to `settings/proposed`, settled in
/// one user tx: `ok` accepts the agent's proposed tx, else it is reverted (`blocked`, and nothing written, when a later
/// change of the same setting came first). Only a proposed tx of `settings_change`; the agent gets a message either
/// way.
pub async fn settings_confirm(
    w: &Writer,
    caller: &Caller,
    p: settings_api::ConfirmParams,
) -> Result<Value, Error> {
    let t = int(p.tx);
    let (ok, error) = (p.ok, p.error.map(|e| e.into_inner()));
    let now = now();
    let state = write_or_undo(w, caller, "settings/confirm", move |tx| {
        let row = opt(tx.sql().query_row(
            "select actor, tool, state from tx where id = ?1",
            [t],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, Option<String>>(1)?,
                    r.get::<_, String>(2)?,
                ))
            },
        ))?;
        let Some((actor, tool, state)) = row else {
            return Err(refused(format!("no tx {t}")));
        };
        if tool.as_deref() != Some(norn::tools::settings::PROPOSED_TOOL) || state != "proposed" {
            return Err(refused(format!(
                "tx {t} is not an agent's proposed settings change"
            )));
        }
        let names: Vec<String> = tx
            .sql()
            .prepare(
                "select id from entity where updated_tx = ?1 \
                 or n in (select n from entity_hist where tx_from = ?1) order by id",
            )?
            .query_map([t], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        let what = names.join(", ");
        let (state, said) = match hist::settle_proposed(tx, &[t], ok)? {
            hist::Revert::Blocked { .. } => (
                settings_api::ConfirmState::Blocked,
                format!(
                    "refused by the editor, but a later change of {what} came first: nothing undone"
                ),
            ),
            hist::Revert::Done { .. } if ok => (
                settings_api::ConfirmState::Accepted,
                format!("{what} applied"),
            ),
            hist::Revert::Done { .. } => (
                settings_api::ConfirmState::Reverted,
                format!(
                    "the editor refused {what} ({}); it is undone",
                    error.as_deref().unwrap_or("no reason given")
                ),
            ),
        };
        let keep = state != settings_api::ConfirmState::Blocked;
        if keep {
            messages::send(
                tx,
                messages::Send {
                    job: None,
                    sender: None,
                    recipient: actor,
                    text: format!("your settings change (tx {t}): {said}"),
                    seen: None,
                    answers: None,
                    question: false,
                },
                now,
            )?;
        }
        Ok((state, keep))
    })
    .await?;
    w.signals.wrote();
    Ok(json!(settings_api::ConfirmAnswer { state }))
}

/// The test seam between a put's or a record's resolve (git, seconds) and its write: a test holds one there.
#[cfg(test)]
mod hooks {
    use std::path::{Path, PathBuf};
    use std::sync::Mutex;

    use tokio::sync::oneshot;

    type Armed = (PathBuf, oneshot::Sender<()>, oneshot::Receiver<()>);

    static ARMED: Mutex<Vec<Armed>> = Mutex::new(Vec::new());

    /// The next put or record on the store at DB stops after its resolve: the first answer says it got there, and
    /// it goes on when the second is sent.
    pub(super) fn arm(db: &Path) -> (oneshot::Receiver<()>, oneshot::Sender<()>) {
        let (reached, told) = oneshot::channel();
        let (go, wait) = oneshot::channel();
        saman::lock(&ARMED).push((db.to_path_buf(), reached, wait));
        (told, go)
    }

    pub(super) async fn between_resolve_and_write(db: &Path) {
        let armed = {
            let mut armed = saman::lock(&ARMED);
            armed
                .iter()
                .position(|(p, _, _)| p == db)
                .map(|i| armed.remove(i))
        };
        if let Some((_, reached, wait)) = armed {
            crate::soft::done(reached.send(()), "reached send");
            crate::soft::done(wait.await, "graph");
        }
    }
}

// ------------------------------------------------------------------------------------------------------- reads

/// The user's scope in a walk: everything.
struct Everything;

impl walk::Scope for Everything {
    fn allows(&self, _: Option<i64>) -> Seen {
        Seen::Full
    }

    fn valid(&self) -> bool {
        true
    }
}

/// Who wrote tx TX: `{tx, actor, class, tool, at}` (null when there is no such tx).
fn tx_by(c: &Connection, tx: i64) -> Result<Value, urdr::SqliteError> {
    Ok(opt(c.query_row(
        "select id, actor, class, tool, at from tx where id = ?1",
        [tx],
        |r| {
            Ok(json!({
                "tx": r.get::<_, i64>(0)?,
                "actor": r.get::<_, String>(1)?,
                "class": r.get::<_, String>(2)?,
                "tool": r.get::<_, Option<String>>(3)?,
                "at": r.get::<_, f64>(4)?,
            }))
        },
    ))?
    .unwrap_or(Value::Null))
}

/// The newest tx.
fn last_tx(c: &Connection) -> Result<i64, urdr::SqliteError> {
    c.query_row("select coalesce(max(id), 0) from tx", [], |r| r.get(0))
}

/// Entity ID's `n`, or `invalid-params` at PATH.
async fn n_of(w: &Writer, id: &str, path: &'static str) -> Result<i64, Error> {
    let key = id.to_owned();
    read(w, move |c| Ok(entity::by_id(c, &key)?.map(|e| e.n)))
        .await?
        .ok_or_else(|| invalid(path, format!("no entity {id}")))
}

/// `graph/entity`.
async fn entity_of(w: &Writer, p: api::EntityParams) -> Result<Value, Error> {
    let id = p.id.into_inner();
    let missing = format!("no entity {id}");
    let include: Vec<api::Include> = p
        .include
        .map(|v| v.iter().copied().collect())
        .unwrap_or_default();
    let as_of = p.as_of.map(int);
    let found = read(w, move |c| {
        let Some(cur) = entity::by_id(c, &id)? else {
            return Ok(None);
        };
        let (ent, approximate) = match as_of {
            Some(t) => match hist::entity_as_of(c, cur.n, t)? {
                Some(a) => (a.ent, a.approximate),
                None => return Ok(None),
            },
            None => (cur, false),
        };
        let mut a = api::EntityAnswer {
            by: json!({"created": tx_by(c, ent.created_tx)?, "updated": tx_by(c, ent.updated_tx)?}),
            entity: json!(ent),
            approximate: approximate.then_some(true),
            links: None,
            notes: None,
            history: None,
        };
        if include.contains(&api::Include::Links) {
            let at = match as_of {
                Some(t) => t,
                None => last_tx(c)?,
            };
            let links = hist::links_as_of(c, ent.n, &[], link::Direction::Both, at)?;
            a.links = Some(links.iter().map(|l| json!(l)).collect());
        }
        if include.contains(&api::Include::Notes) {
            let ns: Vec<i64> = {
                let mut st = c.prepare(
                    "select l.src from link l join entity e on e.n = l.src where l.dst = ?1 and l.kind = 'about' \
                     and l.tx_to = ?2 and e.kind = 'note' and e.retired_tx is null order by l.src",
                )?;
                st.query_map((ent.n, SENTINEL), |r| r.get(0))?
                    .collect::<Result<_, _>>()?
            };
            let mut notes = Vec::new();
            for n in ns {
                notes.extend(entity::by_n(c, n)?.map(|e| json!(e)));
            }
            a.notes = Some(notes);
        }
        if include.contains(&api::Include::History) {
            let versions = hist::history(c, ent.n, None)?;
            a.history = Some(versions.iter().map(|v| json!(v)).collect());
        }
        Ok(Some(a))
    })
    .await?;
    found
        .map(|a| json!(a))
        .ok_or_else(|| invalid("id", missing))
}

fn direction(d: api::Direction) -> link::Direction {
    match d {
        api::Direction::Out => link::Direction::Out,
        api::Direction::In => link::Direction::In,
        api::Direction::Both => link::Direction::Both,
    }
}

fn kinds(k: Option<runstav::types::Bounded<Vec<api::KindName>, 32>>) -> Vec<String> {
    k.map(|v| v.iter().map(|x| x.to_string()).collect())
        .unwrap_or_default()
}

fn walk_error(e: walk::WalkError) -> Error {
    match e {
        walk::WalkError::Refused(text) => invalid("kinds", text),
        walk::WalkError::Sql(text) => internal(text),
    }
}

fn walk_answer(out: walk::WalkOut) -> Value {
    json!(api::WalkAnswer {
        nodes: out.nodes.iter().map(|n| json!(n)).collect(),
        links: out.links.iter().map(|l| json!(l)).collect(),
        hidden: u64::from(out.hidden),
        truncated: out
            .truncated
            .and_then(|t| json!(t).as_str().map(str::to_owned)),
    })
}

/// `graph/neighbors`.
async fn neighbors(w: &Writer, tools: &Coord, p: api::NeighborsParams) -> Result<Value, Error> {
    let (g, _) = store(tools)?;
    let from = n_of(w, &p.id, "id").await?;
    let q = walk::Walk {
        from,
        kinds: kinds(p.kinds),
        direction: direction(p.direction.unwrap_or(api::Direction::Both)),
        depth: p.depth.unwrap_or(1),
        as_of: p.as_of.map(int),
    };
    let out = walk::neighbors(&g.pool, q, &Everything, walk::Budget::default())
        .await
        .map_err(walk_error)?;
    Ok(walk_answer(out))
}

/// `graph/path`.
async fn path(w: &Writer, tools: &Coord, p: api::PathParams) -> Result<Value, Error> {
    let (g, _) = store(tools)?;
    let from = n_of(w, &p.from, "from").await?;
    let to = n_of(w, &p.to, "to").await?;
    let q = walk::PathQ {
        from,
        to,
        kinds: kinds(p.kinds),
        max_depth: p.max_depth.unwrap_or(3),
        as_of: p.as_of.map(int),
    };
    let out = walk::path(&g.pool, q, &Everything, walk::Budget::default())
        .await
        .map_err(walk_error)?;
    Ok(walk_answer(out))
}

/// `graph/history`.
async fn history(w: &Writer, p: api::HistoryParams) -> Result<Value, Error> {
    let n = n_of(w, &p.id, "id").await?;
    let since = p.since.map(int);
    let versions = read(w, move |c| Ok(hist::history(c, n, since)?)).await?;
    Ok(json!(api::HistoryAnswer {
        versions: versions.iter().map(|v| json!(v)).collect(),
    }))
}

/// `graph/sql`.
async fn sql(tools: &Coord, p: api::SqlParams) -> Result<Value, Error> {
    let (g, _) = store(tools)?;
    let params: Vec<Value> = p
        .params
        .map(|v| {
            v.into_inner()
                .into_iter()
                .map(|x| match x {
                    api::SqlParam::Null(()) => Value::Null,
                    api::SqlParam::Bool(b) => json!(b),
                    api::SqlParam::Int(i) => json!(i),
                    api::SqlParam::Real(f) => json!(f),
                    api::SqlParam::Text(t) => json!(t.as_str()),
                })
                .collect()
        })
        .unwrap_or_default();
    let deadline = Duration::from_millis(p.deadline_ms.unwrap_or(2000));
    let cap = usize::try_from(p.rows.unwrap_or(1000)).unwrap_or(1000);
    let rows = sqlro::run(&g.pool, p.sql.into_inner(), params, deadline, cap)
        .await
        .map_err(|r| match r {
            sqlro::SqlRefusal::NotAllowed(what) => invalid(
                "sql",
                format!("graph/sql runs one read-only SELECT: {what} is not allowed"),
            ),
            sqlro::SqlRefusal::Deadline => {
                invalid("deadline_ms", "the query ran past its deadline")
            }
            sqlro::SqlRefusal::TooManyStatements => invalid("sql", "one statement only"),
            sqlro::SqlRefusal::Sql(text) => invalid("sql", text),
        })?;
    Ok(json!(api::SqlAnswer {
        columns: rows.columns,
        rows: rows.rows,
        truncated: rows.truncated,
    }))
}

// ------------------------------------------------------------------------------------------- history's writes

fn revert_answer(out: hist::Revert, listed: bool) -> api::RevertAnswer {
    let mut a = api::RevertAnswer {
        listed: listed.then_some(true),
        ..api::RevertAnswer::default()
    };
    match out {
        hist::Revert::Done { entities, links } => {
            a.reverted = Some(api::Reverted { entities, links })
        }
        hist::Revert::Blocked { later } => a.blocked = Some(later),
    }
    a
}

/// `graph/revert`: a tx (blocked: nothing written, the later txs named), or an entity put back to a version; with
/// `cascade` only what it would do.
async fn revert(w: &Writer, caller: &Caller, p: api::RevertParams) -> Result<Value, Error> {
    let cascade = p.cascade == Some(true);
    let a = match (p.tx, p.entity, p.ver) {
        (Some(t), _, _) => {
            let t = int(t);
            write_or_undo(w, caller, "graph/revert", move |tx| {
                let out = hist::revert(tx, t)?;
                let done = matches!(out, hist::Revert::Done { .. });
                // a reverted grant changes scopes at once
                scope::grants_changed(tx.sql());
                Ok((revert_answer(out, cascade), done && !cascade))
            })
            .await?
        }
        (None, Some(id), Some(ver)) => {
            let (id, ver) = (id.into_inner(), int(ver));
            write_or_undo(w, caller, "graph/revert", move |tx| {
                let e = entity::by_id(tx.sql(), &id)?
                    .ok_or_else(|| refused(format!("no entity {id}")))?;
                hist::restore(tx, e.n, ver)?;
                scope::grants_changed(tx.sql());
                let a = api::RevertAnswer {
                    reverted: Some(api::Reverted {
                        entities: vec![e.n],
                        links: Vec::new(),
                    }),
                    blocked: None,
                    listed: cascade.then_some(true),
                };
                Ok((a, !cascade))
            })
            .await?
        }
        _ => return Err(invalid("tx", "revert takes tx, or entity and ver")),
    };
    Ok(json!(a))
}

/// `graph/proposed`.
async fn proposed(w: &Writer, caller: &Caller, p: api::ProposedParams) -> Result<Value, Error> {
    let (txs, accept) = match (p.accept, p.reject) {
        (Some(a), None) => (a.into_inner(), true),
        (None, Some(r)) => (r.into_inner(), false),
        _ => return Err(invalid("accept", "one of accept or reject")),
    };
    let txs: Vec<i64> = txs.into_iter().map(int).collect();
    let a = write_or_undo(w, caller, "graph/proposed", move |tx| {
        let out = hist::settle_proposed(tx, &txs, accept)?;
        let keep = matches!(out, hist::Revert::Done { .. });
        Ok((revert_answer(out, false), keep))
    })
    .await?;
    Ok(json!(a))
}

/// The regular `*.jsonl` files in DIR (the session transcripts), sorted.
fn transcripts(dir: &Path) -> Vec<PathBuf> {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out: Vec<PathBuf> = rd
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "jsonl"))
        .filter(|p| std::fs::symlink_metadata(p).is_ok_and(|m| m.is_file()))
        .collect();
    out.sort();
    out
}

fn blocker(b: Option<Blocker>) -> Option<String> {
    b.map(|b| {
        match b {
            Blocker::Readers => "readers",
            Blocker::Writer => "writer",
        }
        .to_owned()
    })
}

/// `graph/scrub`: `VACUUM` and a TRUNCATE checkpoint as a writer request (what an excise ends with, on its own).
async fn scrub_of(w: &Writer) -> Result<Value, Error> {
    let writer =
        w.db.graph_writer()
            .cloned()
            .ok_or_else(|| internal("the graph store is not open"))?;
    let s = excise::scrub(&writer).await.map_err(fail)?;
    Ok(json!(api::ScrubAnswer {
        vacuumed: s.vacuumed,
        wal_truncated: s.wal_truncated,
        blocked_by: blocker(s.blocked_by),
    }))
}

/// `graph/compact`: parsed entities' old versions thinned, retired sessions' stats folded (`dry_run`: counted only).
async fn compact_of(
    w: &Writer,
    tools: &Coord,
    caller: &Caller,
    p: api::CompactParams,
) -> Result<Value, Error> {
    let (g, _) = store(tools)?;
    let dry = p.dry_run == Some(true);
    let r = if dry {
        compact::dry_run(&g.pool).await
    } else {
        compact::run(&g.writer, &g.pool, coord::tx_meta(caller, "graph/compact")).await
    }
    .map_err(fail)?;
    if !dry && r != compact::Report::default() {
        w.signals.wrote();
    }
    Ok(json!(api::CompactAnswer {
        versions: r.versions,
        link_stats: r.link_stats,
        dry_run: dry,
    }))
}

/// `graph/excise`: the excise, the scrub after it, then the copies outside work.db that hold the text (removed or
/// redacted on request).
async fn excise_of(
    w: &Writer,
    dirs: Option<&StoreDirs>,
    caller: &Caller,
    p: api::ExciseParams,
) -> Result<Value, Error> {
    let writer =
        w.db.graph_writer()
            .cloned()
            .ok_or_else(|| internal("the graph store is not open"))?;
    // no nightly copy starts while this runs (it would copy the text just before it is blanked)
    let _excising = crate::backup_timer::excising();
    let target = match &p.target {
        api::ExciseTarget::Tx(n) => excise::Target::Tx(int(*n)),
        api::ExciseTarget::Entity(id) => excise::Target::Entity(id.to_string()),
    };
    let fields = p
        .fields
        .as_ref()
        .map(|f| f.iter().map(|x| x.as_str().to_owned()).collect());
    let rep = excise::excise(
        &writer,
        coord::tx_meta(caller, "graph/excise"),
        target,
        fields,
        p.reason.as_str().to_owned(),
        norn::write::blankers(),
    )
    .await
    .map_err(fail)?;
    w.signals.wrote();
    let mut a = api::ExciseAnswer {
        tx: rep.tx,
        entities: rep.entities,
        versions: rep.versions,
        txs_blanked: rep.txs_blanked,
        blanked: rep.blanked,
        ..api::ExciseAnswer::default()
    };
    match excise::scrub(&writer).await {
        Ok(s) => {
            a.vacuumed = s.vacuumed;
            a.wal_truncated = s.wal_truncated;
            a.blocked_by = blocker(s.blocked_by);
        }
        Err(e) => tracing::warn!("the scrub after an excise failed: {e}"),
    }
    let holding = excise::holding(&excise::kept_copies(writer.path()), &rep.needles);
    for f in holding {
        if p.rotate_backups == Some(true) {
            match std::fs::remove_file(&f) {
                Ok(()) => {
                    a.backups_removed.push(show(&f));
                    continue;
                }
                Err(e) => tracing::warn!("cannot remove {}: {e}", f.display()),
            }
        }
        a.backups_holding.push(show(&f));
    }
    if let Some(d) = dirs {
        let marker = excise::marker(rep.tx);
        let files = transcripts(&d.hub.join("sessions"));
        for f in excise::holding(&files, &rep.needles) {
            if p.transcripts == Some(true) {
                match excise::redact(&f, &rep.needles, &marker) {
                    Ok(_) => {
                        a.transcripts_redacted.push(show(&f));
                        continue;
                    }
                    Err(e) => tracing::warn!("cannot redact {}: {e}", f.display()),
                }
            }
            a.transcripts_holding.push(show(&f));
        }
    }
    Ok(json!(a))
}

// ------------------------------------------------------------------------------------------------------ grants

/// Project TEXT's `n`: its id (`project:…`), one of its slugs, or its `n`; a live project only.
fn project_n(c: &Connection, text: &str) -> Result<Option<i64>, urdr::SqliteError> {
    let live = |e: &Ent| e.kind == "project" && e.retired_tx.is_none();
    let full = if text.starts_with("project:") {
        text.to_owned()
    } else {
        format!("project:{text}")
    };
    if let Some(e) = entity::by_id(c, &full)?.filter(live) {
        return Ok(Some(e.n));
    }
    let bare = text.strip_prefix("project:").unwrap_or(text);
    let alias: Option<i64> = opt(c.query_row(
        "select project from project_alias where slug = ?1",
        [bare],
        |r| r.get(0),
    ))?;
    if alias.is_some() {
        return Ok(alias);
    }
    if let Ok(n) = bare.parse::<i64>()
        && entity::by_n(c, n)?.is_some_and(|e| live(&e))
    {
        return Ok(Some(n));
    }
    Ok(None)
}

/// A grant's `who` as the user writes it: `project:ID|SLUG|N`, `profile:NAME`, `session:SID`.
fn who_of(c: &Connection, text: &str) -> Result<Option<Who>, urdr::SqliteError> {
    if text.starts_with("project:") {
        return Ok(project_n(c, text)?.map(Who::Project));
    }
    Ok(Who::parse(text))
}

/// A grant's `what`: `project:ID|SLUG|N`, `*`, `task:ID`, `task:N`, `options:global` or `options:project`.
fn what_of(c: &Connection, text: &str) -> Result<Option<What>, urdr::SqliteError> {
    if text == "*" || text.starts_with("options:") {
        return Ok(What::parse(text));
    }
    if text.starts_with("plan:") {
        return Ok(entity::by_id(c, text)?
            .filter(|e| e.kind == "plan" && e.retired_tx.is_none())
            .map(|e| What::Plan(e.id)));
    }
    if text.starts_with("project:") {
        return Ok(project_n(c, text)?.map(What::Project));
    }
    if let Some(rest) = text.strip_prefix("task:") {
        if let Some(e) = entity::by_id(c, text)?.filter(|e| e.kind == "task") {
            return Ok(Some(What::Task(e.n)));
        }
        return Ok(rest.parse().ok().map(What::Task));
    }
    Ok(None)
}

fn view(g: &grants::Grant, now: f64) -> api::GrantView {
    api::GrantView {
        id: g.id.clone(),
        who: g.who.to_string(),
        what: g.what.to_string(),
        access: g.access.as_str().to_owned(),
        expires: g.expires,
        names: g.names.clone(),
        ops: g.ops.clone(),
        status: g.status.clone(),
        active: g.active(now),
    }
}

/// `graph/grants`.
async fn grants_of(w: &Writer, caller: &Caller, p: api::GrantsParams) -> Result<Value, Error> {
    let at = now();
    if let Some(l) = p.list {
        let who = l.who.map(|s| s.into_inner());
        let active = l.active;
        let effective = l.effective_for.map(|s| s.into_inner());
        let (actor_project, actor_profile) = (
            l.project.map(|s| s.into_inner()),
            l.profile.map(|s| s.into_inner()),
        );
        if effective.is_none() && (actor_project.is_some() || actor_profile.is_some()) {
            return Err(invalid(
                "project",
                "a project or profile names an actor: it goes with effective_for",
            ));
        }
        let list = read(w, move |c| {
            let who = match who {
                Some(t) => {
                    Some(who_of(c, &t)?.ok_or_else(|| refused(format!("no such who: {t}")))?)
                }
                None => None,
            };
            let filter = grants::Filter { who, active };
            let mut list = grants::list(c, &StoreCaller::user(), &filter, at)?;
            if let Some(actor) = &effective {
                // the rights of an actor: its active grants (a project or profile grant needs the actor's project)
                let outside = actor.starts_with("ext:");
                let caller = StoreCaller {
                    class: if outside {
                        urdr::graph::Class::Ext
                    } else {
                        urdr::graph::Class::Agent
                    },
                    actor: actor.clone(),
                    session: Some(actor.clone()),
                    profile: actor_profile,
                    job: None,
                    project: match &actor_project {
                        Some(t) => Some(
                            project_n(c, t)?
                                .ok_or_else(|| refused(format!("no such project: {t}")))?,
                        ),
                        None => None,
                    },
                };
                list.retain(|g| g.active(at) && g.who.matches(&caller));
            }
            Ok(list)
        })
        .await?;
        return Ok(json!(api::GrantsAnswer {
            grants: Some(list.iter().map(|g| view(g, at)).collect()),
            ..api::GrantsAnswer::default()
        }));
    }
    // the registry's class check is the first door; this one holds without it
    if caller.class != runstav::registry::Class::User {
        let path = if p.grant.is_some() {
            "grant"
        } else if p.edit.is_some() {
            "edit"
        } else {
            "revoke"
        };
        return Err(not_allowed(
            path,
            "grants are the user's: an agent's connection never makes or revokes one",
        ));
    }
    if let Some(g) = p.grant {
        let (who, what, access, expires) =
            (g.who.into_inner(), g.what.into_inner(), g.access, g.expires);
        let names: Option<Vec<String>> = g
            .names
            .map(|l| l.into_inner().into_iter().map(|s| s.into_inner()).collect());
        let ops: Option<Vec<String>> = g
            .ops
            .map(|l| l.into_inner().into_iter().map(|s| s.into_inner()).collect());
        let made = w
            .write(caller, "graph/grants", move |tx| {
                let w = who_of(tx.sql(), &who)?.ok_or_else(|| {
                    refused(format!(
                        "no such who: {who} (project:ID or a slug, profile:NAME or session:SID)"
                    ))
                })?;
                let x = what_of(tx.sql(), &what)?.ok_or_else(|| {
                    refused(format!(
                        "no such what: {what} (project:ID or a slug, *, task:ID, plan:ID, options:global or options:project)"
                    ))
                })?;
                if ops.is_some() && access != api::GrantAccess::TaskWrite {
                    return Err(refused("only a task-write grant names operations"));
                }
                match access {
                    api::GrantAccess::TaskWrite => {
                        let ops = ops
                            .ok_or_else(|| refused("a task-write grant needs ops (--what)"))?;
                        Ok(grants::create_task_write(tx, w, x, ops, expires)?)
                    }
                    api::GrantAccess::Options => {
                        Ok(grants::create_options(tx, w, x, names, expires)?)
                    }
                    _ if names.is_some() => Err(refused("only an options grant names settings")),
                    api::GrantAccess::Read => Ok(grants::create(tx, w, x, Access::Read, expires)?),
                    api::GrantAccess::EditUserTasks => {
                        Ok(grants::create(tx, w, x, Access::EditUserTasks, expires)?)
                    }
                }
            })
            .await
            .map_err(coord::fail)?;
        return Ok(json!(api::GrantsAnswer {
            grant: Some(view(&made, at)),
            ..api::GrantsAnswer::default()
        }));
    }
    if let Some(e) = p.edit {
        let ops: Option<Vec<String>> = e
            .ops
            .map(|l| l.into_inner().into_iter().map(|s| s.into_inner()).collect());
        let expires = if e.clear_expires == Some(true) {
            Some(None)
        } else {
            e.expires.map(Some)
        };
        let id = e.id.into_inner();
        let edited = w
            .write(caller, "graph/grants", move |tx| {
                Ok(grants::edit(tx, &id, ops, expires)?)
            })
            .await
            .map_err(coord::fail)?;
        return Ok(json!(api::GrantsAnswer {
            edited: Some(edited),
            ..api::GrantsAnswer::default()
        }));
    }
    let id = p.revoke.map(|r| r.into_inner()).unwrap_or_default();
    let revoked = w
        .write(caller, "graph/grants", move |tx| {
            Ok(grants::revoke(tx, &id)?)
        })
        .await
        .map_err(coord::fail)?;
    Ok(json!(api::GrantsAnswer {
        revoked: Some(revoked),
        ..api::GrantsAnswer::default()
    }))
}

// ------------------------------------------------------------------------------------------------------- cards

/// How long a `session` grant from an access card lasts at most (Task 15b: `expires` = the session's end). The end
/// is not known when the card is settled; a session id is never used again, so the grant opens nothing once its
/// session is gone, and the expiry bounds the row, which would otherwise stay active for good.
const SESSION_GRANT_SECS: f64 = 86_400.0;

fn check_access(choice: &str) -> Result<(), Error> {
    match choice {
        "session" | "project" | "profile" | "refuse" | "resolved" => Ok(()),
        other => Err(invalid(
            "choice",
            format!(
                "an access card's choices are session, project, profile and refuse, not {other:?}"
            ),
        )),
    }
}

fn check_close(choice: &str) -> Result<(), Error> {
    match choice {
        "accept" | "reject" | "resolved" => Ok(()),
        other => Err(invalid(
            "choice",
            format!("a close card's choices are accept and reject, not {other:?}"),
        )),
    }
}

/// The actor a session's notices go to (`agent:SID`; an outside agent's own name).
fn requester(session: &str) -> String {
    if session.starts_with("agent:") || session.starts_with("ext:") {
        session.to_owned()
    } else {
        format!("agent:{session}")
    }
}

/// The card's `data`, parsed (null when it has none, or none that parses).
fn card_data(text: Option<String>) -> Value {
    text.and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or(Value::Null)
}

/// Access card CARD settled with CHOICE (checked): a read grant of the target project for the requesting session,
/// its project or its profile, made in this tx (the user's); nothing for `refuse` and `resolved`. A message tells the
/// requester either way. False when the card was not open.
pub fn settle_access(
    tx: &mut WTx<'_>,
    card: i64,
    choice: &str,
    now: f64,
) -> Result<bool, CoordError> {
    let Some(data) = opt(tx.sql().query_row(
        "select data from card where id = ?1 and state = 'open'",
        [card],
        |r| r.get::<_, Option<String>>(0),
    ))?
    else {
        return Ok(false);
    };
    let d = card_data(data);
    let session = d["session"].as_str().unwrap_or_default().to_owned();
    let target = d["target"].as_str().unwrap_or_default().to_owned();
    let who = match choice {
        "session" if session.is_empty() => {
            return Err(refused("the card names no session: refuse it"));
        }
        "session" => Some(Who::Session(session.clone())),
        "profile" => Some(Who::Profile(
            d["profile"]
                .as_str()
                .filter(|p| !p.is_empty())
                .ok_or_else(|| {
                    refused("the session runs without a profile: grant its session or its project")
                })?
                .to_owned(),
        )),
        "project" => {
            let mine = d["project"].as_str().unwrap_or_default();
            Some(Who::Project(project_n(tx.sql(), mine)?.ok_or_else(
                || refused("the session has no project in the store: grant its session"),
            )?))
        }
        _ => None,
    };
    if !cards::card_settle(tx, card, choice, now)? {
        return Ok(false);
    }
    let said = match who {
        Some(who) => {
            let what = project_n(tx.sql(), &target)?
                .ok_or_else(|| refused(format!("no project {target} in the store: refuse it")))?;
            let shown = who.to_string();
            let expires = matches!(who, Who::Session(_)).then_some(now + SESSION_GRANT_SECS);
            let g = grants::create(tx, who, What::Project(what), Access::Read, expires)?;
            format!("granted ({}): {shown} may read {target}", g.id)
        }
        None => format!("refused: no access to {target}"),
    };
    if !session.is_empty() {
        messages::send(
            tx,
            messages::Send {
                job: None,
                sender: None,
                recipient: requester(&session),
                text: format!("your access request (card {card}): {said}"),
                seen: None,
                answers: None,
                question: false,
            },
            now,
        )?;
    }
    Ok(true)
}

/// Close card CARD settled with CHOICE (checked): `accept` sets the task done as the user if it is still at the
/// card's version (else the conflict: an error, so the card stays open); `reject` and `resolved` change nothing and
/// tell the agent that proposed it. False when the card was not open.
pub fn settle_close(
    tx: &mut WTx<'_>,
    card: i64,
    choice: &str,
    now: f64,
) -> Result<bool, CoordError> {
    let Some((entity_n, data)) = opt(tx.sql().query_row(
        "select entity, data from card where id = ?1 and state = 'open'",
        [card],
        |r| Ok((r.get::<_, Option<i64>>(0)?, r.get::<_, Option<String>>(1)?)),
    ))?
    else {
        return Ok(false);
    };
    let d = card_data(data);
    let task = d["task"].as_str().unwrap_or_default().to_owned();
    let ver = d["ver"].as_i64().unwrap_or(-1);
    let by = d["by"].as_str().unwrap_or_default().to_owned();
    if !cards::card_settle(tx, card, choice, now)? {
        return Ok(false);
    }
    if choice == "accept" {
        match tracker::accept_close(tx, &StoreCaller::user(), &task, ver)? {
            TaskAnswer::Done { .. } => {}
            TaskAnswer::Conflict { ver: at, .. } => {
                return Err(refused(format!(
                    "conflict: {task} changed since the close was proposed (version {ver} then, {at} now); \
                     the card stays open"
                )));
            }
            other => return Err(refused(format!("{task} was not closed: {other:?}"))),
        }
    } else if !by.is_empty() {
        let title = entity::by_id(tx.sql(), &task)?.and_then(|e| e.title);
        notices::notice(
            tx,
            notices::Notice {
                recipient: by,
                entity: entity_n.unwrap_or(0),
                task: task.clone(),
                title,
                fields: vec!["status".into()],
                by: "user".into(),
                note: None,
                says: Some("close rejected".into()),
            },
            now,
        )?;
    }
    Ok(true)
}

/// How long a settings card's `once` grant lasts at most: it is revoked as soon as the change is proposed.
const ONCE_GRANT_SECS: f64 = 60.0;

fn check_setting_access(choice: &str) -> Result<(), Error> {
    match choice {
        "once" | "session" | "refuse" | "resolved" => Ok(()),
        other => Err(invalid(
            "choice",
            format!("a settings card's choices are once, session and refuse, not {other:?}"),
        )),
    }
}

/// What a settings card allowed: the agent's change, proposed once the settle committed, and the grant made for it.
pub struct Allowed {
    caller: StoreCaller,
    change: norn::tools::settings::Change,
    grant: String,
    once: bool,
    card: i64,
}

/// Settings access card CARD (its data D) settled with CHOICE (checked; unified-settings Task 32): `once` and
/// `session` make, in this tx (the user's), an `options` grant of the card's one setting for its session (`once`
/// bound to the card, so it covers only the hub's proposal of the card's value, lasting [`ONCE_GRANT_SECS`] and
/// revoked once the change is proposed; `session` [`SESSION_GRANT_SECS`]); `refuse`
/// and `resolved` nothing. The card's request is checked again first. A message tells the session either way. False
/// when the card was not open.
fn settle_setting(
    tx: &mut WTx<'_>,
    card: i64,
    choice: &str,
    now: f64,
    d: &Value,
) -> Result<(bool, Option<Allowed>), CoordError> {
    let allows = matches!(choice, "once" | "session");
    let request = if allows {
        match norn::tools::settings::card_request(d) {
            Some(Ok(r)) => Some(r),
            Some(Err(e)) => {
                return Err(refused(format!(
                    "the card's request does not hold ({e}): refuse it"
                )));
            }
            None => return Err(refused("not a settings card")),
        }
    } else {
        None
    };
    if let Some((_, change)) = &request
        && change.name.contains('*')
    {
        return Err(refused(
            "the setting's name holds a *, which a grant reads as a glob: refuse it, or grant it yourself",
        ));
    }
    // an outside agent's change is the user's each time (work tracking §5.11): no grant outlives its card
    if choice == "session" && d["class"].as_str() == Some("ext") {
        return Err(refused(
            "an outside agent's setting change is allowed once, card by card: answer once or refuse",
        ));
    }
    if !cards::card_settle(tx, card, choice, now)? {
        return Ok((false, None));
    }
    let session = d["session"].as_str().unwrap_or_default().to_owned();
    let name = d["setting"]["name"].as_str().unwrap_or("?").to_owned();
    let allowed = match request {
        Some((caller, change)) => {
            let what = match change.scope {
                settings_api::SettingScope::Global => What::OptionsGlobal,
                _ => What::OptionsProject,
            };
            let once = choice == "once";
            let who = Who::Session(session.clone());
            let g = if once {
                grants::create_options_once(
                    tx,
                    who,
                    what,
                    change.name.clone(),
                    card,
                    Some(now + ONCE_GRANT_SECS),
                )?
            } else {
                grants::create_options(
                    tx,
                    who,
                    what,
                    Some(vec![change.name.clone()]),
                    Some(now + SESSION_GRANT_SECS),
                )?
            };
            Some(Allowed {
                caller,
                change,
                grant: g.id,
                once,
                card,
            })
        }
        None => None,
    };
    let said = match (&allowed, choice) {
        (Some(_), "once") => format!("allowed once: {name} goes to the editor"),
        (Some(_), _) => format!(
            "allowed for this session: {name} goes to the editor, and so may your next changes of it"
        ),
        (None, _) => format!("refused: {name} stays as it is"),
    };
    if !session.is_empty() {
        messages::send(
            tx,
            messages::Send {
                job: None,
                sender: None,
                recipient: requester(&session),
                text: format!("your settings request (card {card}): {said}"),
                seen: None,
                answers: None,
                question: false,
            },
            now,
        )?;
    }
    Ok((true, allowed))
}

/// After a settings card's `once` or `session` (A): the agent's change proposed to the editor (not waited for: the
/// editor that settled the card answers it), then a `once` grant revoked. A failure goes to the agent as a message.
async fn allow(w: &Writer, tools: Option<&Coord>, caller: &Caller, a: Allowed, now: f64) {
    // a `once` grant covers only this proposal (its request key), never the agent's own next change
    let req = a.once.then(|| norn::options::card_req(a.card));
    let proposed = match tools {
        Some(t) => norn::tools::settings::propose(t, &a.caller, &a.change, req, Duration::ZERO)
            .await
            .map(drop)
            .map_err(|e| e.to_string()),
        None => Err("the hub's tools are not open".to_string()),
    };
    let (grant, once, card, actor) = (a.grant, a.once, a.card, a.caller.actor.clone());
    let failed = proposed.err();
    let r = w
        .write(caller, "cards/settle", move |tx| {
            if once {
                grants::revoke(tx, &grant)?;
            }
            if let Some(e) = failed {
                messages::send(
                    tx,
                    messages::Send {
                        job: None,
                        sender: None,
                        recipient: actor,
                        text: format!(
                            "your settings request (card {card}): allowed, but it could not be proposed: {e}"
                        ),
                        seen: None,
                        answers: None,
                        question: false,
                    },
                    now,
                )?;
            }
            Ok(())
        })
        .await;
    if let Err(e) = r {
        tracing::warn!(card, "after a settings card: {e}");
    }
}

/// Whether D is the data of a browser row's matrix card that lists its choices.
fn is_browser_card(d: &Value) -> bool {
    d["action"]
        .as_str()
        .and_then(norn::matrix::Action::from_id)
        .is_some_and(crate::matrix_gate::is_browser)
        && d["choices"].is_array()
}

/// A browser card's (data D) CHOICE as one of the ids it lists: `allow` reads as `once` and `deny` as `refuse` (the
/// cockpit's generic buttons, the narrowest); any other id is invalid at `choice`.
fn check_browser_choice(choice: &str, d: &Value) -> Result<String, Error> {
    let mapped = match choice {
        "allow" => "once",
        "deny" => "refuse",
        c => c,
    };
    let ids: Vec<&str> = d["choices"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| c["id"].as_str())
        .collect();
    if ids.contains(&mapped) {
        Ok(mapped.to_owned())
    } else {
        Err(invalid(
            "choice",
            format!("this card's choices are {}, not {choice:?}", ids.join(", ")),
        ))
    }
}

/// Browser card CARD (its data D) settled with CHOICE (checked): an allow writes, in this tx (the user's), the matrix
/// grant its scope and width name.
/// - The scope: `once` is the card's session for the card's `once_window` seconds, `session` the session with no end,
///   `plan` every session of the session's plan.
/// - What it opens: for `browser.web` a once covers only the card's first host, the others every public site; for
///   `browser.private` the card's target, its /24 or /64 on the target's port (`…/cidr`), or every LAN and ULA
///   address (`…/all-private`).
///
/// `refuse` marks the card's data `refused` (the web proxy then makes no more cards for the session). The session
/// hears either. False when the card was not open.
fn settle_browser(
    tx: &mut WTx<'_>,
    card: i64,
    choice: &str,
    now: f64,
    d: &Value,
) -> Result<bool, CoordError> {
    use crate::matrix_gate::{DEFAULT_ONCE_WINDOW, cidr_of};
    use gleipnir::net::policy::PrivateTarget;
    use runstav::methods::matrix::Facts;
    let action = d["action"].as_str().unwrap_or_default().to_owned();
    let text = |k: &str| d[k].as_str().filter(|s| !s.is_empty()).map(str::to_owned);
    let session = text("session");
    let grant = if choice == "refuse" {
        None
    } else {
        let (scope, width) = choice.split_once('/').unwrap_or((choice, ""));
        let who = if scope == "plan" {
            Who::Plan(text("plan").ok_or_else(|| {
                refused("the session works for no plan: allow it for the session")
            })?)
        } else {
            Who::Session(
                session
                    .clone()
                    .ok_or_else(|| refused("the card names no session: refuse it"))?,
            )
        };
        let facts: Facts = serde_json::from_value(d["facts"].clone()).unwrap_or_default();
        let (target, host) = match (action.as_str(), width) {
            ("browser.web", _) if scope == "once" => {
                (None, facts.host.as_ref().map(|h| h.as_str().to_owned()))
            }
            ("browser.private", "") => {
                let t = facts
                    .target
                    .clone()
                    .filter(|t| serde_json::from_value::<PrivateTarget>(t.clone()).is_ok())
                    .ok_or_else(|| refused("the card's target does not read: refuse it"))?;
                (Some(t), None)
            }
            ("browser.private", "cidr") => {
                let c = cidr_of(&facts)
                    .ok_or_else(|| refused("the card's target is not a LAN or ULA literal"))?;
                (Some(json!(c)), None)
            }
            ("browser.private", "all-private") => (Some(json!(PrivateTarget::AllPrivate)), None),
            _ => (None, None),
        };
        let window = d["once_window"]
            .as_f64()
            .unwrap_or(DEFAULT_ONCE_WINDOW as f64);
        let expires = (scope == "once").then_some(now + window);
        Some((who, target, host, expires))
    };
    if !cards::card_settle(tx, card, choice, now)? {
        return Ok(false);
    }
    let said = match grant {
        Some((who, target, host, expires)) => {
            let g = grants::create_matrix(tx, who, &action, target, host, expires, card)?;
            format!("allowed ({choice}; grant {}): try again", g.id)
        }
        None => {
            let mut marked = d.clone();
            marked["refused"] = json!(true);
            tx.sql().execute(
                "update card set data = ?1 where id = ?2",
                (marked.to_string(), card),
            )?;
            "refused".to_owned()
        }
    };
    if let Some(s) = &session {
        messages::send(
            tx,
            messages::Send {
                job: None,
                sender: None,
                recipient: requester(s),
                text: format!("your {action} request (card {card}): {said}"),
                seen: None,
                answers: None,
                question: false,
            },
            now,
        )?;
    }
    Ok(true)
}

/// The change an outside agent's matrix card (data D) asks about and the agent's id, when it is one.
fn change_of_card(d: &Value) -> Option<(grants::Change, String)> {
    let session = d["session"]
        .as_str()
        .filter(|s| crate::outside::is_ext(s))?;
    let change = serde_json::from_value(d.get("change")?.clone()).ok()?;
    Some((change, session.to_owned()))
}

/// An outside agent's change card CARD (data D) settled with CHOICE: `allow` writes, in this tx (the user's: the
/// guard refuses a grant from anyone else), the grant of exactly that change until the card's `once_window` ends;
/// the gate lets one retry of it through and spends the card ([`crate::matrix_gate`]).  Any other choice refuses that
/// change for the same window; after it the same call asks again.  The agent hears either.  False when the card was
/// not open.
fn settle_change(
    tx: &mut WTx<'_>,
    card: i64,
    choice: &str,
    now: f64,
    d: &Value,
) -> Result<bool, CoordError> {
    let Some((change, session)) = change_of_card(d) else {
        return cards::card_settle(tx, card, choice, now);
    };
    if !cards::card_settle(tx, card, choice, now)? {
        return Ok(false);
    }
    let window = d["once_window"]
        .as_f64()
        .unwrap_or(crate::matrix_gate::DEFAULT_ONCE_WINDOW as f64);
    let said = if choice == "allow" {
        let g = grants::create_matrix_change(tx, &session, change.clone(), now + window, card)?;
        format!(
            "allowed (grant {}): make the same call again, unchanged, within {} seconds",
            g.id, window
        )
    } else {
        format!("refused: do not retry it within {window} seconds")
    };
    messages::send(
        tx,
        messages::Send {
            job: None,
            sender: None,
            recipient: requester(&session),
            text: format!(
                "your {} on {} (card {card}): {said}",
                change.method, change.record
            ),
            seen: None,
            answers: None,
            question: false,
        },
        now,
    )?;
    Ok(true)
}

/// `cards/settle` without the tools (`crate::coord`'s, the tests'): [`settle_with`] with none.
pub async fn settle(
    w: &Writer,
    caller: &Caller,
    card: i64,
    choice: String,
    now: f64,
) -> Result<Value, Error> {
    settle_with(w, None, caller, card, choice, now).await
}

/// `cards/settle`: an access, a close or a browser card as above (the choice checked first), any other card settled as
/// it is. A settings card's allowed change is proposed through TOOLS after the settle committed ([`allow`]).
pub async fn settle_with(
    w: &Writer,
    tools: Option<&Coord>,
    caller: &Caller,
    card: i64,
    choice: String,
    now: f64,
) -> Result<Value, Error> {
    let refusal: Arc<Mutex<Option<Error>>> = Arc::default();
    let theirs = refusal.clone();
    let allowed: Arc<Mutex<Option<Allowed>>> = Arc::default();
    let mine = allowed.clone();
    let by_user = caller.class == runstav::registry::Class::User;
    let r = w
        .write(caller, "cards/settle", move |tx| {
            let (kind, data) = opt(tx.sql().query_row(
                "select kind, data from card where id = ?1",
                [card],
                |r| {
                    Ok((
                        r.get::<_, Option<String>>(0)?,
                        r.get::<_, Option<String>>(1)?,
                    ))
                },
            ))?
            .unwrap_or((None, None));
            let d = card_data(data);
            let setting = kind.as_deref() == Some("access") && d.get("setting").is_some();
            let browser = kind.as_deref() == Some("matrix") && is_browser_card(&d);
            let checked = match kind.as_deref() {
                Some("access") if setting => check_setting_access(&choice).map(|()| None),
                Some("access") => check_access(&choice).map(|()| None),
                Some("close") => check_close(&choice).map(|()| None),
                Some("matrix") if browser => check_browser_choice(&choice, &d).map(Some),
                _ => Ok(None),
            };
            let mapped = match checked {
                Ok(m) => m,
                Err(e) => {
                    *lock(&theirs) = Some(e);
                    return Err(refused(UNDONE));
                }
            };
            match kind.as_deref() {
                Some("access") if setting => {
                    let (settled, a) = settle_setting(tx, card, &choice, now, &d)?;
                    *lock(&mine) = a;
                    Ok(settled)
                }
                Some("access") => settle_access(tx, card, &choice, now),
                Some("close") => settle_close(tx, card, &choice, now),
                Some("matrix") if browser => {
                    settle_browser(tx, card, mapped.as_deref().unwrap_or("refuse"), now, &d)
                }
                // an outside agent's change is the user's to answer, either way (a no refuses it for the window)
                Some("matrix") if !by_user && change_of_card(&d).is_some() => {
                    *lock(&theirs) = Some(Error {
                        code: ErrorCode::NotAllowed,
                        message: "an outside agent's change card is the user's to answer".into(),
                        path: None,
                    });
                    Err(refused(UNDONE))
                }
                Some("matrix") => settle_change(tx, card, &choice, now, &d),
                _ => cards::card_settle(tx, card, &choice, now),
            }
        })
        .await;
    match r {
        Ok(settled) => {
            let a = lock(&allowed).take();
            if let Some(a) = a {
                allow(w, tools, caller, a, now).await;
            }
            Ok(json!(Settled { settled }))
        }
        Err(e) => Err(lock(&refusal).take().unwrap_or_else(|| coord::fail(e))),
    }
}

// ----------------------------------------------------------------------------------------------------- copies

fn port(r: export::Report) -> Value {
    json!(api::PortAnswer {
        dir: show(&r.dir),
        entities: r.entities,
        links: r.links,
        txs: r.txs,
        skipped: r.skipped,
        refused: r.refused,
        error: r.error,
    })
}

/// `graph/export`.
async fn export_of(w: &Writer, tools: &Coord, p: api::ExportParams) -> Result<Value, Error> {
    let (g, deny) = store(tools)?;
    let dir = match &p.out {
        Some(o) => PathBuf::from(o.as_str()),
        None => data_dir(&g).join("export"),
    };
    let project = match p.project {
        Some(name) => {
            let name = name.into_inner();
            let shown = name.clone();
            let n = read(w, move |c| Ok(project_n(c, &name)?)).await?;
            Some(n.ok_or_else(|| invalid("project", format!("no project {shown}")))?)
        }
        None => None,
    };
    let opts = export::Opts {
        since: p.since.map(int),
        history: p.history == Some(true),
        with_activity: p.with_activity == Some(true),
    };
    // door 5: the personal-notes deny-list (`norn::deny::may_export`)
    let allow: export::Allow = Arc::new(move |e: &Ent| {
        may_export(&deny, e.source.as_deref(), &e.id, &e.data)
            && project.is_none_or(|n| e.project == Some(n))
    });
    Ok(port(export::export(&g.pool, dir, opts, allow).await))
}

/// `graph/import`: never a grant.
async fn import(w: &Writer, tools: &Coord, p: api::ImportParams) -> Result<Value, Error> {
    let (g, deny) = store(tools)?;
    // door 2: the personal-notes deny-list (`norn::deny::may_import`)
    let allow: export::Allow = Arc::new(move |e: &Ent| {
        e.kind != "grant" && may_import(&deny, e.source.as_deref(), &e.id, &e.data)
    });
    let r = export::import(&g.writer, PathBuf::from(p.dir.as_str()), allow).await;
    w.signals.wrote();
    Ok(port(r))
}

/// `graph/backup`: `<data>/backup/work-YYYYMMDD.db`, then the rotation.
async fn backup_now(tools: &Coord, dirs: Option<&StoreDirs>) -> Result<Value, Error> {
    let (g, _) = store(tools)?;
    Ok(json!(run_backup(&g, dirs.map(|d| d.hub.as_path())).await))
}

/// A checked copy in `<data>/backup/` and the rotation after it, logged and recorded for `status.store` and the
/// doctor (the nightly timer's body, and `graph/backup`'s).  With the hub's state folder HUB, each project's
/// `history.db` is copied after the `work.db` copy, one copy each (`history::backup`); a failed one is logged and shown
/// in `status.store`, and never fails the `work.db` copy.
pub async fn run_backup(g: &GraphStore, hub: Option<&Path>) -> api::BackupAnswer {
    let dir = data_dir(g).join("backup");
    let day: String = vitni::log::rfc3339(now() as u64)
        .chars()
        .take(10)
        .filter(char::is_ascii_digit)
        .collect();
    let r = backup::vacuum_into(&g.pool, dir.join(format!("work-{day}.db"))).await;
    let removed = if r.ok {
        backup::rotate(&dir, backup::Policy::default()).unwrap_or_else(|e| {
            tracing::warn!("cannot rotate the backups in {}: {e}", dir.display());
            Vec::new()
        })
    } else {
        Vec::new()
    };
    crate::backup_timer::record(now() as u64, r.ok);
    match &r.error {
        None => tracing::info!(bytes = r.bytes, ms = r.ms, "backup {}", r.path.display()),
        Some(e) => tracing::warn!("backup {} failed: {e}", r.path.display()),
    }
    let history = match hub {
        Some(hub) => {
            let (hub, backup) = (hub.to_path_buf(), dir);
            crate::clock::blocking(move || crate::history_backup::copy_all(&hub, &backup))
                .await
                .unwrap_or_default()
        }
        None => Vec::new(),
    };
    if !history.is_empty() {
        crate::backup_timer::record_history(now() as u64, history.iter().all(|c| c.ok));
    }
    api::BackupAnswer {
        path: show(&r.path),
        ok: r.ok,
        error: r.error,
        bytes: r.bytes,
        ms: r.ms,
        removed: removed.iter().map(|p| show(p)).collect(),
        history,
    }
}

// ---------------------------------------------------------------------------------------------------- settings

/// `graph/settings`: `work.only-user-closes` after a `set`, or as it is. The registry lets only the user's connection
/// in; a `set` writes the hub's settings file (the user level, or the named project's project-local file).
async fn settings(
    hub: &Arc<hattr::Settings>,
    caller: &Caller,
    p: api::SettingsParams,
) -> Result<Value, Error> {
    if let Some(set) = p.set
        && let Some(on) = set.only_user_closes
    {
        if caller.class != runstav::registry::Class::User {
            return Err(not_allowed("set", grants::SETTINGS_ARE_THE_USERS));
        }
        let folder = set.project.map(PathBuf::from);
        let hub = hub.clone();
        crate::clock::blocking(move || hub.set_only_user_closes(on, folder.as_deref()))
            .await
            .map_err(|e| internal(e.to_string()))?
            .map_err(|e| invalid("set", e.to_string()))?;
    }
    Ok(json!(api::Settings {
        only_user_closes: hub.only_user_closes_for(None)
    }))
}

/// The backups and set-aside copies a revoke found still holding excised text, per work.db, until they are deleted
/// or gone: the excise blanks the values, so nothing could find them again once the user said no. Each answer of
/// `graph/privacy` re-offers them.
static HELD_COPIES: Mutex<BTreeMap<PathBuf, BTreeSet<PathBuf>>> =
    std::sync::Mutex::new(BTreeMap::new());

/// Remember FOUND for DB, forget REMOVED and any copy that no longer exists; those still held.
fn held_copies(db: &Path, found: &[PathBuf], removed: &[PathBuf]) -> Vec<PathBuf> {
    let mut all = saman::lock(&HELD_COPIES);
    let set = all.entry(db.to_path_buf()).or_default();
    set.extend(found.iter().cloned());
    set.retain(|p| !removed.contains(p) && p.is_file());
    set.iter().cloned().collect()
}

/// `graph/privacy {reload}`: the opt-ins read again, in force at once (so no door lets back in what goes), then
/// applied (`norn::privacy`, Task 9b): its notice is an `event` row, and a delivery may be due. With `delete_copies`
/// (the user's revoke command, after asking), those of the named copies that are backups or set-aside copies are
/// deleted; exports never are.
async fn privacy(
    w: &Writer,
    tools: &Coord,
    dirs: Option<&StoreDirs>,
    p: api::PrivacyParams,
) -> Result<Value, Error> {
    let (g, _) = store(tools)?;
    let d = dirs.ok_or_else(|| internal("the store's folders are not known yet"))?;
    let (home, config) = (d.home.clone(), d.config.clone());
    let new = Arc::new(
        crate::clock::blocking(move || DenyList::load(&home, &config))
            .await
            .map_err(|e| internal(e.to_string()))?,
    );
    *g.deny.write().unwrap_or_else(|e| e.into_inner()) = Arc::clone(&new);
    let r = norn::privacy::apply(&g.writer, new)
        .await
        .map_err(|t| internal(format!("graph/privacy: {t}")))?;
    if r.notice.is_some() {
        w.signals.wrote();
        w.signals.notify_soon();
    }
    let wanted: Vec<PathBuf> = p
        .delete_copies
        .map(|v| v.into_inner().into_iter().map(PathBuf::from).collect())
        .unwrap_or_default();
    let removed = if wanted.is_empty() {
        Vec::new()
    } else {
        let db = g.writer.path().to_path_buf();
        crate::clock::blocking(move || norn::privacy::delete_copies(&db, &wanted))
            .await
            .map_err(|e| internal(e.to_string()))?
    };
    let paths = |v: &[PathBuf]| v.iter().map(|p| show(p)).collect::<Vec<_>>();
    let holding = held_copies(g.writer.path(), &r.backups_holding, &removed);
    Ok(json!(api::PrivacyAnswer {
        added: paths(&r.added),
        removed: paths(&r.removed),
        ignored: r.ignored,
        excised: r.excised,
        backups_holding: paths(&holding),
        exports_holding: paths(&r.exports_holding),
        backups_removed: paths(&removed),
    }))
}

// ------------------------------------------------------------------------------------------- tools of a session

/// A session's tool sets (call 16): the task's setting, else the profile's, else on.
pub fn tool_sets(task: Option<bool>, profile: Option<bool>) -> ToolSets {
    ToolSets {
        tracker: task.or(profile).unwrap_or(true),
        debug: false,
    }
}

/// Task ID's `data.tracker_tools` (none when unset, or no such task, or the store cannot be read).
pub async fn task_tools(tools: &Coord, id: String) -> Option<bool> {
    tools
        .db()
        .read(move |c| {
            Ok(entity::by_id(c, &id)?
                .and_then(|e| e.data.get("tracker_tools").and_then(Value::as_bool)))
        })
        .await
        .ok()
        .flatten()
}

// --------------------------------------------------------------------------------------------- tasks for the editor

/// A task as `tasks/*` list it.
fn task_view(c: &Connection, e: &Ent, at: f64) -> Result<Value, urdr::SqliteError> {
    let project: Option<String> = match e.project {
        Some(n) => opt(c.query_row("select id from entity where n = ?1", [n], |r| r.get(0)))?,
        None => None,
    };
    let lease = e
        .lease
        .holder
        .as_ref()
        .filter(|_| e.lease.until.is_some_and(|u| u > at))
        .map(|h| json!({"holder": h, "epoch": e.lease.epoch, "until": e.lease.until}));
    Ok(json!({
        "id": e.id,
        "title": e.title,
        "status": e.status,
        "priority": e.priority,
        "assignee": e.assignee,
        "labels": e.data.get("labels"),
        "project": project,
        "ver": e.ver,
        "lease": lease,
    }))
}

/// Project NAME's `n` in a read, or a refusal.
fn named_project(c: &Connection, name: &str) -> Result<i64, CoordError> {
    project_n(c, name)?.ok_or_else(|| refused(format!("no project {name}")))
}

fn label_list(l: Option<runstav::types::Bounded<Vec<tasks_api::Label>, 16>>) -> Vec<String> {
    l.map(|v| v.iter().map(|x| x.to_string()).collect())
        .unwrap_or_default()
}

/// `tasks/ready`.
async fn tasks_ready(w: &Writer, p: tasks_api::ReadyParams) -> Result<Value, Error> {
    let labels = label_list(p.labels);
    let limit = p.limit.unwrap_or(tasks_api::PAGE);
    let project = p.project.map(|x| x.into_inner());
    let tasks = read(w, move |c| {
        let only = match &project {
            Some(name) => Some(named_project(c, name)?),
            None => None,
        };
        let at = now();
        let scope = scope::for_caller(c, &StoreCaller::user(), at)?;
        // a project's ready tasks are a filter of everyone's
        let ask = if only.is_some() { 10_000 } else { limit };
        let mut out = Vec::new();
        for e in tracker::ready(c, &scope, &labels, ask)? {
            if only.is_some_and(|n| e.project != Some(n)) {
                continue;
            }
            out.push(task_view(c, &e, at)?);
            if out.len() >= limit as usize {
                break;
            }
        }
        Ok(out)
    })
    .await?;
    Ok(json!(tasks_api::TaskList {
        tasks,
        cursor: None
    }))
}

/// `tasks/find`.
async fn tasks_find(w: &Writer, p: tasks_api::FindParams) -> Result<Value, Error> {
    let page = tasks_api::PAGE as usize;
    let offset = usize::try_from(p.cursor.unwrap_or(0)).unwrap_or(usize::MAX);
    let words = p
        .query
        .as_ref()
        .map(|q| q.as_str().to_owned())
        .filter(|q| !q.trim().is_empty());
    let status = p.status.as_ref().map(|s| s.as_str().to_owned());
    let assignee = p.assignee.map(|a| a.into_inner());
    let labels = label_list(p.labels);
    let project = p.project.map(|x| x.into_inner());
    let list = read(w, move |c| {
        let only = match &project {
            Some(name) => Some(named_project(c, name)?),
            None => None,
        };
        let ns: Vec<i64> = match &words {
            Some(q) => search::find_fts(c, q, 1000)?
                .into_iter()
                .map(|h| h.n)
                .collect(),
            None => {
                let mut st = c.prepare(
                    "select n from entity where kind = 'task' and retired_tx is null \
                     order by coalesce(priority, 1000000), n",
                )?;
                st.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?
            }
        };
        let at = now();
        let (mut tasks, mut seen, mut more) = (Vec::new(), 0usize, false);
        for n in ns {
            let Some(e) =
                entity::by_n(c, n)?.filter(|e| e.kind == "task" && e.retired_tx.is_none())
            else {
                continue;
            };
            if status
                .as_ref()
                .is_some_and(|s| e.status.as_ref() != Some(s))
                || assignee
                    .as_ref()
                    .is_some_and(|a| e.assignee.as_ref() != Some(a))
                || only.is_some_and(|p| e.project != Some(p))
            {
                continue;
            }
            let have = e.data.get("labels").and_then(Value::as_array);
            if !labels
                .iter()
                .all(|l| have.is_some_and(|h| h.iter().any(|x| x.as_str() == Some(l.as_str()))))
            {
                continue;
            }
            seen += 1;
            if seen <= offset {
                continue;
            }
            if tasks.len() == page {
                more = true;
                break;
            }
            tasks.push(task_view(c, &e, at)?);
        }
        Ok(tasks_api::TaskList {
            tasks,
            cursor: more.then_some((offset + page) as u64),
        })
    })
    .await?;
    Ok(json!(list))
}

fn text(t: Option<runstav::types::Text>) -> Option<String> {
    t.map(|t| t.as_str().to_owned())
}

fn labels32(l: Option<runstav::types::Bounded<Vec<tasks_api::Label>, 32>>) -> Vec<String> {
    l.map(|v| v.iter().map(|x| x.to_string()).collect())
        .unwrap_or_default()
}

/// The tracker op P names (its fields checked by the registry).
fn task_op(p: tasks_api::WriteParams) -> TaskOp {
    use tasks_api::Op;
    let id = p.id.map(|x| x.into_inner()).unwrap_or_default();
    let (ver, lease) = (p.ver.unwrap_or(0), p.lease.unwrap_or(0));
    let to = p.to.map(|x| x.into_inner());
    let (src, kind, dst) = (
        p.src.map(|x| x.into_inner()).unwrap_or_default(),
        p.kind.map(|x| x.into_inner()).unwrap_or_default(),
        p.dst.map(|x| x.into_inner()).unwrap_or_default(),
    );
    match p.op {
        Op::Create => TaskOp::Create {
            title: text(p.title).unwrap_or_default(),
            body: text(p.body),
            priority: p.priority,
            labels: labels32(p.labels),
            acceptance: text(p.acceptance),
            parent: p.parent.map(|x| x.into_inner()),
        },
        Op::Update => TaskOp::Update {
            id,
            ver,
            title: text(p.title),
            body: text(p.body),
            priority: p.priority,
            acceptance: text(p.acceptance),
            status: p.status.map(|s| s.as_str().to_owned()),
        },
        Op::Claim => TaskOp::Claim { id },
        Op::Heartbeat => TaskOp::Heartbeat { id, lease },
        Op::Release => TaskOp::Release {
            id,
            lease,
            note: text(p.note),
        },
        Op::Handoff => TaskOp::Handoff {
            id,
            lease,
            to,
            note: text(p.note).unwrap_or_default(),
        },
        Op::Reassign => TaskOp::Reassign {
            id,
            ver,
            to,
            note: text(p.note).unwrap_or_default(),
        },
        Op::Split => TaskOp::Split {
            id,
            ver,
            parts: p
                .parts
                .map(|v| v.iter().map(|t| t.as_str().to_owned()).collect())
                .unwrap_or_default(),
            mode: p.mode.map(|m| {
                match m {
                    tasks_api::SplitMode::Children => "children",
                    tasks_api::SplitMode::Replace => "replace",
                }
                .to_owned()
            }),
        },
        Op::Complete => TaskOp::Complete {
            id,
            lease,
            note: text(p.note),
        },
        Op::Link => TaskOp::Link { src, kind, dst },
        Op::Unlink => TaskOp::Unlink { src, kind, dst },
        Op::Label => TaskOp::Label {
            id,
            add: labels32(p.add),
            remove: labels32(p.remove),
        },
        Op::Note => TaskOp::Note {
            id,
            text: text(p.note).unwrap_or_default(),
        },
        Op::Tools => TaskOp::Tools {
            id,
            tracker: p.tracker,
        },
    }
}

/// `tasks/write`: one tracker op as the user, in the project named or the folder's (registered when new).
async fn tasks_write(
    w: &Writer,
    caller: &Caller,
    p: tasks_api::WriteParams,
) -> Result<Value, Error> {
    let found = match (&p.project, &p.cwd) {
        (None, Some(cwd)) => project_of(Path::new(cwd.as_str()))
            .await
            .map_err(internal)?,
        _ => None,
    };
    let name = p.project.as_ref().map(|x| x.to_string());
    let op = task_op(p);
    // a conflict or a lost lease rolls the request back (no empty tx row) and answers from here
    let kept = Arc::new(Mutex::new(None));
    let k2 = kept.clone();
    let written = w
        .write(caller, "tasks/write", move |tx| {
            let mut who = StoreCaller::user();
            who.project = match (&name, &found) {
                (Some(name), _) => Some(named_project(tx.sql(), name)?),
                (None, Some(p)) => Some(project::register(tx, p)?),
                (None, None) => None,
            };
            Ok(tracker::op_or_roll_back(tx, &who, op, &k2)?)
        })
        .await;
    let answer = match written {
        Ok(answer) => {
            w.signals.notify_soon();
            answer
        }
        Err(e) => match saman::lock(&kept).take() {
            Some(answer) => answer,
            None => return Err(coord::fail(e)),
        },
    };
    Ok(match answer {
        TaskAnswer::Done {
            id,
            title,
            ver,
            lease,
            parts,
        } => {
            let mut v = json!({"id": id, "title": title, "ver": ver});
            if let Some(l) = lease {
                v["lease"] = json!(l);
            }
            if !parts.is_empty() {
                v["parts"] = json!(parts);
            }
            v
        }
        other => json!(other),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use norn::store::CoordDb;
    use norn::write::cards::NewCard;
    use runstav::registry::Class;

    const DDL: &str = include_str!("../../../../test/fixtures/work-db-6.sql");
    const MINE: &str = "project:aaaaaaaaaaaa";
    const THEIRS: &str = "project:bbbbbbbbbbbb";

    fn user() -> Caller {
        Caller {
            class: Class::User,
            sid: None,
            job: None,
            conn_id: 1,
        }
    }

    fn system() -> TxMeta {
        TxMeta::new("hub", TxClass::System, "test")
    }

    /// A store at schema 7 with two projects (their `n`).
    async fn fixture() -> (tempfile::TempDir, Writer, i64, i64) {
        let dir = tempfile::tempdir().unwrap();
        urdr::Connection::open(dir.path().join("work.db"))
            .unwrap()
            .execute_batch(DDL)
            .unwrap();
        let w = Writer {
            db: CoordDb::spawn(dir.path().join("work.db")),
            signals: Arc::default(),
        };
        let (a, b) =
            w.db.write(system(), |tx| {
                let p = |id: &str, root: &str, c: &str| project::ProjectRef {
                    id: id.into(),
                    root: PathBuf::from(root),
                    slug: root.trim_start_matches('/').into(),
                    root_commit: Some(c.into()),
                    roots: vec![c.into()],
                };
                Ok((
                    project::register(tx, &p(MINE, "/r1", "c1"))?,
                    project::register(tx, &p(THEIRS, "/r2", "c2"))?,
                ))
            })
            .await
            .unwrap();
        (dir, w, a, b)
    }

    async fn access_card(w: &Writer, profile: Option<&str>) -> i64 {
        let data = json!({"session": "s1", "profile": profile, "project": MINE, "target": THEIRS,
                          "reason": "r", "known": true, "choices": ["session", "project", "profile", "refuse"]});
        w.db.write(TxMeta::new("agent:s1", TxClass::Agent, "test"), move |tx| {
            cards::card_create(
                tx,
                NewCard {
                    job: None,
                    task: None,
                    kind: Some("access".into()),
                    title: Some("s1 asks to read".into()),
                    data: Some(data),
                },
                1.0,
            )
        })
        .await
        .unwrap()
    }

    async fn grants_now(w: &Writer) -> Vec<grants::Grant> {
        w.db.read(|c| {
            Ok(grants::list(
                c,
                &StoreCaller::user(),
                &grants::Filter::default(),
                now(),
            )?)
        })
        .await
        .unwrap()
    }

    async fn count(w: &Writer, sql: &'static str) -> i64 {
        w.db.read(move |c| Ok(c.query_row(sql, [], |r| r.get(0))?))
            .await
            .unwrap()
    }

    async fn text_of(w: &Writer, sql: &'static str) -> String {
        w.db.read(move |c| Ok(c.query_row(sql, [], |r| r.get(0))?))
            .await
            .unwrap()
    }

    async fn task_write(w: &Writer, p: Value) -> Value {
        tasks_write(w, &user(), serde_json::from_value(p).unwrap())
            .await
            .unwrap()
    }

    struct Quiet;

    impl norn::tools::Hub for Quiet {
        fn sessions(&self) -> mimir::BoxFuture<'_, Option<Vec<norn::tools::SessionRow>>> {
            Box::pin(async { None })
        }
        fn notify(&self) {}
    }

    const CANARY: &str = "CANARY-u7a-revoke-race-5m1x";

    /// A schema-7 store with a graph and the deny-list of a temp HOME, whose `~/org/reading.org` is opted in.
    struct Race {
        dir: tempfile::TempDir,
        home: PathBuf,
        config: PathBuf,
        w: Arc<Writer>,
        coord: Arc<Coord>,
        deny: norn::deny::SharedDeny,
    }

    impl Race {
        async fn new() -> Race {
            let dir = tempfile::tempdir().unwrap();
            let home = dir.path().join("home");
            let config = dir.path().join("config");
            std::fs::create_dir_all(home.join("org")).unwrap();
            std::fs::create_dir_all(&config).unwrap();
            crate::fsio::write(home.join("org/reading.org"), format!("* {CANARY}\n")).unwrap();
            let file = dir.path().join("work.db");
            let db = CoordDb::spawn(&file);
            db.write(system(), |_| Ok(())).await.unwrap();
            let writer = db.graph_writer().unwrap().clone();
            let deny: norn::deny::SharedDeny = Arc::new(std::sync::RwLock::new(Arc::new(
                DenyList::load(&home, &config),
            )));
            let coord = Coord::new(db.clone(), Arc::new(Quiet)).with_graph(GraphStore {
                writer,
                pool: urdr::graph::ReadPool::open(&file, 2),
                deny: deny.clone(),
            });
            let r = Race {
                w: Arc::new(Writer {
                    db,
                    signals: Arc::default(),
                }),
                coord: Arc::new(coord),
                dir,
                home,
                config,
                deny,
            };
            r.allow(&[&r.reading()]);
            r.reload().await;
            r
        }

        fn reading(&self) -> PathBuf {
            std::fs::canonicalize(self.home.join("org/reading.org")).unwrap()
        }

        fn writer(&self) -> urdr::graph::WriterHandle {
            self.w.db.graph_writer().unwrap().clone()
        }

        fn allow(&self, paths: &[&Path]) {
            crate::fsio::write(
                self.config.join(norn::deny::ALLOW_FILE),
                json!({"version": 1, "paths": paths}).to_string(),
            )
            .unwrap();
        }

        /// What `privacy::tick` does on a change: the list reloaded, in force at once, then applied.
        async fn reload(&self) -> norn::privacy::PrivacyReport {
            let list = Arc::new(DenyList::load(&self.home, &self.config));
            *self.deny.write().unwrap() = list.clone();
            norn::privacy::apply(&self.writer(), list).await.unwrap()
        }

        async fn canaries(&self) -> i64 {
            let like = format!("%{CANARY}%");
            self.w
                .db
                .read(move |c| {
                    Ok(c.query_row(
                        "select count(*) from entity where coalesce(title, '') like ?1",
                        [&like],
                        |r| r.get(0),
                    )?)
                })
                .await
                .unwrap()
        }
    }

    /// After a revoke the user says no to deleting the backups that hold the file's text; a later `graph/privacy`
    /// still lists them (the excise blanked the values, so only the hub's memory can), and deleting them empties it.
    #[test]
    fn backups_held_after_a_no_are_offered_again() {
        saman::block_on_current(async move {
            let race = Race::new().await;
            let r = race.reading().to_string_lossy().into_owned();
            let p: api::PutParsedParams = serde_json::from_value(json!({"sources": [
                {"source": {"kind": "spec", "path": r}, "mtime": 1.0,
                 "entities": [{"id": format!("spec:{r}"), "kind": "spec", "title": CANARY,
                               "data": {"path": r, "line": 1}}]}
            ]}))
            .unwrap();
            put_parsed(&race.w, &race.coord, p).await.unwrap();
            let backup = race.dir.path().join("backup/old.db");
            std::fs::create_dir_all(backup.parent().unwrap()).unwrap();
            crate::fsio::write(&backup, format!("row {CANARY} end")).unwrap();
            let dirs = StoreDirs {
                home: race.home.clone(),
                config: race.config.clone(),
                hub: race.dir.path().join("hub"),
            };
            let ask = |delete: Value| {
                let (w, coord, dirs) = (race.w.clone(), race.coord.clone(), dirs.clone());
                async move {
                    let mut p = json!({"reload": true});
                    if !delete.is_null() {
                        p["delete_copies"] = delete;
                    }
                    privacy(&w, &coord, Some(&dirs), serde_json::from_value(p).unwrap())
                        .await
                        .unwrap()
                }
            };
            race.allow(&[]);
            let held = json!([backup.to_string_lossy()]);
            assert_eq!(ask(Value::Null).await["backups_holding"], held);
            // The user said no: the next answer, with nothing new revoked, lists the copy again.
            assert_eq!(ask(Value::Null).await["backups_holding"], held);
            let a = ask(held.clone()).await;
            assert_eq!(a["backups_removed"], held, "{a}");
            assert_eq!(a["backups_holding"], json!([]), "{a}");
            assert_eq!(ask(Value::Null).await["backups_holding"], json!([]));
        })
    }

    /// F12: the copies a revoke found are the store's (`held_copy`), not the process's: a restart offers them again.
    #[test]
    fn held_copies_survive_a_restart() {
        saman::block_on_current(async move {
            let race = Race::new().await;
            let r = race.reading().to_string_lossy().into_owned();
            let p: api::PutParsedParams = serde_json::from_value(json!({"sources": [
                {"source": {"kind": "spec", "path": r}, "mtime": 1.0,
                 "entities": [{"id": format!("spec:{r}"), "kind": "spec", "title": CANARY,
                               "data": {"path": r, "line": 1}}]}
            ]}))
            .unwrap();
            put_parsed(&race.w, &race.coord, p).await.unwrap();
            let backup = race.dir.path().join("backup/old.db");
            std::fs::create_dir_all(backup.parent().unwrap()).unwrap();
            crate::fsio::write(&backup, format!("row {CANARY} end")).unwrap();
            let dirs = StoreDirs {
                home: race.home.clone(),
                config: race.config.clone(),
                hub: race.dir.path().join("hub"),
            };
            race.allow(&[]);
            let p = serde_json::from_value(json!({"reload": true})).unwrap();
            privacy(&race.w, &race.coord, Some(&dirs), p).await.unwrap();
            // a new process: only the store remembers
            let again = CoordDb::spawn(race.dir.path().join("work.db"));
            assert_eq!(copies::held(&again).await.unwrap(), vec![backup]);
        })
    }

    /// The revoke race (call 8), the scan's half: a `graph/put-parsed` that resolved its projects before the opt-in
    /// was revoked writes after the revoke's excise. It reads the deny-list inside the writer, so it stores nothing
    /// of the file. Held by the test seam between resolve and write, never by a wait.
    #[test]
    fn a_put_resolved_before_a_revoke_stores_nothing() {
        saman::block_on_current(async move {
            let race = Race::new().await;
            let r = race.reading().to_string_lossy().into_owned();
            let p: api::PutParsedParams = serde_json::from_value(json!({"sources": [
                {"source": {"kind": "spec", "path": r}, "mtime": 1.0,
                 "entities": [{"id": format!("spec:{r}"), "kind": "spec", "title": CANARY,
                               "data": {"path": r, "line": 1}}]}
            ]}))
            .unwrap();
            let (reached, go) = hooks::arm(race.writer().path());
            let (w, coord) = (race.w.clone(), race.coord.clone());
            let scan = crate::clock::spawn_untracked(module_path!(), async move {
                put_parsed(&w, &coord, p).await
            });
            reached.await.unwrap();
            race.allow(&[]);
            let revoked = race.reload().await;
            assert_eq!(revoked.removed, [race.reading()]);
            go.send(()).unwrap();
            let answer = scan.await.unwrap().unwrap();
            assert_eq!(
                answer["refused"].as_array().map(Vec::len),
                Some(1),
                "{answer}"
            );
            assert_eq!(
                race.canaries().await,
                0,
                "the put brought the file in after the revoke"
            );
        })
    }

    /// The same race for `graph/record`: a folder added to the user's deny file while a record resolves.
    #[test]
    fn a_record_resolved_before_a_deny_entry_stores_nothing() {
        saman::block_on_current(async move {
            let race = Race::new().await;
            let repo = race.dir.path().join("w/repo");
            std::fs::create_dir_all(&repo).unwrap();
            let repo = std::fs::canonicalize(&repo).unwrap();
            race.w
                .db
                .write(system(), |tx| {
                    entity::create(
                        tx,
                        entity::EntityNew {
                            id: "task:t1".into(),
                            kind: "task".into(),
                            project: None,
                            title: Some("t".into()),
                            status: Some("open".into()),
                            body: None,
                            priority: None,
                            assignee: None,
                            data: json!({}),
                            origin: entity::Origin::Recorded,
                            source: None,
                        },
                    )?;
                    Ok(())
                })
                .await
                .unwrap();
            let p: api::RecordParams = serde_json::from_value(json!({
                "task": "task:t1", "repo": repo,
                "commits": [{"sha": "abcdef0123456789", "date": 1.0, "subject": CANARY}]
            }))
            .unwrap();
            let (reached, go) = hooks::arm(race.writer().path());
            let (w, coord) = (race.w.clone(), race.coord.clone());
            let rec = crate::clock::spawn_untracked(module_path!(), async move {
                record(&w, &coord, &user(), p).await
            });
            reached.await.unwrap();
            crate::fsio::write(
                race.config.join(norn::deny::DENY_FILE),
                json!({"version": 1, "entries": [{"kind": "folder", "path": repo}]}).to_string(),
            )
            .unwrap();
            assert_eq!(race.reload().await.denied_added.len(), 1);
            go.send(()).unwrap();
            assert!(rec.await.unwrap().is_err(), "the record is refused");
            assert_eq!(
                race.canaries().await,
                0,
                "the record wrote after the deny entry"
            );
        })
    }

    #[test]
    fn tasks_write_answers_the_new_title_and_a_conflict_commits_no_tx_row() {
        saman::block_on_current(async move {
            let (_dir, w, _, _) = fixture().await;
            let made = task_write(
                &w,
                json!({"op": "create", "title": "first", "project": MINE}),
            )
            .await;
            let id = made["id"].as_str().unwrap().to_owned();
            let renamed = task_write(
            &w,
            json!({"op": "update", "id": id, "ver": made["ver"], "title": "second", "project": MINE}),
        )
        .await;
            assert_eq!(renamed["title"], "second", "{renamed}");
            let txs = count(&w, "select count(*) from tx").await;
            let stale = task_write(
            &w,
            json!({"op": "update", "id": id, "ver": made["ver"], "title": "third", "project": MINE}),
        )
        .await;
            assert!(stale.get("conflict").is_some(), "{stale}");
            assert_eq!(count(&w, "select count(*) from tx").await, txs);
        })
    }

    /// The registry's class door stops an agent's `graph/grants` first (the row `grants/an-agent-cannot-grant-itself`);
    /// this one holds without it.
    #[test]
    fn grants_refuse_an_agent_past_the_registry() {
        saman::block_on_current(async move {
            let (_dir, w, _, _) = fixture().await;
            for class in [Class::Agent, Class::Service] {
                let caller = Caller {
                    class,
                    sid: Some("s1".into()),
                    job: None,
                    conn_id: 2,
                };
                for p in [
                    json!({"grant": {"who": "session:s1", "what": "*", "access": "read"}}),
                    json!({"revoke": "grant:x"}),
                    json!({"edit": {"id": "grant:x", "ops": ["status.done"]}}),
                    json!({"grant": {"who": "any-outside", "what": "*", "access": "task-write", "ops": ["note"]}}),
                ] {
                    let e = grants_of(&w, &caller, serde_json::from_value(p).unwrap())
                        .await
                        .unwrap_err();
                    assert_eq!(e.code, ErrorCode::NotAllowed, "{class:?}");
                }
            }
            assert!(grants_now(&w).await.is_empty());
        })
    }

    /// `graph grants show WHO --project P --profile NAME`: a grant that names a project or a profile applies to the actor
    /// only when the project or profile is given; another project's does not, and an unknown project is refused.
    #[test]
    fn show_counts_a_project_or_profile_grant_when_the_actor_names_them() {
        saman::block_on_current(async move {
            let (_dir, w, a, b) = fixture().await;
            let call = |p: Value| {
                let w = &w;
                async move { grants_of(w, &user(), serde_json::from_value(p).unwrap()).await }
            };
            for who in [format!("project:{a}"), "profile:claude".to_owned()] {
                call(json!({"grant": {"who": who, "what": format!("project:{a}"),
                "access": "task-write", "ops": ["note"]}}))
                .await
                .unwrap();
            }
            call(
                json!({"grant": {"who": format!("project:{b}"), "what": format!("project:{b}"),
            "access": "task-write", "ops": ["note"]}}),
            )
            .await
            .unwrap();
            let shown = |extra: Value| {
                let mut l = json!({"effective_for": "s-7", "active": true});
                for (k, v) in extra.as_object().unwrap() {
                    l[k] = v.clone();
                }
                call(json!({ "list": l }))
            };
            let count = |v: Value| v["grants"].as_array().unwrap().len();
            assert_eq!(
                count(shown(json!({})).await.unwrap()),
                0,
                "no project, no profile"
            );
            assert_eq!(
                count(shown(json!({"project": a.to_string()})).await.unwrap()),
                1
            );
            assert_eq!(count(shown(json!({"profile": "claude"})).await.unwrap()), 1);
            assert_eq!(
                count(
                    shown(json!({"project": format!("project:{a}"), "profile": "claude"}))
                        .await
                        .unwrap()
                ),
                2
            );
            assert_eq!(
                count(shown(json!({"project": b.to_string()})).await.unwrap()),
                1
            );
            assert!(shown(json!({"project": "project:no-such"})).await.is_err());
            let alone = call(json!({"list": {"project": a.to_string()}})).await;
            assert!(alone.is_err(), "a project names an actor");
        })
    }

    /// The user's write grants: made, listed by the actor they apply to, edited and revoked, each a user-class tx.
    #[test]
    fn task_write_grants_are_made_listed_edited_and_revoked_as_the_user() {
        saman::block_on_current(async move {
            let (_dir, w, a, _b) = fixture().await;
            let call = |p: Value| {
                let w = &w;
                async move { grants_of(w, &user(), serde_json::from_value(p).unwrap()).await }
            };
            let made = call(
                json!({"grant": {"who": "kind:claude", "what": format!("project:{a}"),
            "access": "task-write", "ops": ["note", "status.done"]}}),
            )
            .await
            .unwrap();
            let id = made["grant"]["id"].as_str().unwrap().to_owned();
            assert_eq!(made["grant"]["ops"], json!(["note", "status.done"]));
            assert_eq!(made["grant"]["who"], "kind:claude");
            // the grants that apply to one outside agent: its kind's, not another kind's
            let shown = |actor: &'static str| {
                call(json!({"list": {"effective_for": actor, "active": true}}))
            };
            assert_eq!(
                shown("ext:claude:7-ab").await.unwrap()["grants"]
                    .as_array()
                    .unwrap()
                    .len(),
                1
            );
            assert!(
                shown("ext:codex:7-ab").await.unwrap()["grants"]
                    .as_array()
                    .unwrap()
                    .is_empty()
            );
            // parked, an unknown who, a write grant without ops, ops on a read grant: refused
            for p in [
                json!({"grant": {"who": "any-outside", "what": format!("project:{a}"), "access": "task-write", "ops": ["status.parked"]}}),
                json!({"grant": {"who": "any-outside", "what": format!("project:{a}"), "access": "task-write"}}),
                json!({"grant": {"who": "any-outside", "what": format!("project:{a}"), "access": "read"}}),
                json!({"grant": {"who": "kind:claude", "what": "*", "access": "task-write", "ops": ["note"]}}),
                json!({"grant": {"who": "session:s", "what": format!("project:{a}"), "access": "read", "ops": ["note"]}}),
            ] {
                assert!(call(p.clone()).await.is_err(), "{p}");
            }
            let edited =
                call(json!({"edit": {"id": id, "ops": ["note"], "expires": now() + 3600.0}}))
                    .await
                    .unwrap();
            assert_eq!(edited["edited"], true);
            let gs = grants_now(&w).await;
            assert_eq!(gs.len(), 1);
            assert_eq!(gs[0].ops.as_deref(), Some(&["note".to_owned()][..]));
            assert!(gs[0].expires.is_some());
            let cleared = call(json!({"edit": {"id": id, "clear_expires": true}}))
                .await
                .unwrap();
            assert_eq!(cleared["edited"], true);
            assert!(grants_now(&w).await[0].expires.is_none());
            assert_eq!(call(json!({"revoke": id})).await.unwrap()["revoked"], true);
            assert_eq!(
                call(json!({"edit": {"id": id, "ops": ["note"]}}))
                    .await
                    .unwrap()["edited"],
                false
            );
            // every change is a user-class tx in the history, and nothing else wrote a grant
            assert!(
                count(
                    &w,
                    "select count(*) from tx where class = 'user' and tool = 'proto:graph/grants'"
                )
                .await
                    >= 4
            );
            assert_eq!(
                count(
                    &w,
                    "select count(*) from tx where class <> 'user' and tool = 'proto:graph/grants'"
                )
                .await,
                0
            );
        })
    }

    #[test]
    fn access_card_settle_makes_a_grant() {
        saman::block_on_current(async move {
            let (_dir, w, a, b) = fixture().await;
            let card = access_card(&w, Some("p1")).await;
            let r = settle(&w, &user(), card, "project".into(), now()).await;
            assert_eq!(r.unwrap(), json!({"settled": true}));
            let gs = grants_now(&w).await;
            assert_eq!(gs.len(), 1);
            assert_eq!(
                (&gs[0].who, &gs[0].what, gs[0].access),
                (&Who::Project(a), &What::Project(b), Access::Read)
            );
            // the requester hears it, and the card is settled once
            let heard = count(
                &w,
                "select count(*) from message where recipient = 'agent:s1'",
            )
            .await;
            assert_eq!(heard, 1);
            let again = settle(&w, &user(), card, "project".into(), now()).await;
            assert_eq!(again.unwrap(), json!({"settled": false}));
            assert_eq!(grants_now(&w).await.len(), 1);
            // a session grant and a profile grant name the session and its profile
            let card = access_card(&w, Some("p1")).await;
            settle(&w, &user(), card, "session".into(), now())
                .await
                .unwrap();
            let card = access_card(&w, Some("p1")).await;
            settle(&w, &user(), card, "profile".into(), now())
                .await
                .unwrap();
            let whos: Vec<Who> = grants_now(&w).await.into_iter().map(|g| g.who).collect();
            assert!(whos.contains(&Who::Session("s1".into())), "{whos:?}");
            assert!(whos.contains(&Who::Profile("p1".into())), "{whos:?}");
            // a profile choice for a session without one is refused, the card left open
            let card = access_card(&w, None).await;
            let e = settle(&w, &user(), card, "profile".into(), now())
                .await
                .unwrap_err();
            assert_eq!(e.code, ErrorCode::InvalidParams);
            let state: String =
                w.db.read(move |c| {
                    Ok(c.query_row("select state from card where id = ?1", [card], |r| r.get(0))?)
                })
                .await
                .unwrap();
            assert_eq!(state, "open");
        })
    }

    #[test]
    fn an_unknown_choice_is_invalid() {
        saman::block_on_current(async move {
            let (_dir, w, _, _) = fixture().await;
            let card = access_card(&w, None).await;
            let e = settle(&w, &user(), card, "maybe".into(), now())
                .await
                .unwrap_err();
            assert_eq!(
                (e.code, e.path.as_deref()),
                (ErrorCode::InvalidParams, Some("choice"))
            );
            assert!(grants_now(&w).await.is_empty());
            let open = count(&w, "select count(*) from card where state = 'open'").await;
            assert_eq!(open, 1);
        })
    }

    #[test]
    fn resolved_on_an_access_card_is_refuse() {
        saman::block_on_current(async move {
            let (_dir, w, _, _) = fixture().await;
            for choice in ["resolved", "refuse"] {
                let card = access_card(&w, Some("p1")).await;
                let r = settle(&w, &user(), card, choice.into(), now()).await;
                assert_eq!(r.unwrap(), json!({"settled": true}), "{choice}");
            }
            assert!(grants_now(&w).await.is_empty());
            let heard = count(
            &w,
            "select count(*) from message where recipient = 'agent:s1' and text like '%refused%'",
        )
        .await;
            assert_eq!(heard, 2);
        })
    }

    /// A user's task in project A, and a close card an agent proposed at its version: (task id, card).
    async fn close_card(w: &Writer, a: i64) -> (String, i64) {
        let id =
            w.db.write(TxMeta::new("user", TxClass::User, "test"), move |tx| {
                let mut u = StoreCaller::user();
                u.project = Some(a);
                match tracker::op(
                    tx,
                    &u,
                    TaskOp::Create {
                        title: "the task".into(),
                        body: None,
                        priority: None,
                        labels: Vec::new(),
                        acceptance: None,
                        parent: None,
                    },
                )? {
                    TaskAnswer::Done { id, .. } => Ok(id),
                    other => panic!("{other:?}"),
                }
            })
            .await
            .unwrap();
        let task = id.clone();
        let card =
            w.db.write(system(), move |tx| {
                let e = entity::by_id(tx.sql(), &task)?.unwrap();
                Ok(notices::close_card(
                    tx,
                    notices::Close {
                        entity: e.n,
                        task: &e.id,
                        title: "the task",
                        ver: e.ver,
                        by: "agent:s1",
                        note: None,
                    },
                    1.0,
                )?)
            })
            .await
            .unwrap();
        (id, card)
    }

    async fn status_of(w: &Writer, id: &str) -> Option<String> {
        let id = id.to_owned();
        w.db.read(move |c| Ok(entity::by_id(c, &id)?.and_then(|e| e.status)))
            .await
            .unwrap()
    }

    #[test]
    fn close_accept_sets_done() {
        saman::block_on_current(async move {
            let (_dir, w, a, _) = fixture().await;
            let (id, card) = close_card(&w, a).await;
            let r = settle(&w, &user(), card, "accept".into(), now()).await;
            assert_eq!(r.unwrap(), json!({"settled": true}));
            assert_eq!(status_of(&w, &id).await.as_deref(), Some("done"));
            // the change is the user's
            let actor = text_of(
            &w,
            "select t.actor from entity e join tx t on t.id = e.updated_tx where e.kind = 'task'",
        )
        .await;
            assert_eq!(actor, "user");
        })
    }

    #[test]
    fn close_accept_on_a_changed_task_conflicts() {
        saman::block_on_current(async move {
            let (_dir, w, a, _) = fixture().await;
            let (id, card) = close_card(&w, a).await;
            let task = id.clone();
            w.db.write(TxMeta::new("user", TxClass::User, "test"), move |tx| {
                let e = entity::by_id(tx.sql(), &task)?.unwrap();
                Ok(tracker::op(
                    tx,
                    &StoreCaller::user(),
                    TaskOp::Update {
                        id: task.clone(),
                        ver: e.ver,
                        title: Some("renamed".into()),
                        body: None,
                        priority: None,
                        acceptance: None,
                        status: None,
                    },
                )?)
            })
            .await
            .unwrap();
            let e = settle(&w, &user(), card, "accept".into(), now())
                .await
                .unwrap_err();
            assert_eq!(e.code, ErrorCode::InvalidParams);
            assert!(e.message.starts_with("conflict"), "{}", e.message);
            assert_ne!(status_of(&w, &id).await.as_deref(), Some("done"));
            let state: String =
                w.db.read(move |c| {
                    Ok(c.query_row("select state from card where id = ?1", [card], |r| r.get(0))?)
                })
                .await
                .unwrap();
            assert_eq!(state, "open", "the card stays open");
        })
    }

    #[test]
    fn close_reject_notifies() {
        saman::block_on_current(async move {
            let (_dir, w, a, _) = fixture().await;
            let (id, card) = close_card(&w, a).await;
            let before = count(
                &w,
                "select count(*) from message where recipient = 'agent:s1'",
            )
            .await;
            let r = settle(&w, &user(), card, "reject".into(), now()).await;
            assert_eq!(r.unwrap(), json!({"settled": true}));
            assert_ne!(status_of(&w, &id).await.as_deref(), Some("done"));
            let after = count(
                &w,
                "select count(*) from message where recipient = 'agent:s1'",
            )
            .await;
            assert_eq!(after, before + 1);
            let text = text_of(
                &w,
                "select text from message where recipient = 'agent:s1' order by id desc limit 1",
            )
            .await;
            assert!(text.contains("close rejected"), "{text}");
        })
    }

    #[test]
    fn settings_are_user_only() {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let config = dir.path().join("config");
            std::fs::create_dir_all(&config).unwrap();
            let (_store, runtime) = vitni::runtime_db::open(dir.path()).unwrap();
            let hub = Arc::new(hattr::Settings::new());
            hub.open(config, runtime);
            let set = |on, project: Option<&str>| api::SettingsParams {
                get: None,
                set: Some(api::SettingsSet {
                    only_user_closes: Some(on),
                    project: project.map(String::from),
                }),
            };
            assert_eq!(
                settings(&hub, &user(), set(true, None)).await.unwrap(),
                json!({"only_user_closes": true})
            );
            // any other class is refused at the method
            for class in [Class::Agent, Class::Service] {
                let caller = Caller { class, ..user() };
                let e = settings(&hub, &caller, set(false, None)).await.unwrap_err();
                assert_eq!(e.message, grants::SETTINGS_ARE_THE_USERS);
            }
            let get = api::SettingsParams {
                get: Some(runstav::methods::Empty::default()),
                set: None,
            };
            assert_eq!(
                settings(&hub, &user(), get).await.unwrap(),
                json!({"only_user_closes": true})
            );
        })
    }

    #[test]
    fn a_projects_own_value_beats_the_users_for_its_tasks_only() {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let config = dir.path().join("config");
            std::fs::create_dir_all(&config).unwrap();
            let (_store, runtime) = vitni::runtime_db::open(dir.path()).unwrap();
            let hub = Arc::new(hattr::Settings::new());
            hub.open(config, runtime);
            let (mine, theirs) = (dir.path().join("mine"), dir.path().join("theirs"));
            std::fs::create_dir_all(&mine).unwrap();
            std::fs::create_dir_all(&theirs).unwrap();
            let set = |on, project: Option<&Path>| api::SettingsParams {
                get: None,
                set: Some(api::SettingsSet {
                    only_user_closes: Some(on),
                    project: project.map(|p| p.to_string_lossy().into_owned()),
                }),
            };
            settings(&hub, &user(), set(true, None)).await.unwrap();
            settings(&hub, &user(), set(false, Some(&mine)))
                .await
                .unwrap();
            assert!(!hub.only_user_closes_for(Some(&mine)));
            assert!(hub.only_user_closes_for(Some(&theirs)));
            assert!(hub.only_user_closes_for(None));
        })
    }

    /// An excise of a task whose title a kept backup and a session transcript both hold; `flags` are the
    /// `rotate_backups` / `transcripts` params. Returns the answer and the two files.
    async fn excise_with_copies(flags: Value) -> (Value, PathBuf, PathBuf, tempfile::TempDir) {
        const TEXT: &str = "secret title of the task";
        let (dir, w, _, _) = fixture().await;
        let made = task_write(&w, json!({"op": "create", "title": TEXT, "project": MINE})).await;
        let id = made["id"].as_str().unwrap().to_owned();
        let backup = dir.path().join("backup/old.db");
        let sessions = dir.path().join("hub/sessions");
        std::fs::create_dir_all(backup.parent().unwrap()).unwrap();
        std::fs::create_dir_all(&sessions).unwrap();
        let transcript = sessions.join("s1.jsonl");
        crate::fsio::write(&backup, format!("row {TEXT} end")).unwrap();
        crate::fsio::write(&transcript, format!("{{\"text\": \"{TEXT}\"}}\n")).unwrap();
        let mut p = json!({"target": id, "reason": "r"});
        p.as_object_mut()
            .unwrap()
            .extend(flags.as_object().unwrap().clone());
        let dirs = StoreDirs {
            home: dir.path().join("home"),
            config: dir.path().join("config"),
            hub: dir.path().join("hub"),
        };
        let a = excise_of(&w, Some(&dirs), &user(), serde_json::from_value(p).unwrap())
            .await
            .unwrap();
        (a, backup, transcript, dir)
    }

    /// With the flags the kept backup is removed and the transcript redacted, and the answer lists them.
    #[test]
    fn the_excise_removes_and_redacts_the_copies_when_asked() {
        saman::block_on_current(async move {
            let (a, backup, transcript, _dir) =
                excise_with_copies(json!({"rotate_backups": true, "transcripts": true})).await;
            assert_eq!(
                a["backups_removed"],
                json!([backup.to_string_lossy()]),
                "{a}"
            );
            assert_eq!(a["backups_holding"], json!([]), "{a}");
            assert_eq!(
                a["transcripts_redacted"],
                json!([transcript.to_string_lossy()]),
                "{a}"
            );
            assert_eq!(a["transcripts_holding"], json!([]), "{a}");
            assert!(!backup.exists());
            let t = crate::fsio::read_to_string(&transcript).unwrap();
            assert!(!t.contains("secret title"), "{t}");
        })
    }

    /// Without the flags both copies stay as they were and the answer lists them as still holding the text.
    #[test]
    fn the_excise_leaves_the_copies_alone_unless_asked() {
        saman::block_on_current(async move {
            let (a, backup, transcript, _dir) = excise_with_copies(json!({})).await;
            assert_eq!(
                a["backups_holding"],
                json!([backup.to_string_lossy()]),
                "{a}"
            );
            assert_eq!(a["backups_removed"], json!([]), "{a}");
            assert_eq!(
                a["transcripts_holding"],
                json!([transcript.to_string_lossy()]),
                "{a}"
            );
            assert_eq!(a["transcripts_redacted"], json!([]), "{a}");
            assert_eq!(
                crate::fsio::read_to_string(&backup).unwrap(),
                "row secret title of the task end"
            );
            assert!(
                crate::fsio::read_to_string(&transcript)
                    .unwrap()
                    .contains("secret title of the task")
            );
        })
    }

    /// URDR-EXCISE-OF-MUTANTS-1: the answer of `graph/excise` reports each count of what the excise did (pinned
    /// field by field, so a dropped field fails here).
    #[test]
    fn the_excise_answer_reports_each_count() {
        saman::block_on_current(async move {
            let (_dir, w, _, _) = fixture().await;
            let made = task_write(
                &w,
                json!({"op": "create", "title": "first title of the task", "project": MINE}),
            )
            .await;
            let id = made["id"].as_str().unwrap().to_owned();
            task_write(
            &w,
            json!({"op": "update", "id": id, "ver": made["ver"], "title": "second title of the task", "project": MINE}),
        )
        .await;
            // a third tx whose note quotes the title: it is blanked too
            let n = count(&w, "select n from entity where kind = 'task'").await;
            let mut noted = TxMeta::new("agent:s1", TxClass::Agent, "test");
            noted.note = Some("because first title of the task".into());
            w.db.graph_writer()
                .unwrap()
                .write(noted, move |tx| {
                    urdr::graph::entity::update(
                        tx,
                        n,
                        None,
                        urdr::graph::entity::Changes {
                            body: Some(Some("a body".into())),
                            ..Default::default()
                        },
                    )
                    .map(|_| ())
                })
                .await
                .unwrap();
            let before = count(&w, "select max(id) from tx").await;
            let p: api::ExciseParams =
                serde_json::from_value(json!({"target": id, "reason": "r"})).unwrap();
            let a = excise_of(&w, None, &user(), p).await.unwrap();
            let after = count(&w, "select max(id) from tx").await;
            assert_eq!(after, before + 1, "the excise is one tx");
            assert_eq!(a["tx"], json!(after), "{a}");
            assert_eq!(a["entities"], json!(1), "{a}");
            assert_eq!(a["versions"], json!(3), "{a}");
            assert_eq!(a["txs_blanked"], json!(1), "{a}");
            assert_eq!(a["blanked"], json!(2), "{a}");
        })
    }

    /// The user's `graph/revert`: `cascade` only says what a tx's revert or a version put back would do (nothing is
    /// written); without it the entity is put back to the version.
    #[test]
    fn a_cascade_revert_writes_nothing_and_a_version_is_put_back() {
        saman::block_on_current(async move {
            let (_dir, w, _, _) = fixture().await;
            let made = task_write(
                &w,
                json!({"op": "create", "title": "first", "project": MINE}),
            )
            .await;
            let id = made["id"].as_str().unwrap().to_owned();
            task_write(
            &w,
            json!({"op": "update", "id": id, "ver": made["ver"], "title": "second", "project": MINE}),
        )
        .await;
            let t = count(&w, "select max(id) from tx").await;
            let n = count(&w, "select n from entity where kind = 'task'").await;
            let txs = count(&w, "select count(*) from tx").await;
            let me = user();
            let rev = |p: Value| revert(&w, &me, serde_json::from_value(p).unwrap());
            for p in [
                json!({"tx": t, "cascade": true}),
                json!({"entity": id, "ver": 1, "cascade": true}),
            ] {
                let r = rev(p.clone()).await.unwrap();
                assert_eq!(
                    (&r["listed"], &r["reverted"]["entities"]),
                    (&json!(true), &json!([n])),
                    "{p}: {r}"
                );
                assert_eq!(count(&w, "select count(*) from tx").await, txs, "{p}");
                let title = text_of(&w, "select title from entity where kind = 'task'").await;
                assert_eq!(title, "second", "{p}");
            }
            let r = rev(json!({"entity": id, "ver": 1})).await.unwrap();
            assert_eq!(r["reverted"]["entities"], json!([n]), "{r}");
            assert!(r.get("listed").is_none(), "{r}");
            let title = text_of(&w, "select title from entity where kind = 'task'").await;
            assert_eq!(title, "first");
        })
    }

    /// The user's `graph/proposed`: `accept` marks an agent's proposed tx accepted and keeps its change; `reject`
    /// reverts it (a proposed entity is retired).
    #[test]
    fn the_user_accepts_and_rejects_proposed_txs() {
        saman::block_on_current(async move {
            let (_dir, w, _, _) = fixture().await;
            let mut propose = Vec::new();
            for id in ["task:p1", "task:p2"] {
                let mut m = TxMeta::new("agent:s1", TxClass::Agent, "mcp:task_write/create");
                m.session = Some("s1".into());
                m.state = urdr::graph::TxState::Proposed;
                let t =
                    w.db.write(m, move |tx| {
                        entity::create(
                            tx,
                            entity::EntityNew {
                                id: id.into(),
                                kind: "task".into(),
                                project: None,
                                title: Some(id.into()),
                                status: Some("open".into()),
                                body: None,
                                priority: None,
                                assignee: None,
                                data: json!({}),
                                origin: entity::Origin::Recorded,
                                source: None,
                            },
                        )?;
                        Ok(tx.id())
                    })
                    .await
                    .unwrap();
                propose.push(t);
            }
            let state = |t: i64| {
                w.db.read(move |c| {
                    Ok(c.query_row("select state from tx where id = ?1", [t], |r| {
                        r.get::<_, String>(0)
                    })?)
                })
            };
            let me = user();
            let decide = |p: Value| proposed(&w, &me, serde_json::from_value(p).unwrap());
            let r = decide(json!({"accept": [propose[0]]})).await.unwrap();
            assert!(r["reverted"].is_object(), "{r}");
            assert_eq!(state(propose[0]).await.unwrap(), "accepted");
            let r = decide(json!({"reject": [propose[1]]})).await.unwrap();
            let p2 = count(&w, "select n from entity where id = 'task:p2'").await;
            assert_eq!(r["reverted"]["entities"], json!([p2]), "{r}");
            assert_eq!(state(propose[1]).await.unwrap(), "reverted");
            let live = count(
                &w,
                "select count(*) from entity where kind = 'task' and retired_tx is null",
            )
            .await;
            assert_eq!(live, 1, "p1 kept, p2 retired");
        })
    }

    /// An access card that names no session can't be settled with `session`: refused, no grant, the card open.
    #[test]
    fn a_session_choice_on_a_card_without_a_session_is_refused() {
        saman::block_on_current(async move {
            let (_dir, w, _, _) = fixture().await;
            let data = json!({"profile": "p1", "project": MINE, "target": THEIRS, "reason": "r", "known": true,
                          "choices": ["session", "project", "profile", "refuse"]});
            let card =
                w.db.write(TxMeta::new("agent:s1", TxClass::Agent, "test"), move |tx| {
                    cards::card_create(
                        tx,
                        NewCard {
                            job: None,
                            task: None,
                            kind: Some("access".into()),
                            title: Some("asks to read".into()),
                            data: Some(data),
                        },
                        1.0,
                    )
                })
                .await
                .unwrap();
            let e = settle(&w, &user(), card, "session".into(), now())
                .await
                .unwrap_err();
            assert!(e.message.contains("names no session"), "{}", e.message);
            assert!(grants_now(&w).await.is_empty());
            let open = count(&w, "select count(*) from card where state = 'open'").await;
            assert_eq!(open, 1);
        })
    }

    /// Review finding 10 (Task 15b: `expires` = the session's end for `session`): a session grant from an access card
    /// expires; a project or profile grant lasts until it is revoked.
    #[test]
    fn a_session_grant_from_an_access_card_expires() {
        saman::block_on_current(async move {
            let (_dir, w, _, _) = fixture().await;
            let at = now();
            let card = access_card(&w, Some("p1")).await;
            settle(&w, &user(), card, "session".into(), at)
                .await
                .unwrap();
            let card = access_card(&w, Some("p1")).await;
            settle(&w, &user(), card, "project".into(), at)
                .await
                .unwrap();
            let gs = grants_now(&w).await;
            let session = gs
                .iter()
                .find(|g| g.who == Who::Session("s1".into()))
                .unwrap();
            let ends = session.expires.expect("a session grant expires");
            assert!(ends > at, "{ends} after {at}");
            assert!(ends <= at + SESSION_GRANT_SECS, "a day at most: {ends}");
            assert!(session.active(at) && !session.active(ends));
            let project = gs
                .iter()
                .find(|g| matches!(g.who, Who::Project(_)))
                .unwrap();
            assert_eq!(project.expires, None);
        })
    }

    /// A settings access card (Task 32) of session s1 asking for NAME in SCOPE.
    async fn setting_card(w: &Writer, scope: &str, name: &str) -> i64 {
        let data = json!({"session": "s1", "profile": "p1", "job": null, "project": "r1", "project_n": null,
                          "setting": {"scope": scope, "name": name, "value": "100", "reason": "r", "root": null},
                          "choices": ["once", "session", "refuse"]});
        w.db.write(TxMeta::new("agent:s1", TxClass::Agent, "test"), move |tx| {
            cards::card_create(
                tx,
                NewCard {
                    job: None,
                    task: None,
                    kind: Some("access".into()),
                    title: Some("s1 asks to set".into()),
                    data: Some(data),
                },
                1.0,
            )
        })
        .await
        .unwrap()
    }

    async fn card_state(w: &Writer, card: i64) -> String {
        w.db.read(move |c| {
            Ok(c.query_row("select state from card where id = ?1", [card], |r| r.get(0))?)
        })
        .await
        .unwrap()
    }

    /// Task 32: `session` makes an options grant of the card's one setting for its session (a day), `once` one of a
    /// minute that is revoked after the propose; `refuse` and `resolved` none. The session hears each.
    #[test]
    fn a_settings_card_settles_into_a_grant_of_one_setting() {
        saman::block_on_current(async move {
            let (_dir, w, _, _) = fixture().await;
            let at = now();
            let card = setting_card(&w, "global", "fill-column").await;
            let r = settle(&w, &user(), card, "session".into(), at).await;
            assert_eq!(r.unwrap(), json!({"settled": true}));
            let gs = grants_now(&w).await;
            assert_eq!(gs.len(), 1);
            let g = &gs[0];
            assert_eq!(
                (&g.who, &g.what, g.access, &g.names),
                (
                    &Who::Session("s1".into()),
                    &What::OptionsGlobal,
                    Access::Options,
                    &Some(vec!["fill-column".to_string()])
                )
            );
            let near = |e: Option<f64>, want: f64| e.is_some_and(|e| (e - want).abs() < 0.01);
            assert!(near(g.expires, at + SESSION_GRANT_SECS), "{:?}", g.expires);
            assert!(g.active(at));
            let heard = count(
            &w,
            "select count(*) from message where recipient = 'agent:s1' \
             and text like 'your settings request (card %): allowed for this session: fill-column%'",
        )
        .await;
            assert_eq!(heard, 1);
            // a project scope's grant is options:project; once is revoked at once (no tools: nothing proposed, and the
            // session hears that too)
            let card = setting_card(&w, "shared", "tab-width").await;
            settle(&w, &user(), card, "once".into(), at).await.unwrap();
            let gs = grants_now(&w).await;
            let once = gs
                .iter()
                .find(|g| g.names == Some(vec!["tab-width".to_string()]))
                .unwrap();
            assert_eq!(once.what, What::OptionsProject);
            assert!(
                near(once.expires, at + ONCE_GRANT_SECS),
                "{:?}",
                once.expires
            );
            assert_eq!(once.status, "revoked");
            let heard = count(
            &w,
            "select count(*) from message where recipient = 'agent:s1' and text like '%allowed once: tab-width%'",
        )
        .await;
            assert_eq!(heard, 1);
            let failed = count(
            &w,
            "select count(*) from message where text like '%allowed, but it could not be proposed%'",
        )
        .await;
            assert_eq!(failed, 2);
            for choice in ["refuse", "resolved"] {
                let card = setting_card(&w, "global", "fill-column").await;
                let r = settle(&w, &user(), card, choice.into(), at).await;
                assert_eq!(r.unwrap(), json!({"settled": true}), "{choice}");
                assert_ne!(card_state(&w, card).await, "open", "{choice}");
            }
            assert_eq!(grants_now(&w).await.len(), 2);
            let refused = count(
            &w,
            "select count(*) from message where text like '%refused: fill-column stays as it is'",
        )
        .await;
            assert_eq!(refused, 2);
            // settled once
            let again = settle(&w, &user(), card, "session".into(), at).await;
            assert_eq!(again.unwrap(), json!({"settled": false}));
            assert_eq!(grants_now(&w).await.len(), 2);
        })
    }

    /// F12: a crash between a settings card's settle and its proposal loses nothing: the card stays settled with its
    /// follow-up pending, and the hub's start finishes it once.
    #[test]
    fn an_allowed_card_proposes_after_a_crash() {
        saman::block_on_current(async move {
            let (_dir, w, _, _) = fixture().await;
            let card = setting_card(&w, "global", "fill-column").await;
            follow_ups::crash_before_follow_up();
            settle(&w, &user(), card, "session".into(), now())
                .await
                .unwrap();
            let tried = "select count(*) from message where text like '%allowed, but it could not be proposed%'";
            assert_eq!(count(&w, tried).await, 0, "the follow-up did not run");
            assert_eq!(follow_ups::on_start(&w, None).await, 1);
            assert_eq!(count(&w, tried).await, 1);
            assert_eq!(follow_ups::on_start(&w, None).await, 0, "once");
        })
    }

    /// Task 32: a choice of another card kind is invalid; a card whose request no longer holds (a deny-listed or a
    /// glob name) is refused and stays open.
    #[test]
    fn a_settings_card_is_the_users_and_is_checked_again() {
        saman::block_on_current(async move {
            let (_dir, w, _, _) = fixture().await;
            let card = setting_card(&w, "global", "fill-column").await;
            for choice in ["project", "profile", "maybe"] {
                let e = settle(&w, &user(), card, choice.into(), now())
                    .await
                    .unwrap_err();
                assert_eq!(
                    (e.code, e.path.as_deref()),
                    (ErrorCode::InvalidParams, Some("choice")),
                    "{choice}"
                );
            }
            assert_eq!(card_state(&w, card).await, "open");
            assert!(grants_now(&w).await.is_empty());
            for name in ["agents.profiles", "after-save-hook", "fill-*"] {
                let card = setting_card(&w, "global", name).await;
                let e = settle(&w, &user(), card, "session".into(), now())
                    .await
                    .unwrap_err();
                assert_eq!(e.code, ErrorCode::InvalidParams, "{name}: {}", e.message);
                assert_eq!(card_state(&w, card).await, "open", "{name}");
                // refusing it still works
                let r = settle(&w, &user(), card, "refuse".into(), now()).await;
                assert_eq!(r.unwrap(), json!({"settled": true}), "{name}");
            }
            assert!(grants_now(&w).await.is_empty());
        })
    }

    /// Task 32: `settings/confirm` settles only an agent's proposed tx of `settings_change`; ok accepts it, else it is
    /// reverted; the agent hears either.
    #[test]
    fn settings_confirm_settles_only_a_proposed_settings_change() {
        saman::block_on_current(async move {
            let (_dir, w, _, _) = fixture().await;
            let propose = |tool: &'static str, id: &'static str| {
                let mut m = TxMeta::new("agent:s1", TxClass::Agent, tool);
                m.session = Some("s1".into());
                m.state = urdr::graph::TxState::Proposed;
                w.db.write(m, move |tx| {
                    entity::create(
                        tx,
                        entity::EntityNew {
                            id: id.into(),
                            kind: "task".into(),
                            project: None,
                            title: Some(id.into()),
                            status: Some("open".into()),
                            body: None,
                            priority: None,
                            assignee: None,
                            data: json!({}),
                            origin: entity::Origin::Recorded,
                            source: None,
                        },
                    )?;
                    Ok(tx.id())
                })
            };
            let other = propose("mcp:task_write/create", "task:p1").await.unwrap();
            let mine = propose(norn::tools::settings::PROPOSED_TOOL, "task:p2")
                .await
                .unwrap();
            let mine2 = propose(norn::tools::settings::PROPOSED_TOOL, "task:p3")
                .await
                .unwrap();
            let wr = &w;
            let confirm = |caller: Caller, tx: i64, ok: bool| {
                let p = serde_json::from_value(json!({"tx": tx, "ok": ok, "error": "no"})).unwrap();
                async move { settings_confirm(wr, &caller, p).await }
            };
            let e = confirm(user(), other, true).await.unwrap_err();
            assert!(
                e.message
                    .contains("not an agent's proposed settings change"),
                "{}",
                e.message
            );
            assert_eq!(
                confirm(user(), mine, true).await.unwrap(),
                json!({"state": "accepted"})
            );
            assert_eq!(
                confirm(user(), mine2, false).await.unwrap(),
                json!({"state": "reverted"})
            );
            let e = confirm(user(), mine, true).await.unwrap_err();
            assert!(
                e.message.contains("not an agent's proposed"),
                "{}",
                e.message
            );
            let states = text_of(
            &w,
            "select group_concat(state, ' ') from (select state from tx where tool like 'mcp:%' order by id)",
        )
        .await;
            assert_eq!(states, "proposed accepted reverted");
            let heard = count(
            &w,
            "select count(*) from message where recipient = 'agent:s1' and text like 'your settings change (tx %'",
        )
        .await;
            assert_eq!(heard, 2);
        })
    }

    #[test]
    fn tools_resolution_task_then_profile_then_on() {
        for (task, profile, on) in [
            (None, None, true),
            (None, Some(false), false),
            (None, Some(true), true),
            (Some(true), Some(false), true),
            (Some(false), Some(true), false),
            (Some(false), None, false),
        ] {
            assert_eq!(
                tool_sets(task, profile),
                ToolSets {
                    tracker: on,
                    debug: false
                },
                "{task:?} {profile:?}"
            );
        }
    }

    /// A browser row's card for session s1 (in PLAN), as the matrix gate makes it (Balanced asks a chat for all three
    /// rows).
    async fn browser_card(w: &Writer, a: &str, plan: Option<&str>, facts: Value) -> i64 {
        use crate::matrix_gate::{ActionCtx, Gate, MatrixGate};
        let ctx = ActionCtx {
            session: Some("s1".into()),
            plan: plan.map(Into::into),
            facts: serde_json::from_value(facts).unwrap(),
            ..ActionCtx::default()
        };
        let a = norn::matrix::Action::from_id(a).unwrap();
        let g = MatrixGate::default();
        g.apply_setting(&json!({"preset": "balanced"})).unwrap();
        let who = norn::matrix::Who {
            role: Some(norn::matrix::Role::Chat),
            ..norn::matrix::Who::default()
        };
        let gate =
            w.db.write(system(), move |tx| g.check(tx, &who, a, &ctx, now()))
                .await
                .unwrap();
        let Gate::Ask(card) = gate else {
            panic!("asked: {gate:?}")
        };
        card
    }

    async fn user_plan(w: &Writer, id: &'static str) {
        w.db.write(TxMeta::new("user", TxClass::User, "test"), move |tx| {
            entity::create(
                tx,
                entity::EntityNew {
                    id: id.into(),
                    kind: "plan".into(),
                    project: None,
                    title: Some("p".into()),
                    status: None,
                    body: None,
                    priority: None,
                    assignee: None,
                    data: json!({}),
                    origin: entity::Origin::Recorded,
                    source: None,
                },
            )?;
            Ok(())
        })
        .await
        .unwrap();
    }

    fn private(target: &str, addr: &str, class: &str) -> Value {
        json!({"target": {"host_port": target}, "addr": addr, "class": class})
    }

    /// Each choice of a browser card writes its grant in the user's settle: once (the card's window, the web card's
    /// first host only), session, plan, a LAN literal's /24 and all private; `allow` is once.
    #[test]
    fn a_browser_card_settles_into_its_grant() {
        saman::block_on_current(async move {
            let (_dir, w, _, _) = fixture().await;
            user_plan(&w, "plan:p1").await;
            let at = now();
            let lan = private("192.168.1.20:8080", "192.168.1.20:8080", "lan");
            // in an order where no grant already covers the next card's question (the gate would allow it, no card)
            let cases: [(&str, Value, &str, Option<&str>); 6] = [
                (
                    "browser.web",
                    json!({"host": "example.com:443"}),
                    "plan",
                    Some("plan:p1"),
                ),
                (
                    "browser.web",
                    json!({"host": "example.com:443"}),
                    "allow",
                    None,
                ),
                ("browser.private", lan.clone(), "session/cidr", None),
                (
                    "browser.private",
                    lan.clone(),
                    "plan/all-private",
                    Some("plan:p1"),
                ),
                ("browser.private", lan.clone(), "session", None),
                ("browser", json!({}), "once", None),
            ];
            for (a, facts, choice, plan) in cases {
                let card = browser_card(&w, a, plan, facts).await;
                let r = settle(&w, &user(), card, choice.into(), at).await;
                assert_eq!(r.unwrap(), json!({"settled": true}), "{a} {choice}");
            }
            let gs = grants_now(&w).await;
            assert_eq!(gs.len(), 6, "{gs:?}");
            let near = |e: Option<f64>, want: f64| e.is_some_and(|e| (e - want).abs() < 0.01);
            let web: Vec<_> = gs
                .iter()
                .filter(
                    |g| matches!(&g.what, What::Matrix { action, .. } if action == "browser.web"),
                )
                .collect();
            // allow → once: the first host, for the window
            let once = web.iter().find(|g| g.expires.is_some()).unwrap();
            assert_eq!(once.who, Who::Session("s1".into()));
            assert!(near(once.expires, at + 600.0), "{:?}", once.expires);
            assert!(
                matches!(&once.what, What::Matrix { host: Some(h), .. } if h == "example.com:443"),
                "{:?}",
                once.what
            );
            let plan = web.iter().find(|g| g.expires.is_none()).unwrap();
            assert_eq!(plan.who, Who::Plan("plan:p1".into()));
            assert!(matches!(&plan.what, What::Matrix { host: None, .. }));
            let targets: Vec<(Who, Option<Value>)> = gs
                .iter()
                .filter_map(|g| match &g.what {
                    What::Matrix { action, target, .. } if action == "browser.private" => {
                        Some((g.who.clone(), target.clone()))
                    }
                    _ => None,
                })
                .collect();
            let s1 = || Who::Session("s1".into());
            for want in [
                (s1(), Some(json!({"host_port": "192.168.1.20:8080"}))),
                (
                    s1(),
                    Some(json!({"cidr": "192.168.1.0/24", "ports": "8080"})),
                ),
                (Who::Plan("plan:p1".into()), Some(json!("all_private"))),
            ] {
                assert!(targets.contains(&want), "{want:?} in {targets:?}");
            }
            // the session hears each yes
            let heard = count(
            &w,
            "select count(*) from message where recipient = 'agent:s1' and text like '%: allowed (%'",
        )
        .await;
            assert_eq!(heard, 6);
        })
    }

    /// A choice the card does not list is invalid at `choice` and the card stays open; `deny` is refuse, which marks
    /// the card refused and writes no grant; a plan choice for a session with no plan is not listed.
    #[test]
    fn a_browser_card_takes_only_its_choices_and_records_a_refusal() {
        saman::block_on_current(async move {
            let (_dir, w, _, _) = fixture().await;
            let name = private("printer.local:631", "192.168.1.20:631", "lan");
            let card = browser_card(&w, "browser.private", None, name).await;
            for choice in [
                "plan",
                "session/cidr",
                "session/all-private",
                "project",
                "maybe",
            ] {
                let e = settle(&w, &user(), card, choice.into(), now())
                    .await
                    .unwrap_err();
                assert_eq!(
                    (e.code, e.path.as_deref()),
                    (ErrorCode::InvalidParams, Some("choice")),
                    "{choice}"
                );
            }
            assert_eq!(card_state(&w, card).await, "open");
            let r = settle(&w, &user(), card, "deny".into(), now()).await;
            assert_eq!(r.unwrap(), json!({"settled": true}));
            assert!(grants_now(&w).await.is_empty());
            let (choice, refused): (String, bool) =
                w.db.read(move |c| {
                    Ok(c.query_row(
                        "select choice, json_extract(data, '$.refused') from card where id = ?1",
                        [card],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )?)
                })
                .await
                .unwrap();
            assert_eq!((choice.as_str(), refused), ("refuse", true));
        })
    }
}
