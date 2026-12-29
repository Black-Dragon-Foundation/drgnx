//! The bus's rows: resume, resync (behind, instance, new), coalescing, the cause rule, the restart, the bounds, a
//! duplicate publish, and the wake-up. Pattern D (pure: memory only, no clock, no process; every version is a parameter).

use std::collections::BTreeSet;
use straumr::{
    Bus, Cause, Change, Cursor, Delivery, Delta, Limits, Pushed, Reason, StoreId, Subscription,
};

fn store(s: &str) -> StoreId {
    StoreId::from(s)
}

fn ids(v: &[&str]) -> BTreeSet<String> {
    v.iter().map(|s| s.to_string()).collect()
}

fn job(version: u64, id: &str) -> Change {
    Change::new(
        store("jobs"),
        "i1".into(),
        version,
        None,
        Delta::Jobs {
            ids: ids(&[id]),
            checks: ids(&[]),
        },
    )
}

fn job_delta(jobs: &[&str], checks: &[&str]) -> Delta {
    Delta::Jobs {
        ids: ids(jobs),
        checks: ids(checks),
    }
}

// [D] pure (D8): two job deltas join into one that names both sets of jobs and both sets of checks, and the checks are
// entities of it too
#[test]
fn joins_checks_of_two_job_deltas() {
    let mut a = job_delta(&["j1"], &["c1"]);
    let b = job_delta(&["j2"], &["c2"]);
    assert!(a.join(&b));
    assert_eq!(a, job_delta(&["j1", "j2"], &["c1", "c2"]));
    assert_eq!(a.entities().count(), 4, "jobs and checks are named");
}

// [D] pure: two changes of the list of open projects join into one that names both
#[test]
fn two_changes_of_the_open_projects_join_and_name_both() {
    let of = |v: &[&str]| Delta::Projects { ids: ids(v) };
    let mut a = of(&["p1"]);
    assert!(a.join(&of(&["p2"])));
    assert_eq!(a, of(&["p1", "p2"]));
    assert_eq!(a.entities().collect::<Vec<_>>(), ["p1", "p2"]);
    assert!(!a.join(&Delta::Stalls { ids: ids(&["p3"]) }));
}

fn at(s: &str, instance: &str, version: u64) -> Cursor {
    Cursor {
        store: store(s),
        instance_id: instance.into(),
        version,
    }
}

fn drain(s: &mut Subscription) -> Vec<Delivery> {
    std::iter::from_fn(|| s.try_next()).collect()
}

fn versions(d: &[Delivery]) -> Vec<u64> {
    d.iter()
        .filter_map(|d| match d {
            Delivery::Change(c) => Some(c.version),
            Delivery::Resync(_) => None,
        })
        .collect()
}

// [D] pure
#[test]
fn a_subscriber_gets_every_change_after_its_cursor_in_order_and_resumes_from_it() {
    let bus = Bus::new(Limits::default());
    bus.register(store("jobs"), "i1", 0);
    let mut sub = bus.subscribe([at("jobs", "i1", 0)]);
    for v in 1..=3 {
        bus.publish(job(v, &format!("j{v}")));
    }
    assert_eq!(versions(&drain(&mut sub)), vec![1, 2, 3]);
    // it goes away with its cursor at 3; two more commits; it comes back from 3
    let cursor = sub.cursors().next().unwrap().clone();
    assert_eq!(cursor.version, 3);
    drop(sub);
    bus.publish(job(4, "j4"));
    bus.publish(job(5, "j5"));
    let mut sub = bus.subscribe([cursor]);
    assert_eq!(versions(&drain(&mut sub)), vec![4, 5]);
    assert!(drain(&mut sub).is_empty(), "each change once");
}

