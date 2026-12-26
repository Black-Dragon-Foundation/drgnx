//! The store's invariants over random sequences (the queue's review, 2026-11-28): submit, place, accept, verdicts,
//! lost links, reattach, grace ends, requeues, stops, waits, cards, the clock and restarts (twice, at any point).
//!
//! After every step:
//! 1. a job that ends drops its attempt's maps ([`Effect::Forget`]);
//! 2. a wait on machines names a machine that may still take the job (else the job has ended);
//! 3. a wait on machines has a deadline within the wait limit, a card and a wait the jobs ahead bound none; past it the
//!    job ends; a need that ended
//!    without passing has ended its consumer;
//! 4. a stopped job is never ready, held or offered again;
//! 5. a restart reads back what was written, and a second restart changes nothing;
//! 6. (retired: artifacts move between machines, so the job store keeps no presence; the artifact store's own property
//!    test holds the copies' rules, `runners::artifact`);
//! 7. an end never changes;
//! 9. a server (the user's, [`Kind::Server`]) only runs here, stops or has ended: a stop takes it from any of its
//!    phases, and a restart ends it unless its process lives;
//! 11. a runner's canary ([`Kind::Canary`]) is never held or ready: it enters offered, ends with its verdict, its loss or
//!     a stop, and a restart ends it from any phase.
//! 10. a job running or stopping here (not a server) has its room on the store, and one stopping here keeps it, and
//!     its phase, whatever the clock: it ends at its exit (its verdict) or at a restart that finds it gone.
//!
//! 12. a process and an exit are kept only for a job that ran here: [`Event::Launched`] and [`Event::Exited`] are taken
//!     while an attempt runs here and refused otherwise, and a restart reads them back.
//! 13. a job that ran (`How::Ran`) and did not pass has a failure in its end, whoever ended it (D1).
//! 14. a frozen attempt ([`Phase::Frozen`], job-sizing design §5.5): only a running attempt freezes (a server and a
//!     canary never do), it keeps its site, attempt and deadline, a thaw puts it back to running, a stop takes it, and
//!     past its deadline the job has ended `infra: external-load` (its time box counts while it is frozen); the final
//!     settle gives it no verdict, so only its deadline can end it.
//!
//! And at the end of every sequence (8): with the clock past every bound and the jobs ahead ended, every job has
//! ended or waits only on the user (a card, or the job it needs waits on one).

use super::phase::{Class, Found, How, Job, Kind, Lost, Phase, Requeue, Site, Stop, Why};
use super::store::Store;
use super::testkit::*;
use super::transition::{Effect, Event};
use forseti::{Verdict, WaitReason};
use proptest::prelude::*;
use std::collections::{BTreeMap, BTreeSet};

/// The jobs a sequence works on: a command, one that needs it, the build of `k0`, a consumer of `k0`, a server, and a
/// runner's canary.
const IDS: [&str; 6] = ["xj0", "xj1", "xb0", "xu0", "xs0", "xc0"];

/// The boot the sequences' processes start in.
const BOOT: &str = "boot-a";

#[derive(Clone, Debug)]
enum Op {
    Submit(usize),
    Place(usize, u8),
    /// Its start (launch here, offer there) is out.
    Started(usize),
    Accept(usize),
    Verdict(usize, bool),
    Lost(usize, bool),
    Reattach(usize),
    GraceEnd(usize),
    Requeue(usize),
    Stop(usize),
    Waits(usize, u8),
    Card(usize, bool),
    /// Its process starts here (keyed or not).
    Launch(usize, bool),
    /// Its process here exits with a code.
    Exit(usize, i32),
    Clock(u64),
    /// The hub starts again; true: the server's process still lives (adopted).
    Restart(bool),
    /// Its running attempt is frozen for other programs' load, its time box ending in DT minutes (invariant 14).
    Froze(usize, u8),
    /// Its frozen attempt is let go on.
    Thaw(usize),
}

