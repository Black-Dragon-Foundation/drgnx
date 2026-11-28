//! The store's invariants over random sequences (the queue's review, 2026-11-28): submit, place, accept, verdicts,
//! lost links, reattach, grace ends, requeues, stops, waits, cards, the clock and restarts (twice, at any point).
//!
//! After every step:
//! 1. a job that ends drops its attempt's maps ([`Effect::Forget`]);
//! 2. a wait on machines names a machine that may still take the job (else the job has ended);
//! 3. a wait on machines has a deadline within the wait limit, a card none; past it the job ends; a need that ended
//!    without passing has ended its consumer;
//! 4. a stopped job is never ready, held or offered again;
//! 5. a restart reads back what was written, and a second restart changes nothing;
//! 6. a job is never placed where one of its artifacts is not;
//! 7. an end never changes.

use super::phase::{Class, Phase, Requeue, Site, Stop, Why};
use super::store::Store;
use super::testkit::*;
use super::transition::{Effect, Event};
use forseti::{Verdict, WaitReason};
use proptest::prelude::*;
use std::collections::{BTreeMap, BTreeSet};

/// The jobs a sequence works on: a command, one that needs it, the build of `k0`, and a consumer of `k0`.
const IDS: [&str; 4] = ["xj0", "xj1", "xb0", "xu0"];

#[derive(Clone, Debug)]
enum Op {
    Submit(usize),
    Place(usize, u8),
    Accept(usize),
    Verdict(usize, bool),
    Lost(usize, bool),
    Reattach(usize),
    GraceEnd(usize),
    Requeue(usize),
    Stop(usize),
    Waits(usize, u8),
    Card(usize, bool),
    Clock(u64),
    Restart,
}

fn op() -> impl Strategy<Value = Op> {
    let i = 0..IDS.len();
    prop_oneof![
        i.clone().prop_map(Op::Submit),
        (i.clone(), 0u8..3).prop_map(|(i, s)| Op::Place(i, s)),
        i.clone().prop_map(Op::Accept),
        (i.clone(), any::<bool>()).prop_map(|(i, p)| Op::Verdict(i, p)),
        (i.clone(), any::<bool>()).prop_map(|(i, g)| Op::Lost(i, g)),
        i.clone().prop_map(Op::Reattach),
        i.clone().prop_map(Op::GraceEnd),
        i.clone().prop_map(Op::Requeue),
        i.clone().prop_map(Op::Stop),
        (i.clone(), 0u8..3).prop_map(|(i, w)| Op::Waits(i, w)),
        (i, any::<bool>()).prop_map(|(i, y)| Op::Card(i, y)),
        (0u64..2 * LIMIT_S).prop_map(Op::Clock),
        Just(Op::Restart),
    ]
}

fn site(s: u8) -> Site {
    match s {
        0 => Site::Local,
        1 => Site::Runner("r1".into()),
        _ => Site::Runner("r2".into()),
    }
}

/// The wait W: every machine needs the user, one may still take it, or a card.
fn why(w: u8) -> Why {
    match w {
        0 => Why::Machines(vec![
            refusal(
                "r1",
                WaitReason::Benched,
                Class::NeedsUser("ratatoskr runner unbench r1".into()),
            ),
            refusal("local", WaitReason::Pinned, Class::Never),
        ]),
        1 => Why::Machines(vec![
            refusal(
                "r1",
                WaitReason::DesktopUnreachable { since: 0 },
                Class::Transient,
            ),
            refusal("local", WaitReason::Pinned, Class::Never),
        ]),
        _ => Why::Card(WaitReason::NotAllowed("drgnx jobs allow p image x".into())),
    }
}

fn snapshot(s: &Store) -> Vec<super::phase::Job> {
    s.jobs().cloned().collect()
}

struct Run {
    store: Store,
    c: urdr::Connection,
    now: u64,
    ends: BTreeMap<String, super::phase::End>,
    stopped: BTreeSet<String>,
}

impl Run {
    /// EV to job ID: an event its phase can't take changes nothing.
    fn apply(&mut self, id: &str, ev: Event) {
        let before = snapshot(&self.store);
        let was = self.store.get(id).map(|j| (j.phase.clone(), j.attempt));
        match self.store.apply(id, ev.clone(), &ctx(self.now)) {
            Err(_) => assert_eq!(
                snapshot(&self.store),
                before,
                "a refused {ev:?} changed nothing"
            ),
            Ok(fx) => {
                if let Some((p, attempt)) = &was
                    && p.ended().is_none()
                    && *attempt > 0
                    && self
                        .store
                        .get(id)
                        .is_some_and(|j| j.phase.ended().is_some())
                {
                    assert!(
                        fx.contains(&(id.to_string(), Effect::Forget { attempt: *attempt })),
                        "invariant 1: {id}'s end forgets its attempt: {fx:?}"
                    );
                }
                if matches!(ev, Event::Stop(_)) && was.is_some_and(|(p, _)| p.ended().is_none()) {
                    self.stopped.insert(id.to_string());
                }
            }
        }
    }

