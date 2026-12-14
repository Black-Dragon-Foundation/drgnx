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
use runstav::methods::search::{ReadAnswer, ReadParams};
use runstav::wire::{Error, ErrorCode};

use crate::dispatch::Caller;
use crate::front::Front;
use crate::sessions::Sessions;

fn internal(message: impl ToString) -> Error {
    Error {
        code: ErrorCode::Internal,
        message: message.to_string(),
        path: None,
    }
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

/// Why a hook's SOURCE empties the agent's seen ledger: a `/clear` starts a new context, a compaction drops the old one.
fn reset_of(source: HookSource) -> Option<ResetWhy> {
    match source {
        HookSource::Clear => Some(ResetWhy::Clear),
        HookSource::Compact => Some(ResetWhy::Compact),
        HookSource::Startup | HookSource::Resume | HookSource::End => None,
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
    let joined = {
        let (kind, pids) = (kind.clone(), pids.clone());
        let source = p.source;
        // one transaction: the join, and (for a clear or a compaction) the emptied ledger of what the agent was sent
        db.write(move |c| {
            let key = hefill::session::join(c, &kind, &pids, ev)?;
            if let (Some(k), Some(why)) = (&key, reset_of(source)) {
                hefill::seen::transition(c, &k.0, SeenEvent::Reset(why))?;
            }
            Ok(key)
        })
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

/// `search/read`: lines, a symbol or a handle, as the agent's seen ledger says they are to be told.
pub async fn read(_f: &Front, _p: ReadParams) -> Result<ReadAnswer, Error> {
    Err(internal("read is not made yet"))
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
    s.serve("agent-session-watch", async move {
        if let (Some(pid), Some(start)) = (pid, start) {
            leidangr::exec::wait_gone(pid, start).await;
        }
        let k = key.clone();
        // one transaction: the session ends, and the ledger of what it was sent goes with it
        if let Err(e) = db
            .write(move |c| {
                hefill::session::transition(c, &k, SessionEvent::ProcessEnded)?;
                hefill::seen::transition(c, &k.0, SeenEvent::Reset(ResetWhy::SessionGone))
            })
            .await
        {
            tracing::warn!(key = key.0, "the agent session did not end: {e}");
        }
        saman::lock(&watched).remove(&key.0);
    });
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
        Some(hash) => crate::peer::start_of(pid)
            .is_ok_and(|start| norn::tools::identity::start_hash(start) == hash),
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
    let running = match db
        .write(move |c| hefill::session::restore(c, |k| alive.contains(k)))
        .await
    {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!("the agent sessions were not restored: {e}");
            return;
        }
    };
    for key in running {
        watch(s, db.clone(), key).await;
    }
}
