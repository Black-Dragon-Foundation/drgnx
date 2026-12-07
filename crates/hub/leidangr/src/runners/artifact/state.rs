//! One artifact's copy on one machine: [`CopyState`], the events that change it ([`Event`]), what a change causes
//! ([`Effect`]) and the one rule ([`transition`], artifact placement spec §5.4). Pure: no store, no clock, no I/O.
//!
//! - Every non-terminal state carries what it waits for: its consumers (`by`, `wanted`), its job, its source, its
//!   reason. There is no free text.
//! - An event the table does not name is refused ([`villa::Error::refused`]) and changes nothing.
//! - A copy keeps its own content digest (`Present { digest }`). A build sets it from the runner's `committed` frame; a
//!   copy is verified against its source's digest. The artifact's `digest` is the first build's, the anchor a copy of
//!   an unknown source is checked against.

use std::collections::BTreeSet;

use forseti::disk::plan::Why;
use serde::{Deserialize, Serialize};

use super::JobId;
use super::store::ArtifactRow;

/// What a passed build made: the content digest, its size and the build's cost (`max(cpu_s, wall_s)`), the runner's
/// word in its `committed` frame.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Built {
    pub digest: String,
    pub bytes: u64,
    pub cost_s: f64,
}

/// One artifact's copy on one machine. The only writer is [`transition`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", tag = "state")]
pub enum CopyState {
    /// A consumer needs it here; no way started yet (one tick at most).
    Wanted { by: BTreeSet<JobId> },
    /// A build job makes it here.
    Building { job: JobId, by: BTreeSet<JobId> },
    /// A copy job brings it here from `from`, whose copy has `digest`: the target's copy must have it too.
    Copying {
        job: JobId,
        from: String,
        offset: u64,
        total: u64,
        digest: String,
        by: BTreeSet<JobId>,
    },
    /// Here, with its content digest.
    Present {
        since: u64,
        verified: u64,
        digest: String,
    },
    /// The runner's guard planned it. `wanted`: consumers that asked for it while it was going; they get a new way when
    /// it is gone, or keep it if the removal is refused.
    Evicting {
        why: Why,
        since: u64,
        digest: String,
        wanted: BTreeSet<JobId>,
    },
    /// The last consumer left; the build or copy job was asked to stop. No new way starts for this copy until the
    /// job's end event comes. `expect`: the digest a copy must have; `made`: the digest a commit reported meanwhile.
    Stopping {
        job: JobId,
        wanted: BTreeSet<JobId>,
        expect: Option<String>,
        made: Option<String>,
    },
    /// Not here any more. Terminal for this life; a new want starts a new one.
    Gone { why: GoneWhy, at: u64 },
}

/// Why a copy is gone.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum GoneWhy {
    /// The runner's guard removed it.
    Evicted(Why),
    /// Its build ended without a commit.
    BuildFailed { job: JobId, verdict: String },
    /// Its copy ended without the artifact.
    CopyFailed { job: JobId, why: CopyFailure },
    /// The digest here is not the one it must be.
    DigestMismatch { want: String, got: String },
    /// The runner's inventory at hello did not list it.
    NotHeldAtHello,
    /// Its runner was removed.
    RunnerRemoved,
    /// Every consumer ended before it was made.
    Unwanted,
}

/// Why a copy job ended without the artifact.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CopyFailure {
    SourceGone,
    LinkLost,
    TargetDiskFull,
    LoadFailed(String),
    Stopped,
}

