//! The owner thread's report, its rebuild after a panic, and its end (the runners queue owner-thread design, "Failure",
//! "Shutdown"): the report names the phase and its age on the hub's clock; a panic builds the queue again from the job
//! store and no running job ends; a stop answers every waiting ask with `Cancelled`; no thread stays; a release from an
//! older state is ignored; a check's end is told once, and again after a rebuild; the queue's rules hold over random
//! sequences, and through the thread with senders that run at once.
//! test-pattern: [D] pure, the queue fed by hand with the test seams `Queue::tick_gate` and `Queue::rebuild`; the report's
//! test moves a `stund::Manual` clock; one property test (`proptest`) over `Queue`'s own methods. Each test names the
//! batch part that turns it green.

use super::owner_tests::{owned, reached};
use super::*;
use proptest::prelude::*;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicUsize, Ordering};

/// The messages the owner holds, drained from OUT: whether one says the owner rebuilt its state.
fn rebuilt_told(out: &mut Option<mpsc::UnboundedReceiver<Out>>) -> bool {
    let Some(rx) = out.as_mut() else {
        return false;
    };
    let mut told = false;
    while let Ok(o) = rx.try_recv() {
        told |= o.rebuilt;
    }
    told
}

/// A panic inside a message of the owner thread.
async fn panic_in_owner(q: &Queue) -> villa::Result<()> {
    q.ask_owner(|_, _| {
        panic!("a test panic in a message of the owner thread");
    })
    .await
}

/// The queue with job `xbusy` running here (adopted), restored: it holds the machine's one slot.
fn busy_queue(
    rt: &saman::Executor,
    dir: &std::path::Path,
) -> (Arc<Queue>, Option<mpsc::UnboundedReceiver<Out>>) {
    let (q, _rx) = rt.block_on(async { test_queue(dir, None, true) });
    let out = q.take_out();
    let alive: std::collections::HashSet<String> = ["xbusy".to_string()].into();
    let restored = rt.block_on(q.restore_owned(Kept::default(), alive));
    assert!(restored.is_ok(), "the restore ran: {restored:?}");
    (q, out)
}

/// Whether job ID runs here now.
fn runs_here(q: &Queue, id: &str) -> bool {
    q.job_on_owner(id).is_some_and(|j| j.phase.here())
}

// the report names what the owner does and for how long, on the hub's clock: a tick held at its start shows as a tick, its
// age is the clock's advance, and the batch's time is the clock's too. Green with the report on the hub clock (B5a).
#[test]
fn the_owner_report_names_the_phase_and_its_age() {
    let clock = stund::Manual::default();
    let _on = clock.on_this_thread();
    let rt = saman::Executor::new(2).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let (q, _out) = owned(&rt, dir.path(), false);
    let gate = q.tick_gate();
    let base = gate.ticks();
    gate.hold();
    q.tick_soon();
    assert!(
        reached("the owner's tick holds", || gate.ticks() == base + 1),
        "the owner took the tick"
    );
    let first = q.owner_report();
    assert_eq!(first.phase, saman::owner::Phase::Tick, "{first:?}");
    assert_eq!(first.age_ms, 0, "the tick began at this reading: {first:?}");
    clock.advance(Duration::from_secs(5));
    let later = q.owner_report();
    assert_eq!(later.phase, saman::owner::Phase::Tick, "{later:?}");
    assert_eq!(later.since_ms, first.since_ms, "the same phase");
    assert_eq!(
        later.age_ms, 5000,
        "five virtual seconds in the tick: {later:?}"
    );
    gate.release();
    assert!(
        reached("the owner is idle", || {
            q.owner_report().phase == saman::owner::Phase::Idle
        }),
        "the tick ended"
    );
    let done = q.owner_report();
    assert_eq!(
        done.last_batch_ms, 5000,
        "the batch took what the clock said"
    );
    assert!(done.batches >= 2, "the restore and the tick: {done:?}");
}

