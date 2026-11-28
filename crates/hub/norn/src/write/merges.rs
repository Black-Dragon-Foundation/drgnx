//! The merge queue (work tracking §5.3; `docs/develop/coordination.md`, "The merge queue"): one `merge` entity per
//! branch the manager means to land, `merge:<12 hex>`, no project, `status` its state and `data {branch, head, target,
//! tasks, gate_run?, position, waits_for, sha?, at?, reason?}`.  The manager still runs the merge; the queue records
//! the order and the readiness:
//! - `queued → gating → ready → landed | refused`;
//! - `ready` needs a green `run` (`data.verdict = "pass"`) on the merge's current head (`data.commit`);
//! - a new head sends a `gating` or `ready` merge back to `queued` (its gate ran on another tree);
//! - `landed` is the ref watcher's (`stjorn::refs`): the head is in the target.  It clears the waits on the tasks it
//!   carries ([`crate::tracker::notices::wait_cleared`]); a task's status never changes by it.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use urdr::Connection;
use urdr::graph::entity::{self, Changes, Ent, EntityNew, Origin};
use urdr::graph::{Tx, WriteError};

use crate::scope::Caller;

/// A merge's state.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "lowercase")]
pub enum MergeState {
    Queued,
    Gating,
    Ready,
    Landed { sha: String, at: u64 },
    Refused { reason: String },
}

impl MergeState {
    /// The state's word (the entity's `status`).
    pub fn word(&self) -> &'static str {
        match self {
            MergeState::Queued => "queued",
            MergeState::Gating => "gating",
            MergeState::Ready => "ready",
            MergeState::Landed { .. } => "landed",
            MergeState::Refused { .. } => "refused",
        }
    }

    /// Whether the merge is still in the queue (not landed, not refused).
    pub fn open(&self) -> bool {
        matches!(
            self,
            MergeState::Queued | MergeState::Gating | MergeState::Ready
        )
    }
}

/// One merge, as the queue lists it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Merge {
    pub id: String,
    pub branch: String,
    pub head: String,
    pub target: String,
    /// The tasks the merge carries (their ids).
    pub tasks: Vec<String>,
    /// The run that cleared it for `ready`.
    pub gate_run: Option<String>,
    pub position: u32,
    /// Other merges that land first (their ids).
    pub waits_for: Vec<String>,
    pub state: MergeState,
}

/// What `queue add` takes.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct NewMerge {
    pub branch: String,
    pub head: String,
    pub target: String,
    pub tasks: Vec<String>,
    pub waits_for: Vec<String>,
}

fn refused(t: impl Into<String>) -> WriteError {
    WriteError::Refused(t.into())
}

/// The merge's id: a hash of its branch and target (one merge per branch into a target at a time).
pub fn merge_id(branch: &str, target: &str) -> String {
    use sha1::{Digest, Sha1};
    let hex: String = Sha1::digest(format!("{branch}\0{target}"))
        .iter()
        .take(6)
        .map(|b| format!("{b:02x}"))
        .collect();
    format!("merge:{hex}")
}

/// E as a merge.
pub fn of(e: &Ent) -> Merge {
    let d = &e.data;
    let list = |k: &str| -> Vec<String> {
        d[k].as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect()
    };
    let s = |k: &str| d[k].as_str().unwrap_or("").to_owned();
    let state = match e.status.as_deref().unwrap_or("queued") {
        "gating" => MergeState::Gating,
        "ready" => MergeState::Ready,
        "landed" => MergeState::Landed {
            sha: s("sha"),
            at: d["at"].as_u64().unwrap_or(0),
        },
        "refused" => MergeState::Refused {
            reason: s("reason"),
        },
        _ => MergeState::Queued,
    };
    Merge {
        id: e.id.clone(),
        branch: s("branch"),
        head: s("head"),
        target: s("target"),
        tasks: list("tasks"),
        gate_run: d["gate_run"].as_str().map(str::to_owned),
        position: d["position"].as_u64().unwrap_or(0) as u32,
        waits_for: list("waits_for"),
        state,
    }
}

/// The live merge ID.
fn live(tx: &Tx<'_>, id: &str) -> Result<Ent, WriteError> {
    entity::by_id(tx.sql(), id)?
        .filter(|e| e.kind == "merge" && e.retired_tx.is_none())
        .ok_or_else(|| refused(format!("no merge {id}")))
}