// [D] pure
#[test]
fn a_new_cursor_and_another_instance_get_one_resync_to_the_head() {
    let mut resyncs = 0;
    for cursor in [Cursor::start(store("jobs")), at("jobs", "old", 2)] {
        let bus = Bus::new(Limits::default());
        bus.register(store("jobs"), "i1", 0);
        bus.publish(job(1, "a"));
        bus.publish(job(2, "b"));
        let mut sub = bus.subscribe([cursor]);
        let got = drain(&mut sub);
        assert_eq!(got.len(), 1);
        let Delivery::Resync(r) = &got[0] else {
            panic!("a resync, not {:?}", got[0]);
        };
        assert_eq!(r.reason, Reason::InstanceChanged);
        assert_eq!(r.head, at("jobs", "i1", 2));
        bus.publish(job(3, "c"));
        assert_eq!(versions(&drain(&mut sub)), vec![3], "then it continues");
        // a replay of 3 is a duplicate: nothing more
        bus.publish(job(3, "c"));
        assert!(drain(&mut sub).is_empty());
        resyncs += bus.metrics().resync_instance;
    }
    assert_eq!(resyncs, 2);
}

// [D] pure
#[test]
fn a_cursor_behind_the_ring_gets_a_behind_resync_and_the_owner_is_never_blocked() {
    let bus = Bus::new(Limits {
        max_changes: 2,
        ..Limits::default()
    });
    bus.register(store("jobs"), "i1", 0);
    let mut sub = bus.subscribe([at("jobs", "i1", 0)]);
    // changes of other kinds cannot be joined, so the ring has to drop
    let kinds = [
        job_delta(&["a"], &[]),
        Delta::Sessions { ids: ids(&["b"]) },
        job_delta(&["c"], &[]),
        Delta::Sessions { ids: ids(&["d"]) },
        job_delta(&["e"], &[]),
    ];
    for (i, delta) in kinds.into_iter().enumerate() {
        let pushed = bus.publish(Change::new(
            store("jobs"),
            "i1".into(),
            i as u64 + 1,
            None,
            delta,
        ));
        assert_eq!(
            pushed,
            Pushed::Kept,
            "a publish never waits for a subscriber"
        );
    }
    assert_eq!(bus.held(&store("jobs")).unwrap().0, 2);
    let got = drain(&mut sub);
    let Delivery::Resync(r) = &got[0] else {
        panic!("the first delivery is a resync: {got:?}");
    };
    assert_eq!(r.reason, Reason::Behind);
    assert_eq!(r.head.version, 5);
    assert_eq!(got.len(), 1);
    assert_eq!(bus.metrics().resync_behind, 1);
    assert!(bus.metrics().dropped >= 3);
}

// [D] pure
#[test]
fn a_ring_over_its_bound_joins_deltas_per_entity_before_it_drops_any() {
    let bus = Bus::new(Limits {
        max_changes: 3,
        ..Limits::default()
    });
    bus.register(store("jobs"), "i1", 0);
    for v in 1..=10 {
        bus.publish(job(v, &format!("j{}", v % 4)));
    }
    assert_eq!(bus.held(&store("jobs")).unwrap().0, 3);
    let m = bus.metrics();
    assert_eq!(m.dropped, 0, "kind-alike deltas are joined, not dropped");
    assert_eq!(m.coalesced, 7);
    // a cursor at 1 still resumes: it gets the joined entry, which names every entity the commits after 1 wrote
    let mut sub = bus.subscribe([at("jobs", "i1", 1)]);
    let got = drain(&mut sub);
    let mut seen = BTreeSet::new();
    for d in &got {
        let Delivery::Change(c) = d else {
            panic!("no resync: {d:?}");
        };
        seen.extend(c.delta.entities().map(str::to_string));
    }
    assert_eq!(seen, ids(&["j0", "j1", "j2", "j3"]));
    assert_eq!(sub.cursors().next().unwrap().version, 10);
}

