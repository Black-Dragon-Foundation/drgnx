//! The queue's owner thread (the runners queue owner-thread design): while the queue works, the hub answers; a tick reads
//! the job store once; a batch of link events applies in order, in one tick; log frames cause no tick.
//! test-pattern: [D] pure, the queue fed by hand, with the test seams `Queue::tick_gate` and `Store::reads`. Red until
//! the owner thread lands (each test names the batch that turns it green).

use super::*;

/// What `jobs/status` asks of the queue: the waiters and the machine block, each an ask to the owner.
async fn status_of(q: &Queue, now: u64) -> usize {
    q.waiter_lines().await.unwrap_or_default().len()
        + q.machine_block(now).await.unwrap_or_default().len()
}

// a long tick holds the queue's state; `ping` and every method that does not use the queue still answer, and no
// runtime worker waits on the queue. Green with B4 (every public method an async ask).
#[test]
fn ping_answers_during_a_long_tick() {
    saman::entry(|b| {
        saman::stall::enable();
        let rt = saman::Executor::new(2).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let (q, _out) = owned(b, &rt, dir.path(), false);
        let gate = q.tick_gate();
        gate.hold();
        // the long tick, a `Tick` message: the owner has the queue's state, and waits at its start
        q.tick_soon();
        skuld::wait_until("the tick holds the queue", 30, || {
            (gate.parked() == 1).then_some(())
        });
        // more `jobs/status` calls than the runtime has workers
        let (status_tx, status_rx) = std::sync::mpsc::channel();
        let _statuses: Vec<_> = (0..32)
            .map(|_| {
                let (q, tx) = (q.clone(), status_tx.clone());
                rt.spawn("test:status", async move {
                    status_of(&q, 100).await;
                    annall::done(tx.send(()), "status answered");
                })
            })
            .collect();
        // `ping` does not use the queue
        let (pong_tx, pong_rx) = std::sync::mpsc::channel();
        let _ping = rt.spawn("test:ping", async move {
            annall::done(pong_tx.send(()), "pong");
        });
        // a pass is at once; a failure is bounded by about a second of looks
        let mut looks = 0;
        let answered = skuld::wait_until("ping looked for", 30, || {
            looks += 1;
            match pong_rx.try_recv() {
                Ok(()) => Some(true),
                Err(_) if looks > 100 => Some(false),
                Err(_) => None,
            }
        });
        let waiting: Vec<_> = saman::stall::holders(Duration::from_millis(50))
            .into_iter()
            .filter(|h| h.2 == "test:status")
            .collect();
        // the held tick goes on, so that the runtime can end whatever the result
        gate.release();
        let mut seen = 0;
        skuld::wait_until("every status answered", 30, || {
            while status_rx.try_recv().is_ok() {
                seen += 1;
            }
            (seen == 32).then_some(())
        });
        rt.shutdown_timeout(Duration::from_secs(2));
        assert!(answered, "ping did not answer during the long tick");
        assert!(
            waiting.is_empty(),
            "runtime workers wait on the queue: {waiting:?}"
        );
    })
    .unwrap();
}

// (a tick reads no file: the job store is the owner's memory, so its reads are not counted any more)

/// Link event of RUNNER's frame F (no artifact frame: the link's number is not read).
fn event(runner: &str, f: Frame) -> LinkEvent {
    LinkEvent::Frame {
        runner: runner.into(),
        link: 0,
        frame: f,
    }
}

/// The queue's time of day, as the owner thread reads it for a batch.
fn wall() -> u64 {
    crate::clock::wall_secs() as u64
}

/// The wait that only ends a hung test, in seconds: what the tests wait for (a tick, a frame in the mailbox, a job's end)
/// takes as long as the machine takes, so it has no time of its own. A passing test never reaches it.
const HANG: u64 = 60;

