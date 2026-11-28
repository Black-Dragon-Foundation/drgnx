//! Lanes (work tracking §5.5; `docs/develop/coordination.md`, "Lanes"): one `lane` entity per builder's lane of a
//! plan, `lane:<12 hex>` (a hash of the plan and the lane's name), `status` its state and `data {plan, name, agent?,
//! branch, worktree, base, head?, uncommitted?, owns, current?, next_step?, last_run?, waits_for}`.  A lane's `owns`
//! defaults to what the plan's lane table says (`data.owns` of the plan's head, `stjorn::records`); the ref watcher
//! (`stjorn::refs`) keeps `head` and `uncommitted` current.  `starf::brief` makes the resume brief from it.
//!
//! The lane's state (`status`, `data.state`) is its lifecycle's ([`crate::lifecycle::lane`]): a put that names a
//! state, a current task or a reason moves it through that transition, and only the lane's agent, the user or the
//! hub may change a lane at all. A closed lane is never written again; the refresh skips it.

use serde::Deserialize;
use serde_json::{Map, Value, json};
use urdr::Connection;
use urdr::graph::entity::{self, Changes, Ent, EntityNew, Origin};
use urdr::graph::{Tx, WriteError};

use crate::lifecycle::Reason;
use crate::lifecycle::lane::{self, CloseWhy, Event, State};

/// The state a put asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum LaneState {
    Working,
    /// Needs `reason` (what it waits on) or `waits_for`.
    Waiting,
    /// Needs `reason`.
    Paused,
    Idle,
    /// Needs `reason`; final.
    Closed,
}

/// One lane, as the graph holds it.
#[derive(Clone, Debug, PartialEq)]
pub struct Lane {
    pub id: String,
    /// The plan's head entity.
    pub plan: String,
    pub name: String,
    pub agent: Option<String>,
    pub branch: String,
    pub worktree: String,
    pub base: String,
    pub head: Option<String>,
    pub uncommitted: Option<u32>,
    pub owns: Vec<String>,
    /// The task it works on now (its working state's).
    pub current: Option<String>,
    pub next_step: Option<String>,
    /// Its last run (a `run` entity).
    pub last_run: Option<String>,
    pub waits_for: Vec<String>,
    pub state: State,
}

/// What `lane_write` sets: PLAN and NAME name the lane; every other field left out stays as it is (a new lane needs
/// BRANCH, WORKTREE and BASE).
#[derive(Clone, Debug, Default, PartialEq, Deserialize, schemars::JsonSchema)]
pub struct LanePut {
    pub plan: String,
    pub name: String,
    pub agent: Option<String>,
    pub branch: Option<String>,
    pub worktree: Option<String>,
    pub base: Option<String>,
    pub owns: Option<Vec<String>>,
    pub current: Option<String>,
    pub next_step: Option<String>,
    pub last_run: Option<String>,
    pub waits_for: Option<Vec<String>>,
    pub state: Option<LaneState>,
    /// What a waiting lane waits on, why it is paused or why it closed.
    #[serde(default)]
    pub reason: Option<String>,
}

fn refused(t: impl Into<String>) -> WriteError {
    WriteError::Refused(t.into())
}

/// The lane NAME of PLAN's id.
pub fn lane_id(plan: &str, name: &str) -> String {
    use sha1::{Digest, Sha1};
    let hex: String = Sha1::digest(format!("{plan}\0{name}"))
        .iter()
        .take(6)
        .map(|b| format!("{b:02x}"))
        .collect();
    format!("lane:{hex}")
}

fn strings(v: &Value) -> Vec<String> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect()
}

impl Lane {
    /// The lane as the tools answer it: its fields, `state` its word and `reason` what it waits on, why it is paused
    /// or why it closed.
    pub fn to_json(&self) -> Value {
        let reason = match &self.state {
            State::Waiting { on } => Some(on.as_str().to_owned()),
            State::Paused { why } => Some(why.as_str().to_owned()),
            State::Closed { why } => Some(why.text()),
            _ => None,
        };
        json!({
            "id": self.id, "plan": self.plan, "name": self.name, "agent": self.agent, "branch": self.branch,
            "worktree": self.worktree, "base": self.base, "head": self.head, "uncommitted": self.uncommitted,
            "owns": self.owns, "current": self.current, "next_step": self.next_step, "last_run": self.last_run,
            "waits_for": self.waits_for, "state": self.state.word(), "reason": reason,
        })
    }
}

/// E as a lane; [`crate::lifecycle::Corrupt`] when its state cannot be read.
pub fn of(e: &Ent) -> Result<Lane, crate::lifecycle::Corrupt> {
    let d = &e.data;
    let s = |k: &str| d[k].as_str().unwrap_or("").to_owned();
    let o = |k: &str| d[k].as_str().map(str::to_owned);
    let state = lane::of(&e.id, e.status.as_deref().unwrap_or(""), d)?;
    Ok(Lane {
        id: e.id.clone(),
        plan: s("plan"),
        name: s("name"),
        agent: o("agent"),
        branch: s("branch"),
        worktree: s("worktree"),
        base: s("base"),
        head: o("head"),
        uncommitted: d["uncommitted"].as_u64().map(|n| n as u32),
        owns: strings(&d["owns"]),
        current: state.task().map(str::to_owned),
        next_step: o("next_step"),
        last_run: o("last_run"),
        waits_for: strings(&d["waits_for"]),
        state,
    })
}