fn op() -> impl Strategy<Value = Op> {
    let i = 0..IDS.len();
    prop_oneof![
        i.clone().prop_map(Op::Submit),
        (i.clone(), 0u8..3).prop_map(|(i, s)| Op::Place(i, s)),
        i.clone().prop_map(Op::Started),
        i.clone().prop_map(Op::Accept),
        (i.clone(), any::<bool>()).prop_map(|(i, p)| Op::Verdict(i, p)),
        (i.clone(), any::<bool>()).prop_map(|(i, g)| Op::Lost(i, g)),
        i.clone().prop_map(Op::Reattach),
        i.clone().prop_map(Op::GraceEnd),
        i.clone().prop_map(Op::Requeue),
        i.clone().prop_map(Op::Stop),
        (i.clone(), 0u8..4).prop_map(|(i, w)| Op::Waits(i, w)),
        (i.clone(), any::<bool>()).prop_map(|(i, y)| Op::Card(i, y)),
        (i.clone(), any::<bool>()).prop_map(|(i, k)| Op::Launch(i, k)),
        (i.clone(), 0i32..3).prop_map(|(i, c)| Op::Exit(i, c)),
        (0u64..2 * LIMIT_S).prop_map(Op::Clock),
        any::<bool>().prop_map(Op::Restart),
        (i.clone(), 1u8..90).prop_map(|(i, dt)| Op::Froze(i, dt)),
        i.prop_map(Op::Thaw),
    ]
}

fn site(s: u8) -> Site {
    match s {
        0 => Site::Local,
        1 => Site::Runner("r1".into()),
        _ => Site::Runner("r2".into()),
    }
}

/// The wait W: every machine needs the user, one may still take it, this machine full (the jobs ahead bound it), or a
/// card.
fn why(w: u8) -> Why {
    match w {
        2 => Why::Machines(vec![
            refusal(
                "local",
                WaitReason::NoRoom {
                    need_mib: 64,
                    free_mib: 0,
                },
                Class::Transient,
            ),
            refusal("r1", WaitReason::Pinned("r1".into()), Class::Never),
        ]),
        0 => Why::Machines(vec![
            refusal(
                "r1",
                WaitReason::Benched,
                Class::NeedsUser("drgnx runner unbench r1".into()),
            ),
            refusal("local", WaitReason::Pinned("local".into()), Class::Never),
        ]),
        1 => Why::Machines(vec![
            refusal(
                "r1",
                WaitReason::DesktopUnreachable { since: 0 },
                Class::Transient,
            ),
            refusal("local", WaitReason::Pinned("local".into()), Class::Never),
        ]),
        _ => Why::Card(WaitReason::NotAllowed(vec![forseti::AllowNeed {
            project: "p".into(),
            class: "image".into(),
            value: "x".into(),
            text: "drgnx jobs allow p image x".into(),
        }])),
    }
}

fn snapshot(s: &Store) -> Vec<super::phase::Job> {
    s.jobs()
}

struct Run {
    store: Store,
    dir: tempfile::TempDir,
    now: u64,
    ends: BTreeMap<String, super::phase::End>,
    stopped: BTreeSet<String>,
    /// The jobs seen with an attempt running here (invariant 12).
    ran_here: BTreeSet<String>,
}

