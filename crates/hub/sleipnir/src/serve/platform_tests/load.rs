//! test-pattern: pure (D): `serve` against the fake platform; the memory the fake reads and the platform's pressure level
//! are values the test gives. The state's figures, and the user's `jobs pause`: the runner freezes the job and tells the
//! hub as a fact (`froze`); the hub's job store alone decides the thaw of a user's pause (`thaw`). The controller's own
//! acts are in `act.rs`.

use super::*;

/// A workstation's `serve` with attempt `j1` admitted and started, its memory-pressure level shared with the test.
fn started_j1(
    b: &saman::Blocking,
    d: &Path,
) -> (Serve<Out>, Out, Shared<Calls>, Shared<Option<Level>>) {
    let pressure = Arc::new(Mutex::new(Some(Level::Normal)));
    let (mut s, out, calls, _) = serve_with(b, d, MachineRole::Shared, pressure.clone());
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
            image: Some(TESTS_IMAGE.into()),
            env: vec![],
            net_hosts: vec![],
            net: vec![],
            pins: vec![],
            parser: String::new(),
        },
    );
    (s, out, calls, pressure)
}

/// [D] Every `state` says what our jobs need: the sum of our jobs' need (3000 MiB here), and the memory available with
/// the terms of what is free for jobs.
#[test]
fn a_state_carries_what_our_jobs_need_and_the_terms_of_what_is_free() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, calls, _pressure) = started_j1(b, d.path());
        saman::lock(&calls).psi_trigger = true;
        saman::lock(&calls).used_mib = Some(3000);
        out.take();
        s.ready(b);
        let state = out
            .take()
            .into_iter()
            .find_map(|f| match f {
                Frame::State { frame, .. } => Some(frame),
                _ => None,
            })
            .expect("a state");
        assert_eq!(state.need_mib, 3000, "{state:?}");
        assert_eq!(state.terms.avail_mib, 16_384, "{state:?}");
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
        assert_eq!(saman::lock(&calls).paused, vec!["j1_1".to_string()]);
        let told: Vec<Frame> = out
            .take()
            .into_iter()
            .filter(|f| matches!(f, Frame::Froze { .. }))
            .collect();
        assert!(
            matches!(
                told.as_slice(),
                [Frame::Froze { r, by: Some(by), signal: None, .. }] if *r == jr() && by == "you"
            ),
            "{told:?}"
        );
        for _ in 0..10 {
            s.ready(b);
        }
        assert!(saman::lock(&calls).unpaused.is_empty());
        s.handle(b, Frame::Thaw { r: jr() });
        assert_eq!(saman::lock(&calls).unpaused, vec!["j1_1".to_string()]);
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
            serve_with(b, d.path(), MachineRole::Shared, pressure.clone());
        s.handle(b, Frame::Hello { version: PROTO_VERSION, hub_id: "hubA".into() });
        s.ready(b);
        out.take();
        offer(b, &mut s);
        s.handle(
            b,
            Frame::Start {
                r: jr(),
                image: Some(TESTS_IMAGE.into()),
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
        // the serve's end lets no freeze go
        s.end(b);
        assert!(saman::lock(&calls).unpaused.is_empty(), "the user's freeze stays");
        let (mut s, out, calls2, _) = serve_up(
            b,
            d.path(),
            MachineRole::Shared,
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
        assert_eq!(crate::linux::jobexec::Control::read(b, &dir).by_user, None);
    })
    .unwrap();
}

/// [D] (prevention C: act, check, then record) A user's pause that the platform refuses records nothing: no pause in the
/// attempt's control record, no mark of the user, no `froze`; the next `freeze` asks the platform again.
#[test]
fn a_user_pause_the_platform_refuses_records_nothing_and_the_next_freeze_asks_again() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, calls, _pressure) = started_j1(b, d.path());
        let dir = attempts::dir(&d.path().join("root"), "j1", 1);
        out.take();
        saman::lock(&calls).pause_fails = true;
        s.handle(
            b,
            Frame::Freeze {
                r: jr(),
                by: "you".into(),
            },
        );
        assert!(
            !out.take().iter().any(|f| matches!(f, Frame::Froze { .. })),
            "a refused pause tells the hub nothing"
        );
        assert_eq!(
            crate::linux::jobexec::Control::read(b, &dir).by_user,
            None,
            "no record says what the platform did not do"
        );
        saman::lock(&calls).pause_fails = false;
        s.handle(
            b,
            Frame::Freeze {
                r: jr(),
                by: "you".into(),
            },
        );
        assert_eq!(
            saman::lock(&calls).paused.len(),
            2,
            "the next freeze asks again"
        );
        assert_eq!(
            crate::linux::jobexec::Control::read(b, &dir)
                .by_user
                .as_deref(),
            Some("you"),
            "the pause that took is in the record"
        );
    })
    .unwrap();
}

