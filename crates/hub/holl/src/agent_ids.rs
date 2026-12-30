//! What the hub does with the number of an outside agent's call (`docs/develop/agent-tools.md`): it takes the hook's
//! mark for it ([`crate::agent_marks`]), says who calls, and has that agent's record made or found
//! (`norn::write::agent_ids`). Nothing uses the id as a key yet and no call is refused here: a failure is a log line.
//!
//! test-pattern: table (the number of a call, the walk over a process's parents)

use std::collections::{HashMap, HashSet};

use hefill::session::{AgentId, SessionEvent, SessionState};
use norn::identity::Identity;
use norn::write::agent_ids::{self, Helper, Listed, Process, Processes, Seen};
use serde_json::{Value, json};
use stjorn::host::Host as _;

use crate::agent_marks::{Caller, Mark, caller_of};
use crate::front::Front;

/// The key of `_meta` that Claude Code numbers a call by.
const NUMBER_KEY: &str = "claudecode/toolUseId";

fn failed(e: impl std::fmt::Display) -> villa::Error {
    villa::Error::internal(e.to_string())
}

/// The call number of a call with META; none when it says none, or one longer than the hook sends.
pub(crate) fn number_of(meta: Option<&Value>) -> Option<String> {
    let n = meta?.get(NUMBER_KEY)?.as_str()?;
    (!n.is_empty() && n.len() <= 128).then(|| n.to_owned())
}

/// The helper that CALLER is.
pub(crate) fn helper_of(caller: &Caller) -> Option<Helper> {
    match caller {
        Caller::Helper {
            agent_id,
            agent_type,
        } => Some(Helper {
            agent_id: agent_id.clone(),
            agent_type: agent_type.clone(),
        }),
        _ => None,
    }
}

/// Whether the hub makes an id for CALLER: never for a doubt.
pub(crate) fn names_an_agent(caller: &Caller) -> bool {
    *caller != Caller::Unknown
}

/// Whether one of the processes AGENTS is among the parents of PID, as PARENT reads them; none when they cannot be read.
fn nested(
    pid: u32,
    agents: &HashSet<u32>,
    parent: impl Fn(i32) -> std::io::Result<u32>,
) -> Option<bool> {
    let mut at = pid;
    for _ in 0..64 {
        let up = parent(i32::try_from(at).ok()?).ok()?;
        if up <= 1 {
            return Some(false);
        }
        if agents.contains(&up) {
            return Some(true);
        }
        at = up;
    }
    None
}

/// The process table as the writer of a record reads it, at that moment.
struct Table {
    broken: HashSet<String>,
}

impl Processes for Table {
    fn ended(&self, pid: u32, start: Option<f64>) -> Option<bool> {
        let pid = i32::try_from(pid).ok()?;
        if !draugr::alive(pid) || stofn::peer::zombie(pid) {
            return Some(true);
        }
        let now = stofn::peer::start_of(pid).ok()?;
        start.map(|was| was.to_bits() != now.to_bits())
    }

    fn broken(&self, name: &str) -> bool {
        self.broken.contains(name)
    }
}

/// The agent process of the identity NAME, as it runs now; none when the identity names another process by now.
fn process_of(name: &str) -> Option<Process> {
    let key = AgentId(name.to_owned());
    let pid = key.pid()?;
    let start = match key.hash() {
        Some(hash) => {
            let start = stofn::peer::start_of(i32::try_from(pid).ok()?).ok()?;
            (norn::identity::start_hash(start) == hash).then_some(Some(start))?
        }
        None => None,
    };
    Some(Process {
        name: name.to_owned(),
        pid,
        start,
    })
}

/// What the hub's row of an agent session says of its hooks and pointers.
#[derive(Default)]
struct Row {
    /// A mark or a `SessionStart` of this session came.
    hooked: bool,
    main_type: Option<String>,
    id: Option<String>,
    helpers: HashMap<String, String>,
}

fn row_of(state: Option<SessionState>) -> Row {
    let Some(SessionState::Live {
        hooks,
        marked,
        main_type,
        id,
        agents,
        ..
    }) = state
    else {
        return Row::default();
    };
    Row {
        hooked: marked || !hooks.is_empty() || main_type.is_some(),
        main_type,
        id,
        helpers: agents
            .into_iter()
            .filter_map(|(a, s)| s.id.map(|id| (a, id)))
            .collect(),
    }
}

