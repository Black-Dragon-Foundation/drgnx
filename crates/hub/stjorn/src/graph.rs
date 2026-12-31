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
//!   (`reject`, `resolved`). The requester hears either way. A `mirror-confirm` card's answer is the mirror's resolve,
//!   its move told as a `mirror-state` like every other.
//! - **Errors** as the front's other writes: a refusal is `invalid-params` with its text, a newer file `schema`, the
//!   rest `internal`; what only the user may do, asked by another class, is `not-allowed`.

mod copies;
pub mod follow_ups;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use crate::coord::{self, Writer};
use crate::dispatch::Caller;
use crate::records::worker::Emit;
use norn::deny::{Looked, may_export, may_import};
use norn::grants::{self, Access, What, Who};
use norn::lifecycle::card::FollowUpResult;
use norn::parsed;
use norn::project::ProjectCache;
use norn::read::outline;
use norn::scope::{self, Caller as StoreCaller};
use norn::store::{CoordError, WTx};
use norn::tracker::{self, TaskAnswer, TaskOp, tree};
use norn::write::options as write_options;
use norn::write::{cards, messages, notices};
use runstav::methods::Params;
use runstav::methods::coord::Settled;
use runstav::methods::graph as api;
use runstav::methods::settings as settings_api;
use runstav::methods::tasks as tasks_api;
use runstav::page::{Multi, Page, after_key, cursor_gone, page_lazy, page_offset, page_vec};
use runstav::types::Capped;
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
use verk::{Coord, GraphStore, ToolSets};

/// Where the store's other files are (set by the server once the store is open).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoreDirs {
    /// The user's home (the personal-notes deny-list).
    pub home: PathBuf,
    /// drgnx's config folder (`personal-notes-allow.json`).
    pub config: PathBuf,
    /// `<state>/hub` (the session transcripts in `sessions/`).
    pub hub: PathBuf,
    /// The trees of the agents' steps, `<state>/hub/checkpoints`, with the rule of what they must not hold.
    pub checkpoints: eykt::snapshot::Checkpoints,
}

