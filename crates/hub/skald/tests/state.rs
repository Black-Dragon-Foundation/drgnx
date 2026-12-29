//! test-pattern: a property test over random events, restarts included, and example rows; `skald::state`.

use proptest::prelude::*;
use skald::state::{Event, Reason, State, Step, transition};

/// An event with small numbers and few trees, so that both the fitting and the stale ones come up.
fn event() -> impl Strategy<Value = Event> {
    let op = 0..4u64;
    let tree = prop_oneof![Just("t1".to_owned()), Just("t2".to_owned())];
    prop_oneof![
        op.clone().prop_map(|op| Event::Add { op }),
        (op.clone(), tree.clone()).prop_map(|(op, tree)| Event::Fetched {
            op,
            commit: None,
            tree
        }),
        (op.clone(), tree).prop_map(|(op, tree)| Event::Yes { op, tree }),
        Just(Event::Cancel),
        op.clone().prop_map(|op| Event::Built { op }),
        op.clone().prop_map(|op| Event::Failed {
            op,
            why: Reason::Build("x".to_owned())
        }),
        (op.clone(), any::<bool>()).prop_map(|(op, shipped)| Event::Remove { op, shipped }),
        op.prop_map(|op| Event::Released { op }),
        Just(Event::Restart),
    ]
}

/// The answers that the world gives to STATE when all goes well.
fn answer(state: &State) -> Option<Event> {
    Some(match state {
        State::Asked { op, tree, .. } => Event::Yes {
            op: *op,
            tree: tree.clone(),
        },
        State::Working { op, step, .. } => match step {
            Step::Fetch => Event::Fetched {
                op: *op,
                commit: None,
                tree: "t1".to_owned(),
            },
            Step::Build { .. } => Event::Built { op: *op },
            Step::Release { .. } => Event::Released { op: *op },
        },
        _ => return None,
    })
}

proptest! {
    #[test]
    fn every_history_ends_stops_and_restarts(events in prop::collection::vec(event(), 0..40)) {
        let mut state = State::Absent;
        for e in events {
            let next = transition(&state, e.clone());
            // an installed version goes only by a removal that ended, or gives way to a version that the user said yes to
            if let Some(was) = state.installed()
                && next.installed() != Some(was)
            {
                prop_assert!(
                    matches!(e, Event::Released { .. } | Event::Built { .. }),
                    "{state:?} {e:?} {next:?}"
                );
            }
            state = next;
            // stop works from every state
            prop_assert!(transition(&state, Event::Cancel).at_rest());
            // a restart leaves nothing under way, and a second one changes nothing
            let once = transition(&state, Event::Restart);
            prop_assert!(once.at_rest());
            prop_assert_eq!(&transition(&once, Event::Restart), &once);
            prop_assert_eq!(once.installed(), state.installed());
            // with the world's answers it comes to rest in three steps at most
            let mut ahead = state.clone();
            for _ in 0..3 {
                if let Some(e) = answer(&ahead) {
                    ahead = transition(&ahead, e);
                }
            }
            prop_assert!(ahead.at_rest(), "{state:?} -> {ahead:?}");
        }
    }
}

#[test]
fn a_yes_for_another_tree_and_an_answer_of_an_old_operation_change_nothing() {
    let asked = State::Asked {
        op: 2,
        commit: None,
        tree: "t2".to_owned(),
        had: Some("t1".to_owned()),
    };
    let other = Event::Yes {
        op: 3,
        tree: "t1".to_owned(),
    };
    assert_eq!(transition(&asked, other), asked);
    let working = State::Working {
        op: 3,
        step: Step::Build {
            tree: "t2".to_owned(),
        },
        had: Some("t1".to_owned()),
    };
    assert_eq!(transition(&working, Event::Built { op: 2 }), working);
    let failed = transition(
        &working,
        Event::Failed {
            op: 3,
            why: Reason::Changed,
        },
    );
    assert_eq!(failed.installed(), Some(&"t1".to_owned()));
}
