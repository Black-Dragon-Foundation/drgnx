//! The agent workbench in the hub (docs/guide/workbench.md): the glue between the hub's connections and `hefill`, the
//! workbench's core.
//!
//! - [`hook_session`] answers `agents/hook-session`: an outside agent CLI's hook says that one of its sessions started or
//!   ended, and the hub joins it to the bridge of the agent process (`hefill::session::join`).
//! - [`hook_call`] answers `agents/hook-call`: the hook's mark of which agent makes a drgnx call, kept in memory until
//!   the call takes it ([`crate::agent_marks`]); [`count`] writes the counts `drgnx agents hook stats` shows.
//! - [`bridge_attached`] and [`bridge_ended`] tell the agent session that its bridge came and went
//!   (`Sessions::serve_outside`).
//! - [`restore`] asks the process table once at the hub's start; [`watch`] ends a session when its agent process ends.
//!   The process end is a `pidfd` event, never a poll.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use hefill::seen::{ResetWhy, SeenEvent};
use hefill::session::{AgentId, SessionEvent, StartSource};
use muninn::index::{AnswerOp, CanAnswer};
use runstav::methods::Params;
use runstav::methods::agents::{
    HookCallAnswer, HookCallParams, HookSessionAnswer, HookSessionParams, HookSource, IdCheckAnswer,
};
use runstav::methods::mcp::SessionParams;
use runstav::wire::{Error, ErrorCode};

use stjorn::host::Host as _;
use stjorn::records::mirror::{self, ClaimEnd};

use crate::agent_marks::{Count, Mark, Put};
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
    // after a start of the hub no project is open, and a hook judges a tool call by the open index
    if p.source != HookSource::End {
        open_soon(f, Path::new(&p.cwd.0));
    }
    let db = f
        .mcp
        .runtime_db()
        .ok_or_else(|| internal("runtime.db is not open"))?;
    // a helper's compaction starts a session too: it sets neither the type of the main agent nor the folder
    let helper = p.agent_id.is_some();
    let main_type = (!helper && p.source != HookSource::End)
        .then(|| p.agent_type.map(|t| t.0))
        .flatten();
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
    if let Some(t) = main_type {
        let k = key.clone();
        db.write(move |c| hefill::session::transition(c, &k, SessionEvent::MainType(t)))
            .await
            .map_err(internal)?;
    }
    if p.source != HookSource::End
        && !helper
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

/// `agents/hook-call`: the mark of the call whose number the hook names, for the bridge of the agent process (the first
/// of the hook's ancestors that is the agent of a live bridge of that kind, whatever the hook sessions say). With no
/// such bridge the mark is dropped.
pub async fn hook_call(f: &Front, _c: &Caller, p: HookCallParams) -> Result<HookCallAnswer, Error> {
    let Some(bridge) = f.outside().of_process(&p.kind.0, &p.pids) else {
        return Ok(HookCallAnswer { bridge: None });
    };
    let mark = Mark {
        session: p.session.0,
        agent_id: p.agent_id.map(|a| a.0),
        agent_type: p.agent_type.map(|t| t.0),
    };
    let helper = mark.agent_id.clone();
    let put = saman::lock(&f.mcp.marks).put(&bridge.id, &p.tool_use_id.0, mark);
    if put == Put::Late {
        count_word(f, "late").await;
    }
    if let Some(db) = f.mcp.runtime_db() {
        let key = AgentId(bridge.id.clone());
        db.write(move |c| {
            hefill::session::transition(c, &key, SessionEvent::Marked { agent: helper })
        })
        .await
        .map_err(internal)?;
    }
    Ok(HookCallAnswer {
        bridge: Some(bridge.id),
    })
}

/// `mcp/session`: a session of the tools, opened on the settings as the file says now.
pub async fn mcp_session(f: &Front, p: SessionParams) -> Result<serde_json::Value, Error> {
    let t = crate::clock::real_now();
    f.refresh_settings().await;
    if t.elapsed() > crate::sessions::SLOW_OPEN {
        let ms = t.elapsed().as_millis() as u64;
        tracing::warn!(ms, "mcp/session: the settings took {ms} ms to refresh");
    }
    f.mcp.open(p).await.map(|a| serde_json::json!(a))
}

