//! Lanes (work tracking §5.5; `docs/develop/coordination.md`, "Lanes"): one `lane` entity per builder's lane of a
//! plan, `lane:<12 hex>` (a hash of the plan and the lane's name), `status` its state and `data {plan, name, agent?,
//! branch, worktree, base, head?, uncommitted?, owns, current?, next_step?, last_run?, waits_for}`.  A lane's `owns`
//! defaults to what the plan's lane table says (`data.owns` of the plan's head, `stjorn::records`); the ref watcher
//! (`stjorn::refs`) keeps `head` and `uncommitted` current.  `starf::brief` makes the resume brief from it.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use urdr::Connection;
use urdr::graph::entity::{self, Changes, Ent, EntityNew, Origin};
use urdr::graph::{Tx, WriteError};

/// What a lane is doing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum LaneState {
    Working,
    Waiting,
    Paused,
    Idle,
}

impl LaneState {
    pub fn word(self) -> &'static str {
        match self {
            LaneState::Working => "working",
            LaneState::Waiting => "waiting",
            LaneState::Paused => "paused",
            LaneState::Idle => "idle",
        }
    }

    fn of(w: &str) -> LaneState {
        match w {
            "working" => LaneState::Working,
            "waiting" => LaneState::Waiting,
            "paused" => LaneState::Paused,
            _ => LaneState::Idle,
        }
    }
}

/// One lane, as the graph holds it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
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
    /// The task it works on now.
    pub current: Option<String>,
    pub next_step: Option<String>,
    /// Its last run (a `run` entity).
    pub last_run: Option<String>,
    pub waits_for: Vec<String>,
    pub state: LaneState,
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

/// E as a lane.
pub fn of(e: &Ent) -> Lane {
    let d = &e.data;
    let s = |k: &str| d[k].as_str().unwrap_or("").to_owned();
    let o = |k: &str| d[k].as_str().map(str::to_owned);
    Lane {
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
        current: o("current"),
        next_step: o("next_step"),
        last_run: o("last_run"),
        waits_for: strings(&d["waits_for"]),
        state: LaneState::of(e.status.as_deref().unwrap_or("idle")),
    }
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
    set("agent", p.agent.map(Value::from));
    set("branch", p.branch.clone().map(Value::from));
    set("worktree", p.worktree.clone().map(Value::from));
    set("base", p.base.clone().map(Value::from));
    set("owns", p.owns.map(|o| json!(o)));
    set("current", p.current.map(Value::from));
    set("next_step", p.next_step.map(Value::from));
    set("last_run", p.last_run.map(Value::from));
    set("waits_for", p.waits_for.map(|w| json!(w)));
    let status = p.state.map(|s| s.word().to_owned());
    match entity::by_id(tx.sql(), &id)? {
        Some(e) => {
            if e.retired_tx.is_some() {
                entity::unretire(tx, e.n)?;
            }
            entity::update(
                tx,
                e.n,
                None,
                Changes {
                    status: status.map(Some),
                    data_patch: Some(Value::Object(d)),
                    ..Changes::default()
                },
            )?;
        }
        None => {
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
                    status: Some(status.unwrap_or_else(|| "working".into())),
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
            out.push(of(&e));
        }
    }
    out.sort_by(|a, b| (&a.plan, &a.name).cmp(&(&b.plan, &b.name)));
    Ok(out)
}

/// The live lane ID.
pub fn get(conn: &Connection, id: &str) -> Result<Option<Lane>, urdr::SqliteError> {
    Ok(entity::by_id(conn, id)?
        .filter(|e| e.kind == "lane" && e.retired_tx.is_none())
        .map(|e| of(&e)))
}

/// Lane ID's branch is at HEAD with UNCOMMITTED changed files in its worktree (the ref watcher's); true when that
/// changed anything.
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
    let l = of(&e);
    if l.head.as_deref() == head && l.uncommitted == uncommitted {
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