// [D] pure
#[test]
fn a_ring_over_its_bytes_holds_less_than_its_bound() {
    let bus = Bus::new(Limits {
        max_bytes: 600,
        ..Limits::default()
    });
    bus.register(store("jobs"), "i1", 0);
    for v in 1..=200 {
        bus.publish(job(v, &format!("job-with-a-long-id-{v}")));
    }
    let (_, bytes) = bus.held(&store("jobs")).unwrap();
    assert!(bytes <= 600, "{bytes} bytes held");
}

// [D] pure
#[test]
fn a_change_waits_for_its_cause_and_a_subscriber_that_does_not_follow_the_cause_does_not_wait() {
    let bus = Bus::new(Limits::default());
    bus.register(store("jobs"), "i1", 0);
    bus.register(store("records"), "r1", 0);
    // a job result writes a record: the record's change names the job change that caused it
    let record = Change::new(
        store("records"),
        "r1".into(),
        1,
        Some(Cause {
            store: store("jobs"),
            version: 2,
        }),
        Delta::Records { ids: ids(&["t1"]) },
    );
    bus.publish(record);
    let mut both = bus.subscribe([at("jobs", "i1", 0), at("records", "r1", 0)]);
    let mut only = bus.subscribe([at("records", "r1", 0)]);
    assert_eq!(versions(&drain(&mut only)), vec![1], "no cause to wait for");
    assert!(drain(&mut both).is_empty(), "the record waits for job 2");
    assert_eq!(
        both.waiting(),
        vec![(
            store("records"),
            Cause {
                store: store("jobs"),
                version: 2
            }
        )],
        "and says what for"
    );
    bus.publish(job(1, "a"));
    assert_eq!(
        versions(&drain(&mut both)),
        vec![1],
        "job 1 is not the cause yet"
    );
    assert!(both.waiting().len() == 1);
    bus.publish(job(2, "b"));
    let order: Vec<(String, u64)> = drain(&mut both)
        .into_iter()
        .map(|d| match d {
            Delivery::Change(c) => (c.store.0, c.version),
            Delivery::Resync(_) => panic!("no resync"),
        })
        .collect();
    assert_eq!(
        order,
        vec![("jobs".to_string(), 2), ("records".to_string(), 1)],
        "the cause first"
    );
    assert!(both.waiting().is_empty());
}

// [D] pure (the property test's case: records 2 waits for history 1, history 2 for records 2; history's ring goes over
// its bound and joins its oldest two)
#[test]
fn a_join_never_gives_an_older_change_a_cause_it_did_not_have() {
    let bus = Bus::new(Limits {
        max_changes: 3,
        ..Limits::default()
    });
    bus.register(store("records"), "r1", 0);
    bus.register(store("history"), "h1", 0);
    let mut sub = bus.subscribe([at("records", "r1", 0), at("history", "h1", 0)]);
    let cause = |s: &str, version| {
        Some(Cause {
            store: store(s),
            version,
        })
    };
    let rec = |v: u64, cause| {
        let delta = Delta::Records {
            ids: ids(&[&format!("t{v}")]),
        };
        Change::new(store("records"), "r1".into(), v, cause, delta)
    };
    let hist = |v: u64, cause| {
        let delta = Delta::Presence {
            keys: ids(&[&format!("d{v}")]),
        };
        Change::new(store("history"), "h1".into(), v, cause, delta)
    };
    bus.publish(hist(1, None));
    bus.publish(rec(1, None));
    bus.publish(rec(2, cause("history", 1)));
    bus.publish(hist(2, cause("records", 2)));
    bus.publish(hist(3, None));
    bus.publish(hist(4, None));
    drain(&mut sub);
    assert!(
        sub.waiting().is_empty(),
        "nothing waits: {:?}",
        sub.waiting()
    );
    assert!(
        sub.lag().iter().all(|(_, a)| *a == 0),
        "caught up: {:?}",
        sub.lag()
    );
}