/// A process of job IDS[I], keyed or not.
fn proc_of(i: usize, keyed: bool) -> super::phase::Proc {
    super::phase::Proc {
        pid: 100 + i as i32,
        start_time: 7,
        pgid: 100 + i as i32,
        boot_id: BOOT.into(),
        unit: None,
        relay: None,
        keyed,
        entity: None,
        at: 100.0,
    }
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
                    let after = self.store.get(id).map(|j| (j.kind, j.phase));
                    if let Some((Kind::Server, p)) = after {
                        assert!(
                            matches!(
                                p,
                                Phase::Stopping {
                                    site: Site::Local,
                                    ..
                                } | Phase::Ended(_)
                            ),
                            "invariant 9: a stopped server stops: {p:?}"
                        );
                    }
                }
            }
        }
    }

    fn step(&mut self, b2: &saman::Blocking, op: &Op) {
        match op {
            Op::Submit(i) => {
                let id = IDS[*i];
                if self.store.get(id).is_some() {
                    return;
                }
                if *i == 4 {
                    let r = self.store.serve(job(id, &[]), &ctx(self.now));
                    assert!(r.is_ok(), "a server enters at once: {r:?}");
                    return;
                }
                if *i == 5 {
                    let r = self.store.canary(job(id, &[]), "r1", &ctx(self.now));
                    assert!(r.is_ok(), "a canary enters offered at once: {r:?}");
                    return;
                }
                let j = match *i {
                    1 => job(id, &["xj0"]),
                    2 => build(id, "k0"),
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
                let Some(j) = self.store.get(id) else {
                    return;
                };
                self.apply(id, placed(site, j.attempt + 1, self.now));
            }
            Op::Started(i) => self.apply(IDS[*i], Event::Started),
            Op::Accept(i) => self.apply(IDS[*i], Event::Accepted),
            Op::Verdict(i, pass) => {
                let v = if *pass { Verdict::Pass } else { Verdict::Red };
                self.apply(IDS[*i], Event::verdict(v));
            }
            Op::Lost(i, grace) => {
                let until = grace.then_some(self.now + 600);
                self.apply(IDS[*i], Event::LinkLost { grace_until: until });
            }
            Op::Reattach(i) => self.apply(IDS[*i], Event::Reattached { frozen: None }),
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
            Op::Launch(i, keyed) => {
                let id = IDS[*i];
                let p = proc_of(*i, *keyed);
                let was = self.store.get(id);
                self.apply(id, Event::Launched(p.clone()));
                if let Some(was) = was {
                    let now = self.store.get(id).unwrap();
                    // a start here runs once its process is kept
                    let started = match was.phase {
                        Phase::Starting {
                            site: Site::Local,
                            attempt,
                            ..
                        } => Some(Phase::Running {
                            site: Site::Local,
                            attempt,
                        }),
                        _ => None,
                    };
                    assert_eq!(
                        (now.proc.as_ref(), &now.phase),
                        if was.phase.here() {
                            (Some(&p), started.as_ref().unwrap_or(&was.phase))
                        } else {
                            (was.proc.as_ref(), &was.phase)
                        },
                        "invariant 12: a process is kept for an attempt running here, and for no other"
                    );
                }
            }
            Op::Exit(i, code) => self.apply(IDS[*i], Event::Exited(Some(*code))),
            Op::Froze(i, dt) => {
                let id = IDS[*i];
                let was = self.store.get(id).map(|j| j.phase);
                let deadline = self.now + u64::from(*dt) * 60;
                self.apply(
                    id,
                    Event::Froze {
                        why: super::phase::FrozenWhy::Control {
                            need_mib: 4000,
                            signal: None,
                            pct: 0,
                            disk_mbs: None,
                        },
                        deadline,
                    },
                );
                let now = self.store.get(id).map(|j| j.phase);
                // invariant 14: only a running attempt freezes (never a server or a canary: neither has a time box to
                // end it by), and the freeze keeps its site, its attempt and its deadline
                if let Some(Phase::Frozen {
                    site,
                    attempt,
                    deadline: d,
                    ..
                }) = &now
                    && !matches!(&was, Some(Phase::Frozen { .. }))
                {
                    assert!(
                        matches!(
                            &was,
                            Some(Phase::Running { site: s, attempt: a }) if s == site && a == attempt
                        ),
                        "invariant 14: {id} froze from {was:?}"
                    );
                    assert_eq!(*d, deadline, "invariant 14: the freeze keeps its deadline");
                    assert!(
                        !matches!(IDS[*i], "xs0" | "xc0"),
                        "invariant 14: {id} has no time box to freeze under"
                    );
                }
            }
            Op::Thaw(i) => {
                let id = IDS[*i];
                let was = self.store.get(id).map(|j| j.phase);
                self.apply(id, Event::Thawed);
                let now = self.store.get(id).map(|j| j.phase);
                if let Some(Phase::Frozen { site, attempt, .. }) = was {
                    assert_eq!(
                        now,
                        Some(Phase::Running { site, attempt }),
                        "invariant 14: a thaw puts the frozen attempt back to running"
                    );
                }
            }
            Op::Clock(dt) => {
                self.now += dt;
                for id in IDS {
                    let Some(was) = self.store.get(id) else {
                        continue;
                    };
                    self.apply(id, Event::Clock);
                    // invariant 14: the time box counts while it is frozen: past its deadline the job has ended
                    // `infra: external-load`, never `timeout` and never still frozen
                    if let Phase::Frozen { deadline, .. } = &was.phase
                        && self.now >= *deadline
                    {
                        let after = self.store.get(id).map(|j| j.phase);
                        assert!(
                            matches!(
                                &after,
                                Some(Phase::Ended(e))
                                    if e.verdict == Verdict::Infra(forseti::classify::infra::EXTERNAL_LOAD.into())
                            ),
                            "invariant 14: {id} frozen past its deadline ends external-load: {after:?}"
                        );
                    }
                    if matches!(
                        was.phase,
                        Phase::Stopping {
                            site: Site::Local,
                            ..
                        }
                    ) {
                        // only the wait's start moves: the clock asks for the kill again (audit finding 5)
                        assert!(
                            matches!(
                                self.store.get(id).map(|j| j.phase),
                                Some(Phase::Stopping {
                                    site: Site::Local,
                                    ..
                                })
                            ),
                            "invariant 10: {id} stopping here holds its room until its exit, whatever the clock"
                        );
                    }
                }
            }
            Op::Restart(lives) => {
                let before = snapshot(&self.store);
                let mut back = reload(b2, self.dir.path());
                assert_eq!(
                    snapshot(&back),
                    before,
                    "invariant 5: a restart reads back what was written"
                );
                let alive = |j: &Job| {
                    if *lives && j.id == "xs0" {
                        Found::Alive
                    } else {
                        Found::Lost(Lost::ProcessGone)
                    }
                };
                back.restart(&alive, &ctx(self.now)).unwrap();
                let once = snapshot(&back);
                if let Some(c) = back.get("xc0") {
                    assert!(
                        c.phase.ended().is_some(),
                        "invariant 11: a restart ends a canary, whatever its phase: {:?}",
                        c.phase
                    );
                }
                if let Some(s) = back.get("xs0")
                    && before
                        .iter()
                        .any(|b| b.id == "xs0" && matches!(b.phase, Phase::Running { .. }))
                {
                    assert_eq!(
                        matches!(s.phase, Phase::Running { .. }),
                        *lives,
                        "invariant 9: a restart keeps a server only while its process lives: {:?}",
                        s.phase
                    );
                }
                let mut again = reload(b2, self.dir.path());
                again.restart(&alive, &ctx(self.now)).unwrap();
                assert_eq!(
                    snapshot(&again),
                    once,
                    "invariant 5: a second restart changes nothing"
                );
                self.store = again;
            }
        }
    }

    /// Invariant 13: an attempt that ran and did not pass says what it failed with (a sequence ends jobs with a verdict that
    /// names none: the store fills it).
    fn failures(&self) {
        for j in self.store.jobs() {
            if let Some(e) = j.phase.ended()
                && matches!(e.how, super::phase::How::Ran(_))
                && !matches!(e.verdict, Verdict::Pass | Verdict::Cached(_))
            {
                assert!(
                    e.failure.is_some(),
                    "invariant 13: {}'s end {e:?} has no failure",
                    j.id
                );
            }
        }
    }

    fn check(&mut self) {
        self.failures();
        for j in self.store.jobs() {
            if j.phase.here() {
                self.ran_here.insert(j.id.clone());
            }
            assert!(
                (j.proc.is_none() && j.exit.is_none()) || self.ran_here.contains(&j.id),
                "invariant 12: {} has a process or an exit but never ran here: {:?}",
                j.id,
                j.phase
            );
            if j.phase.here() && j.kind != Kind::Server {
                assert!(
                    j.room.is_some(),
                    "invariant 10: {} runs here with no room on the store: {:?}",
                    j.id,
                    j.phase
                );
            }
            if j.kind == Kind::Canary {
                assert!(
                    !matches!(j.phase, Phase::Held(_) | Phase::Ready { .. }),
                    "invariant 11: canary {} is never in the queue: {:?}",
                    j.id,
                    j.phase
                );
            }
            if j.kind == Kind::Server {
                assert!(
                    matches!(
                        j.phase,
                        Phase::Starting {
                            site: Site::Local,
                            ..
                        } | Phase::Running {
                            site: Site::Local,
                            ..
                        } | Phase::Stopping {
                            site: Site::Local,
                            ..
                        } | Phase::Ended(_)
                    ),
                    "invariant 9: server {} is {:?}",
                    j.id,
                    j.phase
                );
            }
            match &j.phase {
                Phase::Ready {
                    why: w @ Why::Machines(each),
                    since,
                    deadline,
                } => {
                    assert!(
                        each.iter().any(|r| r.class == Class::Transient),
                        "invariant 2: {} waits only on the user: {each:?}",
                        j.id
                    );
                    if w.bounded_by_others() {
                        assert_eq!(
                            *deadline, None,
                            "invariant 3: a wait the jobs ahead bound has no deadline"
                        );
                    } else {
                        let d = deadline.expect("invariant 3: a wait on machines has a deadline");
                        assert!(d <= since + LIMIT_S, "invariant 3: {d} within the limit");
                        assert!(
                            self.now <= d,
                            "invariant 3: {} waits past its deadline",
                            j.id
                        );
                    }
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
                    .and_then(|need| need.phase.ended().cloned())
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
                        Phase::Ready { .. }
                            | Phase::Held(_)
                            | Phase::Offered { .. }
                            | Phase::Frozen { .. }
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
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let mut run = Run {
                store: store(b, t.path()),
                dir: t,
                now: 100,
                ends: BTreeMap::new(),
                stopped: BTreeSet::new(),
                ran_here: BTreeSet::new(),
            };
            for op in &ops {
                run.step(b, op);
                run.check();
            }
            run.settle(b);
        })
        .unwrap();
    }

    // [D] property (temp runtime.db per case): over the same sequences, every job that ran and did not pass has its
    // failure, restarts included (D1)
    #[test]
    fn every_ended_ran_job_that_did_not_pass_has_a_failure(ops in proptest::collection::vec(op(), 1..40)) {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let mut run = Run {
                store: store(b, t.path()),
                dir: t,
                now: 100,
                ends: BTreeMap::new(),
                stopped: BTreeSet::new(),
                ran_here: BTreeSet::new(),
            };
            for op in &ops {
                run.step(b, op);
                run.failures();
            }
        })
        .unwrap();
    }
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 24, ..ProptestConfig::default() })]

    // [D] property (temp jobs.db per case, the writer thread; test 5 of the stage 2 design): the same sequences, with the
    // process ending at random points of the writer's protocol: before the ack of a step's batch, after it, after it and a
    // restart, and with the writer stuck in a call at the stop (the forced end). A batch never acknowledged is not on the
    // file, one acknowledged is, a second restart changes nothing, every path ends in `Ended` or the forced end and never
    // in two writers, and every invariant above holds after each step.
    #[test]
    fn a_crash_at_any_point_of_the_writer_keeps_the_invariants(
        ops in proptest::collection::vec(op(), 1..30),
        at in proptest::collection::vec(any::<bool>(), 30),
        points in proptest::collection::vec(0u8..4, 30),
    ) {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let mut run = Run {
                store: Store::open_writer(b, &t.path().join("jobs.db")).unwrap(),
                dir: t,
                now: 100,
                ends: BTreeMap::new(),
                stopped: BTreeSet::new(),
                ran_here: BTreeSet::new(),
            };
            for (n, op) in ops.iter().enumerate() {
                match op {
                    // a restart of this sequence is a crash after the ack, and the store's restart
                    Op::Restart(_) => run.crash(b, &Op::Clock(0), 2),
                    _ if at[n] && points[n] == 3 => run.stuck(b, op),
                    _ if at[n] => run.crash(b, op, points[n]),
                    _ => {
                        run.step(b, op);
                        run.store.seal();
                    }
                }
                run.check();
            }
            run.store.seal();
            run.store.flush(b, forseti::sizing::StoreBounds::default().ask_bound());
            run.settle(b);
        })
        .unwrap();
    }
}

