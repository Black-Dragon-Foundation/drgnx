//! The room that the hub keeps for a job that waits: one state for each runner ([`Room`]), and the jobs that do not fit
//! there even alone ([`Lacks`]). [`step`] is the one writer of that state, and [`may_start`] the one answer to "may this
//! job start on this runner now?", for a pull and for a job that acts in place. Both are pure; nothing here reads a clock.

use std::collections::BTreeMap;

use crate::control::{Claim, StateFrame};
use crate::model::{JobId, Priority, WaitReason};

pub use crate::estimate::KeyEstimate;

/// Why a job does not fit on a runner even alone.
#[derive(Clone, Debug, PartialEq)]
pub enum Lacks {
    /// The memory that the runner had for jobs when it was last empty; AT_S: that time.
    Memory {
        need_mib: u64,
        free_mib: i64,
        at_s: u64,
    },
    /// The estimate is over the machine's ceiling.
    Ceiling { need_mib: u64, ceiling_mib: u64 },
    /// The free disk does not hold the job's need.
    Disk { need_mib: u64, free_mib: u64 },
}

/// The room that a runner keeps for one job.
#[derive(Clone, Debug, PartialEq)]
pub struct Kept {
    pub job: JobId,
    pub priority: Priority,
    /// What the job takes of this runner, by its estimate at the last look.
    pub claim: Claim,
    /// Since when the room is kept, seconds.
    pub since_s: u64,
    /// The jobs that started on the runner after that, with what each takes.
    pub beside: Vec<(JobId, Claim)>,
}

/// What the hub keeps for one runner. Not stored: after a restart of the hub the first look makes it again.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Room {
    pub kept: Option<Kept>,
    pub passed: BTreeMap<JobId, Lacks>,
}

/// One runner as a look sees it: a runner that may take jobs and has said a `state`.
#[derive(Clone, Debug)]
pub struct Seat {
    pub frame: StateFrame,
    /// The free memory of its standing pull; none: it asks for no job now.
    pub pull_mib: Option<i64>,
    /// The jobs of ours there.
    pub running: Vec<JobId>,
    /// A job that acts in place runs there, one with a planned end (no server): the runner does not know it.
    pub in_place: bool,
}

/// A runner that could take a waiting job (its files, its host, its features, no pause, no bench).
#[derive(Clone, Debug)]
pub struct Offer {
    pub runner: String,
    pub est: KeyEstimate,
    pub min_mib: u64,
    /// The job's disk need and the free disk, when the disk does not hold it now.
    pub disk_short: Option<(u64, u64)>,
    /// Seconds until the job would end there by the estimate: of two rooms, the one where it ends first.
    pub end_s: f64,
}

/// A job that waits, with the runners that could take it.
#[derive(Clone, Debug)]
pub struct Waiter {
    pub job: JobId,
    pub priority: Priority,
    pub offers: Vec<Offer>,
}

/// What happened.
#[derive(Clone, Copy, Debug)]
pub enum Event<'a> {
    /// The runners as they are now, and the waiting jobs in the order of the queue.
    Look {
        seats: &'a BTreeMap<String, Seat>,
        waiters: &'a [Waiter],
    },
    /// JOB started on RUNNER with CLAIM.
    Started {
        runner: &'a str,
        job: &'a JobId,
        claim: Claim,
    },
}

/// A change that the log says.
#[derive(Clone, Debug, PartialEq)]
pub enum Change {
    Kept {
        runner: String,
        job: JobId,
    },
    Opened {
        runner: String,
        job: JobId,
    },
    Passed {
        runner: String,
        job: JobId,
        lacks: Lacks,
    },
    Back {
        runner: String,
        job: JobId,
    },
}

/// The rooms after EVENT at NOW_S, and the changes to log.
pub fn step(
    rooms: &BTreeMap<String, Room>,
    event: Event<'_>,
    now_s: u64,
) -> (BTreeMap<String, Room>, Vec<Change>) {
    let _stub = (event, now_s);
    (rooms.clone(), Vec::new())
}

/// Whether JOB, of priority PRIO with estimate EST and at least MIN_MIB, may start now on the runner of ROOM that said
/// FRAME, with FREE_MIB free for jobs and RUNNING there. Err: why it waits.
#[allow(clippy::too_many_arguments)]
pub fn may_start(
    room: Option<&Room>,
    job: &JobId,
    prio: Priority,
    est: &KeyEstimate,
    min_mib: u64,
    frame: &StateFrame,
    free_mib: i64,
    running: &[JobId],
) -> Result<(), WaitReason> {
    let _stub = (room, job, prio, running);
    crate::control::fits(est, min_mib, frame, free_mib)
}
