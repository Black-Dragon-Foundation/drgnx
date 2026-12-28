//! T1 tests of drag and drop against nh-recorder: drops onto our window from a foreign source (`dnd_offer`,
//! `dnd_motion`, `dnd_leave`, `dnd_drop`, checked through `dnd_log`), and drags out of it, with the recorder as the
//! foreign target (`drag_target`, `drag_drop`, `drag_cancel`, `drag_log`).  The harness is `common/mod.rs`.

use crate::common::*;
use rustix::process::Signal;
use skel::api::*;
use skel::event::*;
use skel::wayland::WaylandShell;
use std::time::Duration;
use stund::Instant;

const TEXT: &str = "text/plain;charset=utf-8";

/// The wait that only ends a hung run: the loops below wait for an event on the shell's wake fd (a record, the end of
/// the connection), and what they wait for is the compositor's, so how long it takes is the machine's. A passing run
/// never reaches it.
const HANG: Duration = Duration::from_secs(30);

/// A recorder, a shell, and a mapped 200x150 window with keyboard focus and the pointer over it.
fn setup(b: &saman::Blocking) -> (Recorder, WaylandShell, u64) {
    let rec = Recorder::start(b, "mutter");
    let mut shell = rec.open(b);
    let id = mapped_window(&mut shell, 200, 150);
    let r = rec.control_ok(b, &format!(r#"{{"cmd":"focus","surface":{id}}}"#));
    assert!(r.contains("\"ok\":true"), "{r}");
    rec.control_ok(b, r#"{"cmd":"pointer","pos":[5,5]}"#);
    wait_event(&mut shell, Kind::PointerEnter);
    (rec, shell, id)
}

fn dnd(ev: &Record) -> DndEv {
    match ev.event {
        ShellEvent::DndEnter(d)
        | ShellEvent::DndMotion(d)
        | ShellEvent::DndLeave(d)
        | ShellEvent::DndDrop(d)
        | ShellEvent::DragAction(d)
        | ShellEvent::DragDropped(d)
        | ShellEvent::DragDone(d) => d,
        e => panic!("not a drag-and-drop record: {e:?}"),
    }
}

/// A foreign source enters the window at (10, 12) with copy and move, offering `types` (MIME, text).
fn offer(
    b: &saman::Blocking,
    rec: &Recorder,
    shell: &mut WaylandShell,
    types: &[(&str, &str)],
    silent: bool,
) -> DndEv {
    let types: Vec<String> = types
        .iter()
        .map(|(m, t)| format!(r#""{m}":"{t}""#))
        .collect();
    let r = rec.control(b, &format!(
        r#"{{"cmd":"dnd_offer","types":{{{}}},"actions":["copy","move"],"preferred":"copy","silent":{silent},"surface":"toplevel","at":[10,12]}}"#,
        types.join(",")
    ));
    assert!(r.contains("\"ok\":true"), "{r}");
    dnd(&wait_event(shell, Kind::DndEnter))
}

fn plain_offer(b: &saman::Blocking, rec: &Recorder, shell: &mut WaylandShell) -> DndEv {
    offer(b, rec, shell, &[("text/plain", "dropped text")], false)
}

/// The recorder's reply to `req` once it contains every one of `want`, within 3 s (the shell's requests travel on
/// another socket than the control commands).
fn wait_reply(b: &saman::Blocking, rec: &Recorder, req: &str, want: &[&str]) -> String {
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let r = rec.control(b, req);
        if want.iter().all(|w| r.contains(w)) {
            return r;
        }
        assert!(Instant::now() < deadline, "{req}: want {want:?}, last {r}");
        stund::sleep_blocking(Duration::from_millis(10));
    }
}

fn wait_log(b: &saman::Blocking, rec: &Recorder, want: &[&str]) -> String {
    wait_reply(b, rec, r#"{"cmd":"dnd_log"}"#, want)
}

/// No record of `kind` within `ms`; the connection is still up.
fn none_of(shell: &mut WaylandShell, kind: Kind, ms: i64) {
    for ev in collect(shell, ms) {
        assert_ne!(ev.kind(), kind, "an unexpected record {kind:?}");
        assert_ne!(ev.kind(), Kind::Disconnected, "the connection ended");
    }
}

/// The recorder presses the left button over the window; the shell has read the press.
fn press(b: &saman::Blocking, rec: &Recorder, shell: &mut WaylandShell) {
    rec.control_ok(b, r#"{"cmd":"button","button":272,"state":"press"}"#);
    wait_for(
        shell,
        |e| matches!(e.event, ShellEvent::Button(p) if p.state == NHSHELL_BUTTON_PRESSED),
    );
}

fn release(b: &saman::Blocking, rec: &Recorder, shell: &mut WaylandShell) {
    rec.control_ok(b, r#"{"cmd":"button","button":272,"state":"release"}"#);
    wait_for(
        shell,
        |e| matches!(e.event, ShellEvent::Button(p) if p.state == NHSHELL_BUTTON_RELEASED),
    );
}

/// Press the button and drag `items` out of window `id`; the recorder has seen the drag start.
fn start_drag(
    b: &saman::Blocking,
    rec: &Recorder,
    shell: &mut WaylandShell,
    id: u64,
    items: &[(&str, &[u8])],
) {
    press(b, rec, shell);
    shell
        .drag_start(id, items, NHSHELL_DND_COPY | NHSHELL_DND_MOVE)
        .expect("drag_start with the button held");
    wait_reply(b, rec, r#"{"cmd":"drag_log"}"#, &["\"result\":\"started\""]);
}

/// Reads records until the pointer is at X, X, and none of them may be of a drag.
fn until_pointer_at(shell: &mut WaylandShell, x: f64) {
    let deadline = Instant::now() + HANG;
    loop {
        while let Some(ev) = shell.next_event().unwrap() {
            assert!(
                !matches!(
                    ev.kind(),
                    Kind::DndEnter | Kind::DndMotion | Kind::DndLeave | Kind::DragDone
                ),
                "{:?} after our cancel",
                ev.kind()
            );
            if let ShellEvent::PointerEnter(p) | ShellEvent::PointerMotion(p) = ev.event
                && p.x == x
            {
                return;
            }
        }
        assert!(Instant::now() < deadline, "no pointer at {x}");
        readable_within(shell.wake_fd(), 50);
    }
}

/// The records up to and including the first `DRAG_DONE`.
fn until_done(shell: &mut WaylandShell) -> Vec<Record> {
    let mut out = Vec::new();
    let deadline = Instant::now() + HANG;
    loop {
        while let Some(ev) = shell.next_event().unwrap() {
            out.push(ev);
            if ev.kind() == Kind::DragDone {
                return out;
            }
        }
        assert!(Instant::now() < deadline, "no DRAG_DONE");
        readable_within(shell.wake_fd(), 50);
    }
}

#[allow(clippy::module_inception)]
mod dnd {
    use super::*;

    // --- drops onto our window ----------------------------------------------------------------------------

    #[test]
    fn enter_motion_drop_reported_in_device_pixels() {
        saman::entry(|b| {
            let (rec, mut shell, id) = setup(b);
            rec.control(b, r#"{"cmd":"scale","value120":240}"#);
            wait_for(
                &mut shell,
                |e| matches!(e.event, ShellEvent::Scale(s) if s.scale120 == 240),
            );
            let enter = plain_offer(b, &rec, &mut shell);
            assert_eq!((enter.x, enter.y), (20.0, 24.0));
            assert_eq!(enter.source_actions, NHSHELL_DND_COPY | NHSHELL_DND_MOVE);
            assert_eq!((enter.action, enter.preferred), (0, NHSHELL_DND_COPY));
            assert_eq!(enter.own, 0);
            assert!(shell.dragging(), "a drag over us: popups take no grab");

            rec.control_ok(b, r#"{"cmd":"dnd_motion","at":[20,21]}"#);
            let ev = wait_event(&mut shell, Kind::DndMotion);
            assert_eq!(ev.window, id);
            let m = dnd(&ev);
            assert_eq!((m.x, m.y), (40.0, 42.0));
            assert_eq!(ev.time_ns, u64::from(m.time_ms) * 1_000_000);

            shell
                .dnd_status(
                    Some("text/plain"),
                    NHSHELL_DND_COPY | NHSHELL_DND_MOVE,
                    NHSHELL_DND_COPY,
                )
                .unwrap();
            wait_log(b, &rec, &["\"chosen\":\"copy\""]);
            rec.control_ok(b, r#"{"cmd":"dnd_drop"}"#);
            let ev = wait_event(&mut shell, Kind::DndDrop);
            assert_eq!(ev.window, id);
            let d = dnd(&ev);
            assert_eq!((d.x, d.y), (40.0, 42.0));
            assert_eq!(d.action, NHSHELL_DND_COPY);
            assert!(!shell.dragging());
            // the leave that follows a drop keeps the offer for the host's finish
            none_of(&mut shell, Kind::DndLeave, 200);
            let data = shell.selection_read(NHSHELL_SEL_DND, "text/plain", 1000);
            assert_eq!(data.as_deref(), Ok(&b"dropped text"[..]));
            shell.dnd_finish(true).unwrap();
            wait_log(b, &rec, &["\"finished\":true", "\"destroyed\":true"]);
            assert_eq!(shell.dnd_finish(true), Err(ShellError::State));
        })
        .unwrap();
    }

    #[test]
    fn offer_types_and_read() {
        saman::entry(|b| {
            let (rec, mut shell, _) = setup(b);
            assert!(shell.selection_types(NHSHELL_SEL_DND).unwrap().is_empty());
            offer(
                b,
                &rec,
                &mut shell,
                &[
                    ("text/plain", "dropped text"),
                    ("text/uri-list", "file:///tmp/a"),
                ],
                false,
            );
            let mut types = shell.selection_types(NHSHELL_SEL_DND).unwrap();
            types.sort();
            assert_eq!(types, ["text/plain", "text/uri-list"]);
            let data = shell.selection_read(NHSHELL_SEL_DND, "text/uri-list", 1000);
            assert_eq!(data.as_deref(), Ok(&b"file:///tmp/a"[..]));
            let data = shell.selection_read(NHSHELL_SEL_DND, "text/plain", 1000);
            assert_eq!(data.as_deref(), Ok(&b"dropped text"[..]));
            assert_eq!(
                shell.selection_read(NHSHELL_SEL_DND, "image/png", 1000),
                Err(ShellError::State)
            );
            assert!(!shell.selection_owned(NHSHELL_SEL_DND).unwrap());
            rec.control_ok(b, r#"{"cmd":"dnd_leave"}"#);
            wait_event(&mut shell, Kind::DndLeave);
            assert!(shell.selection_types(NHSHELL_SEL_DND).unwrap().is_empty());
            assert_eq!(
                shell.selection_read(NHSHELL_SEL_DND, "text/plain", 1000),
                Err(ShellError::State)
            );
            wait_log(b, &rec, &["\"destroyed\":true"]);
        })
        .unwrap();
    }

    #[test]
    fn silent_offer_read_times_out() {
        saman::entry(|b| {
            let (rec, mut shell, _) = setup(b);
            offer(b, &rec, &mut shell, &[("text/plain", "never sent")], true);
            let t0 = Instant::now();
            assert_eq!(
                shell.selection_read(NHSHELL_SEL_DND, "text/plain", 300),
                Err(ShellError::Timeout)
            );
            let took = t0.elapsed();
            assert!(
                took >= Duration::from_millis(300) && took < Duration::from_millis(1000),
                "{took:?}"
            );
            wait_log(b, &rec, &["\"received\":[\"text/plain\"]"]);
            // the shell goes on: the drag still moves, leaves, and the offer is gone
            rec.control_ok(b, r#"{"cmd":"dnd_motion","at":[30,30]}"#);
            wait_event(&mut shell, Kind::DndMotion);
            rec.control_ok(b, r#"{"cmd":"dnd_leave"}"#);
            wait_event(&mut shell, Kind::DndLeave);
            wait_log(b, &rec, &["\"destroyed\":true"]);
            // and the next drop works
            offer(b, &rec, &mut shell, &[("text/plain", "second")], false);
            let data = shell.selection_read(NHSHELL_SEL_DND, "text/plain", 1000);
            assert_eq!(data.as_deref(), Ok(&b"second"[..]));
        })
        .unwrap();
    }

    #[test]
    fn status_accepts_and_sets_actions() {
        saman::entry(|b| {
            let (rec, mut shell, _) = setup(b);
            plain_offer(b, &rec, &mut shell);
            // a preferred action outside the set, unknown bits
            assert_eq!(
                shell.dnd_status(Some("text/plain"), NHSHELL_DND_COPY, NHSHELL_DND_MOVE),
                Err(ShellError::Arg)
            );
            assert_eq!(
                shell.dnd_status(Some("text/plain"), 8, 0),
                Err(ShellError::Arg)
            );
            shell
                .dnd_status(
                    Some("text/plain"),
                    NHSHELL_DND_COPY | NHSHELL_DND_MOVE,
                    NHSHELL_DND_MOVE,
                )
                .unwrap();
            wait_log(
                b,
                &rec,
                &[
                    "\"accepted\":[\"text/plain\"]",
                    "\"actions\":[\"copy\",\"move\"]",
                    "\"preferred\":\"move\"",
                    "\"chosen\":\"move\"",
                ],
            );
            // the compositor's choice comes with the next record
            rec.control_ok(b, r#"{"cmd":"dnd_motion","at":[11,12]}"#);
            let m = dnd(&wait_event(&mut shell, Kind::DndMotion));
            assert_eq!(
                (m.action, m.preferred),
                (NHSHELL_DND_MOVE, NHSHELL_DND_MOVE)
            );
        })
        .unwrap();
    }

    #[test]
    fn finish_without_action_refused() {
        saman::entry(|b| {
            let (rec, mut shell, _) = setup(b);
            plain_offer(b, &rec, &mut shell);
            shell.dnd_status(Some("text/plain"), 0, 0).unwrap();
            wait_log(b, &rec, &["\"accepted\":[\"text/plain\"]"]);
            // `finish` here would be a protocol error: refused, and the offer still goes
            assert_eq!(shell.dnd_finish(true), Err(ShellError::State));
            wait_log(b, &rec, &["\"finished\":false", "\"destroyed\":true"]);
            none_of(&mut shell, Kind::Disconnected, 200);
            shell.dispatch_main().expect("the connection is up");
            assert_eq!(shell.last_error(), "");
            assert_eq!(shell.dnd_finish(false), Err(ShellError::State));
        })
        .unwrap();
    }

    #[test]
    fn reject_sends_null_accept() {
        saman::entry(|b| {
            let (rec, mut shell, _) = setup(b);
            plain_offer(b, &rec, &mut shell);
            shell.dnd_status(None, 0, 0).unwrap();
            wait_log(b, &rec, &["\"accepted\":[null]"]);
            // a refused drop is no drop: the drag only leaves
            rec.control_ok(b, r#"{"cmd":"dnd_drop"}"#);
            let ev = wait_for(&mut shell, |e| {
                e.kind() == Kind::DndDrop || e.kind() == Kind::DndLeave
            });
            assert_eq!(ev.kind(), Kind::DndLeave);
            wait_log(b, &rec, &["\"finished\":false", "\"destroyed\":true"]);
            assert!(!shell.dragging());
        })
        .unwrap();
    }

    // --- drags out of our window --------------------------------------------------------------------------

    #[test]
    fn drag_start_needs_a_held_button() {
        saman::entry(|b| {
            let (rec, mut shell, id) = setup(b);
            let items: &[(&str, &[u8])] = &[(TEXT, b"dragged text")];
            let both = NHSHELL_DND_COPY | NHSHELL_DND_MOVE;
            assert_eq!(
                shell.drag_start(id, items, both),
                Err(ShellError::State),
                "no press"
            );
            press(b, &rec, &mut shell);
            release(b, &rec, &mut shell);
            assert_eq!(
                shell.drag_start(id, items, both),
                Err(ShellError::State),
                "the press was released"
            );
            press(b, &rec, &mut shell);
            assert_eq!(shell.drag_start(id, &[], both), Err(ShellError::Arg));
            assert_eq!(shell.drag_start(id, items, 0), Err(ShellError::Arg));
            assert_eq!(
                shell.drag_start(id + 1000, items, both),
                Err(ShellError::State)
            );
            shell.drag_start(id, items, both).unwrap();
            assert!(shell.dragging());
            assert!(shell.selection_owned(NHSHELL_SEL_DND).unwrap());
            let log = wait_reply(
                b,
                &rec,
                r#"{"cmd":"drag_log"}"#,
                &["\"result\":\"started\""],
            );
            for want in [
                "\"serial_kind\":\"button\"".to_string(),
                format!("\"origin\":{id}"),
                "\"icon\":null".to_string(),
                format!("\"mimes\":[\"{TEXT}\"]"),
                "\"actions\":[\"copy\",\"move\"]".to_string(),
            ] {
                assert!(log.contains(&want), "{want} in {log}");
            }
        })
        .unwrap();
    }

    #[test]
    fn drag_data_written_by_the_reader() {
        saman::entry(|b| {
            let (rec, mut shell, id) = setup(b);
            start_drag(b, &rec, &mut shell, id, &[(TEXT, b"dragged text")]);
            let r = rec.control_ok(
                b,
                &format!(r#"{{"cmd":"drag_target","accept":"{TEXT}","action":"copy"}}"#),
            );
            assert!(r.contains("\"ok\":true"), "{r}");
            // this thread waits in the control call and does not touch the shell: the reader writes the bytes
            let r = rec.control(b, r#"{"cmd":"drag_drop","finish":true}"#);
            assert!(r.contains("\"data\":\"dragged text\""), "{r}");
            assert!(r.contains("\"result\":\"finished\""), "{r}");
            let log = wait_reply(
                b,
                &rec,
                r#"{"cmd":"drag_log"}"#,
                &["\"result\":\"finished\""],
            );
            assert!(log.contains(&format!("\"sends\":[\"{TEXT}\"]")), "{log}");
        })
        .unwrap();
    }

    #[test]
    fn drag_done_ok_on_finish() {
        saman::entry(|b| {
            let (rec, mut shell, id) = setup(b);
            start_drag(b, &rec, &mut shell, id, &[(TEXT, b"dragged text")]);
            rec.control_ok(
                b,
                &format!(r#"{{"cmd":"drag_target","accept":"{TEXT}","action":"copy"}}"#),
            );
            let r = rec.control(b, r#"{"cmd":"drag_drop","finish":true}"#);
            assert!(r.contains("\"result\":\"finished\""), "{r}");
            let evs = until_done(&mut shell);
            let at = |kind: Kind| {
                evs.iter()
                    .position(|e| e.kind() == kind)
                    .unwrap_or_else(|| panic!("no record {kind:?}"))
            };
            assert!(at(Kind::DragAction) < at(Kind::DragDropped));
            assert!(at(Kind::DragDropped) < at(Kind::DragDone));
            assert_eq!(dnd(&evs[at(Kind::DragAction)]).action, NHSHELL_DND_COPY);
            let done = evs.last().unwrap();
            assert_eq!(done.window, id);
            assert_eq!((dnd(done).ok, dnd(done).action), (1, NHSHELL_DND_COPY));
            assert!(!shell.dragging());
            assert!(!shell.selection_owned(NHSHELL_SEL_DND).unwrap());
            // the recorder ends its grab 150 ms later, when a source still alive would hear `cancelled`
            none_of(&mut shell, Kind::DragDone, 400);
        })
        .unwrap();
    }

    #[test]
    fn drag_done_cancelled() {
        saman::entry(|b| {
            let (rec, mut shell, id) = setup(b);
            start_drag(b, &rec, &mut shell, id, &[(TEXT, b"dragged text")]);
            rec.control_ok(b, r#"{"cmd":"drag_cancel"}"#);
            let done = *until_done(&mut shell).last().unwrap();
            assert_eq!((dnd(&done).ok, dnd(&done).action), (0, 0));
            assert!(!shell.dragging());
            none_of(&mut shell, Kind::DragDone, 300);
            // our own cancel: the source goes and nothing follows (the pointer comes back over the window first: the
            // drag's grab had taken it)
            rec.control_ok(b, r#"{"cmd":"pointer","pos":[6,6]}"#);
            press(b, &rec, &mut shell);
            shell
                .drag_start(id, &[(TEXT, b"again")], NHSHELL_DND_COPY)
                .unwrap();
            shell.drag_cancel().unwrap();
            assert!(!shell.dragging());
            none_of(&mut shell, Kind::DragDone, 300);
            shell.drag_cancel().unwrap();
        })
        .unwrap();
    }

    /// Our cancel of our own drag, after the compositor said that drag entered our window: the drag over us ends with
    /// it (a leave for the host, `dragging` off at once), and the compositor's later leave changes nothing. (The order
    /// is forced: the enter is read before the cancel, as on a loaded machine.)
    #[test]
    fn our_cancel_ends_our_own_drag_over_us() {
        saman::entry(|b| {
            let (rec, mut shell, id) = setup(b);
            press(b, &rec, &mut shell);
            shell
                .drag_start(id, &[(TEXT, b"own")], NHSHELL_DND_COPY)
                .unwrap();
            let enter = dnd(&wait_event(&mut shell, Kind::DndEnter));
            assert_eq!(enter.own, 1, "our own drag over our window");
            assert!(shell.dragging());
            shell.drag_cancel().unwrap();
            assert!(!shell.dragging(), "our cancel ends our drag over us");
            let leave = dnd(&wait_event(&mut shell, Kind::DndLeave));
            assert_eq!(leave.own, 1);
            // the compositor's own leave, when it comes, is no second leave and no DRAG_DONE
            for ev in collect(&mut shell, 300) {
                assert_ne!(ev.kind(), Kind::DndLeave, "a second leave");
                assert_ne!(ev.kind(), Kind::DragDone, "a DRAG_DONE after our cancel");
            }
            assert!(!shell.dragging());
        })
        .unwrap();
    }

    /// Our cancel before the compositor's enter of our own drag is read: the drag is over, so the host hears nothing of
    /// that enter, and once the cancel is answered another program's drag is a drag again. The order is forced: the
    /// compositor is stopped while we start the drag and cancel it.
    #[test]
    fn a_late_enter_of_our_cancelled_drag_is_no_drag() {
        saman::entry(|b| {
            let (rec, mut shell, id) = setup(b);
            press(b, &rec, &mut shell);
            rec.signal(Signal::STOP);
            shell
                .drag_start(id, &[(TEXT, b"own")], NHSHELL_DND_COPY)
                .unwrap();
            shell.drag_cancel().unwrap();
            assert!(!shell.dragging());
            rec.signal(Signal::CONT);
            // the recorder has read the drag and its cancel, and it sends the enter of that drag as it reads them
            wait_reply(
                b,
                &rec,
                r#"{"cmd":"drag_log"}"#,
                &["\"result\":\"cancelled\""],
            );
            // the button comes up, which ends the drag's grab: the pointer is the window's again
            rec.control_ok(b, r#"{"cmd":"button","button":272,"state":"release"}"#);
            // two places of the pointer: what the recorder sent before them has been read, and the shell has sent the
            // second sync of its cancel before the second one is read
            for pos in [6, 7] {
                rec.control_ok(b, &format!(r#"{{"cmd":"pointer","pos":[{pos},{pos}]}}"#));
                until_pointer_at(&mut shell, f64::from(pos));
            }
            rec.control_ok(b, r#"{"cmd":"drag_log"}"#);
            assert!(!shell.dragging());
            let foreign = plain_offer(b, &rec, &mut shell);
            assert_eq!(foreign.own, 0, "another program's drag");
        })
        .unwrap();
    }

    #[test]
    fn own_offer_read_without_round_trip() {
        saman::entry(|b| {
            let (rec, mut shell, id) = setup(b);
            let items: &[(&str, &[u8])] = &[(TEXT, b"own bytes"), ("text/uri-list", b"file:///x")];
            start_drag(b, &rec, &mut shell, id, items);
            // the drag moves over our own window
            rec.control_ok(b, r#"{"cmd":"pointer","pos":[30,30]}"#);
            let ev = wait_event(&mut shell, Kind::DndEnter);
            assert_eq!(ev.window, id);
            assert_eq!(dnd(&ev).own, 1);
            let mut types = shell.selection_types(NHSHELL_SEL_DND).unwrap();
            types.sort();
            assert_eq!(types, ["text/plain;charset=utf-8", "text/uri-list"]);
            // a zero timeout: any read through a pipe would time out
            let data = shell.selection_read(NHSHELL_SEL_DND, TEXT, 0);
            assert_eq!(data.as_deref(), Ok(&b"own bytes"[..]));
            // a drop on ourselves: status, drop, finish, done
            shell
                .dnd_status(Some(TEXT), NHSHELL_DND_COPY, NHSHELL_DND_COPY)
                .unwrap();
            // the compositor's answer to the status reaches our source
            wait_for(&mut shell, |e| e.kind() == Kind::DragAction);
            rec.control_ok(b, r#"{"cmd":"button","button":272,"state":"release"}"#);
            let drop = wait_event(&mut shell, Kind::DndDrop);
            assert_eq!((dnd(&drop).own, dnd(&drop).action), (1, NHSHELL_DND_COPY));
            shell.dnd_finish(true).unwrap();
            let done = *until_done(&mut shell).last().unwrap();
            assert_eq!(dnd(&done).ok, 1);
            // the drag's bytes stay readable after it ended
            let data = shell.selection_read(NHSHELL_SEL_DND, "text/uri-list", 0);
            assert_eq!(data.as_deref(), Ok(&b"file:///x"[..]));
        })
        .unwrap();
    }

    #[test]
    fn disconnect_during_drag_reports_done_first() {
        saman::entry(|b| {
            let (rec, mut shell, id) = setup(b);
            start_drag(b, &rec, &mut shell, id, &[(TEXT, b"dragged text")]);
            assert!(rec.control(b, r#"{"cmd":"quit"}"#).contains("\"ok\":true"));
            let mut kinds = Vec::new();
            let mut done = None;
            // the events up to the end of the connection: the loop waits on the wake fd, `HANG` only ends a hung run
            let deadline = Instant::now() + HANG;
            loop {
                match shell.next_event() {
                    Ok(Some(ev)) => {
                        if ev.kind() == Kind::DragDone {
                            done = Some(dnd(&ev));
                        }
                        kinds.push(ev.kind());
                    }
                    Ok(None) => {
                        assert!(Instant::now() < deadline, "no DISCONNECTED: {kinds:?}");
                        readable_within(shell.wake_fd(), 50);
                    }
                    Err(e) => {
                        assert_eq!(e, ShellError::Disconnected);
                        break;
                    }
                }
            }
            let n = kinds.len();
            assert!(n >= 2, "{kinds:?}");
            assert_eq!(
                &kinds[n - 2..],
                [Kind::DragDone, Kind::Disconnected],
                "{kinds:?}"
            );
            assert_eq!(kinds.iter().filter(|&&k| k == Kind::DragDone).count(), 1);
            assert_eq!(done.map(|d| d.ok), Some(0));
            assert!(!shell.dragging());
            assert_eq!(shell.drag_cancel(), Err(ShellError::Disconnected));
        })
        .unwrap();
    }
}
