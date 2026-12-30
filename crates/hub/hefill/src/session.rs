//! The agent session: one agent process, named by its bridge identity `ext:KIND:PID-HASH` (spec §5.9, plan Task 1).
//!
//! The agent CLI gives its `session_id` to the hooks only, and the bridge's identity is the agent's process. The hub joins
//! the two by the process: a hook sends its ancestors (nearest first), and the join picks the first one that is the agent
//! process of a live bridge of the hook's kind. No setting, no argument from the agent.
//!
//! The session has one store, the row of [`TABLE`] in `runtime.db` (its table is made by [`CREATE`] in that file's schema
//! chain), one state type ([`SessionState`]) and one writer, [`transition`]. A session is `Live` while its agent process
//! runs and `Gone` after it, with the reason in the state. Nothing ends a session by a timer: the hub sees the process end
//! (a `pidfd`) and sends [`SessionEvent::ProcessEnded`]; at the hub's start, [`restore`] reads the rows and asks the
//! process table once.

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// The table of the agent sessions, in `runtime.db`.
pub const TABLE: &str = "agent_session";

/// `runtime.db`'s step that makes [`TABLE`]: `key` is the bridge identity, `state` the [`SessionState`] as JSON.
pub const CREATE: &str = "create table agent_session(key text primary key, state text not null);";

/// The most hook sessions one agent keeps (an agent that runs `/clear` often has a new one each time).
const MAX_HOOKS: usize = 8;

/// The bridge identity of an agent process, `ext:KIND:PID-HASH` (`ext:KIND:PID` when its start time was not read).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct AgentId(pub String);

impl AgentId {
    /// The kind and the process id the identity names; none for text that is no outside identity.
    fn parts(&self) -> Option<(&str, u32)> {
        let mut it = self.0.split(':');
        if it.next()? != "ext" {
            return None;
        }
        let kind = it.next()?;
        let pid = it.next()?.split('-').next()?.parse().ok()?;
        it.next().is_none().then_some((kind, pid))
    }

    /// The agent's kind (`claude`, `codex`, …).
    pub fn kind(&self) -> Option<&str> {
        self.parts().map(|(k, _)| k)
    }

    /// The agent's process id.
    pub fn pid(&self) -> Option<u32> {
        self.parts().map(|(_, p)| p)
    }

    /// The hash of the process's start time (`ext:KIND:PID-HASH`); none when the identity is its pid alone.
    pub fn hash(&self) -> Option<&str> {
        self.0.rsplit(':').next()?.split_once('-').map(|(_, h)| h)
    }
}

/// Why a session ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GoneWhy {
    /// The hub saw the agent process end.
    ProcessEnded,
    /// The hub started and found no such process (or another process with that pid).
    HubStartFoundNoProcess,
}

/// A session's state.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum SessionState {
    /// The agent process runs. `bridge`: its MCP bridge is connected now. `hooks`: the agent CLI's hook sessions
    /// (`KIND:SESSION` ids), the newest last. `worktree`: the worktree it works in, once known.
    Live {
        bridge: bool,
        hooks: Vec<String>,
        worktree: Option<PathBuf>,
        /// The id of the main agent's record in work.db (a pointer: the record is the truth).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        /// The helpers that a mark named, by the agent CLI's `agent_id`.
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        agents: BTreeMap<String, SubAgent>,
        /// The `agent_type` of the session's own `SessionStart`, when it said one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        main_type: Option<String>,
        /// A mark of a call of this session came.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        marked: bool,
    },
    /// The agent process is gone. A late event changes nothing.
    Gone { why: GoneWhy },
}

/// A helper of the session's agent.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubAgent {
    /// The id of its record in work.db, once the hub made it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub state: AgentState,
}

/// Whether a helper works.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentState {
    #[default]
    Working,
}

impl SessionState {
    /// The hook session ids (`KIND:SESSION`) the state holds, the ids the agent's claims on mirrors are kept under; none
    /// for a `Gone` one.
    pub fn hooks(&self) -> &[String] {
        match self {
            SessionState::Live { hooks, .. } => hooks,
            SessionState::Gone { .. } => &[],
        }
    }
}

/// What an agent CLI's hook says of its session start (`SessionStart`'s `source`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StartSource {
    Startup,
    Resume,
    /// `/clear`: a new hook session in the same process.
    Clear,
    Compact,
}