impl Run {
    /// The case's file opened again by a writer-thread store: what a restarted hub reads. The old writer's connection ends
    /// first (one writing connection at a time; a crashed writer's thread is joined).
    fn reopen(&mut self, b: &saman::Blocking) {
        let closed = self.store.close(b, super::CLOSE_BOUND);
        assert!(
            matches!(closed, urdr::StoreState::Ended(_)),
            "the old writer ends: {closed:?}"
        );
        self.store.reopen(b).unwrap();
    }

    /// OP, and the writer is stuck in a call when the stop comes (a test's hold): the close gives `Stuck` at its bound,
    /// no second writer opens beside it (neither the store's reopen nor another store), and the forced end ends the
    /// process, which ends the writer with no commit of what it held. The restart then reads the file as the last ack
    /// left it.
    fn stuck(&mut self, b: &saman::Blocking, op: &Op) {
        self.acked(b);
        let before = snapshot(&self.store);
        let tracked = (self.stopped.clone(), self.ran_here.clone());
        let hold = self.store.pause_writer(b);
        let held_from = self.store.seq();
        self.step(b, op);
        self.store.seal();
        // whether the held store thread has a batch to commit when the crash comes (an op may stage nothing)
        let holds_a_batch = self.store.seq() > held_from;
        let state = self.store.close(b, std::time::Duration::ZERO);
        assert!(
            matches!(state, urdr::StoreState::Stuck { .. }),
            "a held writer past the bound is stuck: {state:?}"
        );
        assert!(
            matches!(self.store.store_state(), urdr::StoreState::Stuck { .. }),
            "the urdr store is stuck: {:?}",
            self.store.store_state()
        );
        assert!(
            self.store.reopen(b).is_err(),
            "never two writers: the reopen"
        );
        assert!(
            Store::open_writer(b, &self.dir.path().join("jobs.db")).is_err(),
            "never two writers: another store"
        );
        // the forced end: the process ends, and the writer with it, with no commit of what it held
        hold.crash();
        self.store.join_writer();
        // a held batch: the crash is a panic before its commit; nothing held: the thread reads the close and ends
        let ended = if holds_a_batch {
            urdr::state::End::Panicked
        } else {
            urdr::state::End::Closed
        };
        assert_eq!(
            self.store.store_state(),
            urdr::StoreState::Ended(ended),
            "the crash ends the urdr store's thread before its commit"
        );
        self.store.reopen(b).unwrap();
        assert_eq!(
            snapshot(&self.store),
            before,
            "a batch the stuck writer never acknowledged is not on the file"
        );
        (self.stopped, self.ran_here) = tracked;
        self.due(b);
    }

