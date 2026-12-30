//! The one writer of the records of the agents outside drgnx (`docs/develop/agent-tools.md`, "One id for each agent").
//!
//! The record is the entity `session:ID` of work.db, the kind that drgnx's own agents have. Its `data` names what the
//! outside calls it: the process (with its full start time), the agent CLI's session ids, and for a helper the pair of
//! its main agent and the CLI's `agent_id`. [`agent_seen_as`] is the only function that adds such a name. A wrong join
//! would give one agent the records of another, so each doubt makes a new id.
//!
//! test-pattern: property (random orders of starts, reconnects, `/clear`, `/resume`, copies, crashes, helpers and
//! restarts of the hub) and table (one case for each row of the rules)

use serde::{Deserialize, Serialize};
use urdr::graph::entity::{self, Changes, Ent, EntityNew, Home, Origin};

use crate::store::{CoordError, Tx, WTx};

/// The agent's process, as the hub reads it at the call.
#[derive(Clone, Debug, PartialEq)]
pub struct Process {
    /// The bridge identity (`ext:KIND:PID-HASH`, or `ext:KIND:PID` when its start time could not be read).
    pub name: String,
    pub pid: u32,
    /// The start time in seconds since the epoch; none when it cannot be read.
    pub start: Option<f64>,
}

/// A helper of the main agent (a subagent of the agent CLI).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Helper {
    pub agent_id: String,
    pub agent_type: Option<String>,
}

/// One call of an agent, with what the hub knows of its caller.
#[derive(Clone, Debug, PartialEq)]
pub struct Seen {
    /// `claude`, `codex`, …
    pub kind: String,
    /// The project of the bridge's folder, as its entity id; none when it has none.
    pub project: Option<String>,
    pub process: Process,
    /// The agent CLI's session id, from the call's mark.
    pub session: Option<String>,
    /// The call has a mark of the main agent: its session id is the conversation now.
    pub main_mark: bool,
    pub helper: Option<Helper>,
    /// The id of the running hub: a process with no start time is one process only while this hub runs.
    pub boot: String,
    /// Whether a live agent process is among the parents of the agent's process; none when the parents cannot be read.
    pub nested: Option<bool>,
}

/// What the hub can read of a process now.
pub trait Processes {
    /// Whether the process PID that started at START has ended; none when that cannot be told.
    fn ended(&self, pid: u32, start: Option<f64>) -> Option<bool>;
    /// Whether the hub saw the process NAME end since it started.
    fn broken(&self, name: &str) -> bool;
}

/// The record a call belongs to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Found {
    /// The record of the caller: `session:ID`.
    pub id: String,
    /// The record of the main agent (`id` itself for it).
    pub main: String,
    /// The older processes of an agent that a resume joined (their bridge identities): empty otherwise.
    pub resumed_from: Vec<String>,
}

/// One name of an agent, as `data.aliases` holds it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Alias {
    Process {
        name: String,
        pid: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        start: Option<f64>,
        boot: String,
    },
    Session {
        /// `KIND:SESSION`.
        id: String,
        /// Another agent used this session too: it never joins an agent again.
        #[serde(default)]
        shared: bool,
    },
}

/// `data` of an outside agent's record.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
struct Data {
    kind: String,
    outside: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    project: Option<String>,
    #[serde(default)]
    aliases: Vec<Alias>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    conversation: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    parent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    agent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    agent_type: Option<String>,
}

impl Data {
    /// Whether this record has the process P now.
    fn has_process(&self, p: &Process, boot: &str, procs: &dyn Processes) -> bool {
        self.aliases.iter().any(|a| match a {
            Alias::Process {
                name,
                start,
                boot: at,
                ..
            } if *name == p.name => match (start, p.start) {
                (Some(x), Some(y)) => x.to_bits() == y.to_bits(),
                // no start time: one process only while this hub runs and has not seen it end
                (None, None) => at == boot && !procs.broken(name),
                _ => false,
            },
            _ => false,
        })
    }

    fn session(&self, key: &str) -> Option<bool> {
        self.aliases.iter().find_map(|a| match a {
            Alias::Session { id, shared } if id == key => Some(*shared),
            _ => None,
        })
    }

    fn newest_session(&self) -> Option<&str> {
        self.aliases.iter().rev().find_map(|a| match a {
            Alias::Session { id, .. } => Some(id.as_str()),
            _ => None,
        })
    }

    /// Whether every process this record has had is known to have ended.
    fn all_ended(&self, boot: &str, procs: &dyn Processes) -> bool {
        self.aliases.iter().all(|a| match a {
            Alias::Process {
                name,
                pid,
                start,
                boot: at,
            } => {
                (start.is_none() && at == boot && procs.broken(name))
                    || procs.ended(*pid, *start) == Some(true)
            }
            Alias::Session { .. } => true,
        })
    }
}