/// A word of at most 200 bytes with no control character (a branch, a sha, an id).
fn word(what: &str, v: &str) -> Result<(), WriteError> {
    if v.is_empty() || v.len() > 200 || v.chars().any(char::is_control) {
        return Err(refused(format!(
            "a merge's {what} is a name of 1 to 200 bytes, not {v:?}"
        )));
    }
    Ok(())
}

/// The open merges' ids in position order.
fn open_ids(conn: &Connection) -> Result<Vec<String>, urdr::SqliteError> {
    Ok(list(conn)?
        .into_iter()
        .filter(|m| m.state.open())
        .map(|m| m.id)
        .collect())
}

fn patch(tx: &mut Tx<'_>, e: &Ent, status: Option<&str>, data: Value) -> Result<(), WriteError> {
    entity::update(
        tx,
        e.n,
        None,
        Changes {
            status: status.map(|s| Some(s.to_owned())),
            data_patch: Some(data),
            ..Changes::default()
        },
    )?;
    Ok(())
}

/// The open merges numbered 1.. in the order IDS gives.
fn renumber(tx: &mut Tx<'_>, ids: &[String]) -> Result<(), WriteError> {
    for (i, id) in ids.iter().enumerate() {
        let e = live(tx, id)?;
        let p = i as u64 + 1;
        if e.data["position"].as_u64() != Some(p) {
            patch(tx, &e, None, json!({"position": p}))?;
        }
    }
    Ok(())
}

/// A merge added to the queue's end (a merge of the same branch into the same target already open is refused; a
/// landed or refused one is queued again).  Its id.
pub fn add(tx: &mut Tx<'_>, _caller: &Caller, m: NewMerge) -> Result<String, WriteError> {
    word("branch", &m.branch)?;
    word("head", &m.head)?;
    word("target", &m.target)?;
    for t in m.tasks.iter().chain(&m.waits_for) {
        word("task or wait", t)?;
    }
    let id = merge_id(&m.branch, &m.target);
    let open = open_ids(tx.sql())?;
    let data = json!({
        "branch": m.branch, "head": m.head, "target": m.target, "tasks": m.tasks,
        "waits_for": m.waits_for, "position": open.len() + 1,
        "gate_run": null, "sha": null, "at": null, "reason": null,
    });
    match entity::by_id(tx.sql(), &id)? {
        Some(e) if e.retired_tx.is_none() && of(&e).state.open() => {
            return Err(refused(format!(
                "{} into {} is in the queue already ({id})",
                m.branch, m.target
            )));
        }
        Some(e) => {
            if e.retired_tx.is_some() {
                entity::unretire(tx, e.n)?;
            }
            patch(tx, &e, Some("queued"), data)?;
        }
        None => {
            entity::create(
                tx,
                EntityNew {
                    id: id.clone(),
                    kind: "merge".into(),
                    project: None,
                    title: Some(format!("{} into {}", m.branch, m.target)),
                    status: Some("queued".into()),
                    body: None,
                    priority: None,
                    assignee: None,
                    data,
                    origin: Origin::Recorded,
                    source: None,
                },
            )?;
        }
    }
    Ok(id)
}

/// The queue: every merge, open ones first in position order, then the landed and refused ones, latest first.
pub fn list(conn: &Connection) -> Result<Vec<Merge>, urdr::SqliteError> {
    let mut st = conn.prepare(
        "select id from entity where kind = 'merge' and retired_tx is null order by updated_tx desc",
    )?;
    let ids: Vec<String> = st.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?;
    let mut all = Vec::with_capacity(ids.len());
    for id in ids {
        if let Some(e) = entity::by_id(conn, &id)? {
            all.push(of(&e));
        }
    }
    let (mut open, closed): (Vec<Merge>, Vec<Merge>) =
        all.into_iter().partition(|m| m.state.open());
    open.sort_by_key(|m| m.position);
    open.extend(closed);
    Ok(open)
}