    /// After a lost batch the file is as the last ack left it, but the time went on: a job's deadline can have passed
    /// with its end lost (a `Clock` step's batch). The restarted hub's queue runs what is due at once (`run_due` at the
    /// first `next_due`), so the store ends it before anything else is asked.
    fn due(&mut self, b: &saman::Blocking) {
        self.store.run_due(&ctx(self.now)).unwrap();
        self.acked(b);
    }

    /// The store sealed and every batch acknowledged.
    fn acked(&mut self, b: &saman::Blocking) {
        self.store.seal();
        self.store
            .flush(b, forseti::sizing::StoreBounds::default().ask_bound());
    }

    /// OP, and the process ends at POINT of the writer's protocol: 0, before the ack of OP's batch (it never reaches the
    /// file, and the restarted hub runs what is due); 1, after that ack; 2, after that ack and the store's restart (run
    /// twice: the second changes nothing).
    fn crash(&mut self, b: &saman::Blocking, op: &Op, point: u8) {
        self.acked(b);
        let before = snapshot(&self.store);
        let tracked = (self.stopped.clone(), self.ran_here.clone());
        if point == 0 {
            let hold = self.store.pause_writer(b);
            self.step(b, op);
            self.store.seal();
            hold.crash();
        } else {
            self.step(b, op);
            self.acked(b);
        }
        let after = snapshot(&self.store);
        self.reopen(b);
        if point == 0 {
            assert_eq!(
                snapshot(&self.store),
                before,
                "test 5: a batch never acknowledged is not on the file"
            );
            // the step is lost with its batch: what it stopped or ran is not so
            (self.stopped, self.ran_here) = tracked;
            self.due(b);
            return;
        }
        assert_eq!(
            snapshot(&self.store),
            after,
            "test 5: an acknowledged batch is on the file"
        );
        if point == 2 {
            let alive = |_: &Job| Found::Lost(Lost::ProcessGone);
            self.store.restart(&alive, &ctx(self.now)).unwrap();
            self.acked(b);
            let once = snapshot(&self.store);
            self.reopen(b);
            self.store.restart(&alive, &ctx(self.now)).unwrap();
            self.acked(b);
            assert_eq!(
                snapshot(&self.store),
                once,
                "test 5: a second restart changes nothing"
            );
        }
    }

