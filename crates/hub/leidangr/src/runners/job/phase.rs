//! A job's one state: its [`Phase`], with its reason as data. Text is rendered from it ([`super::render`]), never
//! stored.

use super::super::queue::Placement;
use forseti::{JobSpec, Priority, Verdict, WaitReason};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::PathBuf;

/// Where an attempt runs: this machine, or a runner.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Site {
    Local,
    Runner(String),
}

impl Site {
    /// The machine's name as rows show it (`local`, or the runner's).
    pub fn name(&self) -> &str {
        match self {
            Site::Local => super::super::queue::LOCAL,
            Site::Runner(r) => r,
        }
    }
}

/// How a machine's refusal of a job ends.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Class {
    /// By itself (room frees, a link comes back, the head starts).
    Transient,
    /// Only when the user runs the command it carries (`ratatoskr runner unbench r1`).
    NeedsUser(String),
    /// Never, for this job (trust, the OS, a pin elsewhere, an artifact on a gone runner).
    Never,
}

/// One machine's refusal of a job now: why, how it ends, and when the machine was last heard from (none: this machine,
/// or never).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Refusal {
    pub machine: String,
    pub reason: WaitReason,
    pub class: Class,
    pub last_seen: Option<u64>,
}

/// Why a job that waited goes back to the queue.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Requeue {
    RunnerLost,
    Preempted,
    Refused,
    Moved,
    Evicted,
}

/// Why a job is held before it may be placed.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Held {
    /// The jobs it needs, not all ended.
    Needs(Vec<String>),
    /// A path it holds exclusively is held by HOLDER.
    StatePath { path: PathBuf, holder: String },
}

/// Why a job that may be placed is not placed yet.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Why {
    /// Not looked at yet: entered, restored, or requeued (for its reason).
    New(Option<Requeue>),
    /// Behind a higher priority.
    Behind(Priority),
    /// A whole-machine run's drain holds machine M.
    Drain(String),
    /// The user's answer is pending on a card (an allow-list entry): it has no deadline.
    Card(WaitReason),
    /// Every machine, this one included, with why it refuses the job now.
    Machines(Vec<Refusal>),
}

/// Who stopped a job, and when.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stop {
    pub by: String,
    pub at: u64,
}

/// How a job ended, besides its verdict.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum How {
    /// It ran to its verdict there.
    Ran(Site),
    /// The user (or the hub, for its own reason) stopped it.
    Cancelled(Stop),
    /// A job it needed ended without passing.
    Need { job: String, verdict: Verdict },
    /// Every machine refuses it until the user acts, or for good: each with its command.
    NoMachine(Vec<Refusal>),
    /// It waited past its limit (`jobs.wait-limit`, or its own time box): each machine with its last-seen time.
    WaitedPast {
        limit_s: u64,
        machines: Vec<Refusal>,
    },
    /// The user denied its card.
    Denied(WaitReason),
    /// Its runner went, and it could not run again.
    Lost(String),
    /// The hub restarted while it ran here, and its unit was gone.
    HubRestarted,
}

/// A job's end: kept in the store for `jobs.ended-days`, never changed.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct End {
    pub verdict: Verdict,
    pub at: u64,
    pub how: How,
}

/// A job's phase: the only state a job has.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Phase {
    Held(Held),
    /// May be placed; waits for WHY since SINCE, until DEADLINE (none: a card, which waits for the user).
    Ready {
        why: Why,
        since: u64,
        deadline: Option<u64>,
    },
    /// Offered to RUNNER as ATTEMPT; not admitted yet.
    Offered {
        runner: String,
        attempt: u32,
    },
    Running {
        site: Site,
        attempt: u32,
    },
    /// Its runner can't be heard; the attempt keeps running there until GRACE_UNTIL.
    Detached {
        runner: String,
        attempt: u32,
        grace_until: u64,
    },
    /// Stopped on SITE; the attempt's end is awaited until SINCE + the stop wait.
    Stopping {
        stop: Stop,
        site: Site,
        attempt: u32,
        since: u64,
    },
    Ended(End),
}

impl Phase {
    /// The phase's word, as the `job` table's `phase` column keeps it.
    pub fn word(&self) -> &'static str {
        match self {
            Phase::Held(_) => "held",
            Phase::Ready { .. } => "ready",
            Phase::Offered { .. } => "offered",
            Phase::Running { .. } => "running",
            Phase::Detached { .. } => "detached",
            Phase::Stopping { .. } => "stopping",
            Phase::Ended(_) => "ended",
        }
    }

    pub fn ended(&self) -> Option<&End> {
        match self {
            Phase::Ended(e) => Some(e),
            _ => None,
        }
    }

    /// The machine the job's attempt is on (offered, running, detached or stopping there), or ran on.
    pub fn site(&self) -> Option<Site> {
        match self {
            Phase::Offered { runner, .. } | Phase::Detached { runner, .. } => {
                Some(Site::Runner(runner.clone()))
            }
            Phase::Running { site, .. } | Phase::Stopping { site, .. } => Some(site.clone()),
            Phase::Ended(End {
                how: How::Ran(site),
                ..
            }) => Some(site.clone()),
            _ => None,
        }
    }
}

/// What a job is, for the views and for what its end means.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Kind {
    /// A command the user or a session started.
    Command,
    /// A check's stage.
    Stage,
    /// The build of an artifact (its key in [`Job::builds`]).
    Build,
    /// A runner's health check or canary.
    Canary,
}

/// A job as the store holds it: what it is, and its phase.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Job {
    pub id: String,
    pub kind: Kind,
    pub session: Option<String>,
    pub own: Priority,
    pub submitted: u64,
    pub spec: JobSpec,
    pub place: Placement,
    /// What the job layer starts it from.
    pub pending: Value,
    /// The key of its frozen inputs (`rq_input`); none: it runs here, in its worktree as it is.
    pub input: Option<String>,
    /// The artifact key it builds, for a [`Kind::Build`].
    pub builds: Option<String>,
    pub attempt: u32,
    pub phase: Phase,
}

impl Job {
    /// The artifact keys the job uses: it runs only where every one of them is.
    pub fn uses(&self) -> Vec<String> {
        self.spec
            .artifacts
            .iter()
            .map(|a| a.key.0.clone())
            .collect()
    }
}