/// Until F holds: the state of the owner thread has no event to wait on, so it is looked at (`skuld::wait_until`, which
/// looks at once and then at short steps) and the only bound is the hang guard, which fails the test with WHAT. Always
/// true when it returns; the caller's assertion keeps its message.
pub(super) fn reached(what: &str, mut f: impl FnMut() -> bool) -> bool {
    skuld::wait_until(what, HANG, || f().then_some(true))
}

/// What the owner thread gave the job layer so far, added to ALL.
fn drain(out: &mut Option<mpsc::UnboundedReceiver<Out>>, all: &mut Ticked) {
    let Some(rx) = out.as_mut() else { return };
    while let Ok(o) = rx.try_recv() {
        let mut fx = o.fx;
        all.starts.append(&mut fx.starts);
        all.outcomes.append(&mut fx.outcomes);
        all.evict.append(&mut fx.evict);
    }
}

/// A queue on its owner thread, restored (an empty store), and the owner's output.
pub(super) fn owned(
    b: &saman::Blocking,
    rt: &saman::Executor,
    dir: &std::path::Path,
    busy: bool,
) -> (TestQueue, Option<mpsc::UnboundedReceiver<Out>>) {
    let (q, _rx) = rt.drive(async { test_queue_unrestored(b, dir, None, busy) });
    // these tests are of the owner's own loop: it runs as the hub's does
    q.free_run();
    let out = q.take_out();
    let restored = rt.drive(q.restore_owned(Kept::default(), Default::default()));
    assert!(restored.is_ok(), "the restore ran: {restored:?}");
    // the restore's disk sources pass ends on its own thread and comes back as a message and a batch of its own: taken
    // here, so a test that counts the mailbox or holds a tick starts from a quiet owner
    q.disk_idle(b);
    q.settle_owner(false);
    (q, out)
}

// the frames of one attempt in one batch apply in the order they came, in one tick for the batch: the job ends
// `Pass`, and no phase follows its end. Green with B3 (the owner's batch).
#[test]
fn link_frames_apply_in_order_across_a_batch() {
    saman::entry(|b| {
        let rt = saman::Executor::new(2).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let (q, mut out) = owned(b, &rt, dir.path(), false);
        assert!(out.is_some(), "the owner's output is there to take");
        let t0 = wall();
        rt.block_on(async { add(&q, "r1", 600) });
        hello(&q, "r1", true, t0);
        ready(&q, "r1", 8000, &[], &[], t0);
        let mut s = job("x1", Priority::P3, 64);
        s.place.machine = Machine::Runner("r1".into());
        q.submit_on_owner(s, t0);
        assert_eq!(placed(&q, t0).as_deref(), Some("r1"), "offered to r1");
        let r = current(&q, "x1");
        let gate = q.tick_gate();
        // a first tick holds the owner, so that the three frames wait in the mailbox together
        gate.hold();
        q.tick_soon();
        assert!(
            reached("the owner's tick holds", || gate.parked() == 1),
            "the owner took the tick"
        );
        let base = gate.ticks();
        let grant = forseti::Grant {
            cores: 1,
            mem_cap_mib: 256,
            reserve_mib: 256,
        };
        let frames = vec![
            Frame::Admit {
                r: r.clone(),
                grant,
            },
            Frame::Started {
                r: r.clone(),
                unit: "u".into(),
                at: t0,
            },
            Frame::Finished {
                r,
                result: json!({ "verdict": "Pass" }),
            },
        ];
        rt.block_on(async {
            for f in frames {
                q.send_link(event("r1", f)).await;
            }
        });
        assert!(
            // the writer's ack of the batch before may wait beside them
            reached("the frames wait", || q.owner_depth() >= 3),
            "three frames in the mailbox"
        );
        gate.release();
        let mut got = Ticked::default();
        let ended = reached("x1 ends", || {
            drain(&mut out, &mut got);
            end_of(&got, "x1").is_some()
        });
        assert!(ended, "the job's end reached the job layer");
        let end = end_of(&got, "x1").unwrap_or_default();
        assert!(end.contains("Pass"), "the job ends Pass: {end:?}");
        let history = q.core(|st| st.store.events("x1"));
        assert_eq!(
            history.iter().position(|e| e.phase.ended().is_some()),
            history.len().checked_sub(1),
            "no phase after the end: {history:?}"
        );
        assert_eq!(
            gate.ticks() - base,
            1,
            "one tick for the batch of three frames after the held one"
        );
    })
    .unwrap();
}

