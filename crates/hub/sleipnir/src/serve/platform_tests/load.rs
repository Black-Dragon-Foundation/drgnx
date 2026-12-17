//! test-pattern: pure (D): `serve` against the fake platform; the memory the fake reads and the platform's pressure level
//! are values the test gives. Other programs' load: our jobs give way. The runner freezes at once and tells the hub as a
//! fact (`froze`); the hub's job store alone decides the thaw (`thaw`), so the runner never lets a job go by itself.

use super::*;

/// A workstation's `serve` with attempt `j1` admitted and started, its memory-pressure level shared with the test.
fn started_j1(
    b: &saman::Blocking,
    d: &Path,
) -> (Serve<Out>, Out, Shared<Calls>, Shared<Option<Level>>) {
    let pressure = Arc::new(Mutex::new(Some(Level::Normal)));
    let (mut s, out, calls, _) = serve_with(b, d, Profile::Workstation, pressure.clone());
    s.handle(
        b,
        Frame::Hello {
            version: PROTO_VERSION,
            hub_id: "hubA".into(),
        },
    );
    s.ready(b);
    out.take();
    offer(b, &mut s);
    assert!(matches!(out.take().first(), Some(Frame::Admit { .. })));
    s.handle(
        b,
        Frame::Start {
            r: jr(),
            image: Some("img".into()),
            env: vec![],
            net_hosts: vec![],
            net: vec![],
            pins: vec![],
            parser: String::new(),
        },
    );
    (s, out, calls, pressure)
}

/// [D] (the user's ruling, 2026-12-14: on a desktop the user uses, our jobs give way) At critical a workstation's attempt
/// that uses less than it reserved is frozen at once, marked so, never killed, and the hub is told as a fact (`froze`)
/// with the numbers the ladder read and what is left of the attempt's time box.
#[test]
fn a_workstation_freezes_an_attempt_within_its_reserve_at_critical_and_tells_the_hub() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, calls, pressure) = started_j1(b, d.path());
        out.take();
        *saman::lock(&pressure) = Some(Level::Danger);
        s.ready(b);
        assert_eq!(saman::lock(&calls).paused, vec!["j1".to_string()]);
        assert!(saman::lock(&calls).killed.is_empty());
        let dir = attempts::dir(&d.path().join("root"), "j1", 1);
        assert!(eitri::fs::exists(b, dir.join(crate::linux::jobexec::FROZEN_FOR_LOAD)).unwrap());
        let told: Vec<Frame> = out
            .take()
            .into_iter()
            .filter(|f| matches!(f, Frame::Froze { .. }))
            .collect();
        assert!(
            matches!(
                told.as_slice(),
                [Frame::Froze { r, box_left_s, floor_mib, .. }] if *r == jr() && *box_left_s > 0 && *floor_mib > 0
            ),
            "{told:?}"
        );
    })
    .unwrap();
}

/// [D] The runner never thaws a job it froze for the load by itself: the memory is calm for many ticks and the job stays
/// frozen until the hub's `thaw`; the hub's job store is the one writer of the thaw.
#[test]
fn the_runner_never_thaws_a_load_freeze_by_itself() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, calls, pressure) = started_j1(b, d.path());
        *saman::lock(&pressure) = Some(Level::Danger);
        s.ready(b);
        assert_eq!(saman::lock(&calls).paused, vec!["j1".to_string()]);
        *saman::lock(&pressure) = Some(Level::Normal);
        for _ in 0..10 {
            s.ready(b);
        }
        out.take();
        assert!(
            saman::lock(&calls).unpaused.is_empty(),
            "no calm lets it go: {:?}",
            saman::lock(&calls).unpaused
        );
    })
    .unwrap();
}

/// [D] The hub's `thaw` lets the attempt go on, and its mark goes (a later end of its time box is a `timeout` again).
#[test]
fn a_thaw_frame_lets_the_job_go_on_and_clears_its_mark() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, _out, calls, pressure) = started_j1(b, d.path());
        *saman::lock(&pressure) = Some(Level::Danger);
        s.ready(b);
        let dir = attempts::dir(&d.path().join("root"), "j1", 1);
        let mark = dir.join(crate::linux::jobexec::FROZEN_FOR_LOAD);
        assert!(eitri::fs::exists(b, &mark).unwrap());
        s.handle(b, Frame::Thaw { r: jr() });
        assert_eq!(saman::lock(&calls).unpaused, vec!["j1".to_string()]);
        assert!(!eitri::fs::exists(b, &mark).unwrap());
    })
    .unwrap();
}

