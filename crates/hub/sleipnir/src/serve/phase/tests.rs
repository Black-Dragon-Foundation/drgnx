use super::*;
use proptest::prelude::*;

fn spec() -> OutputSpec {
    OutputSpec {
        build: vec!["b".into()],
        ..OutputSpec::default()
    }
}

fn listed(output: Option<OutputSpec>) -> Phase<()> {
    Phase::ParkedListed {
        prep: (),
        since: 1,
        output,
    }
}

fn building(after: After) -> Phase<()> {
    Phase::Building {
        prep: (),
        begun: 2,
        output: spec(),
        after,
    }
}

fn hashing(after: After) -> Phase<()> {
    Phase::Hashing {
        prep: (),
        begun: 2,
        output: spec(),
        after,
    }
}

fn built() -> Phase<()> {
    Phase::ParkedBuilt {
        prep: (),
        since: 1,
        output: spec(),
        programs: vec![],
    }
}

fn argv(words: &[&str]) -> Command {
    Command {
        argv: Some(words.iter().map(|w| w.to_string()).collect()),
        why: None,
    }
}

fn plan(skip: bool, build: bool, run: Command) -> Event {
    Event::Plan {
        at: 5,
        skip,
        build,
        run,
    }
}

fn deadline() -> Event {
    Event::Deadline {
        at: 5,
        why: "no plan".into(),
    }
}

fn hashed() -> Event {
    Event::Hashed {
        at: 9,
        programs: vec![],
    }
}

fn launch(run: Command) -> Act<()> {
    Act::Launch {
        run,
        prep: (),
        built: None,
    }
}

/// [D] A plan that says skip passes the attempt with no run and no build, in both waiting states.
#[test]
fn a_skip_plan_passes_from_each_waiting_state() {
    for p in [listed(None), listed(Some(spec())), built()] {
        let (next, acts) = p.transition(plan(true, false, Command::default()));
        assert!(next.is_none());
        assert_eq!(acts, vec![Act::Pass { prep: () }]);
    }
}

/// [D] A stage with no output keys runs at once: a plan with a command launches it, a plan with none and the deadline
/// launch the job whole.
#[test]
fn a_stage_with_no_output_keys_runs_at_once() {
    for run in [argv(&["only", "a"]), Command::default()] {
        let (next, acts) = listed(None).transition(plan(false, false, run.clone()));
        assert!(next.is_none());
        assert_eq!(acts, vec![launch(run)]);
    }
    let (next, acts) = listed(None).transition(deadline());
    assert!(next.is_none());
    assert_eq!(acts, vec![launch(Command::whole("no plan".into()))]);
}

/// [D] A stage with output keys never runs before its build: a plan with a command, a plan with none and the deadline all
/// start the build, then list the programs (the run step reads those lists), then run what was asked, with its reason.
#[test]
fn an_output_keyed_stage_builds_before_every_run() {
    let whole = Command::whole("the units could not be listed".into());
    for (ev, run) in [
        (plan(false, false, argv(&["r"])), argv(&["r"])),
        (plan(false, false, whole.clone()), whole),
        (deadline(), Command::whole("no plan".into())),
    ] {
        let (next, acts) = listed(Some(spec())).transition(ev);
        assert_eq!(acts, vec![Act::RunBuild]);
        assert_eq!(next.as_ref().and_then(Phase::begun), Some(5));
        let (next, acts) = next
            .expect("it builds")
            .transition(Event::BuildEnded { ok: true });
        assert_eq!(acts, vec![Act::Hash { digests: false }]);
        let (next, acts) = next.expect("it lists").transition(hashed());
        assert!(next.is_none());
        assert_eq!(acts, vec![launch(run)]);
    }
}

/// [D] A plan after the build launches with what the build made, for the view table, with a command or with none.
#[test]
fn a_plan_after_the_build_launches_with_the_programs() {
    let programs = vec![ProgramDigest {
        unit: "a".into(),
        kind: forseti::unitkey::ProgramKind::Test,
        path: "x".into(),
        sha256: "s".into(),
    }];
    for run in [argv(&["r"]), Command::default()] {
        let p = Phase::ParkedBuilt {
            prep: (),
            since: 1,
            output: spec(),
            programs: programs.clone(),
        };
        let (next, acts) = p.transition(plan(false, false, run.clone()));
        assert!(next.is_none());
        assert_eq!(
            acts,
            vec![Act::Launch {
                run,
                prep: (),
                built: Some((spec(), programs.clone())),
            }]
        );
    }
}

/// [D] The digests: the plan asks, the build runs, its exit 0 starts the hashing, the answer parks the attempt again with
/// the programs; a build that exits with a code that is not zero ends red, whatever was to follow it.
#[test]
fn the_build_phase_walks_listed_building_hashing_parked() {
    let (next, acts) = listed(Some(spec())).transition(plan(false, true, Command::default()));
    assert_eq!(acts, vec![Act::RunBuild]);
    let (next, acts) = next
        .expect("it builds")
        .transition(Event::BuildEnded { ok: true });
    assert_eq!(acts, vec![Act::Hash { digests: true }]);
    let (next, acts) = next.expect("it hashes").transition(hashed());
    assert!(acts.is_empty());
    assert!(matches!(next, Some(Phase::ParkedBuilt { since: 9, .. })));
    for after in [After::Digests, After::Run(argv(&["r"]))] {
        let (next, acts) = building(after).transition(Event::BuildEnded { ok: false });
        assert!(next.is_none());
        assert_eq!(acts, vec![Act::Red { prep: () }]);
    }
}