// [D] pure
#[test]
fn a_subscriber_piled_up_behind_a_cause_resyncs() {
    let bus = Bus::new(Limits {
        max_held: 2,
        ..Limits::default()
    });
    bus.register(store("jobs"), "i1", 0);
    bus.register(store("records"), "r1", 0);
    let mut sub = bus.subscribe([at("jobs", "i1", 0), at("records", "r1", 0)]);
    for v in 1..=4 {
        let cause = (v == 1).then(|| Cause {
            store: store("jobs"),
            version: 9,
        });
        bus.publish(Change::new(
            store("records"),
            "r1".into(),
            v,
            cause,
            Delta::Records {
                ids: ids(&[&format!("t{v}")]),
            },
        ));
    }
    let got = drain(&mut sub);
    let [Delivery::Resync(r)] = got.as_slice() else {
        panic!("one resync: {got:?}");
    };
    assert_eq!(
        (r.store.clone(), r.reason),
        (store("records"), Reason::Behind)
    );
    assert_eq!(r.head.version, 4);
}

// [D] pure
#[test]
fn a_restarted_hub_resumes_a_cursor_at_the_owners_version_and_resyncs_any_other_once() {
    let first = Bus::new(Limits::default());
    first.register(store("jobs"), "i1", 0);
    first.publish(job(1, "a"));
    first.publish(job(2, "b"));
    // the hub starts again: rings are empty, the owner registers with what its file says
    let bus = Bus::new(Limits::default());
    bus.register(store("jobs"), "i1", 2);
    let mut caught_up = bus.subscribe([at("jobs", "i1", 2)]);
    let mut behind = bus.subscribe([at("jobs", "i1", 1)]);
    let mut other = bus.subscribe([at("jobs", "i0", 2)]);
    assert!(drain(&mut caught_up).is_empty(), "it resumes");
    let b = drain(&mut behind);
    assert!(matches!(
        b.as_slice(),
        [Delivery::Resync(r)] if r.reason == Reason::Behind && r.head.version == 2
    ));
    let o = drain(&mut other);
    assert!(matches!(
        o.as_slice(),
        [Delivery::Resync(r)] if r.reason == Reason::InstanceChanged
    ));
    // once: a second drain finds nothing, and the next commit reaches all three
    assert!(drain(&mut behind).is_empty() && drain(&mut other).is_empty());
    bus.publish(job(3, "c"));
    for s in [&mut caught_up, &mut behind, &mut other] {
        assert_eq!(versions(&drain(s)), vec![3]);
    }
    // registering again at the same place keeps the ring
    bus.register(store("jobs"), "i1", 3);
    assert_eq!(bus.held(&store("jobs")).unwrap().0, 1);
    // an owner that comes back as another instance starts the ring over: everyone resyncs
    bus.register(store("jobs"), "i2", 0);
    assert!(matches!(
        drain(&mut caught_up).as_slice(),
        [Delivery::Resync(r)] if r.reason == Reason::InstanceChanged
    ));
}

// [D] pure
#[test]
fn a_skipped_version_starts_the_ring_over_so_nobody_is_served_across_the_gap() {
    let bus = Bus::new(Limits::default());
    bus.register(store("jobs"), "i1", 0);
    bus.publish(job(1, "a"));
    let mut sub = bus.subscribe([at("jobs", "i1", 1)]);
    assert_eq!(bus.publish(job(3, "c")), Pushed::Restarted);
    let got = drain(&mut sub);
    assert!(matches!(
        got.as_slice(),
        [Delivery::Resync(r)] if r.reason == Reason::Behind
    ));
}

