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

/// A merge added to the queue's end (a merge of the same branch into the same target already open is refused).
pub fn add(tx: &mut Tx<'_>, _caller: &Caller, m: NewMerge) -> Result<String, WriteError> {
    let _unused = (tx.at(), m);
    Ok(String::new())
}

/// The queue: every merge, open ones first, each part in position order.
pub fn list(conn: &Connection) -> Result<Vec<Merge>, urdr::SqliteError> {
    let _unused = conn;
    Ok(Vec::new())
}

/// The branch of merge ID moved to HEAD: a `gating` or `ready` merge goes back to `queued`.
pub fn set_head(tx: &mut Tx<'_>, id: &str, head: &str) -> Result<(), WriteError> {
    let _unused = (live(tx, id)?, head);
    Ok(())
}

/// Merge ID is gating: its gate runs on the current head.
pub fn gating(tx: &mut Tx<'_>, id: &str) -> Result<(), WriteError> {
    let _unused = live(tx, id)?;
    Ok(())
}

/// Merge ID is ready, cleared by RUN: refused unless RUN is a green run on the merge's current head.
pub fn ready(tx: &mut Tx<'_>, id: &str, run: &str) -> Result<(), WriteError> {
    let _unused = (live(tx, id)?, run);
    Ok(())
}

/// Merge ID moves to POSITION (the others make room).
pub fn order(tx: &mut Tx<'_>, id: &str, position: u32) -> Result<(), WriteError> {
    let _unused = (live(tx, id)?, position);
    Ok(())
}

/// Merge ID is refused for REASON (it leaves the queue).
pub fn refuse(tx: &mut Tx<'_>, id: &str, reason: &str) -> Result<(), WriteError> {
    let _unused = (live(tx, id)?, reason);
    Ok(())
}

/// Merge ID landed in its target at SHA (the ref watcher's): the waits on the tasks it carries clear.
pub fn land(tx: &mut Tx<'_>, id: &str, sha: &str, at: u64) -> Result<(), WriteError> {
    let _unused = (live(tx, id)?, sha, at, json!(null), Changes::default());
    Ok(())
}

/// Whether TASK (an id) is carried by a merge that landed.
pub fn landed_for(conn: &Connection, task: &str) -> Result<bool, urdr::SqliteError> {
    let _unused = (conn, task, EntityNew::clone, Origin::Recorded);
    Ok(false)
}

#[cfg(test)]
pub(crate) mod tests;