    /// Invariant 8 (everything reaches an end, or waits only on the user): the clock past every bound, the jobs ahead
    /// end (each attempt's verdict comes), so a wait they bound meets only the machines that may never take it, and
    /// its deadline ends it; a card waits for the user, without a deadline.
    fn settle(&mut self, b: &saman::Blocking) {
        for _ in 0..IDS.len() + 1 {
            for j in self.store.live_all() {
                match &j.phase {
                    Phase::Starting { .. }
                    | Phase::Offered { .. }
                    | Phase::Running { .. }
                    | Phase::Detached { .. }
                    | Phase::Stopping { .. } => self.apply(&j.id, Event::verdict(Verdict::Pass)),
                    // no verdict comes for it: its own time box ends it (invariant 14), the clock below proves it
                    Phase::Frozen { .. } => {}
                    Phase::Ready {
                        why: Why::Card(_), ..
                    } => {}
                    Phase::Ready { .. } => self.apply(&j.id, Event::Waits(why(1))),
                    Phase::Held(_) | Phase::Ended(_) => {}
                }
            }
            self.step(b, &Op::Clock(2 * LIMIT_S + 1));
            self.check();
        }
        let live: BTreeSet<String> = self.store.live_all().into_iter().map(|j| j.id).collect();
        for j in self.store.live_all() {
            let on_the_user = match &j.phase {
                Phase::Ready {
                    why: Why::Card(_),
                    deadline,
                    ..
                } => deadline.is_none(),
                // held for a job that waits on the user's card
                Phase::Held(super::phase::Held::Needs(ids)) => ids.iter().all(|n| live.contains(n)),
                _ => false,
            };
            assert!(
                on_the_user,
                "invariant 8: {} never ends: {:?}",
                j.id, j.phase
            );
        }
    }
}

