//! A job's phase times, as the hub shows them. The hub's own phases are a view of the job's phase history (`job_event`,
//! the store's one record of each change: [`super::store::JobEvent`]); nothing is kept for them. The runner's phases
//! come with the job's end ([`super::phase::End::phases`]). `jobs why`, `jobs history` and a check's `summary.txt` show
//! both as one list of rows ([`forseti::phase_row::PhaseRow`]).

use super::phase::{End, Held, Phase};
use super::store::JobEvent;
use forseti::phase_row::{PhaseRow, name};
use serde_json::Value;

/// The name of the phase P is in, when it is one that takes time before the end.
fn name_of(p: &Phase) -> Option<&'static str> {
    Some(match p {
        Phase::Held(Held::Inputs { .. }) => name::HELD_INPUTS,
        Phase::Held(_) => name::HELD,
        Phase::Ready { .. } => name::QUEUED,
        Phase::Starting { .. } | Phase::Offered { .. } => name::STARTING,
        Phase::Running { .. } | Phase::Detached { .. } | Phase::Frozen { .. } => name::RUNNING,
        Phase::Stopping { .. } => name::STOPPING,
        Phase::Ended(_) => return None,
    })
}

/// The hub's rows of a job from its phase history, oldest first: one row for each run of steps that are in the same
/// phase (a wait whose reason changed is still one wait). The last row ends at the job's end, or at NOW when the job
/// has not ended.
pub fn rows(events: &[JobEvent], now: u64) -> Vec<PhaseRow> {
    let mut out: Vec<PhaseRow> = vec![];
    // the open row: its name and its start
    let mut open: Option<(&'static str, u64)> = None;
    let close = |out: &mut Vec<PhaseRow>, row: Option<(&'static str, u64)>, at: u64| {
        if let Some((n, start)) = row {
            out.push(PhaseRow {
                phase: n.into(),
                start,
                secs: at.saturating_sub(start) as f64,
            });
        }
    };
    for e in events {
        let next = name_of(&e.phase);
        match (open, next) {
            (Some((n, _)), Some(m)) if n == m => {}
            _ => {
                close(&mut out, open.take(), e.at);
                open = next.map(|n| (n, e.at));
            }
        }
    }
    close(&mut out, open, now);
    out
}

/// The runner's rows in a result (`result.json`'s `phases`): every row that reads, in order. A row that does not read is
/// dropped, and a result with no list (an older runner's) has none.
pub fn of_result(result: &Value) -> Vec<PhaseRow> {
    result
        .get("phases")
        .and_then(Value::as_array)
        .map(|rows| {
            rows.iter()
                .filter_map(|r| serde_json::from_value(r.clone()).ok())
                .collect()
        })
        .unwrap_or_default()
}

/// Every row of a job: the hub's, then the runner's from END.
pub fn all(events: &[JobEvent], end: Option<&End>, now: u64) -> Vec<PhaseRow> {
    let mut out = rows(events, now);
    out.extend(end.into_iter().flat_map(|e| e.phases.iter().cloned()));
    out
}

/// The lines `jobs why` shows of a job: `phase` and the row's line, for every row of [`all`].
pub fn lines(events: &[JobEvent], end: Option<&End>, now: u64) -> Vec<String> {
    all(events, end, now)
        .iter()
        .map(|r| format!("phase {}", r.line()))
        .collect()
}

/// The row lines of job ID as a check's stage shows them (`NAME start=EPOCH secs=S.S`), read on C by the store's writer:
/// the history and the end are the store's own.
pub(super) fn lines_in(c: &urdr::Connection, id: &str, now: u64) -> Vec<String> {
    let events = super::load::events_in(c, id).unwrap_or_default();
    let end = events.last().and_then(|e| e.phase.ended());
    all(&events, end, now).iter().map(PhaseRow::line).collect()
}

#[cfg(test)]
mod tests;
