//! `serve`'s frames that say how the runner stands (hub isolation, items 19 and 21): the `room` frame and the `watch` of a
//! `pong`. test-pattern: [D] `serve` driven by hand over the fake platform; no clock, no thread.

use super::*;

/// [D] (hub isolation, item 21; proof run 10i: a job held for room by a runner that is short for another reason waits
/// for ever; the order is forced: `serve` driven by hand, each machine read is the test's own `ready` call, no clock) An
/// offer refused for room, then the machine's memory rises past what it needs: no `room` at a read while it stays short,
/// one `room` after the `ready` of the first read above, and none again while it stays above.
#[test]
fn the_runner_says_room_once_when_its_memory_reaches_a_refused_offers_need() {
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
            profile: Profile::Dedicated,
            name: "fake".into(),
            watchdog: None,
            allow: Default::default(),
            reserve_mib: None,
            io_pct: None,
            island: None,
            features: vec![],
            exe: None,
            scheduler: None,
            light: false,
        };
        let mut s = Serve::with_platform(b, cfg, out.clone(), Box::new(fake)).unwrap();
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
            Frame::Offer {
                r,
                spec: Box::new(spec),
                priority: forseti::Priority::P3,
                expected: None,
                input_key: String::new(),
                grant_hint: None,
                sizing: None,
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
        let rooms = |frames: &[Frame]| {
            frames
                .iter()
                .filter(|f| matches!(f, Frame::Room { .. }))
                .count()
        };
        // still short: the reads say no room
        for _ in 0..2 {
            assert!(s.ready(b) == Next::Go);
            assert_eq!(rooms(&out.take()), 0, "a room while the machine is short");
        }
        // another process frees the memory: the next read says so, after its ready, once
        *saman::lock(&avail) = 30_000;
        assert!(s.ready(b) == Next::Go);
        let sent = out.take();
        assert_eq!(rooms(&sent), 1, "{sent:?}");
        assert!(
            matches!(sent.first(), Some(Frame::Ready { .. }))
                && matches!(sent.last(), Some(Frame::Room { .. })),
            "the room follows the ready that carries the read: {sent:?}"
        );
        for _ in 0..2 {
            assert!(s.ready(b) == Next::Go);
            assert_eq!(rooms(&out.take()), 0, "a second room while it stays above");
        }
        // a new refusal arms it again
        *saman::lock(&avail) = 8_000;
        assert!(s.ready(b) == Next::Go);
        out.take();
        s.handle(b, offer("j2"));
        out.take();
        *saman::lock(&avail) = 30_000;
        assert!(s.ready(b) == Next::Go);
        assert_eq!(rooms(&out.take()), 1, "a new refusal arms it again");
    })
    .unwrap();
}

/// [D] (hub isolation, item 25; proof run 10j2: one job at its limit stopped the ladder's admissions, every offer was
/// refused many times a second and the health canary with them) An offer refused for the ladder's stop says so with its
/// typed reason, so the hub holds it off the runner; the hub's health canary is never refused for it; and the end of the
/// stop is told once, in a `room` after the `ready` of the read where the stop is over. Driven by hand: no clock.
#[test]
fn the_ladders_stop_refuses_with_its_reason_never_the_canary_and_its_end_is_told_once() {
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
        let offer = |job: &str, canary: bool| {
            let mut spec = crate::serve::tests_spec();
            if canary {
                spec.kind = forseti::Kind::Canary;
            }
            let mut r = jr();
            r.job = job.into();
            Frame::Offer {
                r,
                spec: Box::new(spec),
                priority: forseti::Priority::P3,
                expected: None,
                input_key: String::new(),
                grant_hint: None,
                sizing: None,
            }
        };
        let stopped = |f: &Frame| {
            matches!(
                f,
                Frame::Refuse {
                    reason: Some(forseti::WaitReason::LadderStop),
                    ..
                }
            )
        };
        let rooms = |frames: &[Frame]| {
            frames
                .iter()
                .filter(|f| matches!(f, Frame::Room { .. }))
                .count()
        };
        s.stop_admitting = true;
        s.handle(b, offer("j1", false));
        let sent = out.take();
        assert!(sent.iter().any(stopped), "{sent:?}");
        // the canary is no job of the runner's work: it is admitted while the ladder stops the rest
        s.handle(b, offer("c1", true));
        let sent = out.take();
        assert!(!sent.iter().any(stopped), "{sent:?}");
        assert!(
            sent.iter().any(|f| matches!(f, Frame::Admit { .. })),
            "{sent:?}"
        );
        // the machine read finds the ladder calm (the fake machine has room): the stop is over, one room after its
        // ready, and none after
        assert!(s.ready(b) == Next::Go);
        let sent = out.take();
        assert_eq!(rooms(&sent), 1, "{sent:?}");
        assert!(
            matches!(sent.last(), Some(Frame::Room { .. })),
            "the room follows the ready: {sent:?}"
        );
        assert!(s.ready(b) == Next::Go);
        assert_eq!(rooms(&out.take()), 0);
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