/// What happens to a session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SessionEvent {
    /// The bridge attached.
    Bridge,
    /// The bridge's connection ended (the hub went, or the bridge did); the agent may run on.
    BridgeLost,
    /// A hook session started.
    Hook { id: String, source: StartSource },
    /// A hook session ended (the process may run on: `/clear` ends one and starts the next).
    HookEnd { id: String },
    /// The agent works in this worktree.
    Worktree(PathBuf),
    /// The `agent_type` of the main agent's `SessionStart`.
    MainType(String),
    /// A mark of a call came; `agent` is the helper it names, none for the main agent. A mark sets it working.
    Marked { agent: Option<String> },
    /// The records of the main agent, and of the helper `agent_id` when given.
    Ids {
        main: String,
        agent: Option<(String, String)>,
    },
    /// The hub saw the process end.
    ProcessEnded,
    /// The hub started and found no process for the session.
    Restart,
}

/// The state after EV: the pure table. STATE is none for a key with no row. A `Gone` session takes no event, so every
/// event is idempotent after the end, and a process end or a restart ends a session from every state.
pub fn step(state: Option<&SessionState>, ev: &SessionEvent) -> SessionState {
    let (mut bridge, mut hooks, mut worktree, mut id, mut agents, mut main_type, mut marked) =
        match state {
            Some(gone @ SessionState::Gone { .. }) => return gone.clone(),
            Some(SessionState::Live {
                bridge,
                hooks,
                worktree,
                id,
                agents,
                main_type,
                marked,
            }) => (
                *bridge,
                hooks.clone(),
                worktree.clone(),
                id.clone(),
                agents.clone(),
                main_type.clone(),
                *marked,
            ),
            None => (false, Vec::new(), None, None, BTreeMap::new(), None, false),
        };
    match ev {
        SessionEvent::Bridge => bridge = true,
        SessionEvent::BridgeLost => bridge = false,
        SessionEvent::Hook { id, source } => {
            if *source == StartSource::Clear {
                hooks.clear();
            }
            if !hooks.contains(id) {
                hooks.push(id.clone());
            }
            while hooks.len() > MAX_HOOKS {
                hooks.remove(0);
            }
        }
        SessionEvent::HookEnd { id } => hooks.retain(|h| h != id),
        SessionEvent::Worktree(path) => worktree = Some(path.clone()),
        SessionEvent::MainType(t) => main_type = Some(t.clone()),
        SessionEvent::Marked { agent } => {
            marked = true;
            if let Some(a) = agent {
                agents.entry(a.clone()).or_default().state = AgentState::Working;
            }
        }
        SessionEvent::Ids { main, agent } => {
            id = Some(main.clone());
            if let Some((a, of)) = agent {
                agents.entry(a.clone()).or_default().id = Some(of.clone());
            }
        }
        SessionEvent::ProcessEnded => {
            return SessionState::Gone {
                why: GoneWhy::ProcessEnded,
            };
        }
        SessionEvent::Restart => {
            return SessionState::Gone {
                why: GoneWhy::HubStartFoundNoProcess,
            };
        }
    }
    SessionState::Live {
        bridge,
        hooks,
        worktree,
        id,
        agents,
        main_type,
        marked,
    }
}

/// A state text that does not read back is the store's fault, never a default.
fn unreadable(e: serde_json::Error) -> urdr::Error {
    urdr::Error::Io(std::io::Error::other(e))
}

/// The rows of the table, in key order.
fn rows(c: &urdr::Connection) -> urdr::Result<Vec<(AgentId, SessionState)>> {
    let mut q = c.prepare("select key, state from agent_session order by key")?;
    let read = q.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
    let mut out = Vec::new();
    for row in read {
        let (key, text) = row?;
        out.push((
            AgentId(key),
            serde_json::from_str(&text).map_err(unreadable)?,
        ));
    }
    Ok(out)
}

/// KEY's state, none when it has no row.
pub fn state_of(c: &urdr::Connection, key: &AgentId) -> urdr::Result<Option<SessionState>> {
    let mut q = c.prepare("select state from agent_session where key = ?1")?;
    let mut read = q.query_map([&key.0], |r| r.get::<_, String>(0))?;
    match read.next() {
        Some(text) => Ok(Some(serde_json::from_str(&text?).map_err(unreadable)?)),
        None => Ok(None),
    }
}