// log frames change no state: 1000 of them cause at most one tick. Green with B3.
#[test]
fn log_frames_cause_no_tick() {
    saman::entry(|b| {
        let rt = saman::Executor::new(2).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let (q, _out) = owned(b, &rt, dir.path(), true);
        rt.block_on(async { add(&q, "r1", 600) });
        let r = JobRef {
            job: "x1".into(),
            attempt: 1,
            nonce: Nonce([7; 16]),
        };
        let gate = q.tick_gate();
        let base = gate.ticks();
        let barrier = rt.block_on(async {
            for upto in 1..=1000 {
                q.send_link(LinkEvent::Logged {
                    runner: "r1".into(),
                    r: r.clone(),
                    upto,
                })
                .await;
            }
            q.ask_owner(|_, _, _| ()).await
        });
        assert!(barrier.is_ok(), "the owner took every frame: {barrier:?}");
        let grew = gate.ticks() - base;
        assert!(grew <= 1, "1000 log frames caused {grew} ticks");
    })
    .unwrap();
}

// a `Submit`'s reply carries its own start: the job the tick placed is answered to its submitter with its slot, one that
// waits with none, and the start is not given to the job layer a second time. Green with B3.
#[test]
fn a_submit_reply_carries_its_own_start() {
    saman::entry(|b| {
        let rt = saman::Executor::new(2).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let (q, mut out) = owned(b, &rt, dir.path(), false);
        let first = rt.block_on(q.submit_owned(here_job("x1", Priority::P3, 64)));
        let second = rt.block_on(q.submit_owned(here_job("x2", Priority::P3, 64)));
        assert!(
            matches!(&first, Ok(Ok(Some(s))) if s.id == "x1"),
            "x1 is admitted at once: its slot is the reply's"
        );
        assert!(
            matches!(&second, Ok(Ok(None))),
            "x2 waits for the one slot: no start in its reply"
        );
        let mut got = Ticked::default();
        let barrier = rt.block_on(q.ask_owner(|_, _, _| ()));
        assert!(barrier.is_ok(), "the owner is up: {barrier:?}");
        drain(&mut out, &mut got);
        assert!(
            !got.starts.iter().any(|s| s == "x1"),
            "the start went to its reply, not to the job layer: {:?}",
            got.starts
        );
    })
    .unwrap();
}

// one tick runs for a batch of messages, never one for each: three submits that wait behind a held tick are one batch.
// Green with B3.
#[test]
fn one_tick_per_batch() {
    saman::entry(|b| {
        let rt = saman::Executor::new(2).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let (q, _out) = owned(b, &rt, dir.path(), false);
        let gate = q.tick_gate();
        gate.hold();
        q.tick_soon();
        assert!(
            reached("the owner's tick holds", || gate.parked() == 1),
            "the owner took the tick"
        );
        let base = gate.ticks();
        let submits: Vec<_> = (1..=3)
            .map(|n| {
                let q = q.clone();
                rt.spawn("test:submit", async move {
                    q.submit_owned(here_job(&format!("x{n}"), Priority::P3, 64))
                        .await
                })
            })
            .collect();
        assert!(
            reached("the submits wait", || q.owner_depth() == 3),
            "three submits in the mailbox"
        );
        gate.release();
        // the answers are kept until the tick count is read: a dropped slot tells the owner to free its room,
        // which is a tick of its own
        let answered = rt.block_on(async {
            let mut kept = Vec::new();
            for s in submits {
                if let Ok(Ok(Ok(slot))) = s.await {
                    kept.push(slot);
                }
            }
            kept
        });
        assert_eq!(answered.len(), 3, "every submit was answered");
        assert_eq!(
            gate.ticks() - base,
            1,
            "one tick for the batch of three submits after the held one"
        );
        drop(answered);
    })
    .unwrap();
}