/// [D] (prevention C) A resume that the platform refuses keeps the user's pause in the record, so the next `thaw` asks
/// the platform again; the resume that took ends the pause in the record.
#[test]
fn a_resume_the_platform_refuses_keeps_the_pause_and_the_next_thaw_asks_again() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, calls, _pressure) = started_j1(b, d.path());
        let dir = attempts::dir(&d.path().join("root"), "j1", 1);
        s.handle(
            b,
            Frame::Freeze {
                r: jr(),
                by: "you".into(),
            },
        );
        out.take();
        saman::lock(&calls).unpause_fails = true;
        s.handle(b, Frame::Thaw { r: jr() });
        assert_eq!(saman::lock(&calls).unpaused.len(), 1);
        assert_eq!(
            crate::linux::jobexec::Control::read(b, &dir)
                .by_user
                .as_deref(),
            Some("you"),
            "a refused resume leaves the job paused by the user"
        );
        assert!(
            crate::linux::jobexec::Control::read(b, &dir)
                .paused_since_ms
                .is_some(),
            "the record job-exec reads says since when it is paused"
        );
        saman::lock(&calls).unpause_fails = false;
        s.handle(b, Frame::Thaw { r: jr() });
        assert_eq!(
            saman::lock(&calls).unpaused.len(),
            2,
            "the next thaw asks again"
        );
        let rec = crate::linux::jobexec::Control::read(b, &dir);
        assert_eq!((rec.by_user, rec.paused_since_ms), (None, None));
    })
    .unwrap();
}

/// [D] (one store) A user's pause stands across a restart of `serve` from the control record alone: the new `serve` lists
/// it frozen by the user in its hello and does not let it go.
#[test]
fn a_user_pause_stands_across_a_restart_from_its_record_alone() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let pressure = Arc::new(Mutex::new(Some(Level::Normal)));
        let (mut s, out, _calls, up) =
            serve_with(b, d.path(), MachineRole::Shared, pressure.clone());
        s.handle(b, Frame::Hello { version: PROTO_VERSION, hub_id: "hubA".into() });
        s.ready(b);
        out.take();
        offer(b, &mut s);
        s.handle(
            b,
            Frame::Start {
                r: jr(),
                image: Some(TESTS_IMAGE.into()),
                env: vec![],
                net_hosts: vec![],
                net: vec![],
                pins: vec![],
                parser: String::new(),
            },
        );
        let dir = attempts::dir(&d.path().join("root"), "j1", 1);
        eitri::fs::remove_file(b, dir.join(RESULT)).unwrap();
        s.end(b);
        // the record says the user paused it (and the freeze mark that a pause leaves); no other file says it
        crate::linux::jobexec::disturbed(b, &dir, "paused").unwrap();
        let rec = crate::linux::jobexec::Control {
            by_user: Some("you".into()),
            ..Default::default()
        };
        rec.write(b, &dir).unwrap();
        let (mut s, out, calls2, _) =
            serve_up(b, d.path(), MachineRole::Shared, pressure, None, None, up);
        assert!(saman::lock(&calls2).unpaused.is_empty(), "the start lets no user's pause go");
        s.handle(b, Frame::Hello { version: PROTO_VERSION, hub_id: "hubA".into() });
        let listed: Vec<_> = out
            .take()
            .iter()
            .filter_map(|f| match f {
                Frame::HelloOk { attempts, .. } => Some(attempts.clone()),
                _ => None,
            })
            .flatten()
            .collect();
        assert!(
            matches!(listed.as_slice(), [a] if a.frozen.as_ref().is_some_and(|z| z.by.as_deref() == Some("you"))),
            "{listed:?}"
        );
    })
    .unwrap();
}