// [D] pure
#[test]
fn a_duplicate_publish_changes_nothing_and_stores_take_turns() {
    let bus = Bus::new(Limits::default());
    bus.register(store("jobs"), "i1", 0);
    bus.register(store("records"), "r1", 0);
    bus.publish(job(1, "a"));
    assert_eq!(bus.publish(job(1, "a")), Pushed::Duplicate);
    assert_eq!(bus.metrics().duplicates, 1);
    for v in 2..=3 {
        bus.publish(job(v, "x"));
    }
    bus.publish(Change::new(
        store("records"),
        "r1".into(),
        1,
        None,
        Delta::Records { ids: ids(&["t"]) },
    ));
    let mut sub = bus.subscribe([at("jobs", "i1", 0), at("records", "r1", 0)]);
    let stores: Vec<String> = drain(&mut sub)
        .into_iter()
        .map(|d| match d {
            Delivery::Change(c) => c.store.0,
            Delivery::Resync(_) => panic!("no resync"),
        })
        .collect();
    assert_eq!(
        stores,
        ["jobs", "records", "jobs", "jobs"],
        "no store starves another"
    );
}

// [D] pure (an async wait on the wake-up: no timer)
#[test]
fn next_waits_for_the_bus_and_wakes_on_a_publish() {
    let ex = saman::Executor::new(1).unwrap();
    ex.block_on(async {
        let bus = Bus::new(Limits::default());
        bus.register(store("jobs"), "i1", 0);
        let mut sub = bus.subscribe([at("jobs", "i1", 0)]);
        let publisher = bus.clone();
        let wait = sub.next();
        tokio::pin!(wait);
        // nothing yet: the future is pending; a publish from another handle wakes it
        assert!(futures_poll(&mut wait).is_none());
        publisher.publish(job(1, "a"));
        let Delivery::Change(c) = wait.await else {
            panic!("a change");
        };
        assert_eq!(c.version, 1);
    });
}

// [D] pure
#[test]
fn streams_deltas_join_by_stream() {
    let mut a = Delta::Streams {
        streams: ids(&["1"]),
        docs: ids(&["d1"]),
    };
    let b = Delta::Streams {
        streams: ids(&["2"]),
        docs: ids(&["d2"]),
    };
    assert!(a.same_kind(&b));
    assert!(a.join(&b), "two stream deltas join");
    assert_eq!(
        a,
        Delta::Streams {
            streams: ids(&["1", "2"]),
            docs: ids(&["d1", "d2"]),
        },
        "the union of both sets"
    );
    assert_eq!(a.entities().count(), 4, "streams and documents are named");
    let mut jobs = job_delta(&["j"], &[]);
    assert!(!jobs.join(&b), "another kind never joins");
    assert!(!a.join(&Delta::Snapshot));
}

// [D] pure
#[test]
fn docs_deltas_join_and_a_full_ring_of_them_never_waits() {
    let mut a = Delta::Docs { ids: ids(&["1"]) };
    assert!(a.join(&Delta::Docs { ids: ids(&["2"]) }));
    assert_eq!(
        a,
        Delta::Docs {
            ids: ids(&["1", "2"])
        },
        "the union"
    );
    assert_eq!(a.entities().count(), 2, "the documents are named");
    assert!(!a.join(&job_delta(&["1"], &[])));
    // the editor's document store: a ring of 2 and 10 edits, published with no reader
    let bus = Bus::new(Limits {
        max_changes: 2,
        ..Limits::default()
    });
    let owner = straumr::Volatile::new(&bus, "docs", "i1".into());
    let mut slow = bus.subscribe([owner.cursor()]);
    for n in 0..10 {
        owner.transition(Delta::Docs {
            ids: ids(&[&n.to_string()]),
        });
    }
    let got = drain(&mut slow);
    let last = got.last().map(|d| match d {
        Delivery::Change(c) => c.version,
        Delivery::Resync(r) => r.head.version,
    });
    assert_eq!(
        last,
        Some(10),
        "the slow subscriber ends at the owner's version"
    );
}

fn pressure(store: &str, state: &str, at_ms: u64) -> Delta {
    Delta::Pressure {
        store: store.into(),
        state: state.into(),
        why: (state != "normal").then(|| "commits take 400 ms".to_owned()),
        at_ms,
    }
}

