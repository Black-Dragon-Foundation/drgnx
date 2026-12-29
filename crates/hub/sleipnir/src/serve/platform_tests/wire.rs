//! `serve`'s frames that say how the runner stands (hub isolation, items 19 and 21): the `state` frame and the `watch` of a
//! `pong`. test-pattern: [D] `serve` driven by hand over the fake platform; no clock, no thread.

use super::*;

/// The free memory for jobs of the first `state` among FRAMES.
pub(super) fn state_free(frames: &[Frame]) -> Option<i64> {
    frames.iter().find_map(|f| match f {
        Frame::State { frame, .. } => Some(frame.free_for_jobs_mib),
        _ => None,
    })
}

/// Each `state` among FRAMES: its version, its free memory for jobs and whether it holds.
pub(super) fn states(frames: &[Frame]) -> Vec<(forseti::attempt::Version, i64, bool)> {
    frames
        .iter()
        .filter_map(|f| match f {
            Frame::State { version, frame, .. } => Some((
                *version,
                frame.free_for_jobs_mib,
                !matches!(frame.state, forseti::control::State::Fill),
            )),
            _ => None,
        })
        .collect()
}

/// [D] (hub isolation, item 21; proof run 10i: a job held for room by a runner that is short for another reason waits
/// for ever; the order is forced: `serve` driven by hand, each machine read is the test's own `ready` call, no clock) An
/// offer is refused for room; no `state` at a look while the machine stays as short; one `state` with a newer version
/// when the memory rises (the hub offers again there, and only there); none while it stays above. The version only
/// grows.
#[test]
fn the_state_frame_is_sent_on_change_only_with_a_version_that_only_grows() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let runtime = d.path().join("run");
        eitri::fs::create_dir_all(b, &runtime).unwrap();
        let fake = Fake::new(runtime);
        let avail = fake.avail_mib.clone();
        *saman::lock(&avail) = 8_000;
        let out = Out::default();
        let cfg = Config {
            root: d.path().join("root"),
            prefix: "t".into(),
            hub_id: "hubA".into(),
            name: "fake".into(),
            watchdog: None,
            allow: Default::default(),
            io_pct: None,
            island: None,
            features: vec![],
            exe: None,
            light: false,
        };
        let mut s = Serve::with_platform(b, cfg, out.clone(), Box::new(fake)).unwrap();
        s.machine(b, MachineRole::Dedicated, Default::default());
        s.handle(
            b,
            Frame::Hello {
                version: PROTO_VERSION,
                hub_id: "hubA".into(),
            },
        );
        // a read of the machine, short: what the refusal below is counted from
        assert!(s.ready(b) == Next::Go);
        out.take();
        let offer = |job: &str| {
            let mut spec = crate::serve::tests_spec();
            spec.mem_mib.min = 20_000;
            spec.mem_mib.max = 20_000;
            let mut r = jr();
            r.job = job.into();
            Frame::Job {
                r,
                spec: Box::new(spec),
                priority: forseti::Priority::P3,
                expected: None,
                input_key: String::new(),
                est: Default::default(),
            }
        };
        s.handle(b, offer("j1"));
        let sent = out.take();
        assert!(
            sent.iter().any(|f| matches!(
                f,
                Frame::Refuse {
                    reason: Some(forseti::WaitReason::NoRoom { .. }),
                    ..
                }
            )),
            "{sent:?}"
        );
        // a job with no rows says nothing of its need to the controller (it counts a small estimate), so the lock's refusal
        // changes no state: what the hub hears is the free memory of the next look that finds it changed
        let mut told = wire::states(&sent);
        assert!(s.ready(b) == Next::Go);
        told.extend(wire::states(&out.take()));
        let mut last = told
            .last()
            .map_or(forseti::attempt::Version::first(0), |t| t.0);
        // still short: the looks say nothing
        for _ in 0..2 {
            assert!(s.ready(b) == Next::Go);
            assert!(
                wire::states(&out.take()).is_empty(),
                "a state while the machine is as short"
            );
        }
        // another process frees the memory: the next look says so, once, with a newer version
        *saman::lock(&avail) = 30_000;
        assert!(s.ready(b) == Next::Go);
        let sent = out.take();
        let more = wire::states(&sent);
        assert_eq!(more.len(), 1, "{sent:?}");
        assert!(
            more[0].0 > last,
            "the version grows: {more:?} after {last:?}"
        );
        assert!(
            more[0].1 >= 20_000,
            "the state covers the refused need: {more:?}"
        );
        assert!(!more[0].2, "the controller fills again: {more:?}");
        last = more[0].0;
        for _ in 0..2 {
            assert!(s.ready(b) == Next::Go);
            assert!(
                wire::states(&out.take()).is_empty(),
                "a second state while it stays above"
            );
        }
        // the memory falls again: that is a change too, and the version still grows
        *saman::lock(&avail) = 8_000;
        assert!(s.ready(b) == Next::Go);
        let fell = wire::states(&out.take());
        assert_eq!(fell.len(), 1);
        assert!(fell[0].0 > last);
    })
    .unwrap();
}