/// The branch of merge ID moved to HEAD: a `gating` or `ready` merge goes back to `queued` (its gate ran on another
/// tree).  The same head changes nothing; a closed merge is left as it is.
pub fn set_head(tx: &mut Tx<'_>, id: &str, head: &str) -> Result<(), WriteError> {
    word("head", head)?;
    let e = live(tx, id)?;
    let m = of(&e);
    if m.head == head || !m.state.open() {
        return Ok(());
    }
    patch(
        tx,
        &e,
        Some("queued"),
        json!({"head": head, "gate_run": null}),
    )
}

/// Merge ID is gating: its gate runs on the current head.
pub fn gating(tx: &mut Tx<'_>, id: &str) -> Result<(), WriteError> {
    let e = live(tx, id)?;
    if !of(&e).state.open() {
        return Err(refused(format!("{id} is not in the queue")));
    }
    patch(tx, &e, Some("gating"), json!({}))
}

/// Merge ID is ready, cleared by RUN: refused unless RUN is a green run on the merge's current head.
pub fn ready(tx: &mut Tx<'_>, id: &str, run: &str) -> Result<(), WriteError> {
    let e = live(tx, id)?;
    let m = of(&e);
    if !m.state.open() {
        return Err(refused(format!("{id} is not in the queue")));
    }
    let r = entity::by_id(tx.sql(), run)?.filter(|r| r.kind == "run" && r.retired_tx.is_none());
    let green = r.as_ref().is_some_and(|r| {
        r.data["verdict"].as_str() == Some("pass")
            && r.data["commit"].as_str() == Some(m.head.as_str())
    });
    if !green {
        return Err(refused(format!(
            "{id} is ready only with a green run on its head {}; {run} is not one",
            m.head
        )));
    }
    patch(tx, &e, Some("ready"), json!({"gate_run": run}))
}

/// Merge ID moves to POSITION (1 is next; the others make room).
pub fn order(tx: &mut Tx<'_>, id: &str, position: u32) -> Result<(), WriteError> {
    let e = live(tx, id)?;
    if !of(&e).state.open() {
        return Err(refused(format!("{id} is not in the queue")));
    }
    let mut ids = open_ids(tx.sql())?;
    ids.retain(|i| i != id);
    let at = (position.max(1) as usize - 1).min(ids.len());
    ids.insert(at, id.to_owned());
    renumber(tx, &ids)
}

/// Merge ID is refused for REASON: it leaves the queue, and the others close up.
pub fn refuse(tx: &mut Tx<'_>, id: &str, reason: &str) -> Result<(), WriteError> {
    let e = live(tx, id)?;
    if !of(&e).state.open() {
        return Err(refused(format!("{id} is not in the queue")));
    }
    patch(tx, &e, Some("refused"), json!({"reason": reason}))?;
    renumber(tx, &open_ids(tx.sql())?)
}

/// Merge ID landed in its target at SHA (the ref watcher's): it leaves the queue, and each wait for a task it carries
/// to land that is now clear tells the manager and the waiting task's assignee
/// ([`crate::tracker::notices::wait_cleared`]).  A task's status never changes by it.
pub fn land(tx: &mut Tx<'_>, id: &str, sha: &str, at: u64) -> Result<(), WriteError> {
    let e = live(tx, id)?;
    let m = of(&e);
    if !m.state.open() {
        return Ok(());
    }
    patch(tx, &e, Some("landed"), json!({"sha": sha, "at": at}))?;
    renumber(tx, &open_ids(tx.sql())?)?;
    let hub = Caller {
        class: urdr::graph::Class::System,
        actor: "hub".into(),
        ..Caller::user()
    };
    let cleared = crate::tracker::notices::Cleared::Landed {
        target: m.target.clone(),
        sha: sha.to_owned(),
    };
    for task in &m.tasks {
        let Some(b) = entity::by_id(tx.sql(), task)? else {
            continue;
        };
        let deps: Vec<i64> = {
            let mut st = tx.sql().prepare(
                "select dst from link where src = ?1 and kind = 'blocks' and tx_to = ?2 \
                 and json_extract(data, '$.wait') = 'landed' order by dst",
            )?;
            st.query_map((b.n, urdr::graph::schema::SENTINEL), |r| r.get(0))?
                .collect::<Result<_, _>>()?
        };
        for d in deps {
            if crate::tracker::is_ready(tx.sql(), d, tx.at())? {
                crate::tracker::notices::wait_cleared(tx, &hub, b.n, d, &cleared)?;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests;
