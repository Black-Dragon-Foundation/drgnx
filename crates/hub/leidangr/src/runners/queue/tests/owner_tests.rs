//! The queue's owner thread (the runners queue owner-thread design): while the queue works, the hub answers; a tick reads
//! the job store once; a batch of link events applies in order, in one tick; log frames cause no tick.
//! test-pattern: [D] pure, the queue fed by hand, with the test seams `Queue::tick_gate` and `Store::reads`. Red until
//! the owner thread lands (each test names the batch that turns it green).

use super::*;

/// What `jobs/status` asks of the queue: the waiters and the machine block. B4 turns these into asks.
fn status_of(q: &Queue, now: u64) -> usize {
    q.waiter_lines().len() + q.machine_block(now).len()
}

// a long tick holds the queue's state; `ping` and every method that does not use the queue still answer, and no
// runtime worker waits on the queue. Green with B4 (every public method an async ask).
#[test]
fn ping_answers_during_a_long_tick() {
    saman::stall::enable();
    let rt = saman::Executor::new(2).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let (q, _rx) = rt.block_on(async { test_queue(dir.path(), None, false) });
    let gate = q.tick_gate();
    gate.hold();
    // the long tick: it has the queue's state, and waits at its start
    let ticking = q.clone();
    let _tick = rt.spawn("test:tick", async move {
        ticking.tick(100);
    });
    skuld::wait_until("the tick holds the queue", 30, || {
        (gate.ticks() == 1).then_some(())
    });
    // more `jobs/status` calls than the runtime has workers
    let (status_tx, status_rx) = std::sync::mpsc::channel();
    let _statuses: Vec<_> = (0..32)
        .map(|_| {
            let (q, tx) = (q.clone(), status_tx.clone());
            rt.spawn("test:status", async move {
                status_of(&q, 100);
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
            q.submit(job(&format!("x{n}"), Priority::P3, 64), 100);
        }
        q.tick(100);
        let before = q.lock().store.reads();
        q.tick(101);
        let after = q.lock().store.reads();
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

/// Link event of RUNNER's frame F.
fn event(runner: &str, f: Frame) -> LinkEvent {
    LinkEvent::Frame {
        runner: runner.into(),
        frame: f,
    }
}

// the frames of one attempt in one batch apply in the order they came, in one tick for the batch: the job ends
// `Pass`, and no phase follows its end. Green with B3 (the owner's batch).
#[test]
fn link_frames_apply_in_order_across_a_batch() {
    saman::block_on_current(async move {
        let dir = tempfile::tempdir().unwrap();
        let (q, _rx) = test_queue(dir.path(), None, false);
        add(&q, "r1", 600);
        hello(&q, "r1", true, 100);
        ready(&q, "r1", 8000, &[], &[], 100);
        let mut s = job("x1", Priority::P3, 64);
        s.place.machine = Machine::Runner("r1".into());
        q.submit(s, 100);
        assert_eq!(placed(&q, 100).as_deref(), Some("r1"), "offered to r1");
        let r = current(&q, "x1");
        let gate = q.tick_gate();
        let ticks = gate.ticks();
        let grant = forseti::Grant {
            cores: 1,
            mem_cap_mib: 256,
            reserve_mib: 256,
        };
        let t = q.link_batch(
            vec![
                event(
                    "r1",
                    Frame::Admit {
                        r: r.clone(),
                        grant,
                    },
                ),
                event(
                    "r1",
                    Frame::Started {
                        r: r.clone(),
                        unit: "u".into(),
                        at: 101,
                    },
                ),
                event(
                    "r1",
                    Frame::Finished {
                        r,
                        result: json!({ "verdict": "Pass" }),
                    },
                ),
            ],
            101,
        );
        let end = end_of(&t, "x1").unwrap_or_default();
        assert!(end.contains("Pass"), "the job ends Pass: {end:?}");
        let history = q.lock().store.events("x1");
        assert_eq!(
            history.iter().position(|e| e.phase.ended().is_some()),
            history.len().checked_sub(1),
            "no phase after the end: {history:?}"
        );
        assert_eq!(
            gate.ticks() - ticks,
            1,
            "one tick for the batch of three frames"
        );
    })
}

// log frames change no state: 1000 of them cause at most one tick. Green with B3.
#[test]
fn log_frames_cause_no_tick() {
    saman::block_on_current(async move {
        let dir = tempfile::tempdir().unwrap();
        let (q, _rx) = test_queue(dir.path(), None, true);
        add(&q, "r1", 600);
        let r = JobRef {
            job: "x1".into(),
            attempt: 1,
            nonce: Nonce([7; 16]),
        };
        let gate = q.tick_gate();
        let ticks = gate.ticks();
        let batch = (1..=1000)
            .map(|upto| LinkEvent::Logged {
                runner: "r1".into(),
                r: r.clone(),
                upto,
            })
            .collect();
        q.link_batch(batch, 101);
        let grew = gate.ticks() - ticks;
        assert!(grew <= 1, "1000 log frames caused {grew} ticks");
    })
}

/// Job ID (see [`here_job`]) that needs the jobs NEEDS.
fn needing(id: &str, needs: &[&str]) -> Submit {
    let mut s = here_job(id, Priority::P3, 64);
    s.spec.needs = needs.iter().map(|n| JobId((*n).into())).collect();
    s
}

/// What the view of the tick that just ended held, against the live jobs the store reads: equal, or no view was made.
fn view_matched(q: &Queue) -> Option<bool> {
    q.lock().store.view_matched()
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
        q.submit(here_job("a", Priority::P3, 64), 100);
        q.submit(needing("b", &["a"]), 100);
        q.submit(needing("c", &["b"]), 100);
        q.submit(here_job("d", Priority::P2, 64), 100);
        q.tick(100);
        assert_eq!(view_matched(&q), Some(true), "the first tick places d");
        q.tick(101);
        assert_eq!(view_matched(&q), Some(true), "a tick that changes nothing");
        // a stop of a, inside a view: three jobs written by one transition
        {
            let mut st = q.lock();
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
            assert_eq!(
                st.store.view_matched(),
                Some(true),
                "a cascade over a, b and c"
            );
        }
        q.tick(103);
        assert_eq!(view_matched(&q), Some(true), "the tick after the cascade");
        q.ended("d", Exited::new(forseti::Verdict::Pass, 5.0), 110);
        q.release("d");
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
            let j = q.job("x1").expect("x1 is in the store");
            q.lock().frozen(&j).map(|f| f.input_key.clone())
        };
        q.submit(with("K1"), 100);
        assert_eq!(key_of(&q), Some("K1".to_string()), "the first inputs");
        let before = q.lock().store.reads().input;
        assert_eq!(key_of(&q), Some("K1".to_string()));
        assert_eq!(
            q.lock().store.reads().input,
            before,
            "the inputs of a job are read once"
        );
        q.stop("x1", "t", 101).expect("x1 stops");
        q.tick(102);
        assert!(
            !q.lock().inputs.contains_key("K1"),
            "no live job uses K1: its entry goes"
        );
        q.submit(with("K2"), 103);
        assert_eq!(key_of(&q), Some("K2".to_string()), "the new inputs");
        q.tick(104);
        let st = q.lock();
        assert!(st.inputs.contains_key("K2"), "a job uses K2: it stays");
        assert!(!st.inputs.contains_key("K1"), "K1 stays gone");
    })
}