    fn step(&mut self, op: &Op) {
        match op {
            Op::Submit(i) => {
                let id = IDS[*i];
                if self.store.get(id).is_some() {
                    return;
                }
                let j = match *i {
                    1 => job(id, &["xj0"]),
                    2 => {
                        let (b, row) = build(id, "k0");
                        self.store.put_artifact(row);
                        b
                    }
                    3 => consumer(id, &["k0"]),
                    _ => job(id, &[]),
                };
                let need_held = j.spec.needs.iter().all(|n| self.store.get(&n.0).is_some());
                let r = self.store.submit(j, &ctx(self.now));
                assert_eq!(
                    r.is_ok(),
                    need_held,
                    "a need the store doesn't hold is refused: {r:?}"
                );
            }
            Op::Place(i, s) => {
                let id = IDS[*i];
                let site = site(*s);
                let Some(j) = self.store.get(id).cloned() else {
                    return;
                };
                let off = self
                    .store
                    .hosts_of(&j)
                    .is_some_and(|hosts| !hosts.contains(site.name()));
                let before = snapshot(&self.store);
                let r = self.store.apply(
                    id,
                    Event::Placed {
                        site,
                        attempt: j.attempt + 1,
                    },
                    &ctx(self.now),
                );
                if off {
                    assert!(r.is_err(), "invariant 6: {id} placed off its artifacts");
                    assert_eq!(snapshot(&self.store), before);
                }
            }
            Op::Accept(i) => self.apply(IDS[*i], Event::Accepted),
            Op::Verdict(i, pass) => {
                let v = if *pass { Verdict::Pass } else { Verdict::Red };
                self.apply(IDS[*i], Event::Verdict(v));
            }
            Op::Lost(i, grace) => {
                let until = grace.then_some(self.now + 600);
                self.apply(IDS[*i], Event::LinkLost { grace_until: until });
            }
            Op::Reattach(i) => self.apply(IDS[*i], Event::Reattached),
            Op::GraceEnd(i) => self.apply(IDS[*i], Event::GraceEnded),
            Op::Requeue(i) => self.apply(IDS[*i], Event::Requeued(Requeue::RunnerLost)),
            Op::Stop(i) => {
                let stop = Stop {
                    by: "you".into(),
                    at: self.now,
                };
                self.apply(IDS[*i], Event::Stop(stop));
            }
            Op::Waits(i, w) => self.apply(IDS[*i], Event::Waits(why(*w))),
            Op::Card(i, y) => self.apply(IDS[*i], Event::CardAnswered(*y)),
            Op::Clock(dt) => {
                self.now += dt;
                for id in IDS {
                    if self.store.get(id).is_some() {
                        self.apply(id, Event::Clock);
                    }
                }
            }
            Op::Restart => {
                let before = snapshot(&self.store);
                let mut back = reload(&mut self.store, &self.c);
                assert_eq!(
                    snapshot(&back),
                    before,
                    "invariant 5: a restart reads back what was written"
                );
                back.restart(&|_| false, &ctx(self.now));
                let once = snapshot(&back);
                let mut again = reload(&mut back, &self.c);
                again.restart(&|_| false, &ctx(self.now));
                assert_eq!(
                    snapshot(&again),
                    once,
                    "invariant 5: a second restart changes nothing"
                );
                self.store = again;
            }
        }
    }

    fn check(&mut self) {
        for j in self.store.jobs() {
            match &j.phase {
                Phase::Ready {
                    why: Why::Machines(each),
                    since,
                    deadline,
                } => {
                    assert!(
                        each.iter().any(|r| r.class == Class::Transient),
                        "invariant 2: {} waits only on the user: {each:?}",
                        j.id
                    );
                    let d = deadline.expect("invariant 3: a wait on machines has a deadline");
                    assert!(d <= since + LIMIT_S, "invariant 3: {d} within the limit");
                    assert!(
                        self.now <= d,
                        "invariant 3: {} waits past its deadline",
                        j.id
                    );
                }
                Phase::Ready {
                    why: Why::Card(_),
                    deadline,
                    ..
                } => assert_eq!(*deadline, None, "invariant 3: a card has no deadline"),
                _ => {}
            }
            for n in &j.spec.needs {
                let failed = self
                    .store
                    .get(&n.0)
                    .and_then(|need| need.phase.ended())
                    .is_some_and(|e| !matches!(e.verdict, Verdict::Pass | Verdict::Cached(_)));
                if failed {
                    assert!(
                        j.phase.ended().is_some(),
                        "invariant 3: {}'s need {} failed",
                        j.id,
                        n.0
                    );
                }
            }
            if self.stopped.contains(&j.id) {
                assert!(
                    !matches!(
                        j.phase,
                        Phase::Ready { .. } | Phase::Held(_) | Phase::Offered { .. }
                    ),
                    "invariant 4: stopped {} is {:?}",
                    j.id,
                    j.phase
                );
            }
            if let Some(e) = j.phase.ended() {
                let first = self.ends.entry(j.id.clone()).or_insert_with(|| e.clone());
                assert_eq!(first, e, "invariant 7: {}'s end never changes", j.id);
            } else {
                assert!(
                    !self.ends.contains_key(&j.id),
                    "invariant 7: {} ended, then came back",
                    j.id
                );
            }
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 64, ..ProptestConfig::default() })]

    // [D] property (temp runtime.db per case): the store's seven invariants hold after every step
    #[test]
    fn the_stores_invariants_hold_over_any_sequence(ops in proptest::collection::vec(op(), 1..40)) {
        let t = tempfile::tempdir().unwrap();
        let (_f, c) = db(t.path());
        let mut run = Run {
            store: Store::default(),
            c,
            now: 100,
            ends: BTreeMap::new(),
            stopped: BTreeSet::new(),
        };
        for op in &ops {
            run.step(op);
            run.check();
        }
    }
}
