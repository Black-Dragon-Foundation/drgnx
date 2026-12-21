//! The phases of an attempt whose stage has output keys (`docs/develop/sleipnir.md`, "The units round trip"): after the
//! listing, the attempt waits for the hub's plan; the plan may ask for the build first, then the runner builds, lists and
//! hashes the programs, tells the hub, and waits again. The state type is [`Phase`]; its one writer is
//! [`Phase::transition`], which does no I/O: it says what the owner (`launch.rs`) must do as a list of [`Act`]s.
//! Between the first plan and the run an attempt is in the map `Serve::parked`; one that runs or ends is out of it.

use crate::proto::OutputSpec;

/// Where a waiting attempt is. `P` is what the owner keeps for the attempt (its prepared launch); the machine never
/// looks into it.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Phase<P> {
    /// The listing was sent: waits for the plan. SINCE: when it began, seconds (the deadline's start).
    ParkedListed {
        prep: P,
        since: u64,
        output: Option<OutputSpec>,
    },
    /// The build runs (a call of the owner).
    Building { prep: P, output: OutputSpec },
    /// The build passed: the programs are listed and hashed (a call of the owner).
    Hashing { prep: P },
    /// The digests were sent: waits for the plan. SINCE: when it began, seconds.
    ParkedBuilt { prep: P, since: u64 },
}

/// What happens to a waiting attempt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Event {
    /// The hub's `units-plan`. SKIP: nothing runs. BUILD: it asks for the build first. ARGV: it has a command.
    /// CAN_BUILD: this runner makes views (a runner with none never builds first).
    Plan {
        skip: bool,
        build: bool,
        argv: bool,
        can_build: bool,
    },
    /// The build ended: OK is exit 0.
    BuildEnded { ok: bool },
    /// The programs were hashed and the answer is sent (reasons are in the answer, never an error here).
    Hashed,
    /// The hub gave no plan in time.
    Deadline,
    /// The hub stopped the attempt (cancel).
    Stop,
    /// This runner started again.
    Restart,
}

/// What the owner does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Act {
    /// Run the build argv.
    RunBuild,
    /// List and hash the programs, then send `units` with `phase: built`.
    Hash,
    /// Run the job: with the plan's command and views when ARGV, else whole.
    Launch { argv: bool },
    /// End passed with no run.
    Pass,
    /// End red (the build failed; its log is the attempt's).
    Red,
    /// End as cancelled.
    Cancelled,
    /// End as an infra end of this runner (it restarted).
    Restarted,
}

impl<P> Phase<P> {
    /// When the attempt began to wait for the hub's plan, seconds; none while it works (the build, the hashing).
    pub(super) fn since(&self) -> Option<u64> {
        match self {
            Phase::ParkedListed { since, .. } | Phase::ParkedBuilt { since, .. } => Some(*since),
            Phase::Building { .. } | Phase::Hashing { .. } => None,
        }
    }

    /// [`Phase::since`], to change (a test moves the deadline).
    #[cfg(test)]
    pub(super) fn since_mut(&mut self) -> Option<&mut u64> {
        match self {
            Phase::ParkedListed { since, .. } | Phase::ParkedBuilt { since, .. } => Some(since),
            Phase::Building { .. } | Phase::Hashing { .. } => None,
        }
    }

    /// Why the attempt is not at an end: what it waits for. Every state has one.
    pub(super) fn reason(&self) -> &'static str {
        ""
    }

    /// The one writer: the next state (none: the attempt left the phases, its end or its run is in the acts) and what to do.
    pub(super) fn transition(self, _ev: Event) -> (Option<Phase<P>>, Vec<Act>) {
        (None, vec![])
    }
}

#[cfg(test)]
mod tests;