/// One fact about a copy: a consumer's want, a job's start or end, a runner's frame, a hub restart.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Event {
    Want {
        consumer: JobId,
    },
    Unwant {
        consumer: JobId,
    },
    BuildStarted {
        job: JobId,
    },
    /// The build job ended (its verdict: passed or not). What it made came in `Committed` before.
    BuildEnded {
        job: JobId,
        passed: bool,
    },
    /// A copy job started from `from`, whose copy has `digest`.
    CopyStarted {
        job: JobId,
        from: String,
        total: u64,
        digest: String,
    },
    CopyProgress {
        job: JobId,
        offset: u64,
    },
    /// The copy job ended: the digest the target computed, or why not.
    CopyEnded {
        job: JobId,
        result: Result<String, CopyFailure>,
    },
    /// The runner committed the artifact (its `committed` frame).
    Committed {
        built: Built,
    },
    /// The runner's inventory at hello lists it, with this digest.
    Held {
        digest: String,
    },
    /// The runner's inventory at hello does not list it.
    NotHeld,
    /// The runner's guard plans to remove it (its `evicting` frame).
    EvictPlanned {
        why: Why,
    },
    /// The runner's guard kept it at removal (a pin came, or podman said the image is in use).
    EvictRefused {
        why: String,
    },
    /// The runner's guard removed it.
    Evicted {
        why: Why,
    },
    RunnerRemoved,
    Restart,
}

/// What the queue does after the store kept a change.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Effect {
    /// Ask this build or copy job to stop.
    StopJob(JobId),
    /// These held consumers look at their inputs again (a copy became present, or went).
    Wake(BTreeSet<JobId>),
    /// The runner of this copy hears its pins again.
    SendPins(String),
    /// The artifact's row takes this build as its anchor (its first passed build).
    Anchor(Built),
}

/// What a hub restart does to a copy (spec §12).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RestartStep {
    /// The row stays as it is; the next tick or the runner's next frame moves it.
    Keep,
    /// The row waits on this job: the job store's restart story decides it, and its end event ends the row.
    CheckJob(JobId),
}

impl CopyState {
    /// Whether the copy's life is over.
    pub fn terminal(&self) -> bool {
        matches!(self, CopyState::Gone { .. })
    }

    /// The consumers that wait on this copy.
    pub fn consumers(&self) -> BTreeSet<JobId> {
        match self {
            CopyState::Wanted { by }
            | CopyState::Building { by, .. }
            | CopyState::Copying { by, .. } => by.clone(),
            CopyState::Evicting { wanted, .. } | CopyState::Stopping { wanted, .. } => {
                wanted.clone()
            }
            CopyState::Present { .. } | CopyState::Gone { .. } => BTreeSet::new(),
        }
    }

    /// The build or copy job this copy waits on, if any.
    pub fn job(&self) -> Option<&str> {
        match self {
            CopyState::Building { job, .. }
            | CopyState::Copying { job, .. }
            | CopyState::Stopping { job, .. } => Some(job),
            _ => None,
        }
    }

    /// The content digest of a present copy.
    pub fn digest(&self) -> Option<&str> {
        match self {
            CopyState::Present { digest, .. } => Some(digest),
            _ => None,
        }
    }

    /// The state's name, as `jobs why` and the logs show it.
    pub fn name(&self) -> &'static str {
        match self {
            CopyState::Wanted { .. } => "wanted",
            CopyState::Building { .. } => "building",
            CopyState::Copying { .. } => "copying",
            CopyState::Present { .. } => "present",
            CopyState::Evicting { .. } => "evicting",
            CopyState::Stopping { .. } => "stopping",
            CopyState::Gone { .. } => "gone",
        }
    }
}

/// The state a copy with no row starts from: gone, at no time (a want, a hello's listing or a commit starts its life).
pub fn absent() -> CopyState {
    CopyState::Gone {
        why: GoneWhy::Unwanted,
        at: 0,
    }
}

/// The next state of copy S on MACHINE after event E, and what the queue does then. A: the artifact's row. Refused
/// (nothing changes) when the table (spec §5.4) has no row for the pair.
pub fn transition(
    s: &CopyState,
    e: &Event,
    a: &ArtifactRow,
    machine: &str,
    now: u64,
) -> villa::Result<(CopyState, Vec<Effect>)> {
    // stub (red run): nothing changes
    let _stub = (e, a, machine, now);
    Ok((s.clone(), vec![]))
}

/// What a hub restart does to copy S (spec §12).
pub fn on_restart(s: &CopyState) -> RestartStep {
    // stub (red run)
    let _stub = s;
    RestartStep::Keep
}