/// [D] After the build the deadline runs the job whole, and so does a plan that asks to build again; each says why.
#[test]
fn after_the_build_a_deadline_or_a_second_build_runs_whole() {
    for ev in [deadline(), plan(false, true, argv(&["r"]))] {
        let (next, acts) = built().transition(ev);
        assert!(next.is_none());
        assert!(
            matches!(
                acts.as_slice(),
                [Act::Launch {
                    run: Command {
                        argv: None,
                        why: Some(_)
                    },
                    ..
                }]
            ),
            "{acts:?}"
        );
    }
}

/// [D] A stop and the time box end the build and the hashing with a kill of their container first (state-outlives-owner:
/// a build that runs on for an attempt that ended is a command with no owner); a waiting attempt has no command to kill,
/// and the time box is not its deadline.
#[test]
fn a_stop_and_the_time_box_kill_the_command_of_a_running_phase() {
    for running in [building(After::Digests), hashing(After::Digests)] {
        let (next, acts) = running.clone().transition(Event::Stop);
        assert!(next.is_none());
        assert_eq!(acts, vec![Act::KillRun, Act::Cancelled { prep: () }]);
        let (next, acts) = running.transition(Event::TimeBox);
        assert!(next.is_none());
        assert_eq!(acts, vec![Act::KillRun, Act::TimedOut { prep: () }]);
    }
    for waiting in [listed(None), built()] {
        let (next, acts) = waiting.clone().transition(Event::Stop);
        assert!(next.is_none());
        assert_eq!(acts, vec![Act::Cancelled { prep: () }]);
        assert_eq!(waiting.begun(), None);
        assert_eq!(
            waiting.clone().transition(Event::TimeBox),
            (Some(waiting), vec![])
        );
    }
}

/// [D] An event that does not belong to the state changes nothing: a plan while it builds, a build's end while it waits.
#[test]
fn a_foreign_event_changes_nothing() {
    let (next, acts) = building(After::Digests).transition(plan(true, false, Command::default()));
    assert!(matches!(next, Some(Phase::Building { .. })));
    assert!(acts.is_empty());
    let (next, acts) = listed(None).transition(Event::BuildEnded { ok: true });
    assert!(matches!(next, Some(Phase::ParkedListed { .. })));
    assert!(acts.is_empty());
}

fn any_after() -> impl Strategy<Value = After> {
    prop_oneof![
        Just(After::Digests),
        Just(After::Run(Command::default())),
        Just(After::Run(argv(&["r"]))),
    ]
}

fn any_phase() -> impl Strategy<Value = Phase<()>> {
    prop_oneof![
        any::<bool>().prop_map(|o| listed(o.then(spec))),
        any_after().prop_map(building),
        any_after().prop_map(hashing),
        Just(built()),
    ]
}

fn any_event() -> impl Strategy<Value = Event> {
    prop_oneof![
        (any::<bool>(), any::<bool>(), any::<bool>()).prop_map(|(s, b, a)| plan(
            s,
            b,
            if a { argv(&["r"]) } else { Command::default() }
        )),
        any::<bool>().prop_map(|ok| Event::BuildEnded { ok }),
        Just(hashed()),
        Just(deadline()),
        Just(Event::TimeBox),
        Just(Event::Stop),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    // [P] whatever the events: a state that is not an end says what it waits for; stop ends every state with its one
    // act (a restart has no case: the phases are in memory, a runner that starts again has none, and the hub ends the
    // attempt as it ends any attempt this runner lost).
    #[test]
    fn attempt_phases_always_end(
        start in any_phase(),
        events in proptest::collection::vec(any_event(), 0..12),
    ) {
        prop_assert!(!start.reason().is_empty());
        let mut state = Some(start);
        for ev in events {
            let Some(p) = state.take() else { break };
            let (next, _) = p.transition(ev);
            if let Some(n) = &next {
                prop_assert!(!n.reason().is_empty(), "a state with no reason: {n:?}");
            }
            state = next;
        }
        if let Some(p) = state {
            let runs = matches!(p, Phase::Building { .. } | Phase::Hashing { .. });
            let (stop, acts) = p.transition(Event::Stop);
            prop_assert!(stop.is_none());
            // a phase that runs a command in the attempt's container ends it with its owner
            let mut want = if runs { vec![Act::KillRun] } else { vec![] };
            want.push(Act::Cancelled { prep: () });
            prop_assert_eq!(acts, want);
        }
    }

    // [P] an output-keyed stage launches only after a build that passed and a listing of its programs, whatever the events
    #[test]
    fn an_output_keyed_stage_never_launches_unbuilt(
        events in proptest::collection::vec(any_event(), 0..12),
    ) {
        let mut state = Some(listed(Some(spec())));
        let (mut passed, mut programs) = (false, false);
        for ev in events {
            let Some(p) = state.take() else { break };
            let was = (
                matches!(p, Phase::Building { .. }) && ev == Event::BuildEnded { ok: true },
                matches!(p, Phase::Hashing { .. }) && matches!(ev, Event::Hashed { .. }),
            );
            let (next, acts) = p.transition(ev);
            passed |= was.0;
            programs |= was.1;
            if acts.iter().any(|a| matches!(a, Act::Launch { .. })) {
                prop_assert!(passed && programs, "a launch with no build: {acts:?}");
            }
            state = next;
        }
    }

    // [P] the plain end of the round trip (the build's end, the hashing's end, the deadline) ends every sequence that
    // began at the build
    #[test]
    fn the_round_trip_always_ends(
        after in any_after(),
        events in proptest::collection::vec(any_event(), 0..12),
    ) {
        let mut state = Some(building(after));
        for ev in events {
            let Some(p) = state.take() else { break };
            state = p.transition(ev).0;
        }
        for ev in [Event::BuildEnded { ok: true }, hashed(), deadline()] {
            let Some(p) = state.take() else { break };
            state = p.transition(ev).0;
        }
        prop_assert!(state.is_none());
    }
}