fn sql(e: impl std::fmt::Display) -> CoordError {
    CoordError::Sql(e.to_string())
}

/// The search for a name of an agent: one pass over the entities, and only the rows that hold the name come out of it.
const HOLDING: &str = "select n from entity where kind = 'session' and retired_tx is null and instr(data, ?1) > 0 \
     order by n desc";

/// The row numbers of the records whose `data` holds the JSON text of WORD, the newest first.
fn rows_holding(c: &Tx, word: &str) -> Result<Vec<i64>, CoordError> {
    let needle = serde_json::to_string(word).map_err(sql)?;
    let mut st = c.prepare(HOLDING).map_err(sql)?;
    st.query_map([&needle], |r| r.get(0))
        .map_err(sql)?
        .collect::<Result<_, _>>()
        .map_err(sql)
}

/// The outside records whose `data` holds the JSON text of WORD, the newest first.
fn holding(c: &Tx, word: &str) -> Result<Vec<(Ent, Data)>, CoordError> {
    let mut out = Vec::new();
    for n in rows_holding(c, word)? {
        if let Some(e) = entity::by_n(c, n).map_err(sql)?
            && let Ok(d) = serde_json::from_value::<Data>(e.data.clone())
            && d.outside
        {
            out.push((e, d));
        }
    }
    Ok(out)
}

fn load(c: &Tx, id: &str) -> Result<Option<(Ent, Data)>, CoordError> {
    Ok(entity::by_id(c, id).map_err(sql)?.and_then(|e| {
        let d = serde_json::from_value::<Data>(e.data.clone()).ok()?;
        (d.outside && e.retired_tx.is_none()).then_some((e, d))
    }))
}

fn store(tx: &mut WTx<'_>, n: i64, d: &Data) -> Result<(), CoordError> {
    let changes = Changes {
        data_patch: Some(serde_json::to_value(d).map_err(sql)?),
        ..Changes::default()
    };
    entity::update(tx, n, None, changes).map_err(sql)?;
    Ok(())
}

/// `LABEL N`, the next number of LABEL.
fn next_title(c: &Tx, label: &str) -> Result<String, CoordError> {
    let n: i64 = c
        .query_row(
            "select count(*) from entity where kind = 'session' and title glob ?1",
            [format!("{label} [0-9]*")],
            |r| r.get(0),
        )
        .map_err(sql)?;
    Ok(format!("{label} {}", n + 1))
}

/// The name of a main agent of KIND in a title: `Claude`.
fn kind_label(kind: &str) -> String {
    let mut chars = kind.chars();
    chars.next().map_or_else(String::new, |f| {
        f.to_uppercase().collect::<String>() + chars.as_str()
    })
}

fn create(tx: &mut WTx<'_>, label: &str, d: &Data) -> Result<String, CoordError> {
    let id = format!("session:a{}", &runstav::proof::nonce().map_err(sql)?[..12]);
    let home = match &d.project {
        Some(p) => entity::by_id(tx.sql(), p)
            .map_err(sql)?
            .map_or(Home::HUB, |e| Home::project(e.n)),
        None => Home::HUB,
    };
    let title = next_title(tx.sql(), label)?;
    let new = EntityNew {
        id: id.clone(),
        kind: "session".into(),
        home,
        title: Some(title),
        status: None,
        body: None,
        priority: None,
        assignee: None,
        data: serde_json::to_value(d).map_err(sql)?,
        origin: Origin::Recorded,
        source: None,
    };
    entity::create(tx, new).map_err(sql)?;
    Ok(id)
}

/// The session key `KIND:SESSION` of S.
fn session_key(s: &Seen) -> Option<String> {
    s.session
        .as_deref()
        .filter(|v| !v.is_empty())
        .map(|v| format!("{}:{v}", s.kind))
}

