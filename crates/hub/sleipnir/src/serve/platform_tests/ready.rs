//! The `ready` read and what asks for it (the concurrency audit, C5).
//!
//! test-pattern: [D] `serve` driven by hand on `stund::Manual`; a call in flight is made by `hold_call`.

use super::*;

/// [D] (C5 of the concurrency audit) Two jobs end close together. The first end starts a `ready` read; the second end asks
/// for one while that read runs. The read in flight took its lists before the second end, so it can not say what that end
/// freed: a read is owed, and it starts when the one in flight ends, with no timer.
#[test]
fn a_ready_asked_while_a_read_runs_is_read_when_that_read_ends() {
    saman::entry(|b| {
        let clock = stund::Manual::default();
        clock.advance(Duration::from_secs(3600));
        let _clock = clock.on_this_thread();
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, _, _) = serve(b, d.path());
        hello(b, &mut s);
        out.take();
        s.hold_call("ready");
        s.ready(b);
        assert!(
            s.ready_due,
            "the read that a job's end asks for is owed, not dropped"
        );
        // the read in flight ends: the owed read is due at once, as an event
        s.end_held_calls();
        assert_eq!(
            s.next_wait(),
            Duration::ZERO,
            "an owed read waits for no timer"
        );
        assert!(s.tick(b) == Next::Go);
        assert!(!s.ready_due, "the owed read ran");
        assert!(
            s.link.last.is_some(),
            "the owed read gave the controller its look"
        );
    })
    .unwrap();
}

/// [D] (the estimate-only mode, 5.9) A platform that arms no pressure trigger and reads no pressure file runs the
/// controller on the estimates alone: the facts say so (`psi` false), and the `state` goes out all the same.
#[test]
fn no_trigger_runs_estimate_only() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, calls, _) = serve(b, d.path());
        assert!(!saman::lock(&calls).psi_trigger);
        hello(b, &mut s);
        let last = s.link.last.clone().expect("a look at the hello");
        assert!(!last.psi, "no pressure file was read");
        assert!(
            out.take().iter().any(|f| matches!(f, Frame::State { .. })),
            "the state goes out on the estimates alone"
        );
    })
    .unwrap();
}

/// [D] (5.3.9) The `state` frame goes out on change only: a look that finds the machine as it was sends none.
#[test]
fn the_state_frame_is_sent_on_change_only() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, _, _) = serve(b, d.path());
        hello(b, &mut s);
        let first = wire::states(&out.take());
        assert_eq!(first.len(), 1, "one state at the hello: {first:?}");
        for _ in 0..3 {
            s.ready(b);
        }
        assert!(
            wire::states(&out.take()).is_empty(),
            "a look that changes nothing says nothing"
        );
    })
    .unwrap();
}

/// [D] (a warm key starts on its warm history) A job that answers a pull is never refused by the controller: the pull
/// was the controller's word that it can start one (the hub placed it by `forseti::control::fits`), so even a key that
/// needs 40 GiB on a 16 GiB machine is admitted, and the state after it says what the machine has left. A key whose
/// estimate says 3000 MiB is counted at that figure, not at the job's declared minimum.
#[test]
fn a_job_that_answers_a_pull_is_never_refused_for_memory() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, _, _) = serve(b, d.path());
        hello(b, &mut s);
        out.take();
        let offer = |mem_p95: u64| Frame::Job {
            r: jr(),
            spec: Box::new(crate::serve::tests_spec()),
            priority: forseti::Priority::P3,
            expected: None,
            input_key: String::new(),
            head: None,
            est: forseti::estimate::KeyEstimate {
                mem_p95_mib: Some(mem_p95),
                ..Default::default()
            },
        };
        // the machine has 16 GiB: a key that needs 40 GiB would not fit a pull. The one that refuses it is the admission
        // lock (the check only the lock can make, over the machine's real memory), never the controller: the state after
        // it holds only because the figure the controller read is under the key's need
        s.handle(b, offer(40_000));
        let sent = out.take();
        assert!(
            matches!(
                sent.first(),
                Some(Frame::Refuse {
                    reason: Some(forseti::WaitReason::NoRoom { .. }),
                    ..
                })
            ),
            "{sent:?}"
        );
        s.handle(b, offer(3_000));
        let sent = out.take();
        assert!(
            sent.iter().any(|f| matches!(f, Frame::Admit { .. })),
            "{sent:?}"
        );
    })
    .unwrap();
}

/// [D] (P6 step A) Two jobs end close together. The first end starts the settle of the pool folders (the merges and the
/// walks); the second end asks for one while it runs. The settle in flight took its list of folders before the second
/// end, so it may not merge that end's folder: a settle is owed, and it starts when the one in flight ends, with no timer.
#[test]
fn a_settle_asked_while_one_runs_runs_when_that_one_ends() {
    saman::entry(|b| {
        let clock = stund::Manual::default();
        clock.advance(Duration::from_secs(3600));
        let _clock = clock.on_this_thread();
        let d = tempfile::tempdir().unwrap();
        let (mut s, _out, _, _) = serve(b, d.path());
        hello(b, &mut s);
        s.hold_call("settle");
        assert!(s.settle_folders(b) == Next::Go);
        assert!(
            s.settle_due,
            "the settle that a job's end asks for is owed, not dropped"
        );
        s.end_held_calls();
        assert_eq!(
            s.next_wait(),
            Duration::ZERO,
            "an owed settle waits for no timer"
        );
        assert!(s.tick(b) == Next::Go);
        assert!(!s.settle_due, "the owed settle ran");
    })
    .unwrap();
}