/// The one list of the methods that are the user's own act: a program of an agent does not get them, also when it
/// connects as the user. `agents/rules/add` with `replace` is the change of a rule.
pub fn is_the_users_own(method: &Params) -> bool {
    matches!(
        method,
        Params::TasksApprove(_)
            | Params::AgentsRulesAdd(_)
            | Params::AgentsRulesList(_)
            | Params::AgentsRulesRemove(_)
            | Params::AgentsRulesRestore(_)
    )
}

/// The refusal of a method of [`is_the_users_own`] to a program of an agent.
pub fn only_the_user() -> Error {
    Error::new(
        ErrorCode::NotAllowed,
        "only the user approves, and only the user reads and changes the rules of a project, in the editor: this \
         call comes from a program of an agent",
    )
}

/// Whether the process PEER is an agent's, or a program that one started: its parents are walked up to the first
/// process. A program that leaves its parents (a service started through the system) is not seen.
pub fn from_an_agent(f: &Front, peer: Option<i32>) -> bool {
    let mut pid = peer.and_then(|p| u32::try_from(p).ok()).unwrap_or(0);
    for _ in 0..64 {
        if pid <= 1 {
            break;
        }
        if f.outside().is_agent_process(pid) {
            return true;
        }
        pid = i32::try_from(pid)
            .ok()
            .and_then(|p| stofn::peer::parent_of(p).ok())
            .map_or(0, |parent| parent.pid);
    }
    false
}

/// `agents/id-check`: the faults of the records of the agents outside drgnx, read now.
pub async fn id_check(f: &Front) -> Result<IdCheckAnswer, Error> {
    let faults = crate::agent_ids::faults(f).await.map_err(internal)?;
    let (faults, omitted) = runstav::types::Capped::new(faults);
    Ok(IdCheckAnswer { faults, omitted })
}

/// One line in the hub's count of the marks (`drgnx agents hook stats`).
pub(crate) async fn count(f: &Front, what: Count) {
    count_word(f, what.word()).await;
}

async fn count_word(f: &Front, what: &'static str) {
    let Some(state) = f.mcp.state_dir() else {
        return;
    };
    let line = kvedja::agents_kit::log::Mark {
        ts_ms: (crate::clock::wall_secs() * 1000.0) as i64,
        what: what.to_owned(),
    };
    let wrote = crate::clock::blocking(move |b| {
        kvedja::agents_kit::log::append_mark(b, &kvedja::agents_kit::log::marks_path(&state), &line)
    })
    .await;
    match wrote {
        Ok(Ok(())) => {}
        Ok(Err(e)) => tracing::debug!("the count of a mark was not written: {e}"),
        Err(e) => tracing::debug!("the count of a mark was not written: {e}"),
    }
}

/// Has the search open the project of FOLDER, with no wait, as a question that cannot be answered yet does: only a
/// project that has an index which its user did not stop, and a pause still holds its vectors.
fn open_soon(f: &Front, folder: &Path) {
    let index = f.search.owned();
    let question = CanAnswer {
        root: folder.to_path_buf(),
        op: AnswerOp::Search,
        paths: Vec::new(),
        names: Vec::new(),
    };
    saman::spawn("agents:open-project", async move {
        if let Err(why) = index.can_answer(question).await {
            tracing::debug!("the project of a new agent session is not open yet: {why}");
        }
    })
    .detach("ends when the search has the question: the opening is its own task");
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
    saman::lock(&s.marks).drop_bridge(key);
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
        Some(pid) => crate::clock::blocking(move |b| crate::peer::owner_start(b, pid))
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
        if let Some(f) = front.as_ref().and_then(std::sync::Weak::upgrade) {
            saman::lock(&f.mcp.marks).ended(&key.0);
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

pub(crate) mod tree;
