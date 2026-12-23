//! The agent workbench in the hub (docs/guide/workbench.md): the glue between the hub's connections and `hefill`, the
//! workbench's core.
//!
//! - [`hook_session`] answers `agents/hook-session`: an outside agent CLI's hook says that one of its sessions started or
//!   ended, and the hub joins it to the bridge of the agent process (`hefill::session::join`).
//! - [`bridge_attached`] and [`bridge_ended`] tell the agent session that its bridge came and went
//!   (`Sessions::serve_outside`).
//! - [`restore`] asks the process table once at the hub's start; [`watch`] ends a session when its agent process ends.
//!   The process end is a `pidfd` event, never a poll.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use hefill::seen::{ResetWhy, SeenEvent};
use hefill::session::{AgentId, SessionEvent, StartSource};
use runstav::methods::agents::{HookSessionAnswer, HookSessionParams, HookSource};
use runstav::methods::search::{NameMatch, ReadAnswer, ReadParams, SymbolHit, SymbolsParams};
use runstav::wire::{Error, ErrorCode};

use muninn::host::Host;
use stjorn::host::Host as _;
use stjorn::records::mirror::{self, ClaimEnd};

use crate::dispatch::Caller;
use crate::front::Front;
use crate::sessions::Sessions;

fn internal(message: impl ToString) -> Error {
    Error::new(ErrorCode::Internal, message.to_string())
}

/// The event a hook's SOURCE makes for the hook session ID.
fn event_of(source: HookSource, id: String) -> SessionEvent {
    let start = |source| SessionEvent::Hook {
        id: id.clone(),
        source,
    };
    match source {
        HookSource::Startup => start(StartSource::Startup),
        HookSource::Resume => start(StartSource::Resume),
        HookSource::Clear => start(StartSource::Clear),
        HookSource::Compact => start(StartSource::Compact),
        HookSource::End => SessionEvent::HookEnd { id },
    }
}

/// `agents/hook-session`: the hook session joins the bridge of its agent process, and the session's worktree is the git
/// top level of the hook's folder.
pub async fn hook_session(
    f: &Front,
    _c: &Caller,
    p: HookSessionParams,
) -> Result<HookSessionAnswer, Error> {
    let db = f
        .mcp
        .runtime_db()
        .ok_or_else(|| internal("runtime.db is not open"))?;
    let (kind, session, cwd, pids) = (p.kind.0, p.session.0, p.cwd.0, p.pids);
    let ev = event_of(p.source, format!("{kind}:{session}"));
    // one transaction: the join (a clear or a compaction empties the ledger of what the agent was sent in it)
    let joined = {
        let (kind, pids) = (kind.clone(), pids.clone());
        db.write(move |c| hefill::session::join(c, &kind, &pids, ev))
            .await
            .map_err(internal)?
    };
    let Some(key) = joined else {
        return Ok(HookSessionAnswer { key: None });
    };
    if p.source != HookSource::End
        && let Some(top) = f.tools.git().get(Path::new(&cwd)).await.top
    {
        let k = key.clone();
        db.write(move |c| {
            hefill::session::transition(c, &k, SessionEvent::Worktree(PathBuf::from(top)))
        })
        .await
        .map_err(internal)?;
    }
    Ok(HookSessionAnswer { key: Some(key.0) })
}

/// `search/read`: lines, a symbol or a handle, as the agent's seen ledger says they are to be told. A file on the
/// deny-list is refused, for every caller.
pub async fn read(
    host: &dyn Host,
    index: &crate::search::Hub,
    p: ReadParams,
) -> Result<ReadAnswer, Error> {
    let root = PathBuf::from(p.root.as_str());
    let fresh = p.fresh.unwrap_or(false);
    let (target, limit) = target_of(host, index, &p).await?;
    let file = file_text(&root, &target.path)
        .await
        .map_err(|e| invalid("path", e));
    // after the read, so the list that decides is the one in force when the text is there
    let notice = index.refuse_denied(root.join(&target.path), "path").await?;
    let file = file?;
    let max_calls = host.settings().workbench_seen_max_calls();
    let text = match p.session {
        // an agent with a ledger: judged, answered and recorded in one transaction
        Some(key) => {
            let db = host
                .runtime_db()
                .ok_or_else(|| internal("runtime.db is not open"))?;
            let done = db
                .write(move |c| {
                    match hefill::read::through(c, &key, &target, &file, fresh, limit, max_calls) {
                        Ok(text) => Ok(Ok(text)),
                        Err(hefill::read::Failure::Refused(why)) => Ok(Err(why)),
                        Err(hefill::read::Failure::Store(e)) => Err(e),
                    }
                })
                .await
                .map_err(internal)?;
            done.map_err(|why| invalid("lines", why))?
        }
        // no agent, no ledger: every line
        None => hefill::read::read(&[], &target, &file, true, limit, 1, max_calls)
            .map(|o| o.text)
            .map_err(|e| match e {
                hefill::read::Failure::Refused(why) => invalid("lines", why),
                hefill::read::Failure::Store(e) => internal(e),
            })?,
    };
    Ok(ReadAnswer { text, notice })
}

