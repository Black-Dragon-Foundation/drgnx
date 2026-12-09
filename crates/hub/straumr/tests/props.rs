//! The state rule's property test for the bus's state (the rings and the cursors; AGENTS.md "State: one owner, one
//! writer"). Pattern D (pure: memory only, no clock, no process).
//!
//! Random sequences of: an owner publishes (with a cause in another store's past, or without), an owner replays a
//! version, a subscriber drains, a subscriber disconnects and resumes from its cursors, the hub restarts (rings gone, the
//! owners register again with the version and instance their files hold), an owner is made again (a new instance).
//! After every drain:
//!
//! 1. in one store a subscriber's versions only go up, and after a resync it continues from the head;
//! 2. every store whose cursor is behind its head has a reason: its next change waits for a cause the subscriber has not
//!    applied, and that cause names a followed store (a non-terminal state has a reason);
//! 3. nothing is lost: every entity an owner published after a subscriber's last resync is in what it was delivered;
//! 4. a drain twice in a row finds nothing the second time (a restart, a reconnect and a resync are idempotent).
//!
//! And after every publish the ring is inside its bounds (an owner is never made to hold more). At the end of a sequence
//! with no store made again, everything has ended: every subscriber is caught up and nothing waits (stop works from
//! every state: a dropped subscription holds nothing, which is every `Reconnect` here).

use proptest::prelude::*;
use std::collections::BTreeSet;
use straumr::{Bus, Cause, Change, Cursor, Delivery, Delta, Limits, StoreId, Subscription};

const STORES: [&str; 3] = ["jobs", "records", "history"];
const LIMITS: Limits = Limits {
    max_changes: 4,
    max_bytes: 400,
    max_held: 3,
};

#[derive(Clone, Debug)]
enum Op {
    Publish {
        store: usize,
        entity: u8,
        cause: Option<(u8, u8)>,
    },
    Replay(usize),
    Drain(usize),
    Reconnect(usize),
    Restart,
    Remake(usize),
}

fn op() -> impl Strategy<Value = Op> {
    prop_oneof![
        6 => (0..3usize, any::<u8>(), proptest::option::of((0u8..2, any::<u8>())))
            .prop_map(|(store, entity, cause)| Op::Publish { store, entity, cause }),
        1 => (0..3usize).prop_map(Op::Replay),
        4 => (0..2usize).prop_map(Op::Drain),
        2 => (0..2usize).prop_map(Op::Reconnect),
        1 => Just(Op::Restart),
        1 => (0..3usize).prop_map(Op::Remake),
    ]
}

fn id(i: usize) -> StoreId {
    StoreId::from(STORES[i])
}

fn delta(store: usize, entity: &str) -> Delta {
    let set: BTreeSet<String> = [entity.to_string()].into();
    match store {
        0 => Delta::Jobs {
            ids: set,
            checks: BTreeSet::new(),
        },
        1 => Delta::Records { ids: set },
        _ => Delta::Presence { keys: set },
    }
}

/// What the owners hold, as their files would.
struct Owners {
    instance: [String; 3],
    version: [u64; 3],
    log: [Vec<(u64, String)>; 3],
    made: [u32; 3],
}

impl Owners {
    fn new() -> Owners {
        Owners {
            instance: [0, 1, 2].map(|i| format!("{}-0", STORES[i])),
            version: [0; 3],
            log: [vec![], vec![], vec![]],
            made: [0; 3],
        }
    }
}

struct Sub {
    sub: Subscription,
    seen: [BTreeSet<String>; 3],
    since: [u64; 3],
    last: [u64; 3],
}

impl Sub {
    fn new(bus: &Bus) -> Sub {
        Sub {
            sub: bus.subscribe((0..3).map(|i| Cursor::start(id(i)))),
            seen: Default::default(),
            since: [0; 3],
            last: [0; 3],
        }
    }

    fn index(c: &StoreId) -> usize {
        STORES.iter().position(|s| *s == c.as_str()).unwrap()
    }

    fn drain(&mut self) {
        while let Some(d) = self.sub.try_next() {
            match d {
                Delivery::Change(c) => {
                    let i = Sub::index(&c.store);
                    assert!(c.version > self.last[i], "{} only goes up", STORES[i]);
                    self.last[i] = c.version;
                    self.seen[i].extend(c.delta.entities().map(str::to_string));
                }
                Delivery::Resync(r) => {
                    let i = Sub::index(&r.store);
                    self.since[i] = r.head.version;
                    self.last[i] = r.head.version;
                    self.seen[i].clear();
                }
            }
        }
    }

