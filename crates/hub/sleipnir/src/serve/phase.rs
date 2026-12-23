//! The phases of an attempt whose stage lists its units (`docs/develop/sleipnir.md`, "The units round trip"): after the
//! listing, the attempt waits for the hub's plan. A stage with output keys never runs before its build: whatever the plan
//! says but `skip`, and with no plan at all, the runner builds and lists the programs first. The plan may ask for the
//! programs' digests, then the attempt waits a second time. The state type is [`Phase`]; its one writer is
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
    /// The build runs (a call of the owner). BEGUN: when it began, seconds (the start of the job's time box for the build
    /// and the listing together). AFTER: what follows the listing of its programs.
    Building {
        prep: P,
        begun: u64,
        output: OutputSpec,
        after: After,
    },
    /// The build passed: the programs are listed, and hashed when the hub asked for their digests (a call of the owner).
    Hashing {
        prep: P,
        begun: u64,
        output: OutputSpec,
        after: After,
    },
    /// The digests were sent: waits for the plan. PROGRAMS: what was hashed, for the view table.
    ParkedBuilt {
        prep: P,
        since: u64,
        output: OutputSpec,
        programs: Vec<ProgramDigest>,
    },
}

/// What follows the build of an output-keyed stage and the listing of its programs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum After {
    /// The hub asked for the programs' digests: send them and wait for its plan.
    Digests,
    /// Run: the build was only the job's own first part.
    Run(Command),
}

/// The command of a run.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Command {
    /// The plan's command; none: the job's own (it runs whole).
    pub argv: Option<Vec<String>>,
    /// Why the job runs whole or records nothing, in words for its log.
    pub why: Option<String>,
}

/// What happens to a waiting attempt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Event {
    /// The hub's `units-plan`, at AT. SKIP: nothing runs. BUILD: it asks for the programs' digests. RUN: what to run.
    Plan {
        at: u64,
        skip: bool,
        build: bool,
        run: Command,
    },
    /// The build ended: OK is exit 0.
    BuildEnded { ok: bool },
    /// The programs were listed (and hashed, for [`After::Digests`]) at AT (reasons are in the answer, never an error here).
    Hashed {
        at: u64,
        programs: Vec<ProgramDigest>,
    },
    /// The hub gave no plan in time: AT, and WHY in words.
    Deadline { at: u64, why: String },
    /// The build and the listing took the job's time.
    TimeBox,
    /// The hub stopped the attempt (cancel).
    Stop,
}

/// What the owner does. An act that ends the wait gives back the attempt's `P`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Act<P> {
    /// Run the build argv.
    RunBuild,
    /// List the programs, and with DIGESTS hash them; then send `units` with `phase: built`.
    Hash { digests: bool },
    /// Run the job as RUN says. BUILT: what the digests were made of, for the view table.
    Launch {
        run: Command,
        prep: P,
        built: Option<(OutputSpec, Vec<ProgramDigest>)>,
    },
    /// End passed with no run.
    Pass { prep: P },
    /// End red (the build failed; its log is the attempt's).
    Red { prep: P },
    /// Kill the command that the build or the hashing runs in the attempt's container (the owner's one end step).
    KillRun,
    /// End as a timeout.
    TimedOut { prep: P },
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

    /// When the attempt's build began, seconds, while it or the listing of its programs runs.
    pub(super) fn begun(&self) -> Option<u64> {
        match self {
            Phase::Building { begun, .. } | Phase::Hashing { begun, .. } => Some(*begun),
            Phase::ParkedListed { .. } | Phase::ParkedBuilt { .. } => None,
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
            (Phase::Building { prep, .. } | Phase::Hashing { prep, .. }, Event::TimeBox) => {
                (None, vec![Act::KillRun, Act::TimedOut { prep }])
            }
            (Phase::ParkedListed { prep, .. } | Phase::ParkedBuilt { prep, .. }, Event::Stop) => {
                (None, vec![Act::Cancelled { prep }])
            }
            (
                Phase::ParkedListed { prep, .. } | Phase::ParkedBuilt { prep, .. },
                Event::Plan { skip: true, .. },
            ) => (None, vec![Act::Pass { prep }]),
            (Phase::ParkedListed { prep, output, .. }, Event::Plan { at, build, run, .. }) => {
                let after = if build {
                    After::Digests
                } else {
                    After::Run(run)
                };
                first(prep, output, at, after)
            }
            (Phase::ParkedListed { prep, output, .. }, Event::Deadline { at, why }) => {
                first(prep, output, at, After::Run(Command::whole(why)))
            }
            (
                Phase::ParkedBuilt {
                    prep,
                    output,
                    programs,
                    ..
                },
                Event::Plan { build, run, .. },
            ) => {
                // a second build is no plan the round trip has: the job runs whole
                let run = if build {
                    Command::whole("the hub asked for a second build".into())
                } else {
                    run
                };
                (
                    None,
                    vec![Act::Launch {
                        run,
                        prep,
                        built: Some((output, programs)),
                    }],
                )
            }
            (Phase::ParkedBuilt { prep, .. }, Event::Deadline { why, .. }) => (
                None,
                vec![Act::Launch {
                    run: Command::whole(why),
                    prep,
                    built: None,
                }],
            ),
            (Phase::Building { prep, .. }, Event::BuildEnded { ok: false }) => {
                (None, vec![Act::Red { prep }])
            }
            (
                Phase::Building {
                    prep,
                    begun,
                    output,
                    after,
                },
                Event::BuildEnded { ok: true },
            ) => {
                // the listing also writes the lists that the run step reads, so it comes before every run
                let digests = after == After::Digests;
                (
                    Some(Phase::Hashing {
                        prep,
                        begun,
                        output,
                        after,
                    }),
                    vec![Act::Hash { digests }],
                )
            }
            (
                Phase::Hashing {
                    prep,
                    output,
                    after: After::Digests,
                    ..
                },
                Event::Hashed { at, programs },
            ) => (
                Some(Phase::ParkedBuilt {
                    prep,
                    since: at,
                    output,
                    programs,
                }),
                vec![],
            ),
            (
                Phase::Hashing {
                    prep,
                    after: After::Run(run),
                    ..
                },
                Event::Hashed { .. },
            ) => (
                None,
                vec![Act::Launch {
                    run,
                    prep,
                    built: None,
                }],
            ),
            (state, _) => (Some(state), vec![]),
        }
    }
}

impl Command {
    /// The job as it is, because of WHY.
    fn whole(why: String) -> Command {
        Command {
            argv: None,
            why: Some(why),
        }
    }
}

/// What a listed attempt does first at AT: an output-keyed stage (OUTPUT) builds, then AFTER; another stage has no build
/// of its own, so it runs at once.
fn first<P>(
    prep: P,
    output: Option<OutputSpec>,
    at: u64,
    after: After,
) -> (Option<Phase<P>>, Vec<Act<P>>) {
    match (output, after) {
        (Some(output), after) => (
            Some(Phase::Building {
                prep,
                begun: at,
                output,
                after,
            }),
            vec![Act::RunBuild],
        ),
        (None, After::Run(run)) => (
            None,
            vec![Act::Launch {
                run,
                prep,
                built: None,
            }],
        ),
        // a plan for another kind of stage
        (None, After::Digests) => (
            None,
            vec![Act::Launch {
                run: Command::whole("the hub asked a stage with no output keys for a build".into()),
                prep,
                built: None,
            }],
        ),
    }
}

#[cfg(test)]
mod tests;