/// The lines a read of P is about, and the most it answers when P names no lines and no symbol.
async fn target_of(
    host: &dyn Host,
    index: &crate::search::Hub,
    p: &ReadParams,
) -> Result<(hefill::read::Target, Option<u32>), Error> {
    use hefill::read::Target;
    if let Some(text) = &p.handle {
        let h = hefill::handle::Handle::parse(text)
            .ok_or_else(|| invalid("handle", "not a handle (H:path:A-B@hash)"))?;
        return Ok((
            Target {
                path: h.path,
                symbol: h.symbol,
                start: h.start,
                end: h.end,
            },
            None,
        ));
    }
    if let Some(name) = &p.symbol {
        let found = index
            .definitions(
                host,
                SymbolsParams {
                    root: p.root.clone(),
                    name: Some(name.clone()),
                    names: None,
                    mode: Some(NameMatch::Exact),
                    kind: None,
                    path: p.path.clone(),
                    scope: None,
                    k: Some(5),
                    base: None,
                },
            )
            .await?;
        return match found.symbols.as_slice() {
            [] => Err(invalid("symbol", format!("no definition named {name}"))),
            [one] => Ok((target_of_hit(one), None)),
            many => {
                let files: Vec<&str> = many.iter().map(|s| s.path.as_str()).collect();
                Err(invalid(
                    "symbol",
                    format!(
                        "{name} is defined in {}: name the file with `path`",
                        files.join(", ")
                    ),
                ))
            }
        };
    }
    let path = p
        .path
        .clone()
        .ok_or_else(|| invalid("path", "give a path, a symbol or a handle"))?;
    match &p.lines {
        Some(l) => {
            let range = l
                .split_once('-')
                .and_then(|(s, e)| Some((s.parse::<u32>().ok()?, e.parse::<u32>().ok()?)))
                .filter(|(s, e)| *s >= 1 && e >= s)
                .ok_or_else(|| invalid("lines", "A-B: line numbers from 1, A not after B"))?;
            Ok((
                Target {
                    path,
                    symbol: None,
                    start: range.0,
                    end: range.1,
                },
                None,
            ))
        }
        // the file's first lines
        None => Ok((
            Target {
                path,
                symbol: None,
                start: 1,
                end: u32::MAX,
            },
            Some(DEFAULT_LINES),
        )),
    }
}

/// The range a definition holds, as a target.
fn target_of_hit(s: &SymbolHit) -> hefill::read::Target {
    hefill::read::Target {
        path: s.path.clone(),
        symbol: Some(s.name.clone()),
        start: s.line_start,
        end: s.line_end,
    }
}

/// The most lines a read of a file with no lines named answers.
const DEFAULT_LINES: u32 = 100;

/// The largest file a read opens.
const READ_MAX: u64 = 2_000_000;

fn invalid(path: &str, message: impl ToString) -> Error {
    Error::new(ErrorCode::InvalidParams, message.to_string()).with_path(path)
}

/// The text of the file REL under ROOT: no link in the path is followed, and a file that is large, not text or outside
/// ROOT is not read.
pub(crate) async fn file_text(root: &Path, rel: &str) -> Result<String, String> {
    let r = Path::new(rel);
    if rel.is_empty()
        || r.is_absolute()
        || r.components()
            .any(|c| !matches!(c, std::path::Component::Normal(_)))
    {
        return Err("a path relative to the root, inside it".to_owned());
    }
    eitri::read_string_async(&root.join(r), READ_MAX)
        .await
        .map_err(|e| format!("{rel}: {e}"))
}