/// The record of the main agent of the process of S: the one that has the process, else the one a resume joins, else a
/// new one.
fn main_seen_as(
    tx: &mut WTx<'_>,
    s: &Seen,
    procs: &dyn Processes,
) -> Result<(String, Vec<String>), CoordError> {
    let key = session_key(s);
    let mine = holding(tx.sql(), &s.process.name)?
        .into_iter()
        .find(|(_, d)| d.parent.is_none() && d.has_process(&s.process, &s.boot, procs));
    let owners = match &key {
        Some(k) => holding(tx.sql(), k)?
            .into_iter()
            .filter(|(_, d)| d.session(k).is_some())
            .collect(),
        None => Vec::new(),
    };
    let process = Alias::Process {
        name: s.process.name.clone(),
        pid: s.process.pid,
        start: s.process.start,
        boot: s.boot.clone(),
    };
    if let Some((e, mut d)) = mine {
        if let Some(k) = &key {
            if owners.iter().any(|(o, _)| o.n != e.n) {
                // another agent's session (`/resume` in the program): the name stays with it, and never joins again
                share(tx, owners, k, Some(e.n))?;
            } else if let Some(shared) = d.session(k) {
                if s.main_mark {
                    d.aliases
                        .retain(|a| !matches!(a, Alias::Session { id, .. } if id == k));
                    d.aliases.push(Alias::Session {
                        id: k.clone(),
                        shared,
                    });
                }
            } else {
                d.aliases.push(Alias::Session {
                    id: k.clone(),
                    shared: false,
                });
            }
            if s.main_mark {
                d.conversation = s.session.clone();
            }
        }
        store(tx, e.n, &d)?;
        return Ok((e.id, Vec::new()));
    }
    // a new process: a resume of the newest session of an agent whose processes all ended goes on as that agent
    if let (Some(k), [(e, d)]) = (&key, owners.as_slice())
        && d.parent.is_none()
        && d.kind == s.kind
        && d.project.is_some()
        && d.project == s.project
        && d.session(k) == Some(false)
        && d.newest_session() == Some(k.as_str())
        && d.conversation == s.session
        && s.nested == Some(false)
        // a process with no start time proves nothing after it ended: its number may be another's now
        && !d.aliases.iter().any(|a| matches!(a, Alias::Process { start: None, .. }))
        && d.all_ended(&s.boot, procs)
    {
        let older = d
            .aliases
            .iter()
            .filter_map(|a| match a {
                Alias::Process { name, .. } => Some(name.clone()),
                _ => None,
            })
            .collect();
        let mut d = d.clone();
        d.aliases.push(process);
        store(tx, e.n, &d)?;
        return Ok((e.id.clone(), older));
    }
    let mut aliases = vec![process];
    let mut conversation = None;
    match &key {
        Some(k) if owners.is_empty() => {
            aliases.push(Alias::Session {
                id: k.clone(),
                shared: false,
            });
            if s.main_mark {
                conversation = s.session.clone();
            }
        }
        Some(k) => share(tx, owners, k, None)?,
        None => {}
    }
    let d = Data {
        kind: s.kind.clone(),
        outside: true,
        project: s.project.clone(),
        aliases,
        conversation,
        ..Data::default()
    };
    Ok((create(tx, &kind_label(&s.kind), &d)?, Vec::new()))
}

/// The session alias KEY of each record of OWNERS (but the one of N) is marked shared.
fn share(
    tx: &mut WTx<'_>,
    owners: Vec<(Ent, Data)>,
    key: &str,
    n: Option<i64>,
) -> Result<(), CoordError> {
    for (e, mut d) in owners {
        if Some(e.n) == n || d.session(key) != Some(false) {
            continue;
        }
        for a in &mut d.aliases {
            if let Alias::Session { id, shared } = a
                && id == key
            {
                *shared = true;
            }
        }
        store(tx, e.n, &d)?;
    }
    Ok(())
}

/// The record of the helper H of the main agent MAIN, when there is one.
fn helper_of(c: &Tx, main: &str, h: &Helper) -> Result<Option<String>, CoordError> {
    Ok(holding(c, &h.agent_id)?
        .into_iter()
        .find(|(_, d)| {
            d.parent.as_deref() == Some(main) && d.agent_id.as_deref() == Some(&h.agent_id)
        })
        .map(|(e, _)| e.id))
}

/// The record of the caller of S, made or joined in this transaction.
pub fn agent_seen_as(
    tx: &mut WTx<'_>,
    s: &Seen,
    procs: &dyn Processes,
) -> Result<Found, CoordError> {
    let (main, resumed_from) = main_seen_as(tx, s, procs)?;
    let Some(h) = &s.helper else {
        return Ok(Found {
            id: main.clone(),
            main,
            resumed_from,
        });
    };
    let id = match helper_of(tx.sql(), &main, h)? {
        Some(id) => id,
        None => {
            let d = Data {
                kind: s.kind.clone(),
                outside: true,
                project: s.project.clone(),
                parent: Some(main.clone()),
                agent_id: Some(h.agent_id.clone()),
                agent_type: h.agent_type.clone(),
                ..Data::default()
            };
            create(tx, h.agent_type.as_deref().unwrap_or(&s.kind), &d)?
        }
    };
    Ok(Found {
        id,
        main,
        resumed_from,
    })
}