// a runner's log frame is written to the hub's copy while the owner holds a long tick: the route table answers it, the
// owner is never asked. Green with B4.
#[test]
fn write_log_never_waits_on_the_owner() {
    saman::entry(|b2| {
        let rt = saman::Executor::new(2).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let (q, _out) = owned(b2, &rt, dir.path(), false);
        let t0 = wall();
        rt.block_on(async { add(&q, "r1", 600) });
        hello(&q, "r1", true, t0);
        ready(&q, "r1", 8000, &[], &[], t0);
        let mut s = job("x1", Priority::P3, 64);
        s.place.machine = Machine::Runner("r1".into());
        q.submit_on_owner(s, t0);
        assert_eq!(placed(&q, t0).as_deref(), Some("r1"), "offered to r1");
        let r = current(&q, "x1");
        let gate = q.tick_gate();
        // the owner's tick holds the queue's state
        gate.hold();
        q.tick_soon();
        assert!(
            reached("the owner's tick holds", || gate.parked() == 1),
            "the owner took the tick"
        );
        // the write comes from a thread of its own, as a runner's read loop does
        let route = q.route();
        let (tx, rx) = std::sync::mpsc::channel();
        let writer = saman::spawn_thread("test:write-log", move |b| {
            annall::done(
                tx.send(route.write_log(b, "r1", &r, 0, 0, b"hello")),
                "written",
            );
        });
        let wrote = reached("the log frame is written", || {
            matches!(
                rx.try_recv(),
                Ok(Some(Ok(crate::runners::link::Appended { to: 5, .. })))
            )
        });
        gate.release();
        if let Ok(w) = writer {
            annall::done(
                saman::join(b2, w).map_err(|_| "the writer panicked"),
                "writer ended",
            );
        }
        assert!(wrote, "the log frame waited for the owner's tick");
        let kept = eitri::fs::read(b2, dir.path().join("x1").join("log")).unwrap_or_default();
        assert_eq!(kept, b"hello", "the hub's copy holds the bytes");
    })
    .unwrap();
}

// the log positions of one attempt that wait in the mailbox together are one event for the owner: the last. The
// frames of two attempts, and a frame of another kind between two, keep each its own. Green with B3.
#[test]
fn logged_and_clock_frames_coalesce_per_attempt() {
    saman::entry(|b| {
        let rt = saman::Executor::new(2).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let (q, _out) = owned(b, &rt, dir.path(), false);
        rt.block_on(async { add(&q, "r1", 600) });
        let attempt = |job: &str| JobRef {
            job: job.into(),
            attempt: 1,
            nonce: Nonce([7; 16]),
        };
        let gate = q.tick_gate();
        gate.hold();
        // the clock task's `due` may come first on a loaded machine (gate cand7): the owner then holds that one, and the
        // tick this test asked for waits behind it. The test makes that order its own, so it never depends on the load.
        q.due_soon();
        assert!(
            reached("the owner's due holds", || gate.parked() == 1),
            "the owner took the due"
        );
        q.tick_soon();
        // what waits behind the held pass now (the tick) is not one of the frames
        let waiting = q.owner_depth();
        let before = q.owner_links();
        rt.block_on(async {
            for upto in 1..=50 {
                q.send_link(LinkEvent::Logged {
                    runner: "r1".into(),
                    r: attempt("x1"),
                    upto,
                })
                .await;
            }
            for upto in 1..=3 {
                q.send_link(LinkEvent::Logged {
                    runner: "r1".into(),
                    r: attempt("x2"),
                    upto,
                })
                .await;
            }
            for _ in 0..20 {
                q.send_link(LinkEvent::Clock {
                    runner: "r1".into(),
                    skew: crate::runners::health::Skew {
                        ms: 0,
                        within_ms: 1,
                    },
                    slow: None,
                    watch: None,
                })
                .await;
            }
        });
        assert!(
            reached("the frames wait", || q.owner_depth() == waiting + 73),
            "73 frames in the mailbox"
        );
        gate.release();
        let barrier = rt.block_on(q.ask_owner(|_, _, _| ()));
        assert!(barrier.is_ok(), "the owner is up: {barrier:?}");
        assert_eq!(
            q.owner_links() - before,
            3,
            "the last position of x1, the last of x2, the last clock reading: 73 frames, 3 events"
        );
    })
    .unwrap();
}

