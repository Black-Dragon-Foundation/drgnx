//! test-pattern: pure (no clock, no process): the stall ring's one writer, its rows and its changes on the bus.

use super::*;
use eykt::stall::Told;
use proptest::prelude::*;

fn stall(owner: &str, late_ms: u64) -> Input {
    Input::Told {
        at_ms: 1_000,
        told: Told::Stall {
            late_ms,
            unexplained: false,
            owner: owner.into(),
            line: format!("worker-0 in {owner} for {late_ms} ms"),
        },
    }
}

fn on_bus() -> (straumr::Bus, Stalls) {
    let bus = straumr::Bus::new(straumr::Limits::default());
    let s = Stalls::default();
    s.publish_to(&bus, "i".into());
    (bus, s)
}

/// The ids the last change of `stalls` named.
fn last_ids(bus: &straumr::Bus) -> Vec<String> {
    match bus.last(&straumr::StoreId::from("stalls")).map(|c| c.delta) {
        Some(straumr::Delta::Stalls { ids }) => ids.into_iter().collect(),
        other => panic!("no stalls change: {other:?}"),
    }
}

#[test]
fn a_stall_is_listed_going_then_ended_and_each_change_names_its_row() {
    let (bus, s) = on_bus();
    s.transition(stall("search:refresh", 400));
    let rows = s.list().stalls;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].id, 1);
    assert_eq!(rows[0].owner, "search:refresh");
    assert_eq!(rows[0].kind, StallKind::Held);
    assert_eq!(rows[0].late_ms, 400);
    assert_eq!(rows[0].state, StallState::Going);
    assert_eq!(last_ids(&bus), ["1"]);
    s.transition(Input::Told {
        at_ms: 2_000,
        told: Told::Ended { lasted_ms: 900 },
    });
    assert_eq!(
        s.list().stalls[0].state,
        StallState::Ended { lasted_ms: 900 }
    );
    assert_eq!(last_ids(&bus), ["1"]);
}

#[test]
fn a_machine_lateness_is_told_once_and_never_going() {
    let (bus, s) = on_bus();
    s.transition(Input::Told {
        at_ms: 5,
        told: Told::Late {
            late_ms: 700,
            line: "the machine did not run the hub".into(),
        },
    });
    let rows = s.list().stalls;
    assert_eq!(rows[0].kind, StallKind::Machine);
    assert_eq!(rows[0].owner, "machine");
    assert_eq!(rows[0].state, StallState::Told);
    assert_eq!(last_ids(&bus), ["1"]);
}

#[test]
fn the_ring_keeps_the_newest_rows_first() {
    let (_bus, s) = on_bus();
    for i in 0..(KEEP as u64 + 5) {
        s.transition(stall("t", i));
        s.transition(Input::Told {
            at_ms: 1,
            told: Told::Ended { lasted_ms: 1 },
        });
    }
    let ids: Vec<u64> = s.list().stalls.iter().map(|r| r.id).collect();
    assert_eq!(ids.len(), KEEP);
    assert_eq!(ids[0], KEEP as u64 + 5);
    assert!(ids.windows(2).all(|w| w[0] > w[1]), "{ids:?}");
}

#[test]
fn the_hub_stop_ends_a_going_stall_and_an_end_with_nothing_going_changes_nothing() {
    let (bus, s) = on_bus();
    s.transition(stall("t", 300));
    s.stop();
    assert_eq!(s.list().stalls[0].state, StallState::HubStopped);
    let head = bus.head(&straumr::StoreId::from("stalls"));
    s.stop();
    s.transition(Input::Told {
        at_ms: 1,
        told: Told::Ended { lasted_ms: 5 },
    });
    assert_eq!(bus.head(&straumr::StoreId::from("stalls")), head);
}

fn input() -> impl Strategy<Value = Option<Input>> {
    // None is a restart of the hub
    prop_oneof![
        (0u64..2_000, any::<bool>()).prop_map(|(late, unexplained)| Some(Input::Told {
            at_ms: 1,
            told: Told::Stall {
                late_ms: late,
                unexplained,
                owner: "t".into(),
                line: "l".into(),
            },
        })),
        (0u64..2_000).prop_map(|late| Some(Input::Told {
            at_ms: 1,
            told: Told::Late {
                late_ms: late,
                line: "l".into(),
            },
        })),
        (0u64..2_000).prop_map(|lasted| Some(Input::Told {
            at_ms: 1,
            told: Told::Ended { lasted_ms: lasted },
        })),
        Just(Some(Input::Stop)),
        Just(None),
    ]
}

proptest! {
    /// Over any events, restarts included: at most one stall is going, and it is the newest held row; ids grow and the
    /// ring keeps at most KEEP rows; a stop ends every state; a second stop and a restart's stop change nothing.
    #[test]
    fn the_ring_holds_its_invariants_over_any_events(events in proptest::collection::vec(input(), 0..200)) {
        let mut s = Stalls::default();
        for e in events {
            match e {
                Some(i) => s.transition(i),
                None => s = Stalls::default(),
            }
            let rows = s.list().stalls;
            prop_assert!(rows.len() <= KEEP);
            prop_assert!(rows.windows(2).all(|w| w[0].id > w[1].id));
            let going: Vec<&Stall> = rows.iter().filter(|r| r.state == StallState::Going).collect();
            prop_assert!(going.len() <= 1);
            if let Some(g) = going.first() {
                prop_assert!(g.kind != StallKind::Machine);
                prop_assert!(!g.owner.is_empty());
                let newest_held = rows.iter().find(|r| r.kind != StallKind::Machine).map(|r| r.id);
                prop_assert_eq!(Some(g.id), newest_held);
            }
            prop_assert!(rows.iter().all(|r| r.kind != StallKind::Machine || r.state == StallState::Told));
        }
        s.stop();
        let after = s.list();
        prop_assert!(after.stalls.iter().all(|r| r.state != StallState::Going));
        s.stop();
        prop_assert_eq!(s.list(), after);
    }
}
