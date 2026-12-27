//! T1 tests of the bell, idle inhibit, xdg-foreign handles, activation tokens and sessions against nh-recorder.
//! `NH_RECORDER` names the recorder binary; each test starts its own with a temporary `XDG_RUNTIME_DIR`.

use crate::common::*;
use rustix::process::Signal;
use skel::api::*;
use skel::event::*;
use skel::wayland::WaylandShell;
use std::time::Duration;
use stund::Instant;

fn desc(flags: u32) -> WindowDesc {
    WindowDesc {
        w: 300,
        h: 200,
        title: "t".into(),
        app_id: "nidhogg.test".into(),
        flags,
    }
}

/// The control reply of `cmd` once `pred` holds for it, within 3 s.
fn until(b: &saman::Blocking, rec: &Recorder, cmd: &str, pred: impl Fn(&str) -> bool) -> String {
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let r = rec.control(b, &format!(r#"{{"cmd":"{cmd}"}}"#));
        if pred(&r) {
            return r;
        }
        assert!(Instant::now() < deadline, "{cmd} never matched; last: {r}");
        stund::sleep_blocking(Duration::from_millis(10));
    }
}

/// A window made with `name` in its session, its first configure acked with a buffer.
fn named_window(shell: &mut WaylandShell, flags: u32, name: &str) -> (u64, ConfigureEv) {
    let id = shell.window_new_named(&desc(flags), Some(name)).unwrap();
    let ev = wait_event(shell, Kind::Configure);
    let c = configure_of(&ev);
    shell
        .ack_configure(id, c.serial, NHSHELL_ACK_CONTENT)
        .unwrap();
    let (w, h) = if c.w > 0 { (c.w, c.h) } else { (300, 200) };
    draw(shell, id, w, h);
    (id, c)
}

fn session_state(shell: &mut WaylandShell) -> u32 {
    match wait_event(shell, Kind::Session).event {
        ShellEvent::Session(s) => s.state,
        e => panic!("not a session record: {e:?}"),
    }
}

mod extras_cases {
    use super::*;

    #[test]
    fn caps_name_the_exporter() {
        saman::entry(|b| {
            let rec = Recorder::start(b, "mutter");
            let shell = rec.open(b);
            assert_eq!(shell.caps().xdg_foreign, 1);
            assert_eq!(shell.caps().system_bell, 1);
        })
        .unwrap();
    }

    #[test]
    fn bell_rings_on_the_root_surface() {
        saman::entry(|b| {
            let rec = Recorder::start(b, "mutter");
            let mut shell = rec.open(b);
            let id = mapped_window(&mut shell, 200, 100);
            shell.bell(id).unwrap();
            until(b, &rec, "bell_log", |r| {
                r.contains(&format!("\"surface\":{id}"))
            });
            // past the rings' spacing (20 ms), which is time itself: a sleep never ends before it has passed
            stund::sleep_blocking(Duration::from_millis(30));
            shell.bell(0).unwrap();
            until(b, &rec, "bell_log", |r| r.contains("\"surface\":null"));
            assert_eq!(shell.bell(9999), Err(ShellError::State));
        })
        .unwrap();
    }

    #[test]
    fn bell_rate_limited() {
        saman::entry(|b| {
            let rec = Recorder::start(b, "mutter");
            let mut shell = rec.open(b);
            let id = mapped_window(&mut shell, 200, 100);
            let t = Instant::now();
            shell.bell(id).unwrap();
            shell.bell(id).unwrap();
            // the two rings were closer than the spacing unless this thread was held up between them (the rule itself is
            // the unit test's, on its own clock)
            let close = t.elapsed() < Duration::from_millis(20);
            // past the rings' spacing (20 ms), which is time itself: a sleep never ends before it has passed
            stund::sleep_blocking(Duration::from_millis(30));
            shell.bell(id).unwrap();
            let log = until(b, &rec, "bell_log", |r| {
                r.matches("\"surface\"").count() >= 2
            });
            // the recorder has every ring the shell sent
            sync(b, &shell);
            let log2 = rec.control(b, r#"{"cmd":"bell_log"}"#);
            let rings = log2.matches("\"surface\"").count();
            if close {
                assert_eq!(rings, 2, "{log} then {log2}");
            } else {
                assert!((2..=3).contains(&rings), "{log} then {log2}");
            }
        })
        .unwrap();
    }

    #[test]
    fn bell_unsupported_without_the_protocol() {
        saman::entry(|b| {
            let rec = Recorder::start(b, "sway");
            let mut shell = rec.open(b);
            let id = mapped_window(&mut shell, 200, 100);
            assert_eq!(shell.bell(id), Err(ShellError::Unsupported));
            assert_eq!(shell.caps().system_bell, 0);
        })
        .unwrap();
    }

    #[test]
    fn idle_inhibitor_follows_the_flag() {
        saman::entry(|b| {
            let rec = Recorder::start(b, "mutter");
            let mut shell = rec.open(b);
            let id = mapped_window(&mut shell, 200, 100);
            let alive = |r: &str| r.matches("\"alive\":true").count();
            shell.inhibit_idle(id, true).unwrap();
            shell.inhibit_idle(id, true).unwrap();
            until(b, &rec, "idle_inhibitors", |r| alive(r) == 1);
            shell.inhibit_idle(id, false).unwrap();
            until(b, &rec, "idle_inhibitors", |r| alive(r) == 0);
            shell.inhibit_idle(id, true).unwrap();
            until(b, &rec, "idle_inhibitors", |r| alive(r) == 1);
            shell.window_destroy(id).unwrap();
            until(b, &rec, "idle_inhibitors", |r| alive(r) == 0);
            assert_eq!(shell.inhibit_idle(id, true), Err(ShellError::State));
        })
        .unwrap();
    }

    /// The handle of window `id`, asked for again after each wake of the shell, as the run loop asks.
    fn exported(shell: &mut WaylandShell, id: u64) -> String {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(handle) = shell.window_export(id).unwrap() {
                return handle;
            }
            assert!(Instant::now() < deadline, "the handle never came");
            readable_within(shell.wake_fd(), 50);
            while shell.next_event().unwrap().is_some() {}
        }
    }

    /// Proves: asking for the handle never waits (a stopped compositor gets the question, and the call returns with no
    /// handle), the answer comes with later events, and a window is exported once.
    #[test]
    fn export_asks_without_a_wait_and_the_handle_is_cached() {
        saman::entry(|b| {
            let rec = Recorder::start(b, "mutter");
            let mut shell = rec.open(b);
            let id = mapped_window(&mut shell, 200, 100);
            rec.signal(Signal::STOP);
            let asked = shell.window_export(id);
            rec.signal(Signal::CONT);
            assert_eq!(asked, Ok(None));
            let handle = exported(&mut shell, id);
            assert_eq!(handle, "rec-1");
            assert_eq!(shell.window_export(id).unwrap(), Some(handle));
            let log = rec.control(b, r#"{"cmd":"exports"}"#);
            assert_eq!(log.matches("\"handle\"").count(), 1, "{log}");
            shell.window_destroy(id).unwrap();
            assert_eq!(shell.window_export(id), Err(ShellError::State));
            let id2 = mapped_window(&mut shell, 200, 100);
            assert_eq!(exported(&mut shell, id2), "rec-2");
        })
        .unwrap();
    }

    /// A compositor that takes the export and sends no handle: once its answer is in, the window has none.
    #[test]
    fn export_with_no_handle_says_unsupported() {
        saman::entry(|b| {
            let rec = Recorder::start(b, "mutter");
            rec.control(b, r#"{"cmd":"export_mute"}"#);
            let mut shell = rec.open(b);
            let id = mapped_window(&mut shell, 200, 100);
            let deadline = Instant::now() + Duration::from_secs(5);
            let answer = loop {
                match shell.window_export(id) {
                    Ok(None) if Instant::now() < deadline => {
                        readable_within(shell.wake_fd(), 50);
                        while shell.next_event().unwrap().is_some() {}
                    }
                    other => break other,
                }
            };
            assert!(matches!(answer, Err(ShellError::Unsupported)), "{answer:?}");
        })
        .unwrap();
    }

    #[test]
    fn export_unsupported_without_the_exporter() {
        saman::entry(|b| {
            let dir = std::env::temp_dir().join(format!("nhshell-extras-{}", std::process::id()));
            eitri::fs::create_dir_all(b, &dir).unwrap();
            let text = eitri::read_string(
                b,
                std::path::Path::new(concat!(
                    env!("CARGO_MANIFEST_DIR"),
                    "/../ritari/profiles/mutter.json"
                )),
                1 << 20,
            )
            .unwrap()
            .replace("\"zxdg_exporter_v2\": 1,\n", "");
            eitri::replace_file(b, &dir.join("no-exporter.json"), text.as_bytes()).unwrap();
            let rec = Recorder::start(b, dir.join("no-exporter").to_str().unwrap());
            let mut shell = rec.open(b);
            let id = mapped_window(&mut shell, 200, 100);
            assert_eq!(shell.caps().xdg_foreign, 0);
            assert_eq!(shell.window_export(id), Err(ShellError::Unsupported));
            let _scratch_dir_may_be_gone = eitri::fs::remove_dir_all(b, &dir);
        })
        .unwrap();
    }

    #[test]
    fn activation_token_needs_a_serial() {
        saman::entry(|b| {
            let rec = Recorder::start(b, "mutter");
            let mut shell = rec.open(b);
            let id = mapped_window(&mut shell, 200, 100);
            assert_eq!(shell.activation_token(id, 100), Err(ShellError::State));
            rec.control_ok(b, r#"{"cmd":"focus","surface":"toplevel"}"#);
            rec.control(b, r#"{"cmd":"pointer","pos":[10,10]}"#);
            rec.control(b, r#"{"cmd":"button","button":272,"state":"press"}"#);
            // the press is a record in the queue; the token must not consume it
            let deadline = Instant::now() + Duration::from_secs(3);
            while !readable_within(shell.wake_fd(), 20) {
                assert!(Instant::now() < deadline, "no input arrived");
            }
            // the press and the pointer's events before it are records
            sync(b, &shell);
            let token = shell.activation_token(id, 1000).unwrap();
            assert!(!token.is_empty());
            let again = shell.activation_token(id, 1000).unwrap();
            assert_ne!(again, token, "every call asks for a fresh token");
            wait_event(&mut shell, Kind::Button);
            // nothing answers: bounded
            rec.signal(Signal::STOP);
            let t = Instant::now();
            assert_eq!(shell.activation_token(id, 50), Err(ShellError::Timeout));
            assert!(t.elapsed() < Duration::from_millis(500));
            rec.signal(Signal::CONT);
        })
        .unwrap();
    }

    #[test]
    fn session_restore_goes_before_the_first_commit() {
        saman::entry(|b2| {
            let rec = Recorder::start(b2, "mutter");
            let mut a = rec.open(b2);
            a.session_open(None, NHSHELL_SESSION_LAUNCH).unwrap();
            assert_eq!(session_state(&mut a), NHSHELL_SESSION_CREATED);
            let id = a.session_id().unwrap();
            assert!(!id.is_empty());
            named_window(&mut a, 0, "initial");
            let log = rec.control(b2, r#"{"cmd":"session_log"}"#);
            assert!(log.contains("\"op\":\"add\""), "{log}");
            assert!(log.contains("\"before_first_commit\":true"), "{log}");

            // a second client takes the session over and restores the window under its name
            let mut b = rec.open(b2);
            b.session_open(Some(&id), NHSHELL_SESSION_RESTORE).unwrap();
            assert_eq!(session_state(&mut b), NHSHELL_SESSION_RESTORED);
            assert_eq!(b.session_id().unwrap(), id);
            assert_eq!(session_state(&mut a), NHSHELL_SESSION_REPLACED);
            let (_, c) = named_window(&mut b, NHSHELL_WIN_RESTORE, "initial");
            assert_eq!((c.w, c.h), (300, 200), "the stored size comes back");
            let log = rec.control(b2, r#"{"cmd":"session_log"}"#);
            assert!(log.contains("\"op\":\"restore\""), "{log}");
            // the reply's keys are sorted: the entry's fields come before its "op"
            let op = log.rfind("\"op\":\"restore\"").unwrap();
            let entry = &log[log[..op].rfind('{').unwrap()..op];
            assert!(entry.contains("\"before_first_commit\":true"), "{log}");

            // taking the window out of the session, and a name already held
            assert_eq!(
                b.window_new_named(&desc(0), Some("initial")),
                Err(ShellError::State)
            );
            let (w, _) = named_window(&mut b, 0, "second");
            b.window_session_remove(w).unwrap();
            assert_eq!(b.window_session_remove(w), Err(ShellError::State));
        })
        .unwrap();
    }

    #[test]
    fn session_replaced_ignores_names() {
        saman::entry(|b2| {
            let rec = Recorder::start(b2, "mutter");
            let mut a = rec.open(b2);
            a.session_open(None, NHSHELL_SESSION_LAUNCH).unwrap();
            session_state(&mut a);
            let id = a.session_id().unwrap();
            let mut b = rec.open(b2);
            b.session_open(Some(&id), NHSHELL_SESSION_RECOVER).unwrap();
            session_state(&mut b);
            assert_eq!(session_state(&mut a), NHSHELL_SESSION_REPLACED);
            let before = rec.control(b2, r#"{"cmd":"session_log"}"#);
            let (w, _) = named_window(&mut a, NHSHELL_WIN_RESTORE, "ignored");
            let after = rec.control(b2, r#"{"cmd":"session_log"}"#);
            assert_eq!(before, after, "no add or restore went out");
            assert_eq!(a.window_session_remove(w), Err(ShellError::State));
        })
        .unwrap();
    }

    #[test]
    fn no_session_ignores_names() {
        saman::entry(|b| {
            let rec = Recorder::start(b, "sway");
            let mut shell = rec.open(b);
            assert_eq!(
                shell.session_open(None, NHSHELL_SESSION_LAUNCH),
                Err(ShellError::Unsupported)
            );
            assert_eq!(shell.session_id(), Err(ShellError::State));
            let (w, _) = named_window(&mut shell, 0, "initial");
            assert_eq!(shell.window_session_remove(w), Err(ShellError::State));
        })
        .unwrap();
    }
}