/// The name that a `work op=hello` call of TOOL with ARGS says.
fn hello_name<'a>(tool: &str, args: &'a Value) -> Option<&'a str> {
    let (op, inner) = match tool {
        "work" => (args["op"].as_str()?, &args["args"]),
        "hello" => ("hello", args),
        _ => return None,
    };
    (op == "hello").then(|| inner["name"].as_str()).flatten()
}

/// The call of TOOL with ARGS and META reached the hub from the outside bridge WHO.
pub(crate) async fn call_arrives(
    f: &Front,
    who: &Identity,
    tool: &str,
    args: &Value,
    meta: Option<&Value>,
) {
    if let Err(why) = arrive(f, who, tool, args, meta).await {
        tracing::warn!("an outside agent's call has no id: {why}");
    }
}

async fn arrive(
    f: &Front,
    who: &Identity,
    tool: &str,
    args: &Value,
    meta: Option<&Value>,
) -> villa::Result<()> {
    let (Some(name), Some(kind)) = (who.id(), who.outside_kind()) else {
        return Ok(());
    };
    // no bridge in a project: no record can say which project the agent is of
    let Some(bridge) = f.outside().get(name) else {
        return Ok(());
    };
    let number = number_of(meta);
    let mark: Option<Mark> = number
        .as_deref()
        .and_then(|n| saman::lock(&f.mcp.marks).take(name, n));
    let Some(runtime) = f.mcp.runtime_db() else {
        return Ok(());
    };
    let key = AgentId(name.to_owned());
    let k = key.clone();
    let row = row_of(
        runtime
            .read(move |c| hefill::session::state_of(c, &k))
            .await
            .map_err(failed)?,
    );
    let (caller, count) = caller_of(
        number.is_some(),
        mark.as_ref(),
        row.hooked,
        row.main_type.as_deref(),
    );
    crate::workbench::count(f, count).await;
    if !names_an_agent(&caller) {
        return Ok(());
    }
    let helper = helper_of(&caller);
    let owned = name.to_owned();
    let Some(process) = crate::clock::blocking(move |_b| process_of(&owned))
        .await
        .map_err(failed)?
    else {
        return Ok(());
    };
    let broken = {
        let marks = saman::lock(&f.mcp.marks);
        marks.saw_end(name).then(|| name.to_owned())
    };
    let seen = Seen {
        kind: kind.to_owned(),
        project: bridge.project.clone(),
        process,
        session: mark.as_ref().map(|m| m.session.clone()),
        main_mark: mark.is_some() && helper.is_none(),
        helper,
        boot: f.mcp.boot.clone(),
        nested: None,
    };
    let said = hello_name(tool, args).map(str::to_owned);
    let db = f.writer().db.clone();
    let (main, id) = (
        row.id.clone(),
        match &seen.helper {
            Some(h) => row.helpers.get(&h.agent_id).cloned(),
            None => row.id.clone(),
        },
    );
    if said.is_none()
        && let (Some(main), Some(id)) = (main, id)
    {
        let (s, table) = (
            seen.clone(),
            Table {
                broken: broken.iter().cloned().collect(),
            },
        );
        if db
            .read(move |c| agent_ids::settled(c, &main, &id, &s, &table))
            .await
            .map_err(failed)?
        {
            return Ok(());
        }
    }
    let mut agents: HashSet<u32> = f
        .outside()
        .list()
        .iter()
        .filter_map(|a| AgentId(a.id.clone()).pid())
        .collect();
    agents.extend(
        runtime
            .read(hefill::session::live_keys)
            .await
            .map_err(failed)?
            .iter()
            .filter_map(AgentId::pid),
    );
    agents.remove(&seen.process.pid);
    let mut seen = seen;
    let pid = seen.process.pid;
    seen.nested = crate::clock::blocking(move |_b| {
        nested(pid, &agents, |p| stofn::peer::parent_of(p).map(|up| up.pid))
    })
    .await
    .map_err(failed)?;
    let table = Table {
        broken: broken.into_iter().collect(),
    };
    let helper_name = seen.helper.as_ref().map(|h| h.agent_id.clone());
    let found = db
        .write(who.tx_meta("agent_seen_as"), move |tx| {
            let found = agent_ids::agent_seen_as(tx, &seen, &table)?;
            if let Some(said) = said {
                agent_ids::name_agent(tx, &found.id, &said)?;
            }
            Ok(found)
        })
        .await
        .map_err(failed)?;
    let ids = SessionEvent::Ids {
        main: found.main.clone(),
        agent: helper_name.map(|a| (a, found.id.clone())),
    };
    runtime
        .write(move |c| hefill::session::transition(c, &key, ids))
        .await
        .map_err(failed)?;
    if !found.resumed_from.is_empty() {
        resumed(f, who, &found.main, found.resumed_from).await?;
    }
    Ok(())
}