// [D] pure
/// A store's pressure is a fact on the bus: two of them join into the newer, and a reader takes each ring's newest change
/// from the bus (`last`, `lasts_of`), asking no owner.
#[test]
fn a_pressure_fact_joins_to_the_newer_and_the_bus_gives_each_stores_last() {
    let mut old = pressure("code/a.db", "elevated", 10);
    assert!(old.join(&pressure("code/a.db", "saturated", 20)));
    assert_eq!(old, pressure("code/a.db", "saturated", 20), "the newer one");
    assert_eq!(old.entities().count(), 0, "it names no entity");
    assert!(!old.join(&job_delta(&["1"], &[])));

    let bus = Bus::new(Limits::default());
    assert!(bus.last(&"store-pressure/code/a.db".into()).is_none());
    let a = straumr::Volatile::new(&bus, "store-pressure/code/a.db", "i1".into());
    let v = straumr::Volatile::new(&bus, "store-pressure/vectors/v.db", "i2".into());
    let other = straumr::Volatile::new(&bus, "docs", "i3".into());
    assert!(
        bus.last(&"store-pressure/code/a.db".into()).is_none(),
        "registered, nothing published: no fact"
    );
    a.transition(pressure("code/a.db", "elevated", 10));
    a.transition(pressure("code/a.db", "normal", 30));
    v.transition(pressure("vectors/v.db", "saturated", 25));
    other.transition(Delta::Docs { ids: ids(&["1"]) });
    let last = bus.last(&"store-pressure/code/a.db".into()).unwrap();
    assert_eq!(last.version, 2);
    assert_eq!(last.delta, pressure("code/a.db", "normal", 30));
    let facts = bus.lasts_of("store-pressure/");
    assert_eq!(facts.len(), 2, "{facts:?}");
    assert_eq!(facts[0].delta, pressure("code/a.db", "normal", 30));
    assert_eq!(facts[1].delta, pressure("vectors/v.db", "saturated", 25));
}

// [D] pure
/// Catches: a store that registers after the subscription began and that the other bus never hears of, and a store that comes
/// back to the bus which it came from.
#[test]
fn a_subscription_to_all_but_some_stores_takes_a_later_store_too() {
    let bus = Bus::new(Limits::default());
    let early = straumr::Volatile::new(&bus, "early", "i1".into());
    let theirs = straumr::Volatile::new(&bus, "theirs", "i2".into());
    let mut sub = bus.subscribe_all_but([store("theirs")]);
    let head = |d: Option<Delivery>| match d {
        Some(Delivery::Resync(r)) => (r.store, r.head.version),
        other => panic!("no resync: {other:?}"),
    };
    assert_eq!(head(sub.try_next()), (store("early"), 0));
    assert!(sub.try_next().is_none());

    theirs.transition(job_delta(&["1"], &[]));
    assert!(sub.try_next().is_none(), "a store that it does not follow");
    let late = straumr::Volatile::new(&bus, "late", "i3".into());
    late.transition(job_delta(&["2"], &[]));
    assert_eq!(head(sub.try_next()), (store("late"), 1));
    early.transition(job_delta(&["3"], &[]));
    match sub.try_next() {
        Some(Delivery::Change(c)) => assert_eq!((c.store, c.version), (store("early"), 1)),
        other => panic!("no change: {other:?}"),
    }
    assert!(sub.try_next().is_none());
}

/// Polls F once without a waker that does anything: Some when it is ready.
fn futures_poll<F: std::future::Future + Unpin>(f: &mut F) -> Option<F::Output> {
    let waker = std::task::Waker::noop();
    let mut cx = std::task::Context::from_waker(waker);
    match std::pin::Pin::new(f).poll(&mut cx) {
        std::task::Poll::Ready(v) => Some(v),
        std::task::Poll::Pending => None,
    }
}
