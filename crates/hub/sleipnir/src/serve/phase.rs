//! The phases of an attempt whose stage has output keys (`docs/develop/sleipnir.md`, "The units round trip"): after the
//! listing, the attempt waits for the hub's plan; the plan may ask for the build first, then the runner builds, lists and
//! hashes the programs, tells the hub, and waits again. The state type is [`Phase`]; its one writer is
//! [`Phase::transition`], which does no I/O: it says what the owner (`launch.rs`) must do as a list of [`Act`]s.
//! Between the listing and the run an attempt is in the map `Serve::parked`; one that runs or ends is out of it.

use crate::proto::{OutputSpec, ProgramDigest};

/// Where a waiting attempt is. `P` is what the owner keeps for the attempt (its prepared launch); the machine never
/// looks into it, and gives it back in the act that ends the attempt's wait.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Phase<P> {
    /// The listing was sent: waits for the plan. SINCE: when it began, seconds (the deadline's start). OUTPUT: the
    /// stage has output keys.
    ParkedListed {
        prep: P,
        since: u64,
        output: Option<OutputSpec>,
    },
    /// The build runs (a call of the owner).
    Building { prep: P, output: OutputSpec },
    /// The build passed: the programs are listed and hashed (a call of the owner).
    Hashing { prep: P, output: OutputSpec },
    /// The digests were sent: waits for the plan. PROGRAMS: what was hashed, for the view table.
    ParkedBuilt {
        prep: P,
        since: u64,
        output: OutputSpec,
        programs: Vec<ProgramDigest>,
    },
}

/// What happens to a waiting attempt.
#[derive(Clone, Debug, PartialEq, Eq)]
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
    /// The programs were hashed and the answer is sent at AT (reasons are in the answer, never an error here).
    Hashed {
        at: u64,
        programs: Vec<ProgramDigest>,
    },
    /// The hub gave no plan in time.
    Deadline,
    /// The hub stopped the attempt (cancel).
    Stop,
}

/// What the owner does. An act that ends the wait gives back the attempt's `P`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Act<P> {
    /// Run the build argv.
    RunBuild,
    /// List and hash the programs, then send `units` with `phase: built`.
    Hash,
    /// Run the job: with the plan's command and views when ARGV, else whole. BUILT: what the build phase made, for the
    /// view table.
    Launch {
        argv: bool,
        prep: P,
        built: Option<(OutputSpec, Vec<ProgramDigest>)>,
    },
    /// End passed with no run.
    Pass { prep: P },
    /// End red (the build failed; its log is the attempt's).
    Red { prep: P },
    /// Kill the command that the build or the hashing runs in the attempt's container (the owner's one end step).
    KillRun,
    /// End as cancelled.
    Cancelled { prep: P },
}

impl<P> Phase<P> {
    /// What the owner keeps for the attempt, in every state.
    pub(super) fn prep(&self) -> &P {
        match self {
            Phase::ParkedListed { prep, .. }
            | Phase::Building { prep, .. }
            | Phase::Hashing { prep, .. }
            | Phase::ParkedBuilt { prep, .. } => prep,
        }
    }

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
        match self {
            Phase::ParkedListed { .. } => "waits for the hub's plan after the listing",
            Phase::Building { .. } => "the build runs",
            Phase::Hashing { .. } => "the programs of the build are listed and hashed",
            Phase::ParkedBuilt { .. } => "waits for the hub's plan after the digests",
        }
    }

    /// The one writer: the next state (none: the attempt left the phases, its end or its run is in the acts) and what to
    /// do. An event that does not belong to the state changes nothing.
    pub(super) fn transition(self, ev: Event) -> (Option<Phase<P>>, Vec<Act<P>>) {
        match (self, ev) {
            // a phase that runs a command ends it with its owner: the kill comes before the end
            (Phase::Building { prep, .. } | Phase::Hashing { prep, .. }, Event::Stop) => {
                (None, vec![Act::KillRun, Act::Cancelled { prep }])
            }
            (Phase::ParkedListed { prep, .. } | Phase::ParkedBuilt { prep, .. }, Event::Stop) => {
                (None, vec![Act::Cancelled { prep }])
            }
            (
                Phase::ParkedListed { prep, output, .. },
                Event::Plan {
                    skip,
                    build,
                    argv,
                    can_build,
                },
            ) => {
                if skip {
                    (None, vec![Act::Pass { prep }])
                } else if build {
                    // a build that cannot be done (no views here, or a stage with no output keys): the job runs whole
                    match output {
                        Some(output) if can_build => {
                            (Some(Phase::Building { prep, output }), vec![Act::RunBuild])
                        }
                        _ => (None, vec![whole(prep)]),
                    }
                } else {
                    (
                        None,
                        vec![Act::Launch {
                            argv,
                            prep,
                            built: None,
                        }],
                    )
                }
            }
            (
                Phase::ParkedBuilt {
                    prep,
                    output,
                    programs,
                    ..
                },
                Event::Plan {
                    skip, build, argv, ..
                },
            ) => {
                if skip {
                    (None, vec![Act::Pass { prep }])
                } else if build {
                    // a second build is no plan the round trip has: the job runs whole
                    (None, vec![whole(prep)])
                } else {
                    (
                        None,
                        vec![Act::Launch {
                            argv,
                            prep,
                            built: Some((output, programs)),
                        }],
                    )
                }
            }
            (
                Phase::ParkedListed { prep, .. } | Phase::ParkedBuilt { prep, .. },
                Event::Deadline,
            ) => (None, vec![whole(prep)]),
            (Phase::Building { prep, output }, Event::BuildEnded { ok }) => {
                if ok {
                    (Some(Phase::Hashing { prep, output }), vec![Act::Hash])
                } else {
                    (None, vec![Act::Red { prep }])
                }
            }
            (Phase::Hashing { prep, output }, Event::Hashed { at, programs }) => (
                Some(Phase::ParkedBuilt {
                    prep,
                    since: at,
                    output,
                    programs,
                }),
                vec![],
            ),
            (state, _) => (Some(state), vec![]),
        }
    }
}

/// The act that runs the job as it is, with no plan's command and no view.
fn whole<P>(prep: P) -> Act<P> {
    Act::Launch {
        argv: false,
        prep,
        built: None,
    }
}

#[cfg(test)]
mod tests;