/// [D] (proof run ipf8b: job x1a27b78dec4f waited for hours on a runner that had refused it for room, while the memory
/// had been free for long) Another process frees memory with no event (a PSI trigger fires when pressure rises, never
/// when it falls), and an idle runner with a platform trigger read the machine only at a pressure event, so it never told
/// the hub that the room had grown. A runner for which the hub says that a job waits (`job-waiting`) reads the machine on
/// the interval, with nothing started: the read says the room, and with no job waiting the runner is idle again.
/// `stund::Manual` clock; no real wait.
#[test]
fn a_runner_that_refused_a_job_for_room_reads_the_machine_again_with_nothing_started() {
    saman::entry(|b| {
        let clock = stund::Manual::default();
        clock.advance(Duration::from_secs(3600));
        let _clock = clock.on_this_thread();
        let d = tempfile::tempdir().unwrap();
        let runtime = d.path().join("run");
        eitri::fs::create_dir_all(b, &runtime).unwrap();
        let fake = Fake::new(runtime);
        let avail = fake.avail_mib.clone();
        // the platform has a pressure trigger, as the desktop's: no timer reads the machine of a runner with no attempt
        saman::lock(&fake.calls).psi_trigger = true;
        *saman::lock(&avail) = 8_000;
        let out = Out::default();
        let cfg = Config {
            root: d.path().join("root"),
            prefix: "t".into(),
            hub_id: "hubA".into(),
            name: "fake".into(),
            watchdog: None,
            allow: Default::default(),
            io_pct: None,
            island: None,
            features: vec![],
            exe: None,
            light: false,
        };
        let mut s = Serve::with_platform(b, cfg, out.clone(), Box::new(fake)).unwrap();
        s.machine(b, MachineRole::Dedicated, Default::default());
        s.handle(
            b,
            Frame::Hello {
                version: PROTO_VERSION,
                hub_id: "hubA".into(),
            },
        );
        assert!(s.ready(b) == Next::Go);
        out.take();
        let mut spec = crate::serve::tests_spec();
        spec.mem_mib.min = 20_000;
        spec.mem_mib.max = 20_000;
        s.handle(
            b,
            Frame::Job {
                r: jr(),
                spec: Box::new(spec),
                priority: forseti::Priority::P3,
                expected: None,
                input_key: String::new(),
                est: Default::default(),
            },
        );
        out.take();
        // the runner keeps no job of its own: the hub's word that one waits for it is what keeps it looking
        s.handle(
            b,
            Frame::JobWaiting {
                yes: true,
                disk_mib: None,
            },
        );
        // the read that the refusal asked for: the machine is as short as it was
        assert!(s.ready(b) == Next::Go);
        out.take();
        assert!(s.started().is_empty());
        assert!(
            s.next_wait() <= super::super::READY_EVERY,
            "a refused job waits and the runner does not look again: {:?}",
            s.next_wait()
        );
        // another process ends: the memory is free, and no event says so
        *saman::lock(&avail) = 30_000;
        clock.advance(super::super::READY_EVERY);
        s.last_frame = stund::Instant::now();
        assert!(s.tick(b) == Next::Go);
        let sent = out.take();
        let free =
            wire::state_free(&sent).unwrap_or_else(|| panic!("no state after the read: {sent:?}"));
        assert!(free >= 20_000, "the state covers the refused need: {free}");
        // the hub withdraws the job that waited and says that none waits: the idle runner has no timer again
        s.handle(b, Frame::Cancel { r: jr() });
        s.handle(
            b,
            Frame::JobWaiting {
                yes: false,
                disk_mib: None,
            },
        );
        assert!(s.tick(b) == Next::Go);
        out.take();
        assert!(
            s.next_wait() > super::super::READY_EVERY,
            "an idle runner with no wait: {:?}",
            s.next_wait()
        );
    })
    .unwrap();
}

