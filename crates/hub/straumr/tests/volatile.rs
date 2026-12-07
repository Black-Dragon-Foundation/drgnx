//! A store kept in memory: the owner's versions count from 1 under the instance it was made with, and a subscriber of
//! another instance (an earlier run of the hub) hears one resync.

use std::collections::BTreeSet;
use straumr::{Bus, Cursor, Delivery, Delta, Limits, Reason, StoreId, Volatile};

fn names(n: &[&str]) -> BTreeSet<String> {
    n.iter().map(|s| s.to_string()).collect()
}

// [D] pure
#[test]
fn each_transition_is_the_next_version_under_the_instance_it_was_made_with() {
    let bus = Bus::new(Limits::default());
    let machines = Volatile::new(&bus, "machines", "run-1".into());
    let mut sub = bus.subscribe([Cursor {
        store: StoreId::from("machines"),
        instance_id: "run-1".into(),
        version: 0,
    }]);
    assert!(sub.try_next().is_none(), "at the head: nothing to hear");
    machines.transition(Delta::Machines {
        names: names(&["a"]),
    });
    machines.transition(Delta::Machines {
        names: names(&["b"]),
    });
    let mut seen = vec![];
    while let Some(Delivery::Change(c)) = sub.try_next() {
        seen.push((
            c.version,
            c.instance_id,
            c.delta.entities().map(str::to_string).collect::<Vec<_>>(),
        ));
    }
    assert_eq!(
        seen,
        vec![
            (1, "run-1".to_string(), vec!["a".to_string()]),
            (2, "run-1".to_string(), vec!["b".to_string()]),
        ]
    );
}

// [D] pure
#[test]
fn a_subscriber_of_an_earlier_run_hears_one_resync_to_the_head() {
    let bus = Bus::new(Limits::default());
    let runners = Volatile::new(&bus, "runners", "run-2".into());
    runners.transition(Delta::Runners {
        names: names(&["r1"]),
    });
    let mut sub = bus.subscribe([Cursor {
        store: StoreId::from("runners"),
        instance_id: "run-1".into(),
        version: 7,
    }]);
    match sub.try_next() {
        Some(Delivery::Resync(r)) => {
            assert_eq!(r.reason, Reason::InstanceChanged);
            assert_eq!((r.head.instance_id.as_str(), r.head.version), ("run-2", 1));
        }
        other => panic!("a resync was due, got {other:?}"),
    }
    assert!(sub.try_next().is_none(), "one resync, nothing after it");
}