// a panic in a message of the owner builds the queue again from the job store: the asker gets an error, the slots of the
// old state are of an older generation, and no job that runs here ends (the job layer says which units live); a job that
// waited still waits, and the queue takes new submits. Green with the rebuild (B5a).
#[test]
fn a_panic_rebuilds_the_queue_and_no_running_job_ends() {
    let rt = saman::Executor::new(2).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let (q, mut out) = busy_queue(&rt, dir.path());
    let waits = rt.block_on(q.submit_owned(here_job("x2", Priority::P3, 64)));
    assert!(matches!(waits, Ok(Ok(None))), "x2 waits for the one slot");
    assert!(runs_here(&q, "xbusy"), "xbusy runs here before the panic");
    let before = q.generation();
    let asked = rt.block_on(panic_in_owner(&q));
    assert!(
        asked.is_err(),
        "the asker of the message that panicked gets an error"
    );
    assert!(
        reached("the owner says it rebuilt", || rebuilt_told(&mut out)),
        "the job layer is told to run the restart story"
    );
    assert_eq!(q.generation(), before + 1, "a new state, a new generation");
    // the owner holds every message until the restart story has run, then goes on
    let alive: std::collections::HashSet<String> = ["xbusy".to_string()].into();
    let restored = rt.block_on(q.restore_owned(Kept::default(), alive));
    assert!(restored.is_ok(), "the restart story ran: {restored:?}");
    let barrier = rt.block_on(q.ask_owner(|_, _| ()));
    assert!(barrier.is_ok(), "the owner is up again: {barrier:?}");
    assert!(
        runs_here(&q, "xbusy"),
        "no running job ended: {:?}",
        q.job_on_owner("xbusy").map(|j| j.phase)
    );
    assert!(
        q.job_on_owner("x2")
            .is_some_and(|j| j.phase.ended().is_none()),
        "the job that waited still waits"
    );
    let next = rt.block_on(q.submit_owned(here_job("x3", Priority::P3, 64)));
    assert!(
        matches!(next, Ok(Ok(None))),
        "the rebuilt queue takes a submit"
    );
}

// the stop of the owner answers every ask that waits behind it with `Cancelled`, and a submit that waited for its tick
// in the same batch too (never "it waits"); an ask after the owner ended gets `Cancelled` at once. Green with the stop (B5a).
#[test]
fn cancel_answers_waiting_asks() {
    let rt = saman::Executor::new(2).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let (q, _out) = owned(&rt, dir.path(), false);
    let gate = q.tick_gate();
    let base = gate.ticks();
    gate.hold();
    q.tick_soon();
    assert!(
        reached("the owner's tick holds", || gate.ticks() == base + 1),
        "the owner took the tick"
    );
    // a submit, then the stop, then three asks: all wait in the mailbox behind the held tick
    let submit = {
        let q = q.clone();
        rt.spawn("test:submit", async move {
            q.submit_owned(here_job("x1", Priority::P3, 64)).await
        })
    };
    assert!(
        reached("the submit waits", || q.owner_depth() == 1),
        "the submit is in the mailbox"
    );
    q.stop_soon();
    let asks: Vec<_> = (0..3)
        .map(|_| {
            let q = q.clone();
            rt.spawn("test:ask", async move { q.ask_owner(|_, _| ()).await })
        })
        .collect();
    assert!(
        reached("the asks wait", || q.owner_depth() == 5),
        "the submit, the stop and the three asks wait"
    );
    gate.release();
    let kinds = rt.block_on(async {
        let mut kinds = vec![match submit.await {
            Ok(Ok(_)) => "answered".to_string(),
            Ok(Err(e)) | Err(e) => e.kind().to_string(),
        }];
        for a in asks {
            kinds.push(match a.await {
                Ok(Ok(())) => "answered".to_string(),
                Ok(Err(e)) | Err(e) => e.kind().to_string(),
            });
        }
        kinds
    });
    assert_eq!(
        kinds,
        vec!["cancelled"; 4],
        "each waiting ask is cancelled, the submit included"
    );
    q.shutdown();
    let late = rt.block_on(q.ask_owner(|_, _| ()));
    assert_eq!(
        late.map_err(|e| e.kind()),
        Err(villa::Kind::Cancelled),
        "an ask after the end is cancelled at once"
    );
}