/// [D] (the one-owner rule: a wait row must not outlive its job) The hub stops a job that this runner refused for room (it
/// is stopped, ended, or placed on another machine) and tells the runner with a `cancel` of that job, though no attempt
/// of it is here. The runner drops the wait row in that same step, says the room at its next read (the read is due at
/// once), and has no wait and no `READY_EVERY` timer after it. `stund::Manual` clock; no real wait.
#[test]
fn the_hubs_cancel_of_a_refused_job_ends_its_wait_and_the_timer() {
    saman::entry(|b| {
        let clock = stund::Manual::default();
        clock.advance(Duration::from_secs(3600));
        let _clock = clock.on_this_thread();
        let d = tempfile::tempdir().unwrap();
        let runtime = d.path().join("run");
        eitri::fs::create_dir_all(b, &runtime).unwrap();
        let fake = Fake::new(runtime);
        let avail = fake.avail_mib.clone();
        saman::lock(&fake.calls).psi_trigger = true;
        *saman::lock(&avail) = 8_000;
        let out = Out::default();
        let cfg = Config {
            root: d.path().join("root"),
            prefix: "t".into(),
            hub_id: "hubA".into(),
            name: "fake".into(),
            watchdog: None,
            allow: Default::default(),
            io_pct: None,
            island: None,
            features: vec![],
            exe: None,
            light: false,
        };
        let mut s = Serve::with_platform(b, cfg, out.clone(), Box::new(fake)).unwrap();
        s.machine(b, MachineRole::Dedicated, Default::default());
        s.handle(
            b,
            Frame::Hello {
                version: PROTO_VERSION,
                hub_id: "hubA".into(),
            },
        );
        assert!(s.ready(b) == Next::Go);
        let mut spec = crate::serve::tests_spec();
        spec.mem_mib.min = 20_000;
        spec.mem_mib.max = 20_000;
        s.handle(
            b,
            Frame::Job {
                r: jr(),
                spec: Box::new(spec),
                priority: forseti::Priority::P3,
                expected: None,
                input_key: String::new(),
                est: Default::default(),
            },
        );
        // the runner keeps no job of its own: the hub's word that one waits for it is what keeps it looking
        s.handle(
            b,
            Frame::JobWaiting {
                yes: true,
                disk_mib: None,
            },
        );
        assert!(s.ready(b) == Next::Go);
        out.take();
        assert!(
            s.next_wait() <= super::super::READY_EVERY,
            "the refused job waits: {:?}",
            s.next_wait()
        );
        // the hub stopped the job: its message is the event
        s.handle(b, Frame::Cancel { r: jr() });
        assert_eq!(s.next_wait(), Duration::ZERO, "the look is due");
        assert!(s.tick(b) == Next::Go);
        let sent = out.take();
        let held = wire::states(&sent);
        assert!(
            held.last().is_none_or(|(_, _, holds)| !holds),
            "the state no longer holds for the withdrawn job: {sent:?}"
        );
        // and no job waits for this runner any more, by the hub's word
        s.handle(
            b,
            Frame::JobWaiting {
                yes: false,
                disk_mib: None,
            },
        );
        assert!(
            s.next_wait() > super::super::READY_EVERY,
            "no wait, no timer: {:?}",
            s.next_wait()
        );
    })
    .unwrap();
}

/// [D] (hub isolation, item 19) A `serve` that has no file watches says why in each `pong`, and one that has them says
/// nothing: the hub shows the runner as one that looks every `TICK`.
#[test]
fn a_pong_says_why_there_are_no_file_watches() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, _, _) = serve(b, d.path());
        let ask = |s: &mut Serve<Out>, at: u64| {
            s.handle(b, Frame::Ping { at, ms: at * 1000 });
            out.take()
                .into_iter()
                .find_map(|f| match f {
                    Frame::Pong { watch, .. } => Some(watch),
                    _ => None,
                })
                .expect("a pong")
        };
        s.handle(
            b,
            Frame::Hello {
                version: PROTO_VERSION,
                hub_id: "hubA".into(),
            },
        );
        out.take();
        assert_eq!(ask(&mut s, 1), None);
        s.watch_off = Some("inotify_init1: Too many open files".into());
        assert_eq!(
            ask(&mut s, 2).as_deref(),
            Some("inotify_init1: Too many open files")
        );
    })
    .unwrap();
}

/// [D] (the room on events: an admission is a change of what the runner holds) An admission asks for the next machine
/// read at once, so the `room` that says what is held goes out with that read and no 2 s look has to find it; a read
/// that runs clears the ask.
#[test]
fn an_admission_asks_for_the_next_read_and_the_read_clears_it() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, _, _) = serve(b, d.path());
        s.handle(
            b,
            Frame::Hello {
                version: PROTO_VERSION,
                hub_id: "hubA".into(),
            },
        );
        out.take();
        assert!(!s.ready_due, "nothing asks for a read after the hello's");
        s.handle(
            b,
            Frame::Job {
                r: jr(),
                spec: Box::new(crate::serve::tests_spec()),
                priority: forseti::Priority::P3,
                expected: None,
                input_key: String::new(),
                est: Default::default(),
            },
        );
        let sent = out.take();
        assert!(
            sent.iter().any(|f| matches!(f, Frame::Admit { .. })),
            "{sent:?}"
        );
        assert!(s.ready_due, "an admission asks for the next read");
        assert!(s.ready(b) == Next::Go);
        assert!(!s.ready_due, "the read clears the ask");
    })
    .unwrap();
}