/// What the kernel has of one job's process at a re-open (section 5 (d) of the store batch 6 design).
#[derive(Clone, Copy, Debug)]
enum Kernel {
    /// Its pid with its start time.
    Same,
    /// Its pid is another process's (another start time): never signalled.
    Reused,
    /// No process with its pid.
    Gone,
}

/// Where one job is when the hub stops: running, frozen or stopping here.
#[derive(Clone, Copy, Debug)]
enum Here {
    Running,
    Frozen,
    Stopping,
}

fn here() -> impl Strategy<Value = Here> {
    prop_oneof![
        Just(Here::Running),
        Just(Here::Frozen),
        Just(Here::Stopping)
    ]
}

fn kernel() -> impl Strategy<Value = Kernel> {
    prop_oneof![Just(Kernel::Same), Just(Kernel::Reused), Just(Kernel::Gone)]
}

/// Job `xk{I}` brought to WHERE here, its process `proc_of(I)`: the phase it reached.
fn bring(store: &mut Store, i: usize, at: Here, now: u64) -> Phase {
    let id = format!("xk{i}");
    store.submit(job(&id, &[]), &ctx(now)).unwrap();
    store
        .apply(&id, placed(Site::Local, 1, now), &ctx(now))
        .unwrap();
    store.apply(&id, Event::Started, &ctx(now)).unwrap();
    store
        .apply(&id, Event::Launched(proc_of(i, false)), &ctx(now))
        .unwrap();
    match at {
        Here::Running => {}
        Here::Frozen => {
            store
                .apply(
                    &id,
                    Event::Froze {
                        why: super::phase::FrozenWhy::Control {
                            need_mib: 4000,
                            signal: None,
                            pct: 0,
                            disk_mbs: None,
                        },
                        deadline: now + 3600,
                    },
                    &ctx(now),
                )
                .unwrap();
        }
        Here::Stopping => {
            let stop = Stop {
                by: "you".into(),
                at: now,
            };
            store.apply(&id, Event::Stop(stop), &ctx(now)).unwrap();
        }
    }
    store.get(&id).unwrap().phase
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 48, ..ProptestConfig::default() })]

    // [D] property (store batch 6d, section 5 (d); the manager's call 2026-12-21: the kernel, never this process's table):
    // jobs running, frozen or stopping here at a re-open, each process alive, reused or gone, in the same boot or after a
    // reboot, with groups no job names. Every job in a running phase is adopted (its phase as it was) or ends (or runs
    // again) with its typed reason; no job whose process is not its own gets a kill; a second re-open changes nothing.
    // An unnamed group is never the store's to find (only a start's unit names one, in the job layer).
    #[test]
    fn a_reopen_adopts_or_ends_each_process_by_the_kernel(
        jobs in proptest::collection::vec((here(), kernel()), 1..5),
        rebooted in any::<bool>(),
        unnamed in proptest::collection::vec(900i32..999, 0..3),
    ) {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let mut store = store(b, t.path());
            let now = 100;
            let before: Vec<Phase> = jobs
                .iter()
                .enumerate()
                .map(|(i, (at, _))| bring(&mut store, i, *at, now))
                .collect();
            store.flush(b, forseti::sizing::StoreBounds::default().ask_bound());
            // the kernel after the hub's stop: this boot, and the live processes by pid with their start times
            let boot = if rebooted { "boot-b" } else { BOOT };
            let mut live: BTreeMap<i32, u64> = unnamed.iter().map(|&p| (p, 1)).collect();
            for (i, (_, k)) in jobs.iter().enumerate() {
                let p = proc_of(i, false);
                match k {
                    Kernel::Same => live.insert(p.pid, p.start_time),
                    Kernel::Reused => live.insert(p.pid, p.start_time + 1),
                    Kernel::Gone => None,
                };
            }
            let found = |j: &Job| {
                let kernel = |p: &super::phase::Proc| {
                    super::adopt::found(p, Some(boot), &|pid| live.get(&pid).copied())
                };
                super::adopt::of_job(j, &kernel, &|_| super::adopt::Left::Nothing)
            };
            drop(store);
            let mut back = reload(b, t.path());
            let fx = back.restart(&found, &ctx(now)).unwrap();
            for (i, (at, k)) in jobs.iter().enumerate() {
                let id = format!("xk{i}");
                let j = back.get(&id).unwrap();
                let alive = !rebooted && matches!(k, Kernel::Same);
                let lost = if rebooted { Lost::Rebooted } else { Lost::ProcessGone };
                let killed = fx.iter().any(|(f, e)| *f == id && matches!(e, Effect::Kill));
                assert!(
                    alive || !killed,
                    "{id} ({at:?}, {k:?}, rebooted {rebooted}): a process that is not its own is never killed: {fx:?}"
                );
                if alive {
                    assert_eq!(j.phase, before[i], "{id} ({at:?}): adopted, its phase as it was");
                    continue;
                }
                match at {
                    Here::Running => assert!(
                        matches!(&j.phase, Phase::Ended(e) if e.how == How::ProcessLost(lost)),
                        "{id} ({k:?}, rebooted {rebooted}): ends with its typed reason: {:?}",
                        j.phase
                    ),
                    Here::Frozen if j.spec.restartable => assert!(
                        j.phase.queued(),
                        "{id} ({k:?}): a restartable frozen job runs again: {:?}",
                        j.phase
                    ),
                    Here::Frozen => assert!(
                        matches!(&j.phase, Phase::Ended(e) if e.how == How::ProcessLost(lost)),
                        "{id} ({k:?}, rebooted {rebooted}): ends with its typed reason: {:?}",
                        j.phase
                    ),
                    Here::Stopping => assert!(
                        matches!(&j.phase, Phase::Ended(e) if matches!(e.how, How::Cancelled(_))),
                        "{id} ({k:?}): its stop ends it: {:?}",
                        j.phase
                    ),
                }
            }
            back.flush(b, forseti::sizing::StoreBounds::default().ask_bound());
            let once = snapshot(&back);
            drop(back);
            let mut again = reload(b, t.path());
            again.restart(&found, &ctx(now)).unwrap();
            assert_eq!(snapshot(&again), once, "a second re-open changes nothing");
        })
        .unwrap();
    }
}