/// How many threads of this process are named `runners-queue` (Linux: `/proc/self/task`).
#[cfg(target_os = "linux")]
fn owner_threads() -> usize {
    std::fs::read_dir("/proc/self/task")
        .into_iter()
        .flatten()
        .flatten()
        .filter(|t| {
            eitri::fs::read_to_string(t.path().join("comm"))
                .is_ok_and(|name| name.trim() == "runners-queue")
        })
        .count()
}

// a queue's owner thread is joined when the queue goes: after the last handle drops no thread named `runners-queue`
// stays, for a restored queue and for one that never was. Each queue is idle when it drops (its owner holds no handle
// then), so the drop is the last. Green with the join (B5a).
#[cfg(target_os = "linux")]
#[test]
fn no_owner_thread_leaks() {
    let rt = saman::Executor::new(2).unwrap();
    let (a, b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    assert_eq!(owner_threads(), 0, "none before");
    let (restored, _out) = owned(&rt, a.path(), false);
    let (never, _rx) = rt.block_on(async { test_queue(b.path(), None, false) });
    assert_eq!(owner_threads(), 2, "one for each queue");
    for q in [&restored, &never] {
        assert!(
            reached("the owner is idle", || {
                q.owner_report().phase == saman::owner::Phase::Idle
            }),
            "the owner waits for a message"
        );
    }
    drop(restored);
    assert_eq!(owner_threads(), 1, "the restored queue's thread was joined");
    drop(never);
    assert_eq!(
        owner_threads(),
        0,
        "the thread of a queue that never restored was joined"
    );
}

// a slot made before a rebuild is of an older state: dropping it gives nothing back, so the job that runs here keeps its
// room. Green with the rebuild's new generation (B5a).
#[test]
fn a_release_from_an_old_core_is_ignored() {
    let rt = saman::Executor::new(2).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let (q, mut out) = busy_queue(&rt, dir.path());
    let old = q.slot("xbusy");
    assert!(rt.block_on(panic_in_owner(&q)).is_err(), "the owner panics");
    assert!(
        reached("the owner says it rebuilt", || rebuilt_told(&mut out)),
        "the queue was rebuilt"
    );
    let alive: std::collections::HashSet<String> = ["xbusy".to_string()].into();
    let restored = rt.block_on(q.restore_owned(Kept::default(), alive));
    assert!(restored.is_ok(), "the restart story ran: {restored:?}");
    drop(old);
    assert!(
        runs_here(&q, "xbusy"),
        "the old state's release ended nothing: {:?}",
        q.job_on_owner("xbusy").map(|j| j.phase)
    );
    // a slot of the new state does give its room back
    let fresh = q.slot("xbusy");
    drop(fresh);
    assert!(
        !runs_here(&q, "xbusy"),
        "a release of the new state ends the job"
    );
}

/// A check C1 whose one stage is job JOB.
fn check_of(check: &str, job: &str) -> super::super::checks::CheckRec {
    super::super::checks::CheckRec {
        check: check.into(),
        project: "p".into(),
        tree: "t".into(),
        commit: None,
        worktree: None,
        tag: None,
        role: Default::default(),
        stages: vec![super::super::checks::StageRec {
            stage: "test".into(),
            job: job.into(),
            command: None,
            filter: None,
        }],
        artifacts: vec![],
    }
}

/// Check CHECK over job JOB (adopted, so it runs here): ended, so the check ends in the store.
fn ended_check(q: &Queue, check: &str, job: &str) {
    q.adopt_on_owner(job, Priority::P3, 100);
    q.open_check_on_owner(check_of(check, job), BTreeMap::new());
    q.ended_on_owner(job, Exited::new(forseti::Verdict::Pass, 1.0), 101);
    q.release_on_owner(job);
}

/// The checks the owner gave the job layer so far, added to ALL.
fn ends_given(out: &mut Option<mpsc::UnboundedReceiver<Out>>, all: &mut Vec<String>) {
    let Some(rx) = out.as_mut() else { return };
    while let Ok(o) = rx.try_recv() {
        all.extend(o.ends.iter().map(|e| e.check.clone()));
    }
}

// a check's end goes to the job layer once, however many ticks come before it is acknowledged; once told, the store
// holds it no more; one whose acknowledgement was lost in a panic is told again after the rebuild. Green with the
// rebuild (B5a); the first parts are the cycle of `untold_ends`, `fire_check_ends` and `Told`.
#[test]
fn a_check_end_is_told_once_and_again_after_a_rebuild() {
    let rt = saman::Executor::new(2).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let (q, mut out) = owned(&rt, dir.path(), false);
    let heard = Arc::new(AtomicUsize::new(0));
    let count = heard.clone();
    q.on_check_ended(Box::new(move |_| {
        count.fetch_add(1, Ordering::SeqCst);
    }));
    ended_check(&q, "c1", "x1");
    let mut given = vec![];
    q.tick_soon();
    assert!(
        reached("c1's end is given", || {
            ends_given(&mut out, &mut given);
            !given.is_empty()
        }),
        "the owner gave the end of c1"
    );
    // more ticks before the acknowledgement give it no second time
    for _ in 0..2 {
        q.tick_soon();
        let barrier = rt.block_on(q.ask_owner(|_, _| ()));
        assert!(barrier.is_ok(), "the owner is up: {barrier:?}");
        ends_given(&mut out, &mut given);
    }
    assert_eq!(given, vec!["c1".to_string()], "told once, not once a tick");
    // the job layer: the callbacks, then the acknowledgement
    let ends = q.core(|st| st.store.untold());
    assert_eq!(ends.len(), 1, "the store still holds it: not told yet");
    q.fire_check_ends(&ends);
    assert_eq!(heard.load(Ordering::SeqCst), 1, "its listeners were told");
    q.told(vec!["c1".into()]);
    q.tick_soon();
    let barrier = rt.block_on(q.ask_owner(|_, _| ()));
    assert!(barrier.is_ok(), "the owner is up: {barrier:?}");
    ends_given(&mut out, &mut given);
    assert_eq!(given.len(), 1, "an acknowledged end is not given again");
    assert!(
        q.core(|st| st.store.untold().is_empty()),
        "the store holds no untold end"
    );
    // a second check ends; its acknowledgement never comes (the owner panics first)
    ended_check(&q, "c2", "x2");
    q.tick_soon();
    assert!(
        reached("c2's end is given", || {
            ends_given(&mut out, &mut given);
            given.len() == 2
        }),
        "the owner gave the end of c2"
    );
    assert!(rt.block_on(panic_in_owner(&q)).is_err(), "the owner panics");
    assert!(
        reached("the owner says it rebuilt", || {
            let Some(rx) = out.as_mut() else { return false };
            let mut rebuilt = false;
            while let Ok(o) = rx.try_recv() {
                rebuilt |= o.rebuilt;
                given.extend(o.ends.iter().map(|e| e.check.clone()));
            }
            rebuilt
        }),
        "the queue was rebuilt"
    );
    let restored = rt.block_on(q.restore_owned(Kept::default(), Default::default()));
    assert!(restored.is_ok(), "the restart story ran: {restored:?}");
    q.tick_soon();
    assert!(
        reached("c2's end is given again", || {
            ends_given(&mut out, &mut given);
            given.len() == 3
        }),
        "the end that was not acknowledged is told again"
    );
    assert_eq!(
        given,
        vec!["c1".to_string(), "c2".to_string(), "c2".to_string()],
        "c1 was acknowledged, c2 was not"
    );
}

// the queue's rules over random sequences of what the hub does to local jobs, restarts and rebuilds included:
// 1. every job that waits has a reason; 2. an end never changes; 3. a stop works from every state, and a stopped job is
// not queued; 4. a restart changes nothing a second time, and neither it nor a rebuild ends a job that runs here (its unit
// lives). Each tick reads the live jobs once, and its view equals the store's reading. After the last step every job
// stops and ends. Green with the rebuild (B5a).
const IDS: [&str; 4] = ["p0", "p1", "p2", "p3"];

#[derive(Clone, Debug)]
enum Op {
    Submit(usize),
    Tick,
    Step(usize),
    Stop(usize),
    Clock(u64),
    Restart,
    Panic,
}

fn op() -> impl Strategy<Value = Op> {
    let i = 0..IDS.len();
    prop_oneof![
        i.clone().prop_map(Op::Submit),
        Just(Op::Tick),
        i.clone().prop_map(Op::Step),
        i.prop_map(Op::Stop),
        (1u64..500).prop_map(Op::Clock),
        Just(Op::Restart),
        Just(Op::Panic),
    ]
}

struct Run {
    q: Arc<Queue>,
    _dir: tempfile::TempDir,
    _rx: mpsc::UnboundedReceiver<LinkEvent>,
    now: u64,
    submitted: BTreeSet<String>,
    ends: BTreeMap<String, String>,
}

impl Run {
    fn new() -> Run {
        let dir = tempfile::tempdir().unwrap();
        let (q, rx) = test_queue(dir.path(), None, false);
        Run {
            q,
            _dir: dir,
            _rx: rx,
            now: 100,
            submitted: BTreeSet::new(),
            ends: BTreeMap::new(),
        }
    }

    /// The ids of the jobs that run here now.
    fn here(&self) -> BTreeSet<String> {
        IDS.iter()
            .filter(|id| runs_here(&self.q, id))
            .map(|id| id.to_string())
            .collect()
    }

    fn snapshot(&self) -> Vec<jb::Job> {
        self.q.core(|st| st.store.jobs())
    }

    /// A tick, and the job layer's acknowledgement of each start (the launch carried out).
    fn tick(&mut self) {
        let before = self.q.core(|st| st.store.reads().live_all);
        let t = self.q.tick(self.now);
        let after = self.q.core(|st| st.store.reads().live_all);
        assert_eq!(after - before, 1, "a tick reads the live jobs once");
        assert_eq!(
            self.q.core(|st| st.store.view_matched()),
            Some(true),
            "the tick's view equals the store's reading"
        );
        for id in t.starts {
            self.q
                .core(move |st| Queue::started_ack(st, &id, &jb::Site::Local));
        }
    }

    /// The job here ends with its process's exit.
    fn exit(&mut self, id: &str) {
        if runs_here(&self.q, id) {
            self.q
                .ended_on_owner(id, Exited::new(forseti::Verdict::Pass, 1.0), self.now);
            self.q.release_on_owner(id);
        }
    }

    fn stop(&mut self, id: &str) {
        // a job that is not here, or has ended, is refused by the queue and not stopped again
        if self
            .q
            .job_on_owner(id)
            .is_none_or(|j| j.phase.ended().is_some())
        {
            return;
        }
        let phase = self.q.stop_on_owner(id, "t", self.now);
        let phase =
            phase.unwrap_or_else(|e| panic!("a stop works from every state: {}", e.message()));
        assert!(
            !matches!(phase, jb::Phase::Ready { .. } | jb::Phase::Held(_)),
            "a stopped job is not queued: {phase:?}"
        );
    }

    fn step(&mut self, op: &Op) {
        match op {
            Op::Submit(i) => {
                let id = IDS[*i];
                if self.submitted.insert(id.to_string()) {
                    self.q
                        .submit_on_owner(here_job(id, Priority::P3, 64), self.now);
                }
            }
            Op::Tick => self.tick(),
            Op::Step(i) => self.exit(IDS[*i]),
            Op::Stop(i) => self.stop(IDS[*i]),
            Op::Clock(dt) => self.now += dt,
            Op::Restart => {
                let here = self.here();
                let alive: std::collections::HashSet<String> = here.iter().cloned().collect();
                self.q.restart_on_owner(alive.clone(), self.now);
                let once = self.snapshot();
                self.q.restart_on_owner(alive, self.now);
                assert_eq!(self.snapshot(), once, "a second restart changes nothing");
                for id in &here {
                    assert!(
                        runs_here(&self.q, id),
                        "a restart ended {id}, whose unit lives"
                    );
                }
            }
            Op::Panic => {
                let here = self.here();
                let generation = self.q.generation();
                assert!(
                    self.q.hand(|q, st| q.rebuild(st)),
                    "the job store opens again"
                );
                assert_eq!(self.q.generation(), generation + 1, "a new generation");
                self.q.restore_kept_on_owner(Kept::default());
                self.q
                    .restart_on_owner(here.iter().cloned().collect(), self.now);
                for id in &here {
                    assert!(
                        runs_here(&self.q, id),
                        "a rebuild ended {id}, whose unit lives"
                    );
                }
            }
        }
    }

    fn check(&mut self) {
        for j in self.snapshot() {
            if let jb::Phase::Ready {
                why: jb::Why::Machines(each),
                ..
            } = &j.phase
            {
                assert!(!each.is_empty(), "{} waits with no reason", j.id);
            }
            match j.phase.ended() {
                Some(e) => {
                    let end = format!("{e:?}");
                    let first = self.ends.entry(j.id.clone()).or_insert_with(|| end.clone());
                    assert_eq!(*first, end, "{}'s end never changes", j.id);
                }
                None => assert!(
                    !self.ends.contains_key(&j.id),
                    "{} ended, then came back",
                    j.id
                ),
            }
        }
    }

    /// Everything reaches an end: each job stops, and each process here exits.
    fn settle(&mut self) {
        for id in IDS {
            self.stop(id);
        }
        for _ in 0..IDS.len() * 3 {
            self.now += 3600;
            for id in IDS {
                self.exit(id);
            }
            self.tick();
            self.check();
        }
        let live: Vec<String> = self
            .q
            .core(|st| st.store.live_all())
            .into_iter()
            .map(|j| j.id)
            .collect();
        assert!(live.is_empty(), "jobs that never end: {live:?}");
    }
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 32, ..ProptestConfig::default() })]

    // [D] property (a temp runtime.db per case): the rules hold after every step
    #[test]
    fn core_holds_the_four_rules(ops in proptest::collection::vec(op(), 1..30)) {
        let mut run = Run::new();
        for op in &ops {
            run.step(op);
            run.check();
        }
        run.settle();
    }
}