/// The event a put P asks for, on a lane whose waits are WAITS (P's or the lane's); `None` when it names no state, no
/// current task and no reason.
fn event_of(p: &LanePut, waits: &[String]) -> Result<Option<Event>, WriteError> {
    let reason = || -> Result<Reason, WriteError> {
        match &p.reason {
            Some(r) => Ok(Reason::new(r)?),
            None if !waits.is_empty() => Ok(Reason::new(&waits.join(", "))?),
            None => Err(crate::lifecycle::Refused::NoReason.into()),
        }
    };
    Ok(match p.state {
        Some(LaneState::Working) => Some(Event::Work {
            task: p.current.clone(),
        }),
        Some(LaneState::Waiting) => Some(Event::Wait { on: reason()? }),
        Some(LaneState::Paused) => Some(Event::Pause { why: reason()? }),
        Some(LaneState::Idle) => Some(Event::Idle),
        Some(LaneState::Closed) => Some(Event::Close {
            why: CloseWhy::Abandoned(Reason::new(p.reason.as_deref().unwrap_or(""))?),
        }),
        None if p.current.is_some() => Some(Event::Work {
            task: p.current.clone(),
        }),
        None => None,
    })
}

/// A field's text: at most 500 bytes, no control character but a newline.
fn text(what: &str, v: &str) -> Result<(), WriteError> {
    if v.is_empty() || v.len() > 500 || v.chars().any(|c| c.is_control() && c != '\n') {
        return Err(refused(format!(
            "a lane's {what} is 1 to 500 bytes of text, not {v:?}"
        )));
    }
    Ok(())
}

/// What the plan's lane table says lane NAME of PLAN owns.
fn owns_of_plan(conn: &Connection, plan: &str, name: &str) -> Result<Vec<String>, WriteError> {
    Ok(entity::by_id(conn, plan)?
        .map(|p| strings(&p.data["owns"][name]))
        .unwrap_or_default())
}

/// Make or change lane P; its id.  A new lane needs its branch, worktree and base, and its plan in the graph.
pub fn put(tx: &mut Tx<'_>, p: LanePut) -> Result<String, WriteError> {
    text("plan", &p.plan)?;
    text("name", &p.name)?;
    for (what, v) in [
        ("agent", &p.agent),
        ("branch", &p.branch),
        ("worktree", &p.worktree),
        ("base", &p.base),
        ("current task", &p.current),
        ("next step", &p.next_step),
        ("last run", &p.last_run),
    ] {
        if let Some(v) = v {
            text(what, v)?;
        }
    }
    let id = lane_id(&p.plan, &p.name);
    let mut d = Map::new();
    let mut set = |k: &str, v: Option<Value>| {
        if let Some(v) = v {
            d.insert(k.into(), v);
        }
    };
    set("agent", p.agent.clone().map(Value::from));
    set("branch", p.branch.clone().map(Value::from));
    set("worktree", p.worktree.clone().map(Value::from));
    set("base", p.base.clone().map(Value::from));
    set("owns", p.owns.clone().map(|o| json!(o)));
    set("next_step", p.next_step.clone().map(Value::from));
    set("last_run", p.last_run.clone().map(Value::from));
    set("waits_for", p.waits_for.clone().map(|w| json!(w)));
    let caller = crate::lifecycle::caller_of(tx);
    // naming another agent as the lane's is the user's (or the hub's)
    if let Some(a) = &p.agent
        && *a != caller.actor
    {
        lane::owner(None, &caller)?;
    }
    match entity::by_id(tx.sql(), &id)? {
        Some(e) => {
            if e.retired_tx.is_some() {
                entity::unretire(tx, e.n)?;
            }
            let l = of(&e).map_err(crate::lifecycle::Refused::Corrupt)?;
            lane::owner(l.agent.as_deref(), &caller)?;
            if let State::Closed { why } = &l.state {
                return Err(refused(format!(
                    "lane {} of {} is closed ({}): name a new lane",
                    p.name,
                    p.plan,
                    why.text()
                )));
            }
            if !d.is_empty() {
                entity::update(
                    tx,
                    e.n,
                    None,
                    Changes {
                        data_patch: Some(Value::Object(d)),
                        ..Changes::default()
                    },
                )?;
            }
            let waits = p.waits_for.clone().unwrap_or(l.waits_for);
            if let Some(ev) = event_of(&p, &waits)? {
                lane::transition(tx, &id, ev, &caller)?;
            }
        }
        None => {
            let waits = p.waits_for.clone().unwrap_or_default();
            let state = lane::first(event_of(&p, &waits)?.unwrap_or(Event::Work {
                task: p.current.clone(),
            }))?;
            d.insert("state".into(), lane::patch(&state)["state"].clone());
            let (Some(_), Some(_), Some(_)) = (&p.branch, &p.worktree, &p.base) else {
                return Err(refused(format!(
                    "a new lane ({} of {}) needs its branch, worktree and base",
                    p.name, p.plan
                )));
            };
            let plan = entity::by_id(tx.sql(), &p.plan)?
                .filter(|e| e.kind == "plan" && e.retired_tx.is_none())
                .ok_or_else(|| refused(format!("no plan {}", p.plan)))?;
            if !d.contains_key("owns") {
                d.insert(
                    "owns".into(),
                    json!(owns_of_plan(tx.sql(), &p.plan, &p.name)?),
                );
            }
            d.entry("waits_for").or_insert_with(|| json!([]));
            d.insert("plan".into(), json!(p.plan));
            d.insert("name".into(), json!(p.name));
            entity::create(
                tx,
                EntityNew {
                    id: id.clone(),
                    kind: "lane".into(),
                    project: plan.project,
                    title: Some(format!(
                        "lane {} of {}",
                        p.name,
                        plan.title.as_deref().unwrap_or(&p.plan)
                    )),
                    status: Some(state.word().into()),
                    body: None,
                    priority: None,
                    assignee: None,
                    data: Value::Object(d),
                    origin: Origin::Recorded,
                    source: None,
                },
            )?;
        }
    }
    Ok(id)
}

