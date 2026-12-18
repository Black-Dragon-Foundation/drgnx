//! A job's phase times, as the hub shows them. The hub's own phases are a view of the job's phase history (`job_event`,
//! the store's one record of each change: [`super::store::JobEvent`]); nothing is kept for them. The runner's phases
//! come with the job's end ([`super::phase::End::phases`]). `jobs why`, `jobs history` and a check's `summary.txt` show
//! both as one list of rows ([`forseti::phase_row::PhaseRow`]).

use super::phase::{End, Phase};
use super::store::JobEvent;
use forseti::phase_row::PhaseRow;
use serde_json::Value;

/// The name of the phase P is in, when it is one that takes time before the end.
fn name_of(_p: &Phase) -> Option<&'static str> {
    None
}

/// The hub's rows of a job from its phase history, oldest first: one row for each run of steps that are in the same
/// phase (a wait whose reason changed is still one wait). The last row ends at the job's end, or at NOW when the job
/// has not ended.
pub fn rows(_events: &[JobEvent], _now: u64) -> Vec<PhaseRow> {
    vec![]
}

/// The runner's rows in a result (`result.json`'s `phases`): every row that reads, in order. A row that does not read is
/// dropped, and a result with no list (an older runner's) has none.
pub fn of_result(_result: &Value) -> Vec<PhaseRow> {
    vec![]
}

/// Every row of a job: the hub's, then the runner's from END.
pub fn all(_events: &[JobEvent], _end: Option<&End>, _now: u64) -> Vec<PhaseRow> {
    vec![]
}

/// The lines `jobs why` shows of a job: `phase` and the row's line, for every row of [`all`].
pub fn lines(_events: &[JobEvent], _end: Option<&End>, _now: u64) -> Vec<String> {
    vec![]
}

/// The row lines of job ID as a check's stage shows them, read on C by the store's writer: the history and the end are
/// the store's own.
pub(super) fn lines_in(_c: &urdr::Connection, _id: &str, _now: u64) -> Vec<String> {
    vec![]
}

#[cfg(test)]
mod tests;
