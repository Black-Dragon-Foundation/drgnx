//! T1 tests of reconnecting in place: the recorder restarts (`restart`: the socket kept, bound again, or gone until
//! `restart_up`) and the shell connects again with its windows, pools and input.  The harness is `common/mod.rs`.
//!
//! The descriptor and thread counts of the twenty-cycle tests are the process's, so every test here holds `SERIAL`:
//! those two exclusively, the others shared.

use crate::common::{self, *};
use skel::api::*;
use skel::caps::NhShellCaps;
use skel::event::*;
use skel::wayland::WaylandShell;
use std::sync::RwLock;
use std::time::Duration;
use stund::Instant;

static SERIAL: RwLock<()> = RwLock::new(());

/// The `wl_pointer` button code of the left button.
const BTN_LEFT: u32 = 272;
/// The evdev code of "a".
const KEY_A: u32 = 30;

mod reconnect_cases {
    use super::*;

    fn shared() -> std::sync::RwLockReadGuard<'static, ()> {
        SERIAL.read().unwrap_or_else(|e| e.into_inner())
    }

    /// A shell on `rec` with reconnecting on.
    fn open(b: &saman::Blocking, rec: &Recorder) -> WaylandShell {
        let mut shell = rec.open(b);
        shell.set_reconnect(true).unwrap();
        shell
    }

    fn restart(b: &saman::Blocking, rec: &Recorder, req: &str) {
        let reply = rec.control(b, req);
        assert!(reply.contains("\"ok\":true"), "{reply}");
    }

    /// Every record up to and including `RECONNECTING`, within 3 s; no `DISCONNECTED` on the way.
    fn until_reconnecting(shell: &mut WaylandShell) -> Vec<Record> {
        let deadline = Instant::now() + Duration::from_secs(3);
        let mut out = Vec::new();
        loop {
            while let Some(ev) = shell.next_event().unwrap() {
                assert_ne!(ev.kind(), Kind::Disconnected, "a hangup is not a loss");
                out.push(ev);
                if ev.kind() == Kind::Reconnecting {
                    return out;
                }
            }
            assert!(Instant::now() < deadline, "no RECONNECTING");
            readable_within(shell.wake_fd(), 50);
        }
    }

    /// Drive `reconnect` as the host's backoff timer would (a 50 ms step every 10 ms) until it succeeds, within
    /// `secs`; then take `RECONNECTED`.
    fn reconnect_within(shell: &mut WaylandShell, secs: u64) {
        reconnect_records(shell, secs);
    }

    /// `reconnect_within`, returning every record up to and including `RECONNECTED`.
    fn reconnect_records(shell: &mut WaylandShell, secs: u64) -> Vec<Record> {
        let deadline = Instant::now() + Duration::from_secs(secs);
        loop {
            match shell.reconnect(50) {
                Ok(()) => break,
                Err(ShellError::Timeout) => {
                    assert!(Instant::now() < deadline, "never reconnected");
                    stund::sleep_blocking(Duration::from_millis(10));
                }
                Err(e) => panic!("reconnect: {e:?}"),
            }
        }
        assert_eq!(shell.connection_state(), ConnectionState::Up);
        let mut out = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            while let Some(ev) = shell.next_event().unwrap() {
                out.push(ev);
                if ev.kind() == Kind::Reconnected {
                    return out;
                }
            }
            assert!(Instant::now() < deadline, "no RECONNECTED");
            readable_within(shell.wake_fd(), 50);
        }
    }

    /// A keep-socket restart, and the reconnect after it: the records up to `RECONNECTED`.
    fn restart_and_reconnect(
        b: &saman::Blocking,
        rec: &Recorder,
        shell: &mut WaylandShell,
    ) -> Vec<Record> {
        restart(b, rec, r#"{"cmd":"restart","mode":"keep-socket"}"#);
        until_reconnecting(shell);
        reconnect_records(shell, 3)
    }

    /// The recorder's next commit number: the commits from it on are the new connection's.
    fn next_seq(b: &saman::Blocking, rec: &Recorder) -> u64 {
        number(&rec.control(b, r#"{"cmd":"log","since":1}"#), "next").expect("next")
    }

    /// Surface `pid`'s commits from recorder commit `seq` on, one JSON text each (sorted keys: `ack_serial` opens
    /// each).
    fn commits(b: &saman::Blocking, rec: &Recorder, seq: u64, pid: u32) -> Vec<String> {
        let log = rec.control(b, &format!(r#"{{"cmd":"log","since":{seq}}}"#));
        log.split("{\"ack_serial\":")
            .skip(1)
            .map(|c| format!("{{\"ack_serial\":{c}"))
            .filter(|c| c.contains(&format!("\"surface\":{pid},")))
            .collect()
    }

    /// The next `CONFIGURE` of window `w`.
    fn configure_of(shell: &mut WaylandShell, w: u64) -> ConfigureEv {
        let ev = wait_for(shell, |e| e.kind() == Kind::Configure && e.window == w);
        common::configure_of(&ev)
    }

    /// Draw window `w` whole at `width` x `height` device px, commit it and flush.
    fn draw(shell: &mut WaylandShell, w: u64, width: i32, height: i32) {
        fill(shell, w, (width, height), GREY, &[]);
    }

    /// The string after `"data":` in a recorder reply (plain text without escapes).
    fn data_of(reply: &str) -> Option<&str> {
        let start = reply.find("\"data\":\"")? + 8;
        let len = reply[start..].find('"')?;
        Some(&reply[start..start + len])
    }

    /// Give window `w` keyboard focus (its surface now: `pid`) and take the `FOCUS` record, which names `w`.
    fn focus(b: &saman::Blocking, rec: &Recorder, shell: &mut WaylandShell, w: u64) {
        let pid = shell.surface_protocol_id(w).unwrap();
        rec.control_ok(b, &format!(r#"{{"cmd":"focus","surface":{pid}}}"#));
        wait_for(
            shell,
            |e| matches!(e.event, ShellEvent::Focus(f) if e.window == w && f.r#in == 1),
        );
    }

    #[test]
    fn epipe_posts_reconnecting_not_disconnected() {
        saman::entry(|b| {
            let _g = shared();
            let rec = Recorder::start(b, "sway");
            let mut shell = open(b, &rec);
            let w = mapped_window(&mut shell, 64, 48);
            assert_eq!(shell.connection_state(), ConnectionState::Up);
            restart(b, &rec, r#"{"cmd":"restart","mode":"gone"}"#);
            let evs = until_reconnecting(&mut shell);
            assert_eq!(evs.last().unwrap().kind(), Kind::Reconnecting);
            assert_eq!(shell.connection_state(), ConnectionState::Reconnecting);
            assert_eq!(shell.last_error(), "", "a hangup is not a protocol error");
            // nothing of the old connection comes after it
            let after = collect(&mut shell, 300);
            assert!(
                after.is_empty(),
                "{} records after RECONNECTING",
                after.len()
            );
            assert_eq!(shell.set_title(w, "x"), Err(ShellError::Reconnecting));
        })
        .unwrap();
    }

    #[test]
    fn protocol_error_still_disconnects() {
        saman::entry(|b| {
            let _g = shared();
            let rec = Recorder::start(b, "sway");
            let mut shell = open(b, &rec);
            let w = mapped_window(&mut shell, 64, 48);
            // a configure serial the compositor never sent: xdg_wm_base's invalid_surface_state
            shell.ack_configure(w, 999_999, 0).unwrap();
            let _not_under_test = shell.present_bare(w);
            let _not_under_test_either = shell.flush();
            let deadline = Instant::now() + Duration::from_secs(3);
            loop {
                match shell.next_event() {
                    Ok(Some(ev)) => assert_ne!(ev.kind(), Kind::Reconnecting),
                    Ok(None) => {
                        assert!(Instant::now() < deadline, "no DISCONNECTED");
                        readable_within(shell.wake_fd(), 50);
                    }
                    Err(e) => {
                        assert_eq!(e, ShellError::Disconnected);
                        break;
                    }
                }
            }
            assert_eq!(shell.connection_state(), ConnectionState::Lost);
            assert!(
                shell.last_error().contains(": error 4: "),
                "{}",
                shell.last_error()
            );
            assert_eq!(shell.reconnect(50), Err(ShellError::Disconnected));
        })
        .unwrap();
    }

    #[test]
    fn calls_while_reconnecting_return_reconnecting() {
        saman::entry(|b| {
            let _g = shared();
            let rec = Recorder::start(b, "sway");
            let mut shell = open(b, &rec);
            let w = mapped_window(&mut shell, 64, 48);
            let other = mapped_window(&mut shell, 32, 32);
            restart(b, &rec, r#"{"cmd":"restart","mode":"gone"}"#);
            until_reconnecting(&mut shell);
            let calls: [(&str, ShellResult); 7] = [
                ("set_title", shell.set_title(w, "x")),
                ("set_fullscreen", shell.set_fullscreen(w, true)),
                ("ack_configure", shell.ack_configure(w, 1, 0)),
                (
                    "window_new",
                    shell
                        .window_new(&WindowDesc {
                            w: 10,
                            h: 10,
                            title: "t".into(),
                            app_id: "nidhogg.test".into(),
                            flags: 0,
                        })
                        .map(drop),
                ),
                ("present_begin", shell.present_begin(w, 64, 48).map(drop)),
                (
                    "selection_own",
                    shell.selection_own(NHSHELL_SEL_CLIPBOARD, &[("text/plain", b"x")]),
                ),
                ("bell", shell.bell(w)),
            ];
            for (name, r) in calls {
                assert_eq!(r, Err(ShellError::Reconnecting), "{name}");
            }
            // local work still goes: a destroyed window is dropped, the host's own calls answer
            assert_eq!(shell.window_destroy(other), Ok(()));
            assert_eq!(shell.dispatch_main(), Ok(()));
            assert!(shell.wake_fd() >= 0);
            // the socket is gone: a step says not yet, at once
            assert_eq!(shell.reconnect(50), Err(ShellError::Timeout));
            assert_eq!(shell.connection_state(), ConnectionState::Reconnecting);
            restart(b, &rec, r#"{"cmd":"restart_up"}"#);
            reconnect_within(&mut shell, 3);
            assert!(shell.caps().compositor >= 4);
        })
        .unwrap();
    }

    #[test]
    fn reconnect_through_a_kept_socket() {
        saman::entry(|b| {
            let _g = shared();
            let rec = Recorder::start(b, "sway");
            let mut shell = open(b, &rec);
            mapped_window(&mut shell, 64, 48);
            restart(b, &rec, r#"{"cmd":"restart","mode":"hold-socket"}"#);
            until_reconnecting(&mut shell);
            // the connect succeeds and waits in the backlog: the bounded steps say not yet until it is served
            for _ in 0..2 {
                assert_eq!(shell.reconnect(50), Err(ShellError::Timeout));
            }
            restart(b, &rec, r#"{"cmd":"restart_up"}"#);
            reconnect_within(&mut shell, 3);
            // one connection for the shell, one for its reconnect
            let c = rec.control(b, r#"{"cmd":"connections"}"#);
            assert_eq!(number(&c, "accepted"), Some(2), "{c}");
            assert_eq!(number(&c, "live"), Some(1), "{c}");
            // the new connection works: the seat and the registry are back
            assert!(shell.caps().seat >= 1);
            assert_eq!(shell.connection_state(), ConnectionState::Up);
        })
        .unwrap();
    }

    #[test]
    fn reconnect_after_rebind() {
        saman::entry(|b| {
            let _g = shared();
            let rec = Recorder::start(b, "sway");
            let mut shell = open(b, &rec);
            mapped_window(&mut shell, 64, 48);
            restart(b, &rec, r#"{"cmd":"restart","mode":"gone"}"#);
            until_reconnecting(&mut shell);
            // no socket (ENOENT): the step ends in a timeout (no wall time is asserted: a loaded machine may delay it by
            // any amount)
            assert_eq!(shell.reconnect(50), Err(ShellError::Timeout));
            // the name is bound again
            restart(b, &rec, r#"{"cmd":"restart_up"}"#);
            reconnect_within(&mut shell, 3);
            let c = rec.control(b, r#"{"cmd":"connections"}"#);
            assert_eq!(number(&c, "live"), Some(1), "{c}");
        })
        .unwrap();
    }

    #[test]
    fn reconnect_never_blocks_past_its_timeout() {
        saman::entry(|b| {
            let _g = shared();
            let rec = Recorder::start(b, "sway");
            let mut shell = open(b, &rec);
            mapped_window(&mut shell, 64, 48);
            restart(b, &rec, r#"{"cmd":"restart","mode":"hold-socket"}"#);
            until_reconnecting(&mut shell);
            // a step that returns is the check: nobody serves the socket, so one that waited for an answer would hang;
            // no wall time is asserted, since a loaded machine may delay one step by any amount
            for _ in 0..10 {
                assert_eq!(shell.reconnect(50), Err(ShellError::Timeout));
            }
            restart(b, &rec, r#"{"cmd":"restart_up"}"#);
            reconnect_within(&mut shell, 3);
        })
        .unwrap();
    }

    #[test]
    fn held_button_released_and_repeat_stopped_at_loss() {
        saman::entry(|b| {
        let _g = shared();
        let rec = Recorder::start(b, "sway");
        let mut shell = open(b, &rec);
        let w = mapped_window(&mut shell, 200, 100);
        rec.control_ok(b, r#"{"cmd":"keymap","rmlvo":{"rules":"evdev","model":"pc105","layout":"us","variant":"","options":""}}"#);
        rec.control_ok(b, &format!(r#"{{"cmd":"focus","surface":{w}}}"#));
        rec.control(b, r#"{"cmd":"pointer","pos":[10,10]}"#);
        rec.control(b, &format!(
            r#"{{"cmd":"button","button":{BTN_LEFT},"state":"press"}}"#
        ));
        rec.control(b, &format!(
            r#"{{"cmd":"key","keycode":{KEY_A},"state":"press"}}"#
        ));
        // the key repeats while held
        wait_for(
            &mut shell,
            |e| matches!(e.event, ShellEvent::Key(k) if k.repeat == 1),
        );
        restart(b, &rec, r#"{"cmd":"restart","mode":"gone"}"#);
        let evs = until_reconnecting(&mut shell);
        let release = evs
            .iter()
            .position(|e| {
                matches!(e.event, ShellEvent::Button(p)
                    if p.button == BTN_LEFT && p.state == NHSHELL_BUTTON_RELEASED)
            })
            .expect("the held button is released at the loss");
        assert_eq!(evs[release].window, w);
        // no repeat after the loss
        let after = collect(&mut shell, 1000);
        assert!(
            after.iter().all(|e| e.kind() != Kind::Key),
            "a key record after RECONNECTING"
        );
    }).unwrap();
    }

    #[test]
    fn pools_remade_from_the_same_memfds() {
        saman::entry(|b2| {
            let _g = shared();
            let rec = Recorder::start(b2, "sway");
            let mut shell = open(b2, &rec);
            // `mapped_window` draws 0x80 into every byte of its one buffer and commits it: the compositor holds it
            let w = mapped_window(&mut shell, 64, 48);
            restart(b2, &rec, r#"{"cmd":"restart","mode":"keep-socket"}"#);
            until_reconnecting(&mut shell);
            reconnect_within(&mut shell, 3);
            let ev = wait_event(&mut shell, Kind::Configure);
            let serial = common::configure_of(&ev).serial;
            shell.ack_configure(w, serial, NHSHELL_ACK_CONTENT).unwrap();
            // every slot counts as released, and nothing of it is on the new compositor's screen: the buffer drawn before
            // the loss comes back with its memory, as one of unknown pixels, and the picture is a whole one
            let leases = shell.present_begin(w, 64, 48).unwrap();
            assert_eq!(leases.age(), 0);
            assert!(leases.source_memory().is_none(), "no picture is shown yet");
            assert_eq!(leases.pixels()[0], GREY, "the same memory");
            shell.present_commit(w, leases, &[]).unwrap();
            shell.flush().unwrap();
            let deadline = Instant::now() + Duration::from_secs(3);
            loop {
                let snap = rec.snapshot(b2);
                if Recorder::snapshot_pixel(&snap, 10, 10) == 0x8080_8080 {
                    break;
                }
                assert!(Instant::now() < deadline, "the old bytes never showed");
                stund::sleep_blocking(Duration::from_millis(20));
            }
        })
        .unwrap();
    }

    /// The compositor goes while a picture is painted, and comes back before the paint ends: the paint still writes into
    /// memory that is there, what it answers is shown on no surface of the new connection, and the next picture is a whole
    /// one in another buffer.
    #[test]
    fn an_answer_of_an_old_connection_is_dropped() {
        saman::entry(|b| {
            let _g = shared();
            let rec = Recorder::start(b, "sway");
            let mut shell = open(b, &rec);
            let w = mapped_window(&mut shell, 64, 48);
            let mut old = shell.present_begin(w, 64, 48).unwrap();
            assert!(old.source_memory().is_some(), "painted from the first one");
            assert!(shell.present_open(w, &old));
            restart(b, &rec, r#"{"cmd":"restart","mode":"keep-socket"}"#);
            until_reconnecting(&mut shell);
            assert!(!shell.present_open(w, &old), "nothing can be shown now");
            let seq = next_seq(b, &rec);
            reconnect_within(&mut shell, 3);
            // the paint goes on all this time
            old.canvas().target.px.fill(0xff00_ff00);
            assert_eq!(mapped_buffers(b), 2);
            assert!(!shell.present_open(w, &old), "it is for the old connection");
            let c = configure_of(&mut shell, w);
            shell
                .ack_configure(w, c.serial, NHSHELL_ACK_CONTENT)
                .unwrap();
            assert_eq!(
                shell.present_commit(w, old, &[]),
                Err(ShellError::State),
                "the old answer was shown"
            );
            assert_eq!(mapped_buffers(b), 0, "its memory went with it");
            let next = shell.present_begin(w, 64, 48).unwrap();
            assert_eq!(next.age(), 0);
            assert!(next.source_memory().is_none(), "a whole picture");
            shell.present_drop(w, next);
            fill(&mut shell, w, (64, 48), 0xffff_0000, &[]);
            sync(b, &shell);
            let pid = shell.surface_protocol_id(w).unwrap();
            let shown: Vec<String> = commits(b, &rec, seq, pid)
                .into_iter()
                .filter(|c| c.contains("\"buffer\":{"))
                .collect();
            assert_eq!(shown.len(), 1, "{shown:?}");
            assert!(shown[0].contains("\"rect\":[0,0,64,48]}]"), "{shown:?}");
        })
        .unwrap();
    }

    #[test]
    fn caps_recomputed_after_reconnect() {
        saman::entry(|b| {
            let _g = shared();
            let rec = Recorder::start(b, "sway");
            let mut shell = open(b, &rec);
            let before: NhShellCaps = shell.caps();
            assert!(before.fractional_scale >= 1);
            restart(
                b,
                &rec,
                r#"{"cmd":"restart","mode":"keep-socket","profile":"no-fractional"}"#,
            );
            until_reconnecting(&mut shell);
            reconnect_within(&mut shell, 3);
            let after = shell.caps();
            assert_eq!(after.fractional_scale, 0, "the new compositor has none");
            assert_eq!(after.compositor, before.compositor);
            assert!(after.seat >= 1);
        })
        .unwrap();
    }

    /// A top-level comes back with its title, app id, min size and the fullscreen state the compositor granted, all
    /// on the new surface's role setup; its id stays.  (Top-levels have no parent in the shell's API.)
    #[test]
    fn toplevels_remade_with_their_state() {
        saman::entry(|b| {
            let _g = shared();
            let rec = Recorder::start(b, "sway");
            let mut shell = open(b, &rec);
            let w = mapped_window(&mut shell, 200, 100);
            shell.set_title(w, "kept title").unwrap();
            shell.set_app_id(w, "nidhogg.kept").unwrap();
            shell.set_min_size(w, 120, 80).unwrap();
            rec.control_ok(b, &format!(
            r#"{{"cmd":"configure","surface":{w},"size":[300,200],"states":["fullscreen"]}}"#
        ));
            let c = configure_of(&mut shell, w);
            assert_ne!(c.states & NHSHELL_STATE_FULLSCREEN, 0);
            shell
                .ack_configure(w, c.serial, NHSHELL_ACK_CONTENT)
                .unwrap();
            draw(&mut shell, w, 300, 200);
            restart(b, &rec, r#"{"cmd":"restart","mode":"keep-socket"}"#);
            until_reconnecting(&mut shell);
            let seq = next_seq(b, &rec);
            reconnect_within(&mut shell, 3);
            let pid = shell.surface_protocol_id(w).expect("the window is kept");
            // the new surface's configure names the same window id
            let c = configure_of(&mut shell, w);
            shell.ack_configure(w, c.serial, 0).unwrap();
            let (cw, ch) = if c.w > 0 { (c.w, c.h) } else { (300, 200) };
            draw(&mut shell, w, cw, ch);
            rec.wait_node(b, u64::from(pid), |n| {
                n.contains("\"role\":\"toplevel\"") && n.contains("\"min_size\":[120,80]")
            });
            let log = commits(b, &rec, seq, pid);
            assert!(!log.is_empty(), "no commit on the new surface");
            assert!(
                log.iter().all(|c| c.contains("\"title\":\"kept title\"")
                    && c.contains("\"app_id\":\"nidhogg.kept\"")),
                "{log:?}"
            );
            // fullscreen was asked for again on the new connection (its input log starts at the restart)
            let input = rec.control(b, r#"{"cmd":"input_log"}"#);
            assert!(
                input
                    .split('{')
                    .any(|e| e.contains("\"req\":\"xdg_toplevel.set_fullscreen\"")
                        && e.contains(&format!("\"surface\":{pid},"))),
                "{input}"
            );
        })
        .unwrap();
    }

    /// Popups close at the reconnect, topmost first, before `RECONNECTED`; their records go, nothing is sent for
    /// them, and a new popup works.
    #[test]
    fn popups_done_topmost_first() {
        saman::entry(|b2| {
            let _g = shared();
            let rec = Recorder::start(b2, "sway");
            let mut shell = open(b2, &rec);
            let top = mapped_window(&mut shell, 200, 100);
            let popup = |shell: &mut WaylandShell, parent: u64| {
                shell
                    .child_new(&ChildDesc {
                        kind: NHSHELL_KIND_POPUP,
                        parent,
                        x: 0,
                        y: 0,
                        w: 60,
                        h: 30,
                        anchor: Anchor {
                            x: 10,
                            y: 10,
                            w: 4,
                            h: 4,
                            gravity: 8,
                            adjust: 0,
                        },
                        flags: 0,
                    })
                    .unwrap()
            };
            let a = popup(&mut shell, top);
            let b = popup(&mut shell, a);
            let c = popup(&mut shell, b);
            let deadline = Instant::now() + Duration::from_secs(3);
            while rec.surfaces(b2, "popup") < 3 {
                assert!(Instant::now() < deadline, "the popups never arrived");
                stund::sleep_blocking(Duration::from_millis(10));
            }
            let evs = restart_and_reconnect(b2, &rec, &mut shell);
            let done: Vec<u64> = evs
                .iter()
                .filter(|e| e.kind() == Kind::PopupDone)
                .map(|e| e.window)
                .collect();
            assert_eq!(done, [c, b, a], "topmost first");
            assert_eq!(evs.last().unwrap().kind(), Kind::Reconnected);
            // the records are gone: destroying one has nothing to do
            assert_eq!(shell.window_destroy(a), Err(ShellError::State));
            let cfg = configure_of(&mut shell, top);
            shell
                .ack_configure(top, cfg.serial, NHSHELL_ACK_CONTENT)
                .unwrap();
            draw(&mut shell, top, 200, 100);
            assert_eq!(rec.surfaces(b2, "popup"), 0);
            let again = popup(&mut shell, top);
            let deadline = Instant::now() + Duration::from_secs(3);
            while rec.surfaces(b2, "popup") < 1 {
                assert!(Instant::now() < deadline, "the new popup never arrived");
                stund::sleep_blocking(Duration::from_millis(10));
            }
            for ev in collect(&mut shell, 200) {
                assert_ne!(ev.kind(), Kind::Disconnected, "a protocol error");
            }
            assert_eq!(shell.last_error(), "");
            assert_eq!(
                shell.window_grabbed(again),
                Ok(false),
                "the new popup is known"
            );
        })
        .unwrap();
    }

    /// A popup closed at the reconnect is the host's until it destroys the popup in turn (the glue's `DELETE` of a
    /// tip waits for the host to read it): no new window takes its id, though the new connection hands out the low ids
    /// again.  Windows made before the popups and gone before the restart put the popups' ids above what the new
    /// connection starts with.  Bare surfaces then take the new connection's ids one at a time up to just below a
    /// closed popup's, so the next window's surface is the one with that protocol id; the test sees that it is.
    #[test]
    fn popups_closed_keep_their_ids_from_new_windows() {
        saman::entry(|b2| {
            let _g = shared();
            let rec = Recorder::start(b2, "sway");
            let mut shell = open(b2, &rec);
            let top = mapped_window(&mut shell, 200, 100);
            let new = |shell: &mut WaylandShell, kind: u32, parent: u64| {
                shell
                    .child_new(&ChildDesc {
                        kind,
                        parent,
                        x: 0,
                        y: 0,
                        w: 60,
                        h: 30,
                        anchor: Anchor {
                            x: 10,
                            y: 10,
                            w: 4,
                            h: 4,
                            gravity: 8,
                            adjust: 0,
                        },
                        flags: 0,
                    })
                    .unwrap()
            };
            let window = |shell: &mut WaylandShell| {
                shell
                    .window_new(&WindowDesc {
                        w: 60,
                        h: 30,
                        title: "t".into(),
                        app_id: "nidhogg.test".into(),
                        flags: 0,
                    })
                    .unwrap()
            };
            let fillers: Vec<u64> = (0..8).map(|_| window(&mut shell)).collect();
            let a = new(&mut shell, NHSHELL_KIND_POPUP, top);
            let b = new(&mut shell, NHSHELL_KIND_POPUP, a);
            let deadline = Instant::now() + Duration::from_secs(3);
            while rec.surfaces(b2, "popup") < 2 {
                assert!(Instant::now() < deadline, "the popups never arrived");
                stund::sleep_blocking(Duration::from_millis(10));
            }
            for f in fillers {
                shell.window_destroy(f).unwrap();
            }
            let evs = restart_and_reconnect(b2, &rec, &mut shell);
            let done: Vec<u64> = evs
                .iter()
                .filter(|e| e.kind() == Kind::PopupDone)
                .map(|e| e.window)
                .collect();
            assert_eq!(done, [b, a]);
            let cfg = configure_of(&mut shell, top);
            shell
                .ack_configure(top, cfg.serial, NHSHELL_ACK_CONTENT)
                .unwrap();
            draw(&mut shell, top, 200, 100);
            // the ids the new connection's objects gave back are free again before the bare surfaces count up: the
            // recorder's `delete_id`s are read
            shell.reader_roundtrip(b2, Duration::from_secs(10)).unwrap();
            let mut closed = [a, b];
            closed.sort_unstable();
            let mut hit = None;
            for t in closed {
                let mut s = shell.surface_new().unwrap();
                while s + 1 < t {
                    s = shell.surface_new().unwrap();
                }
                if s + 1 != t {
                    // a live object of the new connection holds `t`
                    continue;
                }
                let w = window(&mut shell);
                let pid = shell
                    .surface_protocol_id(w)
                    .expect("the new window is kept");
                if u64::from(pid) == t {
                    hit = Some((t, w));
                    break;
                }
            }
            let (t, w) = hit.expect("no new window's surface got a closed popup's protocol id");
            assert_ne!(
                w, t,
                "a new window took the id of popup {t}, closed at the reconnect"
            );
            for p in [a, b] {
                assert_eq!(shell.window_destroy(p), Err(ShellError::State));
            }
            assert!(
                shell.surface_protocol_id(w).is_some(),
                "letting go of the closed popups took the new window"
            );
            assert_eq!(shell.last_error(), "");
        })
        .unwrap();
    }

    /// A top-level drawn before the loss; made again and reconnected.  The window and the recorder's first commit of
    /// the new connection.
    fn drawn_then_reconnected(
        b: &saman::Blocking,
        rec: &Recorder,
        shell: &mut WaylandShell,
    ) -> (u64, u64) {
        let w = shell
            .window_new(&WindowDesc {
                w: 200,
                h: 100,
                title: "t".into(),
                app_id: "nidhogg.test".into(),
                flags: 0,
            })
            .unwrap();
        let c = configure_of(shell, w);
        shell
            .ack_configure(w, c.serial, NHSHELL_ACK_CONTENT)
            .unwrap();
        draw(shell, w, 200, 100);
        restart(b, rec, r#"{"cmd":"restart","mode":"keep-socket"}"#);
        until_reconnecting(shell);
        let seq = next_seq(b, rec);
        reconnect_within(shell, 3);
        (w, seq)
    }

    /// Review Focus 5: a window made again is not presented before the new compositor's configure: a begin is
    /// refused, and on the new connection no buffer is attached before the first `ack_configure` (the trace rule
    /// `unconfigured`).
    #[test]
    fn no_commit_before_the_new_configure() {
        saman::entry(|b| {
            let _g = shared();
            let rec = Recorder::start(b, "sway");
            let mut shell = open(b, &rec);
            let (w, seq) = drawn_then_reconnected(b, &rec, &mut shell);
            assert_eq!(
                shell.present_begin(w, 200, 100).err(),
                Some(ShellError::State)
            );
            assert_eq!(shell.window_ready(w), Ok(0));
            shell.flush().unwrap();
            let c = configure_of(&mut shell, w);
            shell
                .ack_configure(w, c.serial, NHSHELL_ACK_CONTENT)
                .unwrap();
            draw(&mut shell, w, 200, 100);
            let pid = shell.surface_protocol_id(w).unwrap();
            let deadline = Instant::now() + Duration::from_secs(3);
            let log = loop {
                let log = commits(b, &rec, seq, pid);
                if log.iter().any(|c| c.contains("\"buffer\":{")) {
                    break log;
                }
                assert!(
                    Instant::now() < deadline,
                    "no buffer on the new surface: {log:?}"
                );
                stund::sleep_blocking(Duration::from_millis(10));
            };
            let first_buffer = log.iter().position(|c| c.contains("\"buffer\":{")).unwrap();
            let first_ack = log
                .iter()
                .position(|c| !c.starts_with("{\"ack_serial\":null"))
                .expect("an ack on the new surface");
            assert!(
                first_ack <= first_buffer,
                "a buffer before the first ack: {log:?}"
            );
        })
        .unwrap();
    }

    /// The first configure after a reconnect is a content ack even when the host acks it bare: the pacer asks for a
    /// picture, and the ack goes with the window's next buffer.
    #[test]
    fn first_configure_is_a_content_ack() {
        saman::entry(|b| {
            let _g = shared();
            let rec = Recorder::start(b, "sway");
            let mut shell = open(b, &rec);
            let (w, seq) = drawn_then_reconnected(b, &rec, &mut shell);
            let c = configure_of(&mut shell, w);
            // the host's flag says bare (the same size as before)
            shell.ack_configure(w, c.serial, 0).unwrap();
            assert_ne!(
                shell.window_ready(w).unwrap() & NHSHELL_READY_ACK,
                0,
                "the ack waits for a buffer"
            );
            draw(&mut shell, w, 200, 100);
            let pid = shell.surface_protocol_id(w).unwrap();
            let acked = format!("{{\"ack_serial\":{},", c.serial);
            let deadline = Instant::now() + Duration::from_secs(3);
            loop {
                let log = commits(b, &rec, seq, pid);
                if let Some(commit) = log.iter().find(|c| c.starts_with(&acked)) {
                    assert!(commit.contains("\"buffer\":{"), "a bare commit: {commit}");
                    break;
                }
                assert!(Instant::now() < deadline, "the ack never went: {log:?}");
                stund::sleep_blocking(Duration::from_millis(10));
            }
        })
        .unwrap();
    }

    /// What we owned is ours across the restart, and is offered again at the first serial on the new connection
    /// (the keyboard enter): another client then pastes it.
    #[test]
    fn owned_clipboard_offered_again_at_the_first_serial() {
        saman::entry(|b| {
            let _g = shared();
            let rec = Recorder::start(b, "sway");
            let mut shell = open(b, &rec);
            let w = mapped_window(&mut shell, 200, 100);
            focus(b, &rec, &mut shell, w);
            let text: &[u8] = b"kept across the restart";
            shell
                .selection_own(NHSHELL_SEL_CLIPBOARD, &[("text/plain;charset=utf-8", text)])
                .unwrap();
            restart_and_reconnect(b, &rec, &mut shell);
            assert!(shell.selection_owned(NHSHELL_SEL_CLIPBOARD).unwrap());
            // our own bytes still read without a round trip
            assert_eq!(
                shell
                    .selection_read(NHSHELL_SEL_CLIPBOARD, "text/plain;charset=utf-8", 0)
                    .as_deref(),
                Ok(text)
            );
            focus(b, &rec, &mut shell, w);
            let reply = rec.control_ok(
                b,
                r#"{"cmd":"read","kind":"clipboard","type":"text/plain;charset=utf-8"}"#,
            );
            assert_eq!(data_of(&reply), Some("kept across the restart"), "{reply}");
        })
        .unwrap();
    }

    /// The host's own calls between the reconnect and the first serial win: a selection given up is not offered
    /// again, and one owned after the serial replaces the old one.
    #[test]
    fn newer_selection_wins() {
        saman::entry(|b| {
            let _g = shared();
            let rec = Recorder::start(b, "sway");
            let mut shell = open(b, &rec);
            let w = mapped_window(&mut shell, 200, 100);
            focus(b, &rec, &mut shell, w);
            let plain = "text/plain;charset=utf-8";
            shell
                .selection_own(NHSHELL_SEL_CLIPBOARD, &[(plain, b"old")])
                .unwrap();
            shell
                .selection_own(NHSHELL_SEL_PRIMARY, &[(plain, b"given up")])
                .unwrap();
            restart_and_reconnect(b, &rec, &mut shell);
            shell.selection_disown(NHSHELL_SEL_PRIMARY).unwrap();
            focus(b, &rec, &mut shell, w);
            shell
                .selection_own(NHSHELL_SEL_CLIPBOARD, &[(plain, b"new")])
                .unwrap();
            let reply = rec.control_ok(
                b,
                &format!(r#"{{"cmd":"read","kind":"clipboard","type":"{plain}"}}"#),
            );
            assert_eq!(data_of(&reply), Some("new"), "{reply}");
            assert!(!shell.selection_owned(NHSHELL_SEL_PRIMARY).unwrap());
            // the recorder has handled the disown
            sync(b, &shell);
            let reply = rec.control(
                b,
                &format!(r#"{{"cmd":"read","kind":"primary","type":"{plain}"}}"#),
            );
            assert_eq!(
                data_of(&reply),
                None,
                "the given-up primary came back: {reply}"
            );
        })
        .unwrap();
    }

    /// With a session, the reconnect opens it again with reason `recover` and its id, and the window is restored
    /// under its name before its role-setup commit.
    #[test]
    fn session_recovered_by_name() {
        saman::entry(|b| {
            let _g = shared();
            let rec = Recorder::start(b, "mutter");
            let mut shell = open(b, &rec);
            shell.session_open(None, NHSHELL_SESSION_LAUNCH).unwrap();
            let ev = wait_event(&mut shell, Kind::Session);
            assert!(
                matches!(ev.event, ShellEvent::Session(s) if s.state == NHSHELL_SESSION_CREATED)
            );
            let id = shell.session_id().unwrap();
            let w = shell
                .window_new_named(
                    &WindowDesc {
                        w: 300,
                        h: 200,
                        title: "t".into(),
                        app_id: "nidhogg.test".into(),
                        flags: 0,
                    },
                    Some("initial"),
                )
                .unwrap();
            let c = configure_of(&mut shell, w);
            shell
                .ack_configure(w, c.serial, NHSHELL_ACK_CONTENT)
                .unwrap();
            draw(&mut shell, w, 300, 200);
            restart_and_reconnect(b, &rec, &mut shell);
            let ev = wait_event(&mut shell, Kind::Session);
            assert!(
                matches!(ev.event, ShellEvent::Session(s) if s.state == NHSHELL_SESSION_RESTORED)
            );
            assert_eq!(shell.session_id().unwrap(), id);
            let log = rec.control(b, r#"{"cmd":"session_log"}"#);
            // the reply's keys are sorted: an entry's fields before its "op" and its "reason" after it
            let get = log.find("\"op\":\"get_session\"").expect("get_session");
            let rest = &log[get..];
            assert!(
                rest[..rest.find('}').unwrap()].contains("\"reason\":\"recover\""),
                "{log}"
            );
            assert!(log[..get].contains(&format!("\"id\":\"{id}\"")), "{log}");
            let op = log.rfind("\"op\":\"restore\"").expect("restore");
            let entry = &log[log[..op].rfind('{').unwrap()..op];
            assert!(entry.contains("\"before_first_commit\":true"), "{log}");
            assert!(entry.contains("\"name\":\"initial\""), "{log}");
            assert!(
                op > get,
                "restored after the session was opened again: {log}"
            );
        })
        .unwrap();
    }

    /// At the loss our drag ends (`DRAG_DONE`, not ok) and the drop it was making on our own window leaves
    /// (`DND_LEAVE`), both before `RECONNECTING`; after the reconnect nothing of either is left.
    #[test]
    fn drag_done_and_leave_posted() {
        saman::entry(|b| {
            let _g = shared();
            let rec = Recorder::start(b, "mutter");
            let mut shell = open(b, &rec);
            let w = mapped_window(&mut shell, 200, 150);
            focus(b, &rec, &mut shell, w);
            rec.control_ok(b, r#"{"cmd":"pointer","pos":[5,5]}"#);
            wait_event(&mut shell, Kind::PointerEnter);
            rec.control_ok(b, r#"{"cmd":"button","button":272,"state":"press"}"#);
            wait_for(
                &mut shell,
                |e| matches!(e.event, ShellEvent::Button(p) if p.state == NHSHELL_BUTTON_PRESSED),
            );
            shell
                .drag_start(
                    w,
                    &[("text/plain;charset=utf-8", b"dragged")],
                    NHSHELL_DND_COPY,
                )
                .unwrap();
            rec.control_ok(b, r#"{"cmd":"pointer","pos":[30,30]}"#);
            let enter = wait_event(&mut shell, Kind::DndEnter);
            assert_eq!(enter.window, w);
            restart(b, &rec, r#"{"cmd":"restart","mode":"keep-socket"}"#);
            let evs = until_reconnecting(&mut shell);
            let at = |kind: Kind| evs.iter().position(|e| e.kind() == kind);
            let leave = at(Kind::DndLeave).expect("the drop leaves");
            let done = at(Kind::DragDone).expect("the drag ends");
            assert_eq!(evs[leave].window, w);
            assert!(matches!(evs[done].event, ShellEvent::DragDone(d) if d.ok == 0));
            assert!(leave < done && done < evs.len() - 1);
            reconnect_within(&mut shell, 3);
            assert!(!shell.selection_owned(NHSHELL_SEL_DND).unwrap());
            assert!(shell.selection_types(NHSHELL_SEL_DND).unwrap().is_empty());
            assert_eq!(shell.dnd_finish(true), Err(ShellError::State));
            assert!(!shell.dragging());
        })
        .unwrap();
    }

    /// The open descriptors as `FD -> TARGET` lines, sorted by number: what each one is (`socket:[inode]`, `pipe:[inode]`,
    /// `anon_inode:[eventfd]`, a file, `/memfd:NAME (deleted)`). The listing's own directory descriptor is among them.
    fn fd_lines(b: &saman::Blocking) -> Vec<String> {
        let mut lines: Vec<(u64, String)> = eitri::fs::read_dir(b, "/proc/self/fd")
            .unwrap()
            .flatten()
            .filter_map(|e| {
                let n: u64 = e.file_name().to_str()?.parse().ok()?;
                let to = eitri::fs::read_link(b, e.path())
                    .map(|p| p.display().to_string())
                    .unwrap_or_else(|x| format!("(gone: {x})"));
                Some((n, to))
            })
            .collect();
        lines.sort();
        lines
            .into_iter()
            .map(|(n, to)| format!("{n} -> {to}"))
            .collect()
    }

    /// The descriptors of LINES by kind, the numbers and inodes taken out (a new connection has new ones): what must be
    /// the same set at every cycle.
    fn fd_kinds(lines: &[String]) -> Vec<String> {
        let mut kinds: Vec<String> = lines
            .iter()
            .map(|l| {
                let to = l.split_once(" -> ").map_or("", |(_, t)| t);
                match to.split_once(":[") {
                    Some((kind, _)) => format!("{kind}:[]"),
                    None => to.to_string(),
                }
            })
            .collect();
        kinds.sort();
        kinds
    }

    fn tasks(b: &saman::Blocking) -> usize {
        live_threads(b)
    }

    /// VmRSS in KiB.
    fn rss_kib(b: &saman::Blocking) -> u64 {
        let status = eitri::read_string(
            b,
            std::path::Path::new(&format!("/proc/{}/status", std::process::id())),
            1 << 16,
        )
        .unwrap();
        let line = status.lines().find(|l| l.starts_with("VmRSS:")).unwrap();
        line.split_whitespace().nth(1).unwrap().parse().unwrap()
    }

    /// Twenty restarts with the socket kept: descriptors and threads equal cycle 5's, the resident set grows less than
    /// 2 MiB, and each reconnect made one connection.
    #[test]
    fn twenty_reconnects_free_everything() {
        saman::entry(|b| {
            let _g = SERIAL.write().unwrap_or_else(|e| e.into_inner());
            let rec = Recorder::start(b, "sway");
            let mut shell = open(b, &rec);
            // 470 KiB of drawn buffer, remade every cycle: a kept mapping or memfd would show
            mapped_window(&mut shell, 400, 300);
            let mut at5 = None;
            for cycle in 1..=20 {
                restart(b, &rec, r#"{"cmd":"restart","mode":"keep-socket"}"#);
                until_reconnecting(&mut shell);
                reconnect_within(&mut shell, 3);
                // the reader has handled every event of the new connection, then every event those made the recorder
                // send: the first roundtrip ends after the seat's capabilities, whose handling asks for the keyboard,
                // and the second after the keyboard's keymap, whose handling builds the compose table (it opens the
                // locale's Compose file and closes it again, on the reader thread: a descriptor that a sample after
                // one roundtrip met open, 21 against 20). Each ends in order after what the recorder sent before it
                sync(b, &shell);
                sync(b, &shell);
                if cycle == 5 {
                    at5 = Some((fd_lines(b), tasks(b), rss_kib(b)));
                }
                if let Some((lines5, _, _)) = &at5 {
                    let now = fd_lines(b);
                    assert_eq!(
                        fd_kinds(&now),
                        fd_kinds(lines5),
                        "descriptors at cycle {cycle}: now {now:#?}, at cycle 5 {lines5:#?}"
                    );
                }
            }
            let (_, task5, rss5) = at5.unwrap();
            let (task20, rss20) = (tasks(b), rss_kib(b));
            assert_eq!(task20, task5, "threads");
            assert!(
                rss20 < rss5 + 2048,
                "VmRSS grew {} KiB over 15 cycles",
                rss20.saturating_sub(rss5)
            );
            let c = rec.control(b, r#"{"cmd":"connections"}"#);
            assert_eq!(number(&c, "accepted"), Some(21), "{c}");
            assert_eq!(number(&c, "live"), Some(1), "{c}");
        })
        .unwrap();
    }
}