    fn check(&self, o: &Owners) {
        let waiting: Vec<_> = self.sub.waiting();
        for (store, ahead) in self.sub.lag() {
            if ahead > 0 {
                let w = waiting.iter().find(|(s, _)| *s == store);
                let (_, cause) =
                    w.unwrap_or_else(|| panic!("{store:?} is {ahead} behind with no reason"));
                let followed = self.sub.cursors().find(|c| c.store == cause.store);
                assert!(
                    followed.is_some_and(|c| c.version < cause.version),
                    "{store:?} waits for {cause:?}, which is applied or not followed"
                );
            }
        }
        for (i, name) in STORES.iter().enumerate() {
            let caught_up = self
                .sub
                .lag()
                .iter()
                .any(|(s, a)| s.as_str() == *name && *a == 0);
            let blocked = waiting.iter().any(|(s, _)| s.as_str() == *name);
            if caught_up && !blocked {
                let want: BTreeSet<&str> = o.log[i]
                    .iter()
                    .filter(|(v, _)| *v > self.since[i])
                    .map(|(_, e)| e.as_str())
                    .collect();
                let got: BTreeSet<&str> = self.seen[i].iter().map(String::as_str).collect();
                assert!(
                    want.is_subset(&got),
                    "{name}: published {want:?}, delivered {got:?}"
                );
            }
        }
    }
}

fn register_all(bus: &Bus, o: &Owners) {
    for i in 0..3 {
        bus.register(id(i), &o.instance[i], o.version[i]);
    }
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 128, ..ProptestConfig::default() })]

    // [D] property (memory only): the four invariants hold after every drain, the bounds after every publish, and
    // a sequence with no store made again ends caught up with nothing waiting
    #[test]
    fn the_bus_resumes_resyncs_waits_for_a_reason_and_ends(ops in proptest::collection::vec(op(), 1..60)) {
        let mut bus = Bus::new(LIMITS);
        let mut o = Owners::new();
        register_all(&bus, &o);
        let mut subs = [Sub::new(&bus), Sub::new(&bus)];
        let mut remade = false;
        for op in ops {
            match op {
                Op::Publish { store, entity, cause } => {
                    let cause = cause.and_then(|(k, v)| {
                        let other = (store + 1 + k as usize) % 3;
                        let head = o.version[other];
                        (head > 0).then(|| Cause {
                            store: id(other),
                            version: u64::from(v) % head + 1,
                        })
                    });
                    o.version[store] += 1;
                    let v = o.version[store];
                    let e = format!("e{}", entity % 6);
                    o.log[store].push((v, e.clone()));
                    bus.publish(Change::new(id(store), o.instance[store].clone(), v, cause, delta(store, &e)));
                    let (n, bytes) = bus.held(&id(store)).unwrap();
                    prop_assert!(n <= LIMITS.max_changes && bytes <= LIMITS.max_bytes, "{n} entries, {bytes} bytes");
                }
                Op::Replay(store) => {
                    if let Some((v, e)) = o.log[store].last().cloned() {
                        bus.publish(Change::new(id(store), o.instance[store].clone(), v, None, delta(store, &e)));
                    }
                }
                Op::Drain(i) => {
                    subs[i].drain();
                    subs[i].check(&o);
                    // idempotent: a second drain finds nothing
                    prop_assert!(subs[i].sub.try_next().is_none());
                }
                Op::Reconnect(i) => {
                    let cursors: Vec<Cursor> = subs[i].sub.cursors().cloned().collect();
                    subs[i].sub = bus.subscribe(cursors);
                }
                Op::Restart => {
                    let cursors: Vec<Vec<Cursor>> =
                        subs.iter().map(|s| s.sub.cursors().cloned().collect()).collect();
                    bus = Bus::new(LIMITS);
                    register_all(&bus, &o);
                    for (s, c) in subs.iter_mut().zip(cursors) {
                        s.sub = bus.subscribe(c);
                    }
                }
                Op::Remake(store) => {
                    // restored or cloned: a new instance, its version counting again from nothing
                    remade = true;
                    o.made[store] += 1;
                    o.instance[store] = format!("{}-{}", STORES[store], o.made[store]);
                    o.version[store] = 0;
                    o.log[store].clear();
                    bus.register(id(store), &o.instance[store], 0);
                }
            }
        }
        for s in &mut subs {
            s.drain();
            s.check(&o);
            prop_assert!(s.sub.try_next().is_none());
            if !remade {
                prop_assert!(s.sub.waiting().is_empty(), "everything ends: nothing waits");
                prop_assert!(s.sub.lag().iter().all(|(_, a)| *a == 0), "everything ends: caught up");
            }
        }
    }
}