fn error(code: ErrorCode, message: impl ToString, path: Option<&str>) -> Error {
    Error::new(code, message.to_string()).with_path_opt(path.map(str::to_owned))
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
        WriteError::Refused(text) | WriteError::Missing(text) => {
            (ErrorCode::InvalidParams, text.clone())
        }
        WriteError::Conflict(_) => (ErrorCode::InvalidParams, e.to_string()),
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

/// The hub's graph store, for a call that no file of the user goes in or out by.
fn store(tools: &Coord) -> Result<GraphStore, Error> {
    let g = tools.graph().cloned();
    g.ok_or_else(|| internal("the graph store is not open"))
}

/// The hub's graph store and the look at the deny-list for one call of its doors ([`Looked::door`]).
async fn door(tools: &Coord) -> Result<(GraphStore, Looked), Error> {
    let g = store(tools)?;
    let looked = g.deny.look().await;
    Ok((g, looked))
}

/// DIRS resolved to projects (git), on a blocking thread; an error naming git when it cannot answer for one.
async fn resolve(dirs: Vec<PathBuf>) -> Result<ProjectCache, Error> {
    if dirs.is_empty() {
        return Ok(ProjectCache::default());
    }
    crate::clock::blocking(move |b| {
        let mut cache = ProjectCache::default();
        for d in &dirs {
            cache.fill(b, d).map_err(|e| e.to_string())?;
        }
        Ok::<_, String>(cache)
    })
    .await
    .map_err(|e| internal(e.to_string()))?
    .map_err(internal)
}

/// The project of DIR through norn's door (`norn::project::folder::project_of`), its error as the sentence the callers
/// carry.
pub(crate) async fn project_of(
    db: &norn::store::CoordDb,
    dir: &Path,
) -> Result<Option<norn::project::folder::Found>, String> {
    norn::project::folder::project_of(db, dir)
        .await
        .map_err(|e| e.to_string())
}

/// [`project_of`] for a caller that has no use for a folder that is no repository (`norn::project::folder::repo_of`):
/// such a folder is never written to the table.
pub(crate) async fn repo_of(
    db: &norn::store::CoordDb,
    dir: &Path,
) -> Result<Option<norn::project::folder::Found>, String> {
    norn::project::folder::repo_of(db, dir)
        .await
        .map_err(|e| e.to_string())
}

/// F in one request of WRITER after its `tx` row from META; a store that is not open runs its opening rule again at the
/// start of the write's group.
async fn write<R, F>(writer: &WriterHandle, meta: TxMeta, f: F) -> Result<Written<R>, Error>
where
    R: Serialize + DeserializeOwned + Send + 'static,
    F: for<'t, 'c> FnOnce(&'t mut Tx<'c>) -> Result<R, WriteError> + Send + 'static,
{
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

/// The store's methods (`graph/*`, `tasks/*`) when PARAMS is one; any other method's params come back.  EMIT hears
/// the mirror moves a card's answer makes (the host's broadcast).
pub async fn serve(
    w: &Writer,
    tools: &Coord,
    moves: Moves<'_>,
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
        Params::GraphImport(p) => import(w, tools, moves.lane, p).await,
        Params::GraphBackup(_) => backup_now(tools, hub).await,
        Params::GraphCompact(p) => compact_of(w, tools, caller, p).await,
        Params::GraphScrub(_) => scrub_of(w).await,
        Params::GraphSettings(p) => settings(hub, caller, p).await,
        Params::GraphPrivacy(p) => privacy(w, tools, moves.lane, p).await,
        Params::SettingsRecord(p) => settings_record(w, tools, caller, p).await,
        // here rather than in crate::coord: a settings card's allowed change is proposed through the tools
        Params::CardsSettle(p) => {
            let choice = p.choice.as_str().to_owned();
            settle_with(w, Some(tools), moves, caller, int(p.card), choice, now()).await
        }
        Params::TasksReady(p) => tasks_ready(w, p).await,
        Params::TasksFind(p) => tasks_find(w, p).await,
        Params::TasksOutline(p) => tasks_outline(w, p).await,
        Params::TasksWrite(p) => tasks_write(w, caller, p).await,
        Params::TasksApprove(p) => tasks_approve(w, caller, p).await,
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
    let (g, looked) = door(tools).await?;
    let req = Arc::new(p);
    let (d, r) = (looked.door(), req.clone());
    let dirs = g
        .pool
        .with(move |b, conn| parsed::dirs(b, conn, &d, &r))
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
    let after = looked.after();
    let written = write(&g.writer, meta, move |tx| {
        let deny = after.door();
        // the writer's thread is no runtime's: it takes its own token
        saman::entry(|b| parsed::put_with(b, tx, &deny, &mut projects, req))
            .map_err(|e| WriteError::Sql(e.to_string()))?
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
    let (g, looked) = door(tools).await?;
    let (d, repo) = (looked.door(), p.clone());
    let dir = crate::clock::blocking(move |b| parsed::record_dir(b, &d, &repo))
        .await
        .map_err(|e| internal(e.to_string()))?;
    let mut projects = resolve(dir.into_iter().collect()).await?;
    #[cfg(test)]
    hooks::between_resolve_and_write(g.writer.path()).await;
    let mut meta = coord::tx_meta(caller, "graph/record");
    meta.req = p.collected.as_ref().map(|k| k.to_string());
    // As in `put_parsed`: the list in force when the write runs.
    let after = looked.after();
    let written = write(&g.writer, meta, move |tx| {
        let deny = after.door();
        // the writer's thread is no runtime's: it takes its own token
        saman::entry(|b| parsed::record(b, tx, &deny, &mut projects, p))
            .map_err(|e| WriteError::Sql(e.to_string()))?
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
    let g = store(tools)?;
    let changes = p.changes.clone();
    let project = g
        .pool
        .with(move |_b, conn| write_options::project_of(conn, &changes))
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
        if tool.as_deref() != Some(verk::settings::PROPOSED_TOOL) || state != "proposed" {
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
            annall::done(reached.send(()), "reached send");
            annall::done(wait.await, "graph");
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
    // the cursor is read before the entity: a cursor of other params is refused first
    let scope = format!("graph/entity|{id}|{as_of:?}|{include:?}");
    let page = Page::resolve(
        p.limit,
        p.cursor.as_ref(),
        api::ENTITY_DEFAULT_LIMIT,
        api::ENTITY_MAX_LIMIT,
        &scope,
    )?;
    let mut pager = Multi::new(&page, include.len().max(1))?;
    let found = read(w, move |c| {
        let Some(cur) = entity::by_id(c, &id)? else {
            return Ok(None);
        };
        let ent = match as_of {
            Some(t) => match hist::entity_as_of(c, cur.n, t)? {
                Some(e) => e,
                None => return Ok(None),
            },
            None => cur,
        };
        let mut a = api::EntityAnswer {
            by: json!({"created": tx_by(c, ent.created_tx)?, "updated": tx_by(c, ent.updated_tx)?}),
            entity: json!(ent),
            links: None,
            notes: None,
            history: None,
            next: None,
            remaining: None,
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
    let Some(mut a) = found else {
        return Err(invalid("id", missing));
    };
    // each included list is a page of its own under the one cursor
    if let Some(links) = a.links.take() {
        a.links = Some(pager.take_indexed("links", links)?);
    }
    if let Some(notes) = a.notes.take() {
        a.notes = Some(pager.take("notes", notes, |_, n| n["id"].clone())?);
    }
    if let Some(history) = a.history.take() {
        a.history = Some(pager.take("history", history, |_, v| v["ver"].clone())?);
    }
    let info = pager.finish(&scope);
    a.next = info.next;
    a.remaining = info.remaining;
    Ok(json!(a))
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
    // the links among the (at most 200) nodes are cut at their own bound, and `truncated` says so like the node bound
    let cut = out.links.len() > api::WALK_LINKS_MAX;
    json!(api::WalkAnswer {
        nodes: out.nodes.iter().map(|n| json!(n)).collect(),
        links: out
            .links
            .iter()
            .take(api::WALK_LINKS_MAX)
            .map(|l| json!(l))
            .collect(),
        hidden: u64::from(out.hidden),
        truncated: out
            .truncated
            .and_then(|t| json!(t).as_str().map(str::to_owned))
            .or_else(|| cut.then(|| "cap".to_owned())),
    })
}

/// `graph/neighbors`.
async fn neighbors(w: &Writer, tools: &Coord, p: api::NeighborsParams) -> Result<Value, Error> {
    let g = store(tools)?;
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
    let g = store(tools)?;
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
    let scope = format!("graph/history|{}|{:?}", *p.id, p.since);
    let page = Page::resolve(
        p.limit,
        p.cursor.as_ref(),
        api::HISTORY_DEFAULT_LIMIT,
        api::HISTORY_MAX_LIMIT,
        &scope,
    )?;
    let n = n_of(w, &p.id, "id").await?;
    let since = p.since.map(int);
    let versions = read(w, move |c| Ok(hist::history(c, n, since)?)).await?;
    // a version is named by its number, which is unique in the entity and grows with the log
    let (versions, info) = page_vec(
        versions.iter().map(|v| json!(v)).collect(),
        &page,
        &scope,
        |v: &Value| v["ver"].as_i64().unwrap_or(0),
    )?;
    Ok(json!(api::HistoryAnswer {
        versions,
        next: info.next,
        remaining: info.remaining,
    }))
}

/// `graph/sql`.
async fn sql(tools: &Coord, p: api::SqlParams) -> Result<Value, Error> {
    // the cursor names this query (its text, params and row cap): another query's cursor is refused before it runs
    let scope = format!(
        "graph/sql|{}|{}|{:?}",
        p.sql.as_str(),
        json!(p.params),
        p.rows
    );
    let page = Page::resolve(
        p.limit,
        p.cursor.as_ref(),
        api::SQL_DEFAULT_LIMIT,
        api::SQL_MAX_LIMIT,
        &scope,
    )?;
    let g = store(tools)?;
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
    // the rows read (at most `rows`) are paged by their place in the result: a query with an `order by` gives the same
    // order for every page
    let (rows_page, info) = page_offset(rows.rows, &page, &scope)?;
    Ok(json!(api::SqlAnswer {
        columns: rows.columns,
        rows: rows_page,
        truncated: rows.truncated,
        next: info.next,
        remaining: info.remaining,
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
            a.reverted = Some(api::Reverted {
                entities_total: entities.len() as u64,
                links_total: links.len() as u64,
                entities,
                links,
            })
        }
        hist::Revert::Blocked { later } => {
            a.blocked_total = Some(later.len() as u64);
            a.blocked = Some(later);
        }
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
                let a = api::RevertAnswer {
                    reverted: Some(api::Reverted {
                        entities: vec![e.n],
                        entities_total: 1,
                        links: Vec::new(),
                        links_total: 0,
                    }),
                    blocked: None,
                    blocked_total: None,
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
fn transcripts(b: &saman::Blocking, dir: &Path) -> Vec<PathBuf> {
    let Ok(rd) = eitri::fs::read_dir(b, dir) else {
        return Vec::new();
    };
    let mut out: Vec<PathBuf> = rd
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "jsonl"))
        .filter(|p| eitri::fs::symlink_metadata(b, p).is_ok_and(|m| m.is_file()))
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

/// `graph/scrub`: a TRUNCATE checkpoint as a writer request (what an excise ends with, on its own). No `VACUUM`: deleted
/// text is zeroed when it is deleted, and a start gives free space back.
async fn scrub_of(w: &Writer) -> Result<Value, Error> {
    let writer =
        w.db.graph_writer()
            .cloned()
            .ok_or_else(|| internal("the graph store is not open"))?;
    let s = excise::scrub(&writer).await.map_err(fail)?;
    Ok(json!(api::ScrubAnswer {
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
    let g = store(tools)?;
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

/// What an answer says of the older store files that it names: when they go, and NOTE, what the deletion of one costs.
fn older_goes(
    data: &Path,
    older: &[PathBuf],
    copies: &[String],
    note: Option<&str>,
) -> Option<String> {
    let copies: Vec<PathBuf> = copies.iter().map(PathBuf::from).collect();
    let goes = (norn::privacy::in_older_folders(data, older, &copies) > 0)
        .then_some(norn::privacy::OLDER_GOES);
    let said: Vec<&str> = goes.into_iter().chain(note).collect();
    (!said.is_empty()).then(|| said.join(" "))
}

/// `graph/excise`: the excise, the scrub after it, then the copies outside work.db that hold the text, listed and kept
/// (`held_copy`): none is removed here (the user is asked for each by name, `graph/privacy {delete_copies}`). The
/// transcripts are redacted on request.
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
            a.wal_truncated = s.wal_truncated;
            a.blocked_by = blocker(s.blocked_by);
        }
        Err(e) => tracing::warn!("the scrub after an excise failed: {e}"),
    }
    let (data, live) = (writer.data().to_path_buf(), writer.path().to_path_buf());
    let kept_needles = rep.needles.clone();
    let (holding, listed, exports, only, note) = crate::clock::blocking(move |b| {
        let found = excise::holding(
            b,
            &norn::privacy::kept_copies(b, &data, &live),
            &kept_needles,
        );
        // the exports are the user's own files; a copy that can be the only one of newer days is never removed on request
        let deletable = norn::privacy::deletable_copies_in(b, &data, &live);
        let export = data.join("export");
        let (exports, found): (Vec<PathBuf>, Vec<PathBuf>) =
            found.into_iter().partition(|f| f.starts_with(&export));
        let (holding, only): (Vec<PathBuf>, Vec<PathBuf>) =
            found.into_iter().partition(|f| deletable.contains(f));
        // what a deletion costs, said before the user is asked for it
        let note = norn::privacy::way_back_note(b, &data, &holding);
        let listed = as_listed(b, &holding);
        (holding, listed, exports, only, note)
    })
    .await
    .map_err(|e| internal(e.to_string()))?;
    // the older folders of the hub's stores hold the text too (the streams' segments hold file texts)
    let mut older = only;
    if let Some(d) = dirs {
        let (data, hub, needles) = (
            writer.data().to_path_buf(),
            d.hub.clone(),
            rep.needles.clone(),
        );
        older.extend(
            crate::clock::blocking(move |b| norn::privacy::older_holding(b, &data, &hub, &needles))
                .await
                .map_err(|e| internal(e.to_string()))?,
        );
    }
    // kept, so that `graph/privacy` names them again until they are gone: once the values are blanked, nothing could
    // find them again
    norn::privacy::hold(&writer, &[&holding[..], &older[..]].concat())
        .await
        .map_err(|e| internal(e.to_string()))?;
    a.backups_holding = holding.iter().map(|f| show(f)).collect();
    a.backups_listed = listed;
    a.exports_holding = exports.iter().map(|f| show(f)).collect();
    a.older_holding = older.iter().map(|f| show(f)).collect();
    a.older_goes = older_goes(writer.data(), &older, &a.backups_holding, note);
    if let Some(d) = dirs {
        // the transcripts are searched and rewritten on a blocking thread of the runtime: each with whether it was redacted
        let marker = excise::marker(rep.tx);
        let (sessions, needles) = (d.hub.join("sessions"), rep.needles.clone());
        let rewrite = p.transcripts == Some(true);
        let found = crate::clock::blocking(move |b| {
            let files = transcripts(b, &sessions);
            excise::holding(b, &files, &needles)
                .into_iter()
                .map(|f| {
                    let done = rewrite
                        && match excise::redact(b, &f, &needles, &marker) {
                            Ok(_) => true,
                            Err(e) => {
                                tracing::warn!("cannot redact {}: {e}", f.display());
                                false
                            }
                        };
                    (f, done)
                })
                .collect::<Vec<_>>()
        })
        .await;
        match found {
            Ok(list) => {
                for (f, done) in list {
                    if done {
                        a.transcripts_redacted.push(show(&f));
                    } else {
                        a.transcripts_holding.push(show(&f));
                    }
                }
            }
            Err(e) => tracing::warn!("the transcripts were not searched: {e}"),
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
                    api::GrantAccess::EditRecords => {
                        Ok(grants::create(tx, w, x, Access::EditRecords, expires)?)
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
            notices::InboxRow {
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
    change: verk::settings::Change,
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
        match verk::settings::card_request(d) {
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
    // an allowed change is proposed after this tx commits: its result is the card's follow-up ([`allow`])
    let settled = if request.is_some() {
        cards::card_settle_pending(tx, card, choice, now)?
    } else {
        cards::card_settle(tx, card, choice, now)?
    };
    if !settled {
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
/// editor that settled the card answers it), then a `once` grant spent, and the card's follow-up done or failed (a
/// failed one waits on the user again, with why). A failure goes to the agent as a message too.
async fn allow(w: &Writer, tools: Option<&Coord>, caller: &Caller, a: Allowed, now: f64) {
    // a `once` grant covers only this proposal (its request key), never the agent's own next change
    let req = a.once.then(|| norn::options::card_req(a.card));
    let proposed = match tools {
        Some(t) => verk::settings::propose(t, &a.caller, &a.change, req, Duration::ZERO)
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
                grants::spend(tx, &grant, card)?;
            }
            let result = match failed.as_deref() {
                None => FollowUpResult::Done,
                Some(e) => FollowUpResult::Failed(
                    norn::lifecycle::Reason::new(e)
                        .or_else(|_| norn::lifecycle::Reason::new("it could not be proposed"))
                        .map_err(|r| CoordError::Refused(r.to_string()))?,
                ),
            };
            cards::card_follow_up(tx, card, result, now)?;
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
            // after the settle: the stored data (its `state` too) gets the mark
            norn::lifecycle::card::mark_refused(tx, card)?;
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

/// `cards/settle` without the tools and with no one to tell (`crate::coord`'s, the tests'): [`settle_with`] with none.
pub async fn settle(
    w: &Writer,
    caller: &Caller,
    card: i64,
    choice: String,
    now: f64,
) -> Result<Value, Error> {
    settle_with(w, None, Moves::default(), caller, card, choice, now).await
}

/// What a card's answer needs to make a mirror move: who hears it (the host's broadcast) and the lane the move takes
/// (the one the hub's `Mirrors` holds). Neither: a mirror's card is refused.
#[derive(Clone, Copy, Default)]
pub struct Moves<'a> {
    pub emit: Option<&'a Emit>,
    pub lane: Option<&'a crate::records::mirror::MirrorLane>,
}

/// A `mirror-confirm` card is the view of a mirror's hold: answering it is the user's `records resolve` (the choice
/// `mine`, `record` or `discard`): the move's outcome is told to EMIT as the mirrors' worker tells every move
/// (`mirror-state`, [`crate::records::worker::state_body`]), and the move that leaves the hold settles the card.  `None`: CARD is another
/// kind; `Some(false)`: the mirror no longer waits on it.
async fn settle_mirror_confirm(
    w: &Writer,
    moves: Moves<'_>,
    caller: &Caller,
    card: i64,
    choice: &str,
) -> Result<Option<bool>, Error> {
    let found =
        w.db.read(move |c| {
            Ok(opt(c.query_row(
                "select data from card where id = ?1 and kind = 'mirror-confirm'",
                [card],
                |r| r.get::<_, Option<String>>(0),
            ))?)
        })
        .await
        .map_err(coord::fail)?;
    let Some(data) = found else {
        return Ok(None);
    };
    if caller.class != runstav::registry::Class::User {
        return Err(Error::new(
            ErrorCode::NotAllowed,
            "a mirror's confirm card is the user's to answer",
        ));
    }
    let r = crate::records::mirror::Resolution::of_word(choice).ok_or_else(|| {
        Error::new(
            ErrorCode::InvalidParams,
            format!("{choice:?} is no answer to a confirm card: mine, record or discard"),
        )
    })?;
    let Some(path) = card_data(data)
        .get("path")
        .and_then(Value::as_str)
        .map(std::path::PathBuf::from)
    else {
        return Ok(Some(false));
    };
    let before = crate::records::mirror::state(&w.db, &path)
        .await
        .map_err(crate::records::structure::wire_of)?;
    if before
        .as_ref()
        .and_then(crate::records::mirror::confirm_card)
        != Some(card)
    {
        return Ok(Some(false));
    }
    let Some(lane) = moves.lane else {
        return Err(Error::new(
            ErrorCode::NotAllowed,
            "a mirror's confirm card is settled through the hub's front, which holds the mirrors",
        ));
    };
    let s = crate::records::mirror::resolve(lane, &w.db, &path, r)
        .await
        .map_err(crate::records::structure::wire_of)?;
    if let Some(tell) = moves.emit {
        tell(
            "mirror-state",
            crate::records::worker::state_body(&path, &s),
        );
    }
    Ok(Some(true))
}

/// `cards/settle`: an access, a close or a browser card as above (the choice checked first), any other card settled as
/// it is. A settings card's allowed change is proposed through TOOLS after the settle committed ([`allow`]); a mirror
/// confirm card's move is told to EMIT ([`settle_mirror_confirm`]).
pub async fn settle_with(
    w: &Writer,
    tools: Option<&Coord>,
    moves: Moves<'_>,
    caller: &Caller,
    card: i64,
    choice: String,
    now: f64,
) -> Result<Value, Error> {
    if let Some(settled) = settle_mirror_confirm(w, moves, caller, card, &choice).await? {
        return Ok(json!(Settled { settled }));
    }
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
                    *lock(&theirs) = Some(Error::new(
                        ErrorCode::NotAllowed,
                        "an outside agent's change card is the user's to answer",
                    ));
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
            // a crash here leaves the card settled with its follow-up pending: the hub's start finishes it
            if let Some(a) = a
                && !follow_ups::crashed()
            {
                allow(w, tools, caller, a, now).await;
            }
            Ok(json!(Settled { settled }))
        }
        Err(e) => Err(lock(&refusal).take().unwrap_or_else(|| coord::fail(e))),
    }
}

// ----------------------------------------------------------------------------------------------------- copies

/// R's answer; CLOSED is why the records with a path were left out, when they were ([`norn::deny::DenyList::closed`]).
fn port(r: export::Report, closed: Option<String>) -> Value {
    json!(api::PortAnswer {
        dir: show(&r.dir),
        entities: r.entities,
        links: r.links,
        txs: r.txs,
        skipped: r.skipped,
        refused: r.refused,
        error: r.error.or(closed),
    })
}

/// `graph/export`. The folder stays only while the list that it was written under is in force: a copy of what the user keeps
/// out now would be one that no later change of the list takes away.
async fn export_of(w: &Writer, tools: &Coord, p: api::ExportParams) -> Result<Value, Error> {
    let (g, looked) = door(tools).await?;
    let deny = looked.door();
    let judged = looked.search();
    let dir = match &p.out {
        Some(o) => PathBuf::from(o.as_str()),
        None => g.writer.data().join("export"),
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
    let closed = deny.closed();
    let allow: export::Allow = Arc::new(move |b: &saman::Blocking, e: &Ent| {
        may_export(b, &deny, e.source.as_deref(), &e.id, &e.data)
            && project.is_none_or(|n| e.project == Some(n))
    });
    let r = export::export(&g.pool, dir, opts, allow).await;
    // with no list at the begin no record with a path left, so no other list can have to say something to it
    if r.error.is_none()
        && let Ok(judged) = judged
        && let Err(why) = g.deny.stands(&judged).await
    {
        let dir = r.dir.clone();
        crate::clock::blocking(move |b| eitri::fs::remove_dir_all(b, &dir))
            .await
            .map_err(|e| internal(e.to_string()))?
            .map_err(|e| {
                internal(format!(
                    "graph/export: {why}, and the folder {} could not be removed ({e}): delete it, it can hold a record that \
                     you keep out",
                    show(&r.dir)
                ))
            })?;
        return Err(internal(format!(
            "graph/export: {why}, so nothing is exported: export again"
        )));
    }
    Ok(port(r, closed))
}

/// `graph/import`: never a grant. What the list denies that is in force after the last write goes again.
async fn import(
    w: &Writer,
    tools: &Coord,
    lane: Option<&crate::records::mirror::MirrorLane>,
    p: api::ImportParams,
) -> Result<Value, Error> {
    let (g, looked) = door(tools).await?;
    let was = looked.now();
    // door 2: the personal-notes deny-list (`norn::deny::may_import`)
    let deny = looked.door();
    let closed = deny.closed();
    let allow: export::Allow = Arc::new(move |b: &saman::Blocking, e: &Ent| {
        e.kind != "grant" && may_import(b, &deny, e.source.as_deref(), &e.id, &e.data)
    });
    let r = export::import(&g.writer, PathBuf::from(p.dir.as_str()), allow).await;
    w.signals.wrote();
    if looked.failed().is_none() {
        // also after an error: it can come after a part of the records
        let kept = crate::records::if_moved(lane, &w.db, &g.deny, &was).await;
        kept.map_err(|e| {
            internal(format!(
                "graph/import: the records are written, and it is not known yet whether you keep one of them out ({}). It \
                 goes as soon as that is known",
                e.message
            ))
        })?;
    }
    Ok(port(r, closed))
}

/// `graph/backup`: `<data>/backup/work-YYYYMMDD.db`, then the rotation.
async fn backup_now(tools: &Coord, hub: &Arc<hattr::Settings>) -> Result<Value, Error> {
    let g = store(tools)?;
    Ok(json!(run_backup(&g, hub).await))
}

/// The rotation of the backups under the hub's settings now (`disk.kinds.store-backup`, spec §12).
pub fn backup_policy(hub: &hattr::Settings) -> backup::Policy {
    hattr::disk::backup_policy(&hub.stack().snapshot())
}

/// A checked copy in `<data>/backup/` and the rotation the hub's settings give after it ([`backup_policy`]), logged and
/// recorded for `status.store` and the doctor (the nightly timer's body, and `graph/backup`'s).
pub async fn run_backup(g: &GraphStore, hub: &hattr::Settings) -> api::BackupAnswer {
    let policy = backup_policy(hub);
    let dir = g.writer.data().join("backup");
    let day: String = stund::rfc3339(now() as u64)
        .chars()
        .take(10)
        .filter(char::is_ascii_digit)
        .collect();
    let r = backup::vacuum_into(&g.pool, dir.join(format!("work-{day}.db"))).await;
    let removed = if r.ok {
        let at = dir.clone();
        match crate::clock::blocking(move |b| backup::rotate(b, &at, policy)).await {
            Ok(Ok(gone)) => gone,
            Ok(Err(e)) => {
                tracing::warn!("cannot rotate the backups in {}: {e}", dir.display());
                Vec::new()
            }
            Err(e) => {
                tracing::warn!("cannot rotate the backups in {}: {e}", dir.display());
                Vec::new()
            }
        }
    } else {
        Vec::new()
    };
    crate::backup_timer::record(now() as u64, r.ok);
    match &r.error {
        None => tracing::info!(bytes = r.bytes, ms = r.ms, "backup {}", r.path.display()),
        Some(e) => tracing::warn!("backup {} failed: {e}", r.path.display()),
    }
    api::BackupAnswer {
        path: show(&r.path),
        ok: r.ok,
        error: r.error,
        bytes: r.bytes,
        ms: r.ms,
        removed: removed.iter().map(|p| show(p)).collect(),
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
        crate::clock::blocking(move |b| hub.set_only_user_closes(b, on, folder.as_deref()))
            .await
            .map_err(|e| internal(e.to_string()))?
            .map_err(|e| invalid("set", e.to_string()))?;
    }
    Ok(json!(api::Settings {
        only_user_closes: hub.only_user_closes_default()
    }))
}

/// `graph/privacy {reload}`: the opt-ins read again, in force at once (so no door lets back in what goes), then
/// applied (`norn::privacy`, Task 9b): its notice is an `event` row, and a delivery may be due. With `delete_copies`
/// (the user's own command, after asking), those of the named copies that are backups or set-aside copies and are
/// still the files that were listed are deleted; exports never are.
async fn privacy(
    w: &Writer,
    tools: &Coord,
    lane: Option<&crate::records::mirror::MirrorLane>,
    p: api::PrivacyParams,
) -> Result<Value, Error> {
    let g = store(tools)?;
    // read again whatever the stamps say: a file that an opt-in names can have come or gone
    let looked = g.deny.look_again().await;
    if let Some(why) = looked.failed() {
        return Err(internal(format!("graph/privacy: {why}")));
    }
    let r = match lane {
        Some(l) => crate::records::mirror::apply_privacy(l, &w.db, &g.writer, looked.now()).await,
        None => norn::privacy::apply_in(&g.writer, looked.now(), w.db.hub_folder()).await,
    }
    .map_err(|t| internal(format!("graph/privacy: {t}")))?;
    if r.notice.is_some() {
        w.signals.wrote();
        w.signals.notify_soon();
    }
    let wanted: Vec<(PathBuf, String)> = p
        .delete_copies
        .map(|v| {
            let listed = v.into_inner().into_iter();
            listed.map(|c| (PathBuf::from(c.path), c.mark)).collect()
        })
        .unwrap_or_default();
    let removed = if wanted.is_empty() {
        Vec::new()
    } else {
        let (data, live) = (g.writer.data().to_path_buf(), g.writer.path().to_path_buf());
        crate::clock::blocking(move |b| norn::privacy::delete_copies_in(b, &data, &live, &wanted))
            .await
            .map_err(|e| internal(e.to_string()))?
    };
    let paths = |v: &[PathBuf]| v.iter().map(|p| show(p)).collect::<Vec<_>>();
    // the copies held are the store's (`held_copy`, [`copies`]): the excise blanked the values, so only those rows
    // can offer them again once the user said no, after a restart too
    copies::forget(&w.db, &removed)
        .await
        .map_err(|e| internal(e.to_string()))?;
    let held = copies::held(&w.db)
        .await
        .map_err(|e| internal(e.to_string()))?;
    // the hub's older store files, and a `work.db` that can be the only one of newer days, are never offered for
    // deletion
    let (data, hub) = (
        g.writer.data().to_path_buf(),
        w.db.hub_folder().map(Path::to_path_buf),
    );
    let (older, holding, listed, note) = crate::clock::blocking(move |b| {
        let (older, holding) = norn::privacy::split_held(b, &data, hub.as_deref(), held);
        let note = norn::privacy::way_back_note(b, &data, &holding);
        let listed = as_listed(b, &holding);
        (older, holding, listed, note)
    })
    .await
    .map_err(|e| internal(e.to_string()))?;
    let mut older: std::collections::BTreeSet<PathBuf> = older.into_iter().collect();
    older.extend(r.older_holding);
    let older: Vec<PathBuf> = older.into_iter().collect();
    let backups_holding = paths(&holding);
    Ok(json!(api::PrivacyAnswer {
        added: paths(&r.added),
        removed: paths(&r.removed),
        ignored: r.ignored,
        excised: r.excised,
        older_goes: older_goes(g.writer.data(), &older, &backups_holding, note),
        older_holding: paths(&older),
        backups_holding,
        backups_listed: listed,
        exports_holding: paths(&r.exports_holding),
        backups_removed: paths(&removed),
        notice: r.notice,
    }))
}

/// FILES as an answer lists them for a deletion; a file that cannot be read has no mark and cannot be asked for.
fn as_listed(b: &saman::Blocking, files: &[PathBuf]) -> Vec<api::ListedCopy> {
    let listed = files.iter().filter_map(|f| {
        let mark = norn::privacy::mark(b, f)?;
        Some(api::ListedCopy {
            path: show(f),
            mark,
        })
    });
    listed.collect()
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
    // `limit` is at most `PAGE` (the registry check), so the list never reaches the cap of `TaskList`
    let (tasks, _) = Capped::new(tasks);
    Ok(json!(tasks_api::TaskList {
        tasks,
        next: None,
        remaining: None,
    }))
}

/// `tasks/outline`.
async fn tasks_outline(w: &Writer, p: tasks_api::OutlineParams) -> Result<Value, Error> {
    let project = p.project.into_inner();
    let all = p.all.unwrap_or(false);
    let scope = format!(
        "tasks/outline|{project:?}|{:?}|{all}",
        p.closed_since.map(f64::to_bits)
    );
    let page = Page::resolve(
        None,
        p.cursor.as_ref(),
        tasks_api::OUTLINE_PAGE,
        tasks_api::OUTLINE_PAGE,
        &scope,
    )?;
    let after: i64 = after_key(&page)?.unwrap_or(0);
    let ids: Option<Vec<String>> = p
        .ids
        .map(|l| l.into_inner().into_iter().map(|i| i.into_inner()).collect());
    let closed_since = p.closed_since;
    let answer = read(w, move |c| {
        let ask = outline::Ask {
            project: named_project(c, &project)?,
            closed_since: closed_since.unwrap_or_else(|| now() - outline::RECENT_S),
            all,
            after,
            limit: page.limit,
            ids,
        };
        Ok(outline::answer(c, ask, &page, &scope, now())?)
    })
    .await??;
    Ok(json!(answer))
}

/// `tasks/find`.
async fn tasks_find(w: &Writer, p: tasks_api::FindParams) -> Result<Value, Error> {
    let scope = format!(
        "tasks/find|{:?}|{:?}|{:?}|{:?}|{:?}|{:?}",
        p.query, p.status, p.assignee, p.labels, p.project, p.word
    );
    let page = Page::resolve(
        p.limit,
        p.cursor.as_ref(),
        tasks_api::PAGE,
        tasks_api::FIND_MAX_LIMIT,
        &scope,
    )?;
    let after: Option<i64> = after_key(&page)?;
    let words = p
        .query
        .as_ref()
        .map(|q| q.as_str().to_owned())
        .filter(|q| !q.trim().is_empty());
    let status = p.status.as_ref().map(|s| s.as_str().to_owned());
    let assignee = p.assignee.map(|a| a.into_inner());
    let labels = label_list(p.labels);
    let word = p.word.map(|w| w.to_lowercase());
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
        // the cursor holds the `n` of the last task a page took: the next page starts after it in this order
        let from = match after {
            Some(a) => match ns.iter().position(|n| *n == a) {
                Some(i) => i + 1,
                None => return Ok(Err(cursor_gone())),
            },
            None => 0,
        };
        // the tasks that pass every filter, one more than a page holds (that is how the page knows more follow)
        let mut rows: Vec<(i64, Value)> = Vec::new();
        for n in ns.into_iter().skip(from) {
            if rows.len() > page.limit {
                break;
            }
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
                || word
                    .as_ref()
                    .is_some_and(|w| tree::type_of(&e).map(str::to_lowercase).as_ref() != Some(w))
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
            rows.push((e.n, task_view(c, &e, at)?));
        }
        // the cursor's refusal is an answer, not a store failure: it leaves the read as its own `Result`
        Ok(page_lazy(rows, &page, &scope).map(|(tasks, info)| {
            // a page never holds more than its `limit`, at most `FIND_MAX_LIMIT`, the cap of `TaskList`
            let (tasks, _) = Capped::new(tasks);
            tasks_api::TaskList {
                tasks,
                next: info.next,
                remaining: info.remaining,
            }
        }))
    })
    .await??;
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
    let word = p.word.map(|w| w.to_string());
    let op = match p.op {
        Op::Move => TaskOp::Move {
            moves: p
                .moves
                .map(|v| v.iter().map(move_one).collect())
                .unwrap_or_default(),
        },
        Op::Set => TaskOp::Set {
            items: p
                .items
                .map(|v| v.iter().map(set_item).collect())
                .unwrap_or_default(),
        },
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
    };
    match word {
        Some(word) if matches!(p.op, Op::Create | Op::Update) => TaskOp::Typed {
            op: Box::new(op),
            word,
        },
        _ => op,
    }
}

fn move_one(m: &tasks_api::MoveParam) -> tree::MoveOne {
    tree::MoveOne {
        id: m.id.as_str().to_owned(),
        parent: m.parent.as_ref().map(|x| x.as_str().to_owned()),
        from: m.from.as_ref().map(|x| x.as_str().to_owned()),
    }
}

fn set_item(i: &tasks_api::SetParam) -> tree::SetItem {
    let text = |t: &Option<runstav::types::Text>| t.as_ref().map(|t| t.as_str().to_owned());
    tree::SetItem {
        id: i.id.to_string(),
        ver: i.ver,
        word: i.word.as_ref().map(|x| x.as_str().to_owned()),
        priority: i.priority,
        add: labels32(i.add.clone()),
        remove: labels32(i.remove.clone()),
        title: text(&i.title),
        body: text(&i.body),
        acceptance: text(&i.acceptance),
        status: i.status.as_ref().map(|s| s.as_str().to_owned()),
    }
}

/// `tasks/approve`: the user's approval of a task's spec or plan, through the task's stage (its one writer), and the
/// stage the task rests in after it moved on ([`norn::lifecycle::stage::settle`]).
async fn tasks_approve(
    w: &Writer,
    caller: &Caller,
    p: tasks_api::ApproveParams,
) -> Result<Value, Error> {
    use norn::lifecycle::stage::{self, Event, GateName};
    let gate = match p.gate {
        tasks_api::ApproveGate::Spec => GateName::SpecApproved,
        tasks_api::ApproveGate::Plan => GateName::PlanApproved,
    };
    let task = p.task.to_string();
    let after = w
        .write(caller, "tasks/approve", move |tx| {
            let who = StoreCaller::user();
            // a plan: the yes is for each step it has now, in the text it has now
            if gate == GateName::PlanApproved
                && entity::by_id(tx.sql(), &task)?.is_some_and(|e| e.kind == "plan")
            {
                return Ok(stage::approve_plan(tx, &task, "user", &who)?);
            }
            stage::ensure(tx, &task, &who)?;
            let by_user = Event::Approved {
                by_user: "user".into(),
                gate,
            };
            stage::transition(tx, &task, by_user, &who, 0.0)?;
            // the moves that follow a gate are the hub's
            Ok(stage::settle(tx, &task, &norn::lifecycle::hub())?)
        })
        .await
        .map_err(coord::fail)?;
    w.signals.notify_soon();
    Ok(json!({"stage": after.word()}))
}

/// `tasks/write`: one tracker op as the user, in the project named or the folder's (registered when new).
async fn tasks_write(
    w: &Writer,
    caller: &Caller,
    p: tasks_api::WriteParams,
) -> Result<Value, Error> {
    let found = match (&p.project, &p.cwd) {
        (None, Some(cwd)) => project_of(&w.db, Path::new(cwd.as_str()))
            .await
            .map_err(internal)?,
        _ => None,
    };
    let name = p.project.as_ref().map(|x| x.to_string());
    let mut meta = coord::tx_meta(caller, "tasks/write");
    // The writer answers a key that it has applied with that write's answer (`tx_req`); the prefix keeps these keys
    // apart from those of the tools' `task_write`.
    meta.req = p.req.as_ref().map(|r| format!("tasks:{}", r.as_str()));
    let writer = (w.db.graph_writer()).ok_or_else(|| internal("work.db is not open yet"))?;
    let op = task_op(p);
    // a conflict or a lost lease rolls the request back (no empty tx row) and answers from here
    let kept = Arc::new(Mutex::new(None));
    let k2 = kept.clone();
    let written = writer
        .write(meta, move |tx| {
            let mut who = StoreCaller::user();
            who.project = match (&name, &found) {
                (Some(name), _) => {
                    let n = named_project(tx.sql(), name).map_err(|e| match e {
                        CoordError::Refused(why) => WriteError::Refused(why),
                        e => WriteError::Sql(e.to_string()),
                    })?;
                    Some(n)
                }
                (None, Some(p)) => Some(p.n),
                (None, None) => None,
            };
            // the user closes a task by their own right: no close rule applies
            let closes = tracker::CloseRule::default();
            let answer = tracker::op_or_roll_back(tx, &who, &closes, op, &k2)?;
            Ok((answer, tx.id()))
        })
        .await;
    let (answer, at) = match written {
        Ok(written) => {
            if !written.replayed {
                w.signals.wrote();
                w.signals.notify_soon();
            }
            let (answer, at) = written.value;
            (answer, Some(at))
        }
        Err(e) => match saman::lock(&kept).take() {
            Some(answer) => (answer, None),
            None => return Err(coord::fail(e.into())),
        },
    };
    let mut out = match answer {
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
    };
    if let Some(at) = at {
        out["tx"] = json!(at);
    }
    Ok(out)
}

#[cfg(test)]
mod tests;