/// EV happens to KEY's session, in the caller's transaction: the state after it, written. The one writer of the table.
pub fn transition(
    c: &urdr::Connection,
    key: &AgentId,
    ev: SessionEvent,
) -> urdr::Result<SessionState> {
    let was = state_of(c, key)?;
    let now = step(was.as_ref(), &ev);
    if was.as_ref() != Some(&now) {
        let text = serde_json::to_string(&now).map_err(unreadable)?;
        c.execute(
            "insert into agent_session(key, state) values (?1, ?2) \
             on conflict(key) do update set state = excluded.state",
            (&key.0, text),
        )?;
    }
    Ok(now)
}

/// The key of the live session that has the hook session HOOK_ID (`KIND:SESSION`); none when no live session has it.
pub fn key_of_hook(c: &urdr::Connection, hook_id: &str) -> urdr::Result<Option<AgentId>> {
    Ok(rows(c)?.into_iter().find_map(|(key, state)| match state {
        SessionState::Live { hooks, .. } if hooks.iter().any(|h| h == hook_id) => Some(key),
        _ => None,
    }))
}

/// The hook session ID of an agent of KIND starts (or ends) in a process that has ANCESTORS (its own parent chain, nearest
/// first): it joins the first ancestor that is the agent process of a live bridge of KIND. The key it joined, or none
/// when no ancestor is one (the hook ran outside any attached agent). A `clear` or a compaction of the agent's context
/// empties its seen ledger in the same transaction: what it was sent is no longer in its context.
pub fn join(
    c: &urdr::Connection,
    kind: &str,
    ancestors: &[u32],
    ev: SessionEvent,
) -> urdr::Result<Option<AgentId>> {
    let reset = match &ev {
        SessionEvent::Hook {
            source: StartSource::Clear,
            ..
        } => Some(crate::seen::ResetWhy::Clear),
        SessionEvent::Hook {
            source: StartSource::Compact,
            ..
        } => Some(crate::seen::ResetWhy::Compact),
        _ => None,
    };
    let bridges: Vec<AgentId> = rows(c)?
        .into_iter()
        .filter_map(|(key, state)| match state {
            SessionState::Live { bridge: true, .. } if key.kind() == Some(kind) => Some(key),
            _ => None,
        })
        .collect();
    for pid in ancestors {
        if let Some(key) = bridges.iter().find(|k| k.pid() == Some(*pid)) {
            transition(c, key, ev)?;
            if let Some(why) = reset {
                crate::seen::transition(c, &key.0, crate::seen::SeenEvent::Reset(why))?;
            }
            return Ok(Some(key.clone()));
        }
    }
    Ok(None)
}

/// The keys of the live sessions (what the hub asks the process table about at its start).
pub fn live_keys(c: &urdr::Connection) -> urdr::Result<Vec<AgentId>> {
    Ok(rows(c)?
        .into_iter()
        .filter_map(|(key, state)| matches!(state, SessionState::Live { .. }).then_some(key))
        .collect())
}

/// The live sessions with their hook session ids (read before a restart ends some: a `Gone` session holds none).
pub fn live_hooks(c: &urdr::Connection) -> urdr::Result<Vec<(AgentId, Vec<String>)>> {
    Ok(rows(c)?
        .into_iter()
        .filter(|(_, state)| matches!(state, SessionState::Live { .. }))
        .map(|(key, state)| (key, state.hooks().to_vec()))
        .collect())
}

/// The hub starts: the rows of ended sessions go, and each live one is asked of ALIVE (is its agent process still that
/// process?): one that is gone ends with [`GoneWhy::HubStartFoundNoProcess`], one that runs loses its bridge (the old
/// connection died with the hub; the bridge attaches again). The keys that run, for the hub to watch.
pub fn restore(
    c: &urdr::Connection,
    alive: impl Fn(&AgentId) -> bool,
) -> urdr::Result<Vec<AgentId>> {
    c.execute(
        "delete from agent_session where json_extract(state, '$.state') = 'gone'",
        [],
    )?;
    let mut running = Vec::new();
    for (key, state) in rows(c)? {
        if !matches!(state, SessionState::Live { .. }) {
            continue;
        }
        if alive(&key) {
            transition(c, &key, SessionEvent::BridgeLost)?;
            running.push(key);
        } else {
            transition(c, &key, SessionEvent::Restart)?;
            // an agent that is gone has no ledger of what it was sent
            crate::seen::transition(
                c,
                &key.0,
                crate::seen::SeenEvent::Reset(crate::seen::ResetWhy::SessionGone),
            )?;
        }
    }
    Ok(running)
}

#[cfg(test)]
mod tests;