// the gate counts the ticks that wait at its start, apart from the ticks that ran before the hold (gate cand4: a test took
// a tick that an earlier event had asked for as the tick it held, read "the owner waits" at once, sent its frames to an
// owner that drained them, and waited 60 s for a mailbox depth that never came). A tick that ran with no hold is not parked;
// a tick that waits is, and the frames then wait in the mailbox behind it.
#[test]
fn a_tick_that_ran_before_the_hold_is_not_a_parked_tick() {
    saman::entry(|b| {
        let rt = saman::Executor::new(2).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let (q, _out) = owned(b, &rt, dir.path(), false);
        let gate = q.tick_gate();
        let base = gate.ticks();
        q.tick_soon();
        assert!(
            reached("the tick ran", || gate.ticks() > base),
            "the owner ran a tick with no hold"
        );
        assert_eq!(gate.parked(), 0, "a tick with no hold waited for nothing");
        gate.hold();
        q.tick_soon();
        assert!(
            reached("a tick waits at the gate", || gate.parked() == 1),
            "the held tick is the one parked"
        );
        rt.block_on(async {
            q.send_link(LinkEvent::Logged {
                runner: "r1".into(),
                r: JobRef {
                    job: "x1".into(),
                    attempt: 1,
                    nonce: Nonce([7; 16]),
                },
                upto: 1,
            })
            .await;
        });
        assert!(
            reached("the frame waits", || q.owner_depth() == 1),
            "the held owner leaves the frame in the mailbox"
        );
        gate.release();
        let barrier = rt.block_on(q.ask_owner(|_, _, _| ()));
        assert!(barrier.is_ok(), "the owner is up: {barrier:?}");
        assert_eq!(gate.parked(), 1, "one tick waited");
    })
    .unwrap();
}

// a loss, a `bye` and a result go to the owner with no permit, so they never wait behind a flood of log positions that
// holds every permit; a log position does wait. Green with B3.
#[test]
fn lost_and_bye_never_wait_for_a_permit() {
    saman::entry(|b| {
        let rt = saman::Executor::new(2).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let (q, _out) = owned(b, &rt, dir.path(), false);
        rt.block_on(async { add(&q, "r1", 600) });
        let gate = q.tick_gate();
        gate.hold();
        q.tick_soon();
        assert!(
            reached("the owner's tick holds", || gate.parked() == 1),
            "the owner took the tick"
        );
        // every permit is taken by a log position that waits in the mailbox
        let logged = |upto: u64| LinkEvent::Logged {
            runner: "r1".into(),
            r: JobRef {
                job: "x1".into(),
                attempt: 1,
                nonce: Nonce([7; 16]),
            },
            upto,
        };
        rt.block_on(async {
            for upto in 0..MAILBOX as u64 {
                q.send_link(logged(upto)).await;
            }
        });
        let sent = |ev: LinkEvent| {
            let q = q.clone();
            let (tx, rx) = std::sync::mpsc::channel();
            let task = rt.spawn("test:send", async move {
                q.send_link(ev).await;
                annall::done(tx.send(()), "sent");
            });
            (task, rx)
        };
        let (_lost_task, lost) = sent(LinkEvent::Lost {
            runner: "r1".into(),
            why: "test".into(),
        });
        let (_bye_task, bye) = sent(LinkEvent::Bye {
            runner: "r1".into(),
            account: None,
        });
        let (_logged_task, one_more) = sent(logged(MAILBOX as u64));
        let lost_sent = reached("the loss is sent", || lost.try_recv().is_ok());
        let bye_sent = reached("the bye is sent", || bye.try_recv().is_ok());
        // the log position has waited as long: it is still waiting for a permit
        let logged_sent = one_more.try_recv().is_ok();
        gate.release();
        assert!(lost_sent, "a loss waited for a permit");
        assert!(bye_sent, "a bye waited for a permit");
        assert!(!logged_sent, "a log position took no permit");
    })
    .unwrap();
}