/// A resume joined the agent ID, that had the processes OLDER: an event names it and its unwritten files, so the user
/// sees it.
async fn resumed(f: &Front, who: &Identity, id: &str, older: Vec<String>) -> villa::Result<()> {
    // no overlay service yet: the hub is starting, and then no file is named
    let left = match laekr::streams::service_of(f) {
        Some(overlays) => overlays.overlays_of_sessions(older).await?,
        None => Vec::new(),
    };
    let files: Vec<String> = left
        .iter()
        .flat_map(|l| {
            l.files
                .iter()
                .map(move |p| l.root.join(p).display().to_string())
        })
        .collect();
    let agent = who.id().map(str::to_owned);
    let id = id.to_owned();
    f.writer()
        .db
        .write(who.tx_meta("agent_seen_as"), move |tx| {
            let name = agent_ids::listed(tx.sql(), std::slice::from_ref(&id))?
                .pop()
                .map_or_else(|| id.clone(), |l| l.name);
            let event = norn::write::event::Event {
                at: crate::clock::wall_secs(),
                agent,
                job: None,
                task: None,
                kind: norn::write::event::EventKind::Status,
                summary: format!(
                    "{name} goes on after a resume, with {} unwritten files",
                    files.len()
                ),
                data: Some(json!({"agent": id, "files": files})),
                turn: false,
            };
            norn::write::event::event(tx, event)?;
            Ok(())
        })
        .await
        .map_err(failed)
}

/// What is wrong with the records of the agents outside drgnx ([`agent_ids::check`]): a read.
pub(crate) async fn faults(f: &Front) -> villa::Result<Vec<String>> {
    let table = Table {
        broken: HashSet::new(),
    };
    f.writer()
        .db
        .read(move |c| agent_ids::check(c, &table))
        .await
        .map_err(failed)
}

/// The agents outside drgnx that run now, as their records name them: the main agents first, then their helpers.
pub(crate) async fn listed(f: &Front) -> Vec<Listed> {
    let Some(runtime) = f.mcp.runtime_db() else {
        return Vec::new();
    };
    let ids = runtime
        .read(|c| {
            let mut ids = Vec::new();
            for key in hefill::session::live_keys(c)? {
                let row = row_of(hefill::session::state_of(c, &key)?);
                ids.extend(row.id);
                let mut helpers: Vec<String> = row.helpers.into_values().collect();
                helpers.sort();
                ids.extend(helpers);
            }
            Ok(ids)
        })
        .await;
    let ids = match ids {
        Ok(ids) => ids,
        Err(e) => {
            tracing::warn!("the agents' ids were not read: {e}");
            return Vec::new();
        }
    };
    match f
        .writer()
        .db
        .read(move |c| agent_ids::listed(c, &ids))
        .await
    {
        Ok(rows) => rows,
        Err(e) => {
            tracing::warn!("the agents' records were not read: {e}");
            Vec::new()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_number_is_the_claude_key_of_at_most_128_bytes() {
        let of = |v: Value| number_of(Some(&v));
        assert_eq!(
            of(json!({"claudecode/toolUseId": "toolu_9"})).as_deref(),
            Some("toolu_9")
        );
        assert_eq!(of(json!({"claudecode/toolUseId": ""})), None);
        assert_eq!(of(json!({"claudecode/toolUseId": "x".repeat(129)})), None);
        assert_eq!(of(json!({"progressToken": 1})), None);
        assert_eq!(number_of(None), None);
    }

    #[test]
    fn an_agent_among_the_parents_is_found_and_a_parent_that_cannot_be_read_is_a_doubt() {
        let tree = HashMap::from([(30u32, 20u32), (20, 10), (10, 1)]);
        let parent = |p: i32| {
            tree.get(&(p as u32))
                .copied()
                .ok_or_else(|| std::io::Error::other("gone"))
        };
        assert_eq!(nested(30, &HashSet::from([10]), parent), Some(true));
        assert_eq!(nested(30, &HashSet::from([99]), parent), Some(false));
        assert_eq!(nested(40, &HashSet::new(), parent), None);
    }
}