/// The bridge of the agent KEY attached: its session lives (made when it is new), and the hub waits for the process.
pub(crate) async fn bridge_attached(s: &Sessions, key: &str) {
    let Some(db) = s.runtime_db() else { return };
    let key = AgentId(key.to_owned());
    let k = key.clone();
    if let Err(e) = db
        .write(move |c| hefill::session::transition(c, &k, SessionEvent::Bridge))
        .await
    {
        tracing::warn!(
            key = key.0,
            "the agent session did not take its bridge: {e}"
        );
        return;
    }
    watch(s, db, key).await;
}

/// The provider cleared old tool results out of the context of the hub session SESSION: what the hub sent it before may be
/// gone from its context, so its seen ledger is emptied (`seen::transition` is the one writer; the code tool keys a hub
/// session's ledger `session:SID`).
pub(crate) async fn tool_results_cleared(s: &Sessions, session: &str) {
    let Some(db) = s.runtime_db() else { return };
    let key = format!("session:{session}");
    if let Err(e) = db
        .write(move |c| {
            hefill::seen::transition(c, &key, SeenEvent::Reset(ResetWhy::ToolResultsCleared))
        })
        .await
    {
        tracing::warn!("the seen ledger of a session did not reset after a clear: {e}");
    }
}

/// The bridge of the agent KEY ended; the agent process may run on.
pub(crate) async fn bridge_ended(s: &Sessions, key: &str) {
    let Some(db) = s.runtime_db() else { return };
    let key = AgentId(key.to_owned());
    if let Err(e) = db
        .write(move |c| hefill::session::transition(c, &key, SessionEvent::BridgeLost))
        .await
    {
        tracing::warn!("the agent session did not lose its bridge: {e}");
    }
}

/// One task for each live agent session: it waits for the agent process to end, then writes `ProcessEnded`. A process
/// that is not there at once ends the session at once.
async fn watch(s: &Sessions, db: urdr::Handle, key: AgentId) {
    if !saman::lock(&s.agent_watch).insert(key.0.clone()) {
        return;
    }
    let pid = key.pid().and_then(|p| i32::try_from(p).ok());
    let start = match pid {
        Some(pid) => crate::clock::blocking(move |b| crate::sessions::owner_start(b, pid))
            .await
            .ok()
            .flatten(),
        None => None,
    };
    let watched = s.agent_watch.clone();
    let front = s.front_handle();
    s.serve("agent-session-watch", async move {
        if let (Some(pid), Some(start)) = (pid, start) {
            leidangr::exec::wait_gone(pid, start).await;
        }
        let k = key.clone();
        // one transaction: the session ends, and the ledger of what it was sent goes with it; its hook ids are read
        // first (a `Gone` session holds none), for the claims they name
        match db
            .write(move |c| {
                let hooks = hefill::session::state_of(c, &k)?
                    .map(|s| s.hooks().to_vec())
                    .unwrap_or_default();
                hefill::session::transition(c, &k, SessionEvent::ProcessEnded)?;
                hefill::seen::transition(c, &k.0, SeenEvent::Reset(ResetWhy::SessionGone))?;
                Ok(hooks)
            })
            .await
        {
            Ok(hooks) => {
                end_claims(front.as_ref(), &hooks).await;
                end_orphans(front.as_ref(), &db).await;
            }
            Err(e) => tracing::warn!(key = key.0, "the agent session did not end: {e}"),
        }
        saman::lock(&watched).remove(&key.0);
    });
}

/// The claims of the hook sessions HOOKS end, because their agent process ended (a killed agent, a crash, a hub that
/// found it gone): a claim keeps its agent's hook id (`KIND:SESSION`) as its key, so each id ends its own, once.
async fn end_claims(front: Option<&std::sync::Weak<Front>>, hooks: &[String]) {
    if hooks.is_empty() {
        return;
    }
    let Some(front) = front.and_then(std::sync::Weak::upgrade) else {
        tracing::warn!("the claims of an agent that ended stay: the hub's front is not there");
        return;
    };
    for id in hooks {
        if let Err(e) = mirror::claims_end_for_key(
            front.records().lane(),
            &front.writer().db,
            id,
            ClaimEnd::ProcessEnded,
        )
        .await
        {
            tracing::warn!(
                hook = id,
                "the claims of an agent that ended did not end: {e}"
            );
        }
    }
}