// the same rules through the thread, with senders that run at once: every sender is answered, the one slot goes to one
// job, the rest wait; every job stops from where it is, and none stays. Green with the owner thread (B3), kept green
// by the rebuild (B5a).
#[test]
fn concurrent_senders_are_each_answered_and_the_state_holds() {
    let rt = saman::Executor::new(4).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let (q, _out) = owned(&rt, dir.path(), false);
    let ids: Vec<String> = (0..8).map(|n| format!("c{n}")).collect();
    let senders: Vec<_> = ids
        .iter()
        .map(|id| {
            let (q, id) = (q.clone(), id.clone());
            rt.spawn("test:submit", async move {
                q.submit_owned(here_job(&id, Priority::P3, 64)).await
            })
        })
        .collect();
    let answers = rt.block_on(async {
        let mut got = vec![];
        for s in senders {
            got.push(s.await);
        }
        got
    });
    let (mut slots, mut waits) = (0, 0);
    for a in answers {
        match a {
            // the launch is carried out: the job's process runs
            Ok(Ok(Ok(Some(slot)))) => {
                slots += 1;
                slot.to_process();
            }
            Ok(Ok(Ok(None))) => waits += 1,
            _ => {}
        }
    }
    assert_eq!((slots, waits), (1, 7), "one job has the slot, seven wait");
    let stops: Vec<_> = ids
        .iter()
        .map(|id| {
            let (q, id) = (q.clone(), id.clone());
            rt.spawn("test:stop", async move {
                q.ask_owner(move |q, st| q.stop_in(st, &id, "t", 200).map(|_| ()))
                    .await
            })
        })
        .collect();
    let stopped = rt.block_on(async {
        let mut ok = 0;
        for s in stops {
            if matches!(s.await, Ok(Ok(Ok(())))) {
                ok += 1;
            }
        }
        ok
    });
    assert_eq!(stopped, 8, "every job stops from where it is");
    // the one that ran here exits, and nothing is left
    let ended = rt.block_on(q.ask_owner(|q, st| {
        for id in (0..8).map(|n| format!("c{n}")) {
            if q.job_in(st, &id).is_some_and(|j| j.phase.here()) {
                q.ended_in(st, &id, Exited::new(forseti::Verdict::Pass, 1.0), 201);
                q.release_in(st, &id);
            }
        }
        st.store.live_all().len()
    }));
    assert!(matches!(ended, Ok(0)), "no job stays: {ended:?}");
}
