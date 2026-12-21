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

fn plan(skip: bool, build: bool, argv: bool, can_build: bool) -> Event {
    Event::Plan {
        skip,
        build,
        argv,
        can_build,
    }
}

/// [D] A plan that says skip passes the attempt with no run, in both waiting states.
#[test]
fn a_skip_plan_passes_from_each_waiting_state() {
    for p in [listed(None), Phase::ParkedBuilt { prep: (), since: 1 }] {
        let (next, acts) = p.transition(plan(true, false, false, true));
        assert!(next.is_none());
        assert_eq!(acts, vec![Act::Pass]);
    }
}

/// [D] A plan with a command launches it; a plan with none launches the job whole.
#[test]
fn a_plan_launches_with_its_command_or_whole() {
    let (next, acts) = listed(None).transition(plan(false, false, true, true));
    assert!(next.is_none());
    assert_eq!(acts, vec![Act::Launch { argv: true }]);
    let (next, acts) = listed(None).transition(plan(false, false, false, true));
    assert!(next.is_none());
    assert_eq!(acts, vec![Act::Launch { argv: false }]);
}

/// [D] The build first: the plan asks, the build runs, its exit 0 starts the hashing, the answer parks the attempt
/// again; a build that exits with a code that is not zero ends red.
#[test]
fn the_build_phase_walks_listed_building_hashing_parked() {
    let (next, acts) = listed(Some(spec())).transition(plan(false, true, false, true));
    assert_eq!(acts, vec![Act::RunBuild]);
    let building = next.expect("it builds");
    assert!(matches!(building, Phase::Building { .. }));
    let (next, acts) = building.transition(Event::BuildEnded { ok: true });
    assert_eq!(acts, vec![Act::Hash]);
    let hashing = next.expect("it hashes");
    assert!(matches!(hashing, Phase::Hashing { .. }));
    let (next, acts) = hashing.transition(Event::Hashed);
    assert!(acts.is_empty());
    assert!(matches!(next, Some(Phase::ParkedBuilt { .. })));
    let (next, acts) = Phase::Building {
        prep: (),
        output: spec(),
    }
    .transition(Event::BuildEnded { ok: false });
    assert!(next.is_none());
    assert_eq!(acts, vec![Act::Red]);
}

/// [D] A runner with no views (M5) never builds first: the plan's build is not done, the job runs whole. The same for a
/// stage with no output keys.
#[test]
fn a_build_that_cannot_be_done_runs_whole() {
    let (next, acts) = listed(Some(spec())).transition(plan(false, true, false, false));
    assert!(next.is_none());
    assert_eq!(acts, vec![Act::Launch { argv: false }]);
    let (next, acts) = listed(None).transition(plan(false, true, false, true));
    assert!(next.is_none());
    assert_eq!(acts, vec![Act::Launch { argv: false }]);
}

/// [D] The deadline of a parked attempt runs it whole; a plan that asks to build again after the build runs whole too.
#[test]
fn a_deadline_or_a_second_build_runs_whole() {
    for p in [listed(None), Phase::ParkedBuilt { prep: (), since: 1 }] {
        let (next, acts) = p.transition(Event::Deadline);
        assert!(next.is_none());
        assert_eq!(acts, vec![Act::Launch { argv: false }]);
    }
    let (next, acts) =
        Phase::ParkedBuilt { prep: (), since: 1 }.transition(plan(false, true, false, true));
    assert!(next.is_none());
    assert_eq!(acts, vec![Act::Launch { argv: false }]);
}

/// [D] An event that does not belong to the state changes nothing: a plan while it builds, a build's end while it waits.
#[test]
fn a_foreign_event_changes_nothing() {
    let (next, acts) = Phase::Building {
        prep: (),
        output: spec(),
    }
    .transition(plan(true, false, false, true));
    assert!(matches!(next, Some(Phase::Building { .. })));
    assert!(acts.is_empty());
    let (next, acts) = listed(None).transition(Event::BuildEnded { ok: true });
    assert!(matches!(next, Some(Phase::ParkedListed { .. })));
    assert!(acts.is_empty());
}

fn any_phase() -> impl Strategy<Value = Phase<()>> {
    prop_oneof![
        any::<bool>().prop_map(|o| listed(o.then(spec))),
        Just(Phase::Building {
            prep: (),
            output: spec()
        }),
        Just(Phase::Hashing { prep: () }),
        Just(Phase::ParkedBuilt { prep: (), since: 1 }),
    ]
}

fn any_event() -> impl Strategy<Value = Event> {
    prop_oneof![
        (any::<bool>(), any::<bool>(), any::<bool>(), any::<bool>())
            .prop_map(|(s, b, a, c)| plan(s, b, a, c)),
        any::<bool>().prop_map(|ok| Event::BuildEnded { ok }),
        Just(Event::Hashed),
        Just(Event::Deadline),
        Just(Event::Stop),
        Just(Event::Restart),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    // [P] whatever the events: a state that is not an end says what it waits for; the plain end of the round trip (the
    // build's end, the hashing's end, the deadline) ends every sequence; stop and a restart end every state, each with
    // its one act, and a restart of an attempt that is gone has nothing to do.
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
            let (stop, acts) = p.transition(Event::Stop);
            prop_assert!(stop.is_none());
            prop_assert_eq!(acts, vec![Act::Cancelled]);
        }
    }

    #[test]
    fn the_round_trip_always_ends_and_a_restart_ends_every_state(
        start in any_phase(),
        events in proptest::collection::vec(any_event(), 0..12),
    ) {
        let mut state = Some(start);
        for ev in events {
            let Some(p) = state.take() else { break };
            state = p.transition(ev).0;
        }
        // restart: one act, no state; a second restart finds no attempt
        if let Some(p) = state {
            let (r, acts) = p.transition(Event::Restart);
            prop_assert!(r.is_none());
            prop_assert_eq!(acts, vec![Act::Restarted]);
        }
        // the plain end of the round trip
        let mut state = Some(Phase::Building { prep: (), output: spec() });
        for ev in [Event::BuildEnded { ok: true }, Event::Hashed, Event::Deadline] {
            let Some(p) = state.take() else { break };
            state = p.transition(ev).0;
        }
        prop_assert!(state.is_none());
    }
}
