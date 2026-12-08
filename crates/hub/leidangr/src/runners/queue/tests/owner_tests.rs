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
    saman::stall::enable();
    let rt = saman::Executor::new(2).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let (q, _out) = owned(&rt, dir.path(), false);
    let gate = q.tick_gate();
    let base = gate.ticks();
    gate.hold();
    // the long tick, a `Tick` message: the owner has the queue's state, and waits at its start
    q.tick_soon();
    skuld::wait_until("the tick holds the queue", 30, || {
        (gate.ticks() == base + 1).then_some(())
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
}

// a tick reads the job store once: one `live_all`, no `live`, and the frozen inputs of a job read before are not read
// again. Green with B2.
#[test]
fn a_tick_reads_the_store_once() {
    saman::block_on_current(async move {
        let dir = tempfile::tempdir().unwrap();
        let (q, _rx) = test_queue(dir.path(), None, true);
        for n in 1..=5 {
            q.submit_on_owner(job(&format!("x{n}"), Priority::P3, 64), 100);
        }
        q.tick(100);
        let before = q.core(|st| st.store.reads());
        q.tick(101);
        let after = q.core(|st| st.store.reads());
        assert_eq!(
            after.live_all - before.live_all,
            1,
            "one read of the live jobs per tick: {before:?} then {after:?}"
        );
        assert_eq!(after.live, before.live, "no other read of them: {after:?}");
        assert_eq!(
            after.input, before.input,
            "inputs read before are not read again: {after:?}"
        );
    })
}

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

/// F looked at every 10 ms, for about three seconds: whether it held. A failure is bounded and is the caller's assertion.
pub(super) fn reached(what: &str, mut f: impl FnMut() -> bool) -> bool {
    let mut looks = 0;
    skuld::wait_until(what, 30, || {
        looks += 1;
        match f() {
            true => Some(true),
            false if looks > 300 => Some(false),
            false => None,
        }
    })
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
    rt: &saman::Executor,
    dir: &std::path::Path,
    busy: bool,
) -> (Arc<Queue>, Option<mpsc::UnboundedReceiver<Out>>) {
    let (q, _rx) = rt.block_on(async { test_queue_unrestored(dir, None, busy) });
    let out = q.take_out();
    let restored = rt.block_on(q.restore_owned(Kept::default(), Default::default()));
    assert!(restored.is_ok(), "the restore ran: {restored:?}");
    (q, out)
}

// the frames of one attempt in one batch apply in the order they came, in one tick for the batch: the job ends
// `Pass`, and no phase follows its end. Green with B3 (the owner's batch).
#[test]
fn link_frames_apply_in_order_across_a_batch() {
    let rt = saman::Executor::new(2).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let (q, mut out) = owned(&rt, dir.path(), false);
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
    let base = gate.ticks();
    // a first tick holds the owner, so that the three frames wait in the mailbox together
    gate.hold();
    q.tick_soon();
    assert!(
        reached("the owner's tick holds", || gate.ticks() == base + 1),
        "the owner took the tick"
    );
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
        reached("the frames wait", || q.owner_depth() == 3),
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
        2,
        "the held tick, and one tick for the batch of three frames"
    );
}

// log frames change no state: 1000 of them cause at most one tick. Green with B3.
#[test]
fn log_frames_cause_no_tick() {
    let rt = saman::Executor::new(2).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let (q, _out) = owned(&rt, dir.path(), true);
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
        q.ask_owner(|_, _| ()).await
    });
    assert!(barrier.is_ok(), "the owner took every frame: {barrier:?}");
    let grew = gate.ticks() - base;
    assert!(grew <= 1, "1000 log frames caused {grew} ticks");
}

// a `Submit`'s reply carries its own start: the job the tick placed is answered to its submitter with its slot, one that
// waits with none, and the start is not given to the job layer a second time. Green with B3.
#[test]
fn a_submit_reply_carries_its_own_start() {
    let rt = saman::Executor::new(2).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let (q, mut out) = owned(&rt, dir.path(), false);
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
    let barrier = rt.block_on(q.ask_owner(|_, _| ()));
    assert!(barrier.is_ok(), "the owner is up: {barrier:?}");
    drain(&mut out, &mut got);
    assert!(
        !got.starts.iter().any(|s| s == "x1"),
        "the start went to its reply, not to the job layer: {:?}",
        got.starts
    );
}

// one tick runs for a batch of messages, never one for each: three submits that wait behind a held tick are one batch.
// Green with B3.
#[test]
fn one_tick_per_batch() {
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
    let answered = rt.block_on(async {
        let mut ok = 0;
        for s in submits {
            if matches!(s.await, Ok(Ok(Ok(_)))) {
                ok += 1;
            }
        }
        ok
    });
    assert_eq!(answered, 3, "every submit was answered");
    assert_eq!(
        gate.ticks() - base,
        2,
        "the held tick, and one tick for the batch of three submits"
    );
}