// a submitter that gives up (its reply is dropped) still has its job launched, by the job layer, once. Green with B3.
#[test]
fn a_dropped_submit_reply_launches_once() {
    saman::entry(|b| {
        let rt = saman::Executor::new(2).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let (q, mut out) = owned(b, &rt, dir.path(), false);
        let gate = q.tick_gate();
        gate.hold();
        q.tick_soon();
        assert!(
            reached("the owner's tick holds", || gate.parked() == 1),
            "the owner took the tick"
        );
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
        // the caller goes away before its answer: its reply has no receiver
        submit.abort();
        rt.block_on(async move {
            annall::done(submit.await.map(|_| ()), "the submit task ended");
        });
        gate.release();
        let mut got = Ticked::default();
        let started = reached("x1 is started", || {
            drain(&mut out, &mut got);
            got.starts.iter().any(|s| s == "x1")
        });
        assert!(started, "the job layer is given the start");
        let barrier = rt.block_on(q.ask_owner(|_, _, _| ()));
        assert!(barrier.is_ok(), "the owner is up: {barrier:?}");
        drain(&mut out, &mut got);
        assert_eq!(
            got.starts.iter().filter(|s| *s == "x1").count(),
            1,
            "launched exactly once: {:?}",
            got.starts
        );
        assert!(q.job_on_owner("x1").is_some(), "the job was not given back");
    })
    .unwrap();
}

// the owner holds every message until the restore has run: a `hello` that comes first waits for it. Green with B3.
#[test]
fn hello_before_restore_waits() {
    saman::entry(|b| {
        let rt = saman::Executor::new(2).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let (q, _rx) = rt.block_on(async { test_queue_unrestored(b, dir.path(), None, false) });
        // the hub's own owner: it holds a hello until the restore
        q.free_run();
        rt.block_on(async { add(&q, "r1", 600) });
        let unsettled = |q: &Queue| {
            q.core(|st| {
                matches!(
                    st.state_of("r1"),
                    Some(forseti::RunnerState::Unreachable { since: 0 })
                )
            })
        };
        assert!(unsettled(&q), "a new link is unreachable until its hello");
        let hello_ok = Frame::HelloOk {
            version: PROTO_VERSION,
            bundle: String::new(),
            hub_id: "h".into(),
            runner_id: String::new(),
            boot_id: String::new(),
            linger: true,
            attempts: vec![],
            missing: vec![],
            ceiling_mib: 0,
        };
        rt.block_on(q.send_link(event("r1", hello_ok)));
        assert!(
            reached("the owner holds the hello", || q.owner_held() == 1),
            "the owner took the hello and keeps it"
        );
        assert!(unsettled(&q), "the hello waits for the restore");
        let restored = rt.block_on(q.restore_owned(Kept::default(), Default::default()));
        assert!(restored.is_ok(), "the restore ran: {restored:?}");
        let barrier = rt.block_on(q.ask_owner(|_, _, _| ()));
        assert!(barrier.is_ok(), "the owner is up: {barrier:?}");
        assert!(
            !unsettled(&q),
            "the held hello was applied after the restore"
        );
        assert_eq!(q.owner_held(), 0, "nothing is held now");
    })
    .unwrap();
}