/// The live lanes (of PLAN, when named), by plan and name.
pub fn list(conn: &Connection, plan: Option<&str>) -> Result<Vec<Lane>, urdr::SqliteError> {
    let mut st = conn.prepare(
        "select id from entity where kind = 'lane' and retired_tx is null \
         and (?1 is null or json_extract(data, '$.plan') = ?1) order by n",
    )?;
    let ids: Vec<String> = st
        .query_map([plan], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    let mut out = Vec::new();
    for id in ids {
        if let Some(e) = entity::by_id(conn, &id)? {
            match of(&e) {
                Ok(l) => out.push(l),
                Err(c) => tracing::warn!("{}", crate::lifecycle::Refused::Corrupt(c)),
            }
        }
    }
    out.sort_by(|a, b| (&a.plan, &a.name).cmp(&(&b.plan, &b.name)));
    Ok(out)
}

/// The live lane ID (`None` too when its state cannot be read: logged).
pub fn get(conn: &Connection, id: &str) -> Result<Option<Lane>, urdr::SqliteError> {
    let Some(e) = entity::by_id(conn, id)?.filter(|e| e.kind == "lane" && e.retired_tx.is_none())
    else {
        return Ok(None);
    };
    Ok(of(&e)
        .map_err(|c| tracing::warn!("{}", crate::lifecycle::Refused::Corrupt(c)))
        .ok())
}

/// The lanes the ref watcher refreshes: the live ones that are not closed, as (id, worktree, branch).
pub fn open(conn: &Connection) -> Result<Vec<(String, String, String)>, urdr::SqliteError> {
    let mut st = conn.prepare(
        "select id, coalesce(json_extract(data, '$.worktree'), ''), coalesce(json_extract(data, '$.branch'), '') \
         from entity where kind = 'lane' and retired_tx is null and coalesce(status, '') <> 'closed' order by n",
    )?;
    st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect()
}

/// Lane ID's worktree is gone (the ref watcher's, the hub's caller): the lane closes (`WorktreeGone`).
pub fn worktree_gone(tx: &mut Tx<'_>, id: &str) -> Result<(), WriteError> {
    let caller = crate::lifecycle::caller_of(tx);
    lane::transition(
        tx,
        id,
        Event::Close {
            why: CloseWhy::WorktreeGone,
        },
        &caller,
    )?;
    Ok(())
}

/// Lane ID's branch is at HEAD with UNCOMMITTED changed files in its worktree (the ref watcher's); true when that
/// changed anything. A closed lane is left as it is.
pub fn refresh(
    tx: &mut Tx<'_>,
    id: &str,
    head: Option<&str>,
    uncommitted: Option<u32>,
) -> Result<bool, WriteError> {
    let Some(e) =
        entity::by_id(tx.sql(), id)?.filter(|e| e.kind == "lane" && e.retired_tx.is_none())
    else {
        return Ok(false);
    };
    let l = of(&e).map_err(crate::lifecycle::Refused::Corrupt)?;
    if matches!(l.state, State::Closed { .. })
        || (l.head.as_deref() == head && l.uncommitted == uncommitted)
    {
        return Ok(false);
    }
    entity::update(
        tx,
        e.n,
        None,
        Changes {
            data_patch: Some(json!({"head": head, "uncommitted": uncommitted})),
            ..Changes::default()
        },
    )?;
    Ok(true)
}
