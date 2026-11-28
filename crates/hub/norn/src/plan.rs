//! A plan's one writer ([`write`]): its creation and its title.  A plan has no lifecycle of its own (its progress is
//! its tasks', it holds no lease, waits on nothing and has no bound, so a restart has nothing to finish), so it has
//! no state enum: only this writer.  If a plan ever gets a status of its own, it gets the full set (a state enum, its
//! exits and a property test).

use serde_json::Value;
use urdr::Connection;
use urdr::graph::entity::{Ent, Origin};
use urdr::graph::{Tx, WriteError};

use crate::scope::Caller;

/// A plan to make ([`PlanOp::Create`]).
#[derive(Clone, Debug, PartialEq)]
pub struct PlanNew {
    /// Its id; none: a new one in its project (`tracker::new_id`).
    pub id: Option<String>,
    pub project: Option<i64>,
    pub title: Option<String>,
    pub body: Option<String>,
    /// Its `data` (a JSON object).
    pub data: Value,
    /// `recorded` for a plan of the graph, `imported` for a record file's head.
    pub origin: Origin,
    /// `entity.source` (a record file's).
    pub source: Option<String>,
}

/// What [`write`] does to a plan.
#[derive(Clone, Debug, PartialEq)]
pub enum PlanOp {
    Create(PlanNew),
    /// PLAN's title is TITLE now; refused while its file is only imported (`tracker::ops::piece_writable`).
    Title {
        plan: Ent,
        title: String,
    },
}

/// OP by CALLER, in TX: the plan as it is after it.
pub fn write(_tx: &mut Tx<'_>, _op: PlanOp, _caller: &Caller) -> Result<Ent, WriteError> {
    Err(WriteError::Refused("plan::write is not written yet".into()))
}

/// The plan the file at PATH is: its head (kind `plan`, `data.records.file` PATH, live), the one answer to "which
/// entity is this plan file" (a job's plan, its budget's spec).  None while the file is not imported.
pub fn by_file(_conn: &Connection, _path: &str) -> Result<Option<Ent>, WriteError> {
    Ok(None)
}