/// Whether a call S of an agent whose record ids are MAIN and ID (its pointers) changes nothing: the records have every
/// name S gives. A read, so that a call of a known agent writes nothing.
pub fn settled(
    c: &Tx,
    main: &str,
    id: &str,
    s: &Seen,
    procs: &dyn Processes,
) -> Result<bool, CoordError> {
    let Some((_, d)) = load(c, main)? else {
        return Ok(false);
    };
    if !d.has_process(&s.process, &s.boot, procs) {
        return Ok(false);
    }
    if let Some(k) = session_key(s) {
        let named = d.session(&k).is_some()
            || holding(c, &k)?
                .iter()
                .any(|(_, o)| o.session(&k) == Some(true));
        if !named || (s.main_mark && d.conversation != s.session) {
            return Ok(false);
        }
    }
    let Some(h) = &s.helper else {
        return Ok(id == main);
    };
    Ok(load(c, id)?.is_some_and(|(_, d)| {
        d.parent.as_deref() == Some(main) && d.agent_id.as_deref() == Some(&h.agent_id)
    }))
}

/// The most characters of a name a person sees.
const NAME_MAX: usize = 80;

/// The record ID gets the name the agent said (`work op=hello`): a model's text, shown and never obeyed.
pub fn name_agent(tx: &mut WTx<'_>, id: &str, name: &str) -> Result<(), CoordError> {
    let name = runstav::text::coord_line(name, NAME_MAX);
    if name.is_empty() {
        return Ok(());
    }
    let Some((e, _)) = load(tx.sql(), id)? else {
        return Ok(());
    };
    let changes = Changes {
        title: Some(Some(name)),
        ..Changes::default()
    };
    entity::update(tx, e.n, None, changes).map_err(sql)?;
    Ok(())
}

/// The record that has the process NAME (a bridge identity), the newest; its row number.
pub fn record_of_process(c: &Tx, name: &str) -> Result<Option<i64>, CoordError> {
    Ok(holding(c, name)?
        .into_iter()
        .find(|(_, d)| {
            d.parent.is_none()
                && d.aliases
                    .iter()
                    .any(|a| matches!(a, Alias::Process { name: n, .. } if n == name))
        })
        .map(|(e, _)| e.n))
}

/// An agent as a person sees it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Listed {
    pub id: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    /// The process identities, the sessions (`session KIND:ID`, `shared` after it) and a helper's `agent_id`.
    pub aliases: Vec<String>,
}

/// The records of IDS, in their order; one that is no outside agent's record is left out.
pub fn listed(c: &Tx, ids: &[String]) -> Result<Vec<Listed>, CoordError> {
    let mut out = Vec::new();
    for id in ids {
        let Some((e, d)) = load(c, id)? else {
            continue;
        };
        let mut aliases: Vec<String> = d
            .aliases
            .iter()
            .map(|a| match a {
                Alias::Process { name, .. } => name.clone(),
                Alias::Session { id, shared: false } => format!("session {id}"),
                Alias::Session { id, shared: true } => format!("session {id} shared"),
            })
            .collect();
        aliases.extend(d.agent_id.iter().map(|a| format!("agent {a}")));
        out.push(Listed {
            id: e.id,
            name: e.title.unwrap_or_default(),
            parent: d.parent,
            aliases,
        });
    }
    Ok(out)
}

/// What is wrong with the records, one line each: an alias at two ids, an id with two live processes, a helper with two
/// ids. Empty is right.
pub fn check(c: &Tx, procs: &dyn Processes) -> Result<Vec<String>, CoordError> {
    let mut st = c
        .prepare("select n from entity where kind = 'session' and retired_tx is null")
        .map_err(sql)?;
    let ns: Vec<i64> = st
        .query_map([], |r| r.get(0))
        .map_err(sql)?
        .collect::<Result<_, _>>()
        .map_err(sql)?;
    let mut out = Vec::new();
    let mut aliases = std::collections::BTreeMap::<String, String>::new();
    let mut helpers = std::collections::BTreeMap::<(String, String), String>::new();
    for n in ns {
        let Some(e) = entity::by_n(c, n).map_err(sql)? else {
            continue;
        };
        let Ok(d) = serde_json::from_value::<Data>(e.data.clone()) else {
            continue;
        };
        if !d.outside {
            continue;
        }
        let mut live = 0;
        for a in &d.aliases {
            let key = match a {
                Alias::Process {
                    name, pid, start, ..
                } => {
                    live += usize::from(procs.ended(*pid, *start) != Some(true));
                    // with no start time a name is no one process: a later agent can have it again, rightly
                    if start.is_none() {
                        continue;
                    }
                    format!("{name} {start:?}")
                }
                Alias::Session { id, .. } => format!("session {id}"),
            };
            if let Some(other) = aliases.insert(key.clone(), e.id.clone()) {
                out.push(format!("{key} is at {other} and {}", e.id));
            }
        }
        if live > 1 {
            out.push(format!("{} has {live} live processes", e.id));
        }
        if let (Some(p), Some(a)) = (d.parent, d.agent_id)
            && let Some(other) = helpers.insert((p.clone(), a.clone()), e.id.clone())
        {
            out.push(format!("the helper {a} of {p} is {other} and {}", e.id));
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests;
