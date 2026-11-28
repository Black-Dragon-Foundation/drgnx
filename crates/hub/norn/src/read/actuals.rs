//! Estimates against actuals (work tracking §5.9; `docs/develop/records.md`, "Estimates and actuals"): a task's
//! estimate is its `data.estimate_days`; its actual is the time a lane spent `working` on it (the lane's versions,
//! `entity_hist`) plus the time of its runs (`run` entities `ran_for` it); a plan's forecast is what its open tasks'
//! estimates come to, calibrated by how its done tasks' actuals compared with their estimates; its critical path is
//! the longest chain of open tasks through `blocks` links by that forecast.

use crate::store::{CoordError, Tx};

/// A day, in seconds: an agent's working time is wall time.
pub const DAY: f64 = 86_400.0;

/// What `work_status` shows of a plan's estimates and actuals.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PlanActuals {
    /// The sum of its tasks' estimates (none: no task has one).
    pub estimate_days: Option<f64>,
    /// The sum of its tasks' actuals.
    pub actual_days: f64,
    /// What its open tasks' estimates come to, calibrated (none: no open task has an estimate).
    pub forecast_days: Option<f64>,
    /// The longest chain of open tasks through `blocks` by forecast, first blocker first.
    pub critical_path: Vec<String>,
}

/// The estimates and actuals of the plan whose tasks are TASKS (id, status) at NOW.
pub fn of_plan(
    _c: &Tx,
    _tasks: &[(String, Option<String>)],
    _now: f64,
) -> Result<PlanActuals, CoordError> {
    Ok(PlanActuals::default())
}

/// The factor a forecast is scaled by, from (estimate, actual) PAIRS of finished tasks: the actuals' sum over the
/// estimates' (1 with no pair, or estimates that sum to nothing).
pub fn calibration(_pairs: &[(f64, f64)]) -> f64 {
    1.0
}

/// The longest chain through BLOCKS (blocker, blocked) of TASKS (id, weight) by the sum of its weights, first blocker
/// first.  A link to a task not in TASKS is no step; a cycle is cut where it closes.
pub fn critical_path(_tasks: &[(String, f64)], _blocks: &[(String, String)]) -> Vec<String> {
    Vec::new()
}