// an ask that comes before the restore is held, and is answered once the restore has run: a `jobs/disk` that comes just
// after a start waits and is not lost. A guard of the designed order.
#[test]
fn an_ask_before_the_restore_is_held_then_answered() {
    saman::entry(|b| {
        let rt = saman::Executor::new(2).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let (q, _rx) = rt.block_on(async { test_queue_unrestored(b, dir.path(), None, false) });
        q.free_run();
        let (answered, answer) = std::sync::mpsc::channel();
        let asked = q.clone();
        let _ask = rt.spawn("test:disk-runs", async move {
            let runs = asked.disk_runs(0).await.map(|runs| runs.of.len());
            annall::done(answered.send(runs), "the answer");
        });
        assert!(
            reached("the owner holds the ask", || q.owner_held() == 1),
            "the owner took the ask and keeps it"
        );
        assert!(answer.try_recv().is_err(), "no answer before the restore");
        let restored = rt.block_on(q.restore_owned(Kept::default(), Default::default()));
        assert!(restored.is_ok(), "the restore ran: {restored:?}");
        let mut got = None;
        assert!(
            reached("the ask is answered", || {
                got = answer.try_recv().ok();
                got.is_some()
            }),
            "the held ask is answered"
        );
        assert!(matches!(got, Some(Ok(0))), "no run is recorded: {got:?}");
        assert_eq!(q.owner_held(), 0, "nothing is held now");
    })
    .unwrap();
}

// an `ask` made on the owner thread is an error in every build, never a wait for itself. Green with B3.
#[test]
fn ask_on_the_owner_thread_is_an_error() {
    saman::entry(|b| {
        let rt = saman::Executor::new(2).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let (q, _out) = owned(b, &rt, dir.path(), false);
        let inner = rt.block_on(
            q.ask_owner(|_, q, _| saman::block_on_current(q.ask_owner(|_, _, _| ())).is_err()),
        );
        assert!(
            matches!(inner, Ok(true)),
            "the owner's ask to itself is refused: {inner:?}"
        );
    })
    .unwrap();
}

// (the tick has no view of its own any more: every look reads the store's memory, which the owner alone changes)

// a job's frozen inputs go with its end; a job id submitted again with other inputs has those, never the old ones.
#[test]
fn a_resubmitted_id_with_new_inputs_reads_them_again() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let with = |key: &str| {
                let mut s = job("x1", Priority::P3, 64);
                s.inputs = Some(frozen(key, 1));
                s
            };
            let key_of = |q: &Queue| {
                let j = q.job_on_owner("x1").expect("x1 is in the store");
                q.core(move |st| st.frozen(&j).map(|f| f.input_key.clone()))
            };
            q.submit_on_owner(with("K1"), 100);
            assert_eq!(key_of(&q), Some("K1".to_string()), "the first inputs");
            assert_eq!(key_of(&q), Some("K1".to_string()));
            q.stop_on_owner("x1", "t", 101).expect("x1 stops");
            q.tick(102);
            assert!(
                q.core(|st| st.frozen_of("x1").is_none()),
                "the ended job's inputs go"
            );
            q.submit_on_owner(with("K2"), 103);
            assert_eq!(key_of(&q), Some("K2".to_string()), "the new inputs");
            q.tick(104);
            assert_eq!(key_of(&q), Some("K2".to_string()), "they stay");
        })
    })
    .unwrap();
}

// two jobs with one input key, of two worktrees, before and after a push: each has its own worktree and its own count of
// commits that the origin lacks
#[test]
fn two_jobs_with_one_input_key_keep_their_own_inputs() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            for (id, tree, ahead) in [("x1", "/src/one", 1), ("x2", "/src/two", 0)] {
                let mut inputs = frozen("K", 0);
                inputs.worktree = tree.into();
                inputs.visibility = sync::Visibility::Public;
                inputs.not_on_origin = ahead;
                let mut s = job(id, Priority::P3, 64);
                s.inputs = Some(inputs);
                q.submit_on_owner(s, 100);
            }
            q.tick(101);
            let of = |id: &'static str| {
                q.core(move |st| {
                    st.frozen_of(id)
                        .map(|f| (f.worktree.clone(), f.not_on_origin))
                })
            };
            assert_eq!(of("x1"), Some(("/src/one".into(), 1)));
            assert_eq!(of("x2"), Some(("/src/two".into(), 0)));
        })
    })
    .unwrap();
}
