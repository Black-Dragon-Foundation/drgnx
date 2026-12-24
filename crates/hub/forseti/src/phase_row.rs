//! One phase of a job, a check or an update, with its start and its length: the row that every part writes and that
//! `jobs why`, `jobs history` and a check's `summary.txt` show. The row has no clock: the writer reads its own (`stund`).
//!
//! The NAME of a phase is an open string on the wire and in the store: a reader that does not know a name still reads
//! the row and shows it. [`name`] is the closed list for the WRITERS only, so that a name is spelled one way.

use serde::{Deserialize, Serialize};

/// The phase names that the writers use. A reader never matches on them.
pub mod name {
    // the hub's view of a job (its phase history, `job_event`)
    /// Waiting to be placed (its reason is in the phase history).
    pub const QUEUED: &str = "queued";
    /// Held until the artifacts it uses are present on the machine that was chosen for it.
    pub const HELD_INPUTS: &str = "held-inputs";
    /// Held for any other reason (the jobs it needs, a path it holds).
    pub const HELD: &str = "held";
    /// Placed, and its start is out (launch here or offer to a runner), not yet running.
    pub const STARTING: &str = "starting";
    /// Its attempt runs (or is detached or frozen: the attempt is still there).
    pub const RUNNING: &str = "running";
    /// Stopped and waiting for the attempt's end.
    pub const STOPPING: &str = "stopping";
    // the runner's view of an attempt (its `result.json`)
    /// The offer's admission on the runner: its checks, the register entry and the attempt's folder (its call, from
    /// its start to its answer; a slow one shows a register or a disk that held it).
    pub const ADMIT: &str = "admit";
    /// The checkout: the tree the job reads (a slot borrowed or copied).
    pub const CHECKOUT: &str = "checkout";
    /// The output folders borrowed for the job.
    pub const OUTPUTS_BORROW: &str = "outputs-borrow";
    /// The look at what the output folders' file system can do, a real clone and a real mount (a part of
    /// `outputs-borrow`).
    pub const OUTPUTS_PROBE: &str = "outputs-probe";
    /// The output folders released after the job: the whole release, from the end of the command (the folders' records, the
    /// layer merges, the prune).
    pub const OUTPUTS_RELEASE: &str = "outputs-release";
    /// The layer merges inside the release (a part of `outputs-release`).
    pub const OUTPUTS_MERGE: &str = "outputs-merge";
    /// The walk that gives a released pool folder's files their write bits: after the job's result is sent, never in the
    /// release (the serve's log names it; the hub's history has no row for it, as the result is gone).
    pub const OUTPUTS_WRITABLE: &str = "outputs-writable";
    /// The unit launched (the container's start is part of the command until the container reports ready).
    pub const LAUNCH: &str = "launch";
    /// Before the command: the swap check and the helper's start.
    pub const SETUP: &str = "setup";
    /// The job's command, to its exit.
    pub const COMMAND: &str = "command";
    /// The result and the records written.
    pub const RESULTS_WRITE: &str = "results-write";
    // a check
    /// The whole check, from its start to the end of its last stage.
    pub const CHECK: &str = "check";
    /// One stage of a check, from its job's first phase to its end.
    pub const STAGE: &str = "stage";
    // `ratatoskr update`
    /// The bundle is checked.
    pub const BUNDLE_CHECK: &str = "bundle-check";
    /// The store is kept (a backup, or the proof that it is kept).
    pub const STORE_KEEP: &str = "store-keep";
    /// The old hub stops.
    pub const HUB_STOP: &str = "hub-stop";
    /// The new hub starts, to its first answer.
    pub const HUB_START: &str = "hub-start";
    /// The runner's files are copied.
    pub const RUNNER_COPY: &str = "runner-copy";
    /// The canary job runs.
    pub const CANARY: &str = "canary";
}

/// A phase: its NAME, when it began (seconds since the epoch) and how long it lasted (seconds).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PhaseRow {
    pub phase: String,
    pub start: u64,
    pub secs: f64,
}

impl PhaseRow {
    /// The row as one line, as every reader shows it: `NAME start=EPOCH secs=S.S`.
    pub fn line(&self) -> String {
        format!("{} start={} secs={:.1}", self.phase, self.start, self.secs)
    }

    /// A row from [`PhaseRow::line`]'s text. The name may be any word; none for text that is no row.
    pub fn parse(text: &str) -> Option<PhaseRow> {
        let mut words = text.split_whitespace();
        let phase = words.next()?.to_string();
        let start = words.next()?.strip_prefix("start=")?.parse().ok()?;
        let secs: f64 = words.next()?.strip_prefix("secs=")?.parse().ok()?;
        if words.next().is_some() || !secs.is_finite() || secs < 0.0 {
            return None;
        }
        Some(PhaseRow { phase, start, secs })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// [D] The one line of a row: name, start, length with one decimal.
    #[test]
    fn a_row_is_one_line_with_its_name_start_and_length() {
        let r = PhaseRow {
            phase: name::COMMAND.into(),
            start: 1_797_634_495,
            secs: 12.34,
        };
        assert_eq!(r.line(), "command start=1797634495 secs=12.3");
    }

    /// [D] A reader reads a name it does not know: the name is an open string.
    #[test]
    fn a_line_reads_back_and_a_name_that_is_not_known_still_reads() {
        for p in [name::QUEUED, "a-phase-of-a-newer-runner"] {
            let r = PhaseRow {
                phase: p.into(),
                start: 7,
                secs: 0.5,
            };
            assert_eq!(PhaseRow::parse(&r.line()), Some(r));
        }
    }

    /// [D] Text that is no row is no row.
    #[test]
    fn text_that_is_no_row_does_not_read() {
        for t in [
            "",
            "command",
            "command start=x secs=1.0",
            "command secs=1.0",
        ] {
            assert_eq!(PhaseRow::parse(t), None, "{t:?}");
        }
    }

    /// [D] A row survives the store's JSON, and the name is kept as written.
    #[test]
    fn a_row_round_trips_through_json() {
        let r = PhaseRow {
            phase: "x-y".into(),
            start: 3,
            secs: 2.0,
        };
        let j = serde_json::to_string(&r).unwrap();
        assert_eq!(serde_json::from_str::<PhaseRow>(&j).unwrap(), r);
    }
}