/// [D] (desktop, 2026-12-21) A settle that its class refuses (the class is full) is never lost: it is owed, it waits for a
/// call's end (an event: no spin while the class is full), and it runs then.
#[test]
fn a_refused_settle_is_owed_and_runs_when_a_call_ends() {
    saman::entry(|b| {
        let clock = stund::Manual::default();
        clock.advance(Duration::from_secs(3600));
        let _clock = clock.on_this_thread();
        let d = tempfile::tempdir().unwrap();
        let (mut s, _out, _, _) = serve(b, d.path());
        hello(b, &mut s);
        let held = s.hold_call("probe");
        assert!(s.settled(b, Err(villa::Error::refused("the class is full"))) == Next::Go);
        assert!(s.settle_due, "a refused settle is owed, not lost");
        assert_ne!(
            s.next_wait(),
            Duration::ZERO,
            "no spin while the class is full"
        );
        assert!(s.call_done(b, held, Ok(Box::new(()))) == Next::Go);
        assert_eq!(
            s.next_wait(),
            Duration::ZERO,
            "a call's end lets the owed settle go"
        );
        assert!(s.tick(b) == Next::Go);
        assert!(!s.settle_due, "the owed settle ran");
    })
    .unwrap();
}

/// [D] (desktop, 2026-12-22: "the private output folders: the `serve-guard` blocking class is full", and the folder
/// stayed) The removal of an attempt's scratch that the guard's class refuses is owed, never lost: the
/// next settle's end gives it to the class again, and the folder goes.
#[test]
fn a_refused_scratch_removal_is_owed_and_runs_at_the_next_settle() {
    saman::entry(|b| {
        let clock = stund::Manual::default();
        clock.advance(Duration::from_secs(3600));
        let _clock = clock.on_this_thread();
        let d = tempfile::tempdir().unwrap();
        let (mut s, _out, _, _) = serve(b, d.path());
        hello(b, &mut s);
        let attempt = d.path().join("attempt");
        let target = attempt.join(platform::OUTPUTS_DIR).join("target");
        eitri::fs::create_dir_all(b, &target).unwrap();
        let refused = villa::Error::refused("the `serve-guard` blocking class is full");
        let owed: std::collections::BTreeMap<_, _> = [(
            attempt.clone(),
            vec![std::path::Path::new(platform::OUTPUTS_DIR).join("target")],
        )]
        .into();
        assert!(s.scratch_gone(owed.clone(), Err(refused)) == Next::Go);
        assert_eq!(s.scratch_owed, owed, "a refused removal is owed");
        assert!(eitri::fs::present(b, &target), "nothing removed yet");
        assert!(s.settled(b, Ok(super::super::merges::Look::default())) == Next::Go);
        assert!(
            s.scratch_owed.is_empty(),
            "the settle's end gave it to the class again"
        );
        assert!(!eitri::fs::present(b, &target), "the private folder went");
    })
    .unwrap();
}

/// [D] (desktop, 2026-12-21) The `pong`'s slow call says how long the call waited in its class's queue and how long it has
/// run on its thread, apart: a settle behind the disk guard's pass shows as queue time, not as a slow settle.
#[test]
fn the_slow_call_says_its_queue_time_apart_from_its_run_time() {
    saman::entry(|b| {
        let clock = stund::Manual::default();
        clock.advance(Duration::from_secs(3600));
        let _clock = clock.on_this_thread();
        let d = tempfile::tempdir().unwrap();
        let (mut s, _out, _, _) = serve(b, d.path());
        hello(b, &mut s);
        s.end_held_calls();
        let id = s.hold_call("settle");
        clock.advance(Duration::from_secs(70));
        let waiting = s.slow().unwrap();
        assert_eq!((waiting.age_ms, waiting.queued_ms), (0, 70_000));
        s.start_held(id);
        clock.advance(Duration::from_secs(2));
        let running = s.slow().unwrap();
        assert_eq!((running.age_ms, running.queued_ms), (2_000, 70_000));
    })
    .unwrap();
}

/// [D] The reserve the hub passes (`--reserve-mib`, `--reserve-threads`) holds on a light `serve` too: the light rules
/// keep 2 GiB without one, and the passed value takes their place, in the limits and in the room a `ready` says.
#[test]
fn a_light_serve_keeps_the_reserve_the_hub_passed() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, out) = serve_tweaked(b, d.path(), |c| c.light = true);
        // the keys come in the hub's `machine` frame
        let keys = forseti::SizingSettings {
            reserve_mib: Some(4096),
            reserve_threads: Some(2),
            ..Default::default()
        };
        s.machine(b, MachineRole::Shared, keys);
        assert_eq!(s.limits.reserve_user_mib, 4096);
        assert_eq!(s.limits.reserve_user_threads, 2);
        assert!(s.limits.light_only, "the light rules still hold");
        hello(b, &mut s);
        assert_eq!(wire::state_free(&out.take()), Some(16_384 - 1536 - 4096));
    })
    .unwrap();
}