/// The binding that the live agent KEY acts under: the project its process works in, and the binding for its kind there
/// (the one the `ext:` id's workers would have as parent). None for a process that is gone, in no project or unbound.
async fn binding_of(front: &Front, key: &AgentId) -> Option<String> {
    let kind = key.kind()?.to_owned();
    let pid = i32::try_from(key.pid()?).ok()?;
    let cwd = crate::clock::blocking(move |b| stofn::peer::cwd_of(b, pid))
        .await
        .ok()?
        .ok()?;
    let root = norn::project::folder::repo_of(&front.writer.db, &cwd)
        .await
        .ok()??
        .root;
    front
        .writer
        .db
        .read(move |c| Ok(norn::bindings::binding_for(c, &kind, &root)?))
        .await
        .ok()?
        .map(|b| b.id)
}

/// The workers of an outside manager whose binding no live agent process acts under any more stop (Task 32): the live
/// agents are read from the sessions' store, each one's binding from its process's folder, and the stop is the one the
/// manager's `agent_stop` is (`end_orphan_workers`, which a manager session's end uses too). A process that ended and a
/// hub that starts and finds it gone come here alike.
async fn end_orphans(front: Option<&std::sync::Weak<Front>>, db: &urdr::Handle) {
    let Some(front) = front.and_then(std::sync::Weak::upgrade) else {
        tracing::warn!("the workers of a manager that ended stay: the hub's front is not there");
        return;
    };
    let keys = match db.read(hefill::session::live_keys).await {
        Ok(keys) => keys,
        Err(e) => {
            tracing::warn!("the workers of a manager that ended stay: {e}");
            return;
        }
    };
    let mut live = std::collections::HashSet::new();
    for key in &keys {
        live.extend(binding_of(&front, key).await);
    }
    for (worker, why) in
        stjorn::manager::end_orphan_workers(&*front, stjorn::manager::Gone::NoProcessOf(&live))
            .await
    {
        tracing::info!(worker, ?why, "a worker ended with its manager's process");
    }
}

/// Whether the agent process of KEY is still the process the identity names: its pid runs (a zombie has ended) and its
/// start time hashes to the identity's hash.
fn same_process(key: &AgentId) -> bool {
    let Some(pid) = key.pid().and_then(|p| i32::try_from(p).ok()) else {
        return false;
    };
    if !draugr::alive(pid) || crate::peer::zombie(pid) {
        return false;
    }
    match key.hash() {
        Some(hash) => {
            crate::peer::start_of(pid).is_ok_and(|start| norn::identity::start_hash(start) == hash)
        }
        // an identity that is its pid alone cannot tell a reused pid; the hub waits and the session ends with the pid
        None => true,
    }
}

/// At the hub's start (after the process table is readable): each live agent session is asked of the process table once.
/// A session whose process is gone ends with its reason; one whose process runs loses its old bridge and is watched.
pub(crate) async fn restore(s: &Sessions) {
    let Some(db) = s.runtime_db() else { return };
    let live = match db.read(hefill::session::live_keys).await {
        Ok(k) => k,
        Err(e) => {
            tracing::warn!("cannot read the agent sessions: {e}");
            return;
        }
    };
    let alive: BTreeSet<AgentId> =
        match crate::clock::blocking(move |_b| live.into_iter().filter(same_process).collect())
            .await
        {
            Ok(a) => a,
            Err(e) => {
                tracing::warn!("cannot look the agent processes up: {e}");
                return;
            }
        };
    // one transaction: the hook ids of each live session are read before the restart ends the ones whose process is gone
    let (running, gone_hooks) = match db
        .write(move |c| {
            let before = hefill::session::live_hooks(c)?;
            let running = hefill::session::restore(c, |k| alive.contains(k))?;
            let gone: Vec<String> = before
                .into_iter()
                .filter(|(k, _)| !running.contains(k))
                .flat_map(|(_, hooks)| hooks)
                .collect();
            Ok((running, gone))
        })
        .await
    {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!("the agent sessions were not restored: {e}");
            return;
        }
    };
    end_claims(s.front_handle().as_ref(), &gone_hooks).await;
    end_orphans(s.front_handle().as_ref(), &db).await;
    for key in running {
        watch(s, db.clone(), key).await;
    }
}

#[cfg(test)]
mod tests;
