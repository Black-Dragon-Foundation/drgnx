//! The job's one writer's rule: [`transition`], pure. The store ([`super::store`]) applies its result in one
//! transaction; nothing else changes a job's phase.

use super::phase::{Job, Phase, Requeue, Site, Stop, Why};
use forseti::Verdict;

/// What a transition needs besides the job and the event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ctx {
    /// The queue's clock, seconds since the epoch.
    pub now: u64,
    /// `jobs.wait-limit`, seconds: how long a job may wait on machines that may still take it.
    pub wait_limit_s: u64,
    /// How long a stopped attempt's end is awaited before the job ends cancelled anyway, seconds.
    pub stop_wait_s: u64,
}

/// What happens to a job.
#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    /// A job it needs ended so (the store sends it to every consumer in the same transaction).
    NeedEnded { job: String, verdict: Verdict },
    /// The holder of a path it holds exclusively let go of it.
    HolderGone,
    /// The tick looked at it and it waits, for WHY.
    Waits(Why),
    /// The tick placed it: started here, or offered to a runner, as ATTEMPT.
    Placed { site: Site, attempt: u32 },
    /// Its runner admitted (or started) the offered attempt.
    Accepted,
    /// Its attempt went back to the queue, for REQUEUE.
    Requeued(Requeue),
    /// Its current attempt's verdict.
    Verdict(Verdict),
    /// Its runner can't be heard: GRACE_UNTIL when its attempt keeps running there, none when it ends with the link.
    LinkLost { grace_until: Option<u64> },
    /// Its runner listed the detached attempt again.
    Reattached,
    /// The detached attempt's grace ended.
    GraceEnded,
    /// The user (or the hub) stops it.
    Stop(Stop),
    /// The user answered its card.
    CardAnswered(bool),
    /// The clock moved: deadlines and stop waits.
    Clock,
    /// The hub started again; ALIVE: its attempt here still runs (adopted by its unit).
    HubRestarted { alive: bool },
}

/// What the caller carries out once the transition is stored.
#[derive(Clone, Debug, PartialEq)]
pub enum Effect {
    /// Cancel ATTEMPT of the job on RUNNER.
    Cancel { runner: String, attempt: u32 },
    /// Stop the job's unit here.
    Kill,
    /// The job ended: its end goes to the job layer and to its consumers.
    Ended(Verdict),
    /// Drop every map keyed by (job, ATTEMPT).
    Forget { attempt: u32 },
}

/// JOB's next phase after EV at CTX, and what to carry out; an error for an event its phase can't take.
pub fn transition(job: &Job, _ev: &Event, _ctx: &Ctx) -> villa::Result<(Phase, Vec<Effect>)> {
    Ok((job.phase.clone(), vec![]))
}