// a runner's log frame is written to the hub's copy while the owner holds a long tick: the route table answers it, the
// owner is never asked. Green with B4.
#[test]
fn write_log_never_waits_on_the_owner() {
    let rt = saman::Executor::new(2).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let (q, _out) = owned(&rt, dir.path(), false);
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
    let base = gate.ticks();
    // the owner's tick holds the queue's state
    gate.hold();
    q.tick_soon();
    assert!(
        reached("the owner's tick holds", || gate.ticks() == base + 1),
        "the owner took the tick"
    );
    // the write comes from a thread of its own, as a runner's read loop does
    let route = q.route();
    let (tx, rx) = std::sync::mpsc::channel();
    let writer = saman::spawn_thread("test:write-log", move || {
        annall::done(
            tx.send(route.write_log("r1", &r, 0, 0, b"hello")),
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
        annall::done(w.join().map_err(|_| "the writer panicked"), "writer ended");
    }
    assert!(wrote, "the log frame waited for the owner's tick");
    let kept = std::fs::read(dir.path().join("x1").join("log")).unwrap_or_default();
    assert_eq!(kept, b"hello", "the hub's copy holds the bytes");
}

// the log positions of one attempt that wait in the mailbox together are one event for the owner: the last. The
// frames of two attempts, and a frame of another kind between two, keep each its own. Green with B3.
#[test]
fn logged_and_clock_frames_coalesce_per_attempt() {
    let rt = saman::Executor::new(2).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let (q, _out) = owned(&rt, dir.path(), false);
    rt.block_on(async { add(&q, "r1", 600) });
    let attempt = |job: &str| JobRef {
        job: job.into(),
        attempt: 1,
        nonce: Nonce([7; 16]),
    };
    let gate = q.tick_gate();
    let base = gate.ticks();
    gate.hold();
    q.tick_soon();
    assert!(
        reached("the owner's tick holds", || gate.ticks() == base + 1),
        "the owner took the tick"
    );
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
            })
            .await;
        }
    });
    assert!(
        reached("the frames wait", || q.owner_depth() == 73),
        "73 frames in the mailbox"
    );
    gate.release();
    let barrier = rt.block_on(q.ask_owner(|_, _| ()));
    assert!(barrier.is_ok(), "the owner is up: {barrier:?}");
    assert_eq!(
        q.owner_links() - before,
        3,
        "the last position of x1, the last of x2, the last clock reading: 73 frames, 3 events"
    );
}