/// [D] Every `ready` says what our jobs use and what the rest of the machine uses: the sum of our jobs' used memory (3000
/// MiB here) and the machine's total less its available less ours.
#[test]
fn a_ready_carries_what_our_jobs_use_and_what_the_others_use() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, calls, _pressure) = started_j1(b, d.path());
        saman::lock(&calls).used_mib = Some(3000);
        out.take();
        s.ready(b);
        let ready = out
            .take()
            .into_iter()
            .find_map(|f| match f {
                Frame::Ready {
                    ours_mib,
                    others_mib,
                    mem_available_mib,
                    ..
                } => Some((ours_mib, others_mib, mem_available_mib)),
                _ => None,
            })
            .expect("a ready");
        assert_eq!(ready.0, 3000, "{ready:?}");
        assert!(ready.1 > 0, "{ready:?}");
    })
    .unwrap();
}

/// [D] The hub's `freeze` (`jobs pause`) freezes the attempt at calm memory and is answered with a `froze` that names the
/// user and carries no load numbers; the calm of the memory never lets it go, only the hub's `thaw` does.
#[test]
fn a_freeze_frame_freezes_the_attempt_for_the_user_until_the_hubs_thaw() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, calls, _pressure) = started_j1(b, d.path());
        out.take();
        s.handle(
            b,
            Frame::Freeze {
                r: jr(),
                by: "you".into(),
            },
        );
        assert_eq!(saman::lock(&calls).paused, vec!["j1".to_string()]);
        let told: Vec<Frame> = out
            .take()
            .into_iter()
            .filter(|f| matches!(f, Frame::Froze { .. }))
            .collect();
        assert!(
            matches!(
                told.as_slice(),
                [Frame::Froze { r, by: Some(by), floor_mib: 0, .. }] if *r == jr() && by == "you"
            ),
            "{told:?}"
        );
        for _ in 0..10 {
            s.ready(b);
        }
        assert!(saman::lock(&calls).unpaused.is_empty());
        s.handle(b, Frame::Thaw { r: jr() });
        assert_eq!(saman::lock(&calls).unpaused, vec!["j1".to_string()]);
    })
    .unwrap();
}

/// [D] (F15 follow-up) A user's freeze outlives a restart of `serve`: the attempt is frozen still, so the new `serve` holds it
/// frozen (the calm of the memory never lets it go), lists it frozen in its hello (with who), and only the
/// hub's `thaw` lets it go and removes the mark.
#[test]
fn a_restarted_serve_lists_a_job_the_user_froze_as_frozen_in_its_hello() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let pressure = Arc::new(Mutex::new(Some(Level::Normal)));
        let (mut s, out, calls, up) =
            serve_with(b, d.path(), Profile::Workstation, pressure.clone());
        s.handle(b, Frame::Hello { version: PROTO_VERSION, hub_id: "hubA".into() });
        s.ready(b);
        out.take();
        offer(b, &mut s);
        s.handle(
            b,
            Frame::Start {
                r: jr(),
                image: Some("img".into()),
                env: vec![],
                net_hosts: vec![],
                net: vec![],
                pins: vec![],
                parser: String::new(),
            },
        );
        s.handle(b, Frame::Freeze { r: jr(), by: "you".into() });
        let dir = attempts::dir(&d.path().join("root"), "j1", 1);
        // the attempt runs still (its unit is frozen, not ended): no result yet
        eitri::fs::remove_file(b, dir.join(RESULT)).unwrap();
        // the serve's end lets the ladder's pauses go, never the user's
        s.end(b);
        assert!(saman::lock(&calls).unpaused.is_empty(), "the user's freeze stays");
        let (mut s, out, calls2, _) = serve_up(
            b,
            d.path(),
            Profile::Workstation,
            pressure,
            None,
            None,
            up,
        );
        s.handle(b, Frame::Hello { version: PROTO_VERSION, hub_id: "hubA".into() });
        let frames = out.take();
        // the hello's own list says the attempt is frozen and by whom, and no `froze` follows it: one source of the fact
        let listed: Vec<_> = frames
            .iter()
            .filter_map(|f| match f {
                Frame::HelloOk { attempts, .. } => Some(attempts.clone()),
                _ => None,
            })
            .flatten()
            .collect();
        assert!(
            matches!(listed.as_slice(), [a] if a.r == jr() && a.frozen.as_ref().is_some_and(|z| z.by.as_deref() == Some("you") && z.box_left_s > 0)),
            "{listed:?}"
        );
        assert!(
            !frames.iter().any(|f| matches!(f, Frame::Froze { .. })),
            "no second source: {frames:?}"
        );
        for _ in 0..10 {
            s.ready(b);
        }
        assert!(saman::lock(&calls2).unpaused.is_empty());
        s.handle(b, Frame::Thaw { r: jr() });
        assert!(!eitri::fs::present(b, dir.join(crate::linux::jobexec::FROZEN_BY_USER)));
    })
    .unwrap();
}