// a loss, a `bye` and a result go to the owner with no permit, so they never wait behind a flood of log positions that
// holds every permit; a log position does wait. Green with B3.
#[test]
fn lost_and_bye_never_wait_for_a_permit() {
    let rt = saman::Executor::new(2).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let (q, _out) = owned(&rt, dir.path(), false);
    rt.block_on(async { add(&q, "r1", 600) });
    let gate = q.tick_gate();
    let base = gate.ticks();
    gate.hold();
    q.tick_soon();
    assert!(
        reached("the owner's tick holds", || gate.ticks() == base + 1),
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
}

// a submitter that gives up (its reply is dropped) still has its job launched, by the job layer, once. Green with B3.
#[test]
fn a_dropped_submit_reply_launches_once() {
    let rt = saman::Executor::new(2).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let (q, mut out) = owned(&rt, dir.path(), false);
    let gate = q.tick_gate();
    let base = gate.ticks();
    gate.hold();
    q.tick_soon();
    assert!(
        reached("the owner's tick holds", || gate.ticks() == base + 1),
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
    let barrier = rt.block_on(q.ask_owner(|_, _| ()));
    assert!(barrier.is_ok(), "the owner is up: {barrier:?}");
    drain(&mut out, &mut got);
    assert_eq!(
        got.starts.iter().filter(|s| *s == "x1").count(),
        1,
        "launched exactly once: {:?}",
        got.starts
    );
    assert!(q.job_on_owner("x1").is_some(), "the job was not given back");
}

// the owner holds every message until the restore has run: a `hello` that comes first waits for it. Green with B3.
#[test]
fn hello_before_restore_waits() {
    let rt = saman::Executor::new(2).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let (q, _rx) = rt.block_on(async { test_queue_unrestored(dir.path(), None, false) });
    rt.block_on(async { add(&q, "r1", 600) });
    let unsettled = |q: &Queue| {
        q.core(|st| {
            st.runners
                .get("r1")
                .is_some_and(|r| matches!(r.state, forseti::RunnerState::Unreachable { since: 0 }))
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
    };
    rt.block_on(q.send_link(event("r1", hello_ok)));
    assert!(
        reached("the owner holds the hello", || q.owner_held() == 1),
        "the owner took the hello and keeps it"
    );
    assert!(unsettled(&q), "the hello waits for the restore");
    let restored = rt.block_on(q.restore_owned(Kept::default(), Default::default()));
    assert!(restored.is_ok(), "the restore ran: {restored:?}");
    let barrier = rt.block_on(q.ask_owner(|_, _| ()));
    assert!(barrier.is_ok(), "the owner is up: {barrier:?}");
    assert!(
        !unsettled(&q),
        "the held hello was applied after the restore"
    );
    assert_eq!(q.owner_held(), 0, "nothing is held now");
}

// an `ask` made on the owner thread is an error in every build, never a wait for itself. Green with B3.
#[test]
fn ask_on_the_owner_thread_is_an_error() {
    let rt = saman::Executor::new(2).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let (q, _out) = owned(&rt, dir.path(), false);
    let inner =
        rt.block_on(q.ask_owner(|q, _| saman::block_on_current(q.ask_owner(|_, _| ())).is_err()));
    assert!(
        matches!(inner, Ok(true)),
        "the owner's ask to itself is refused: {inner:?}"
    );
}

/// Job ID (see [`here_job`]) that needs the jobs NEEDS.
fn needing(id: &str, needs: &[&str]) -> Submit {
    let mut s = here_job(id, Priority::P3, 64);
    s.spec.needs = needs.iter().map(|n| JobId((*n).into())).collect();
    s
}

/// What the view of the tick that just ended held, against the live jobs the store reads: equal, or no view was made.
fn view_matched(q: &Queue) -> Option<bool> {
    q.core(|st| st.store.view_matched())
}

// the tick's view of the live jobs equals what the store reads, after each tick and after a transaction that
// cascades (a stop of a need ends the jobs that wait for it, and the ones that wait for those). Green with B2.
#[test]
fn tick_view_equals_live_after_each_tick() {
    saman::block_on_current(async move {
        let dir = tempfile::tempdir().unwrap();
        let (q, _rx) = test_queue(dir.path(), None, false);
        q.tick(99);
        assert_eq!(view_matched(&q), Some(true), "a tick over no job");
        q.submit_on_owner(here_job("a", Priority::P3, 64), 100);
        q.submit_on_owner(needing("b", &["a"]), 100);
        q.submit_on_owner(needing("c", &["b"]), 100);
        q.submit_on_owner(here_job("d", Priority::P2, 64), 100);
        q.tick(100);
        assert_eq!(view_matched(&q), Some(true), "the first tick places d");
        q.tick(101);
        assert_eq!(view_matched(&q), Some(true), "a tick that changes nothing");
        // a stop of a, inside a view: three jobs written by one transition
        let cascade = q.core(|st| {
            let ctx = st.ctx(102);
            st.store.begin_view();
            let stop = jb::Stop {
                by: "t".into(),
                at: 102,
            };
            st.store
                .apply("a", jb::Event::Stop(stop), &ctx)
                .expect("a stops");
            st.store.end_view();
            st.store.view_matched()
        });
        assert_eq!(cascade, Some(true), "a cascade over a, b and c");
        q.tick(103);
        assert_eq!(view_matched(&q), Some(true), "the tick after the cascade");
        q.ended_on_owner("d", Exited::new(forseti::Verdict::Pass, 5.0), 110);
        q.release_on_owner("d");
        q.tick(111);
        assert_eq!(view_matched(&q), Some(true), "the tick after d ends");
    })
}

// a job's frozen inputs are read once, and kept by their key until no live job uses it; a job id submitted again with
// other inputs reads them again, never the old ones. Green with B2.
#[test]
fn a_resubmitted_id_with_new_inputs_reads_them_again() {
    saman::block_on_current(async move {
        let dir = tempfile::tempdir().unwrap();
        let (q, _rx) = test_queue(dir.path(), None, true);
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
        let before = q.core(|st| st.store.reads().input);
        assert_eq!(key_of(&q), Some("K1".to_string()));
        assert_eq!(
            q.core(|st| st.store.reads().input),
            before,
            "the inputs of a job are read once"
        );
        q.stop_on_owner("x1", "t", 101).expect("x1 stops");
        q.tick(102);
        assert!(
            !q.core(|st| st.inputs.contains_key("K1")),
            "no live job uses K1: its entry goes"
        );
        q.submit_on_owner(with("K2"), 103);
        assert_eq!(key_of(&q), Some("K2".to_string()), "the new inputs");
        q.tick(104);
        let (has_k2, has_k1) =
            q.core(|st| (st.inputs.contains_key("K2"), st.inputs.contains_key("K1")));
        assert!(has_k2, "a job uses K2: it stays");
        assert!(!has_k1, "K1 stays gone");
    })
}
