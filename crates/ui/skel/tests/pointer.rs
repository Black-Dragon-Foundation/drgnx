//! T1 tests of the pointer against nh-recorder: motion in device pixels, scroll frames, cursor shapes and press serials.
//! The harness is `common/mod.rs`.

use crate::common::*;
use skel::api::{NHSHELL_CURSOR_POINTER, NHSHELL_CURSOR_TEXT, ShellBackend, WindowDesc};
use skel::event::*;
use skel::wayland::WaylandShell;
use std::time::Duration;
use stund::Instant;

/// A shell on a fresh recorder with one window that has its first configure and the keyboard focus.
fn setup(b: &saman::Blocking, profile: &str) -> (Recorder, WaylandShell, u64) {
    let rec = Recorder::start(b, profile);
    let mut shell = rec.open(b);
    let id = shell
        .window_new(&WindowDesc {
            w: 200,
            h: 100,
            title: "t".into(),
            app_id: "nidhogg.test".into(),
            flags: 0,
        })
        .unwrap();
    wait_event(&mut shell, Kind::Configure);
    assert!(
        rec.control(b, r#"{"cmd":"focus","surface":"toplevel"}"#)
            .contains("\"ok\":true")
    );
    (rec, shell, id)
}

fn pointer_ev(ev: &Record) -> PointerEv {
    pointer_of(ev)
}

fn scroll_ev(ev: &Record) -> ScrollEv {
    match ev.event {
        ShellEvent::Scroll(s) => s,
        e => panic!("not a scroll record: {e:?}"),
    }
}

#[allow(clippy::module_inception)]
mod pointer {
    use super::*;

    #[test]
    fn motion_in_device_px() {
        saman::entry(|b| {
            let (rec, mut shell, id) = setup(b, "mutter");
            rec.control(b, r#"{"cmd":"scale","value120":180}"#);
            wait_for(
                &mut shell,
                |e| matches!(e.event, ShellEvent::Scale(s) if s.scale120 == 180),
            );
            rec.control(b, r#"{"cmd":"pointer","pos":[100,50]}"#);
            let enter = wait_event(&mut shell, Kind::PointerEnter);
            assert_eq!(enter.window, id);
            // the compositor reports the first position with the enter itself
            let e = pointer_ev(&enter);
            assert_eq!((e.x, e.y), (150.0, 75.0));
            rec.control(b, r#"{"cmd":"pointer","pos":[102,50]}"#);
            let m = pointer_ev(&wait_event(&mut shell, Kind::PointerMotion));
            assert_eq!((m.x, m.y), (153.0, 75.0));
        })
        .unwrap();
    }

    #[test]
    fn a_button_carries_the_pointers_place() {
        saman::entry(|b| {
            let (rec, mut shell, id) = setup(b, "mutter");
            rec.control(b, r#"{"cmd":"scale","value120":180}"#);
            wait_for(
                &mut shell,
                |e| matches!(e.event, ShellEvent::Scale(s) if s.scale120 == 180),
            );
            rec.control(b, r#"{"cmd":"pointer","pos":[100,50]}"#);
            wait_event(&mut shell, Kind::PointerEnter);
            for state in ["press", "release"] {
                rec.control(
                    b,
                    &format!(r#"{{"cmd":"button","button":272,"state":"{state}"}}"#),
                );
                let ev = wait_event(&mut shell, Kind::Button);
                assert_eq!(ev.window, id);
                let p = pointer_ev(&ev);
                assert_eq!((p.x, p.y), (150.0, 75.0), "{state}");
            }
        })
        .unwrap();
    }

    /// A compositor with no fractional scale says the integer buffer scale, and the unit is the same one.
    #[test]
    fn motion_in_device_px_at_an_integer_scale() {
        saman::entry(|b| {
            let (rec, mut shell, _) = setup(b, "no-fractional");
            rec.control(b, r#"{"cmd":"scale","value120":240}"#);
            wait_for(
                &mut shell,
                |e| matches!(e.event, ShellEvent::Scale(s) if s.scale120 == 240),
            );
            rec.control(b, r#"{"cmd":"pointer","pos":[100,50]}"#);
            let e = pointer_ev(&wait_event(&mut shell, Kind::PointerEnter));
            assert_eq!((e.x, e.y), (200.0, 100.0));
        })
        .unwrap();
    }

    #[test]
    fn value120_with_seat_8() {
        saman::entry(|b| {
            let (rec, mut shell, _) = setup(b, "mutter");
            rec.control(b, r#"{"cmd":"pointer","pos":[10,10]}"#);
            rec.control(b, r#"{"cmd":"axis","source":"wheel","v120":120}"#);
            let s = scroll_ev(&wait_event(&mut shell, Kind::Scroll));
            assert_eq!((s.v120x, s.v120y), (0, 120));
            assert_eq!(s.dy, 15.0);
            assert_eq!((s.source, s.stop), (NHSHELL_SCROLL_WHEEL, 0));
        })
        .unwrap();
    }

    #[test]
    fn stop_sets_flag() {
        saman::entry(|b| {
            let (rec, mut shell, _) = setup(b, "mutter");
            rec.control(b, r#"{"cmd":"pointer","pos":[10,10]}"#);
            rec.control(b, r#"{"cmd":"axis","source":"finger","stop":true}"#);
            let s = scroll_ev(&wait_event(&mut shell, Kind::Scroll));
            assert_eq!((s.source, s.stop), (NHSHELL_SCROLL_FINGER, 1));
        })
        .unwrap();
    }

    #[test]
    fn cursor_shape_after_enter() {
        saman::entry(|b| {
            let (rec, mut shell, id) = setup(b, "mutter");
            assert!(shell.caps().cursor_shape > 0);
            rec.control(b, r#"{"cmd":"pointer","pos":[10,10]}"#);
            wait_event(&mut shell, Kind::PointerEnter);
            shell.set_cursor(id, NHSHELL_CURSOR_TEXT).unwrap();
            let deadline = Instant::now() + Duration::from_secs(3);
            loop {
                let log = rec.control(b, r#"{"cmd":"input_log","since":1}"#);
                if log.contains(r#""req":"set_shape""#) && log.contains(r#""shape":"text""#) {
                    break;
                }
                assert!(Instant::now() < deadline, "no set_shape in {log}");
                stund::sleep_blocking(Duration::from_millis(10));
            }
        })
        .unwrap();
    }

    /// Proves: an enter gets the default shape from the shell itself, while its host does nothing.
    #[test]
    fn an_enter_sends_the_default_shape_with_no_call_of_the_host() {
        saman::entry(|b| {
            let (rec, shell, _) = setup(b, "mutter");
            rec.control(b, r#"{"cmd":"pointer","pos":[10,10]}"#);
            let got = rec.control(
                b,
                r#"{"cmd":"wait","for":"input","req":"set_shape","since":1,"timeout_ms":10000}"#,
            );
            assert!(got.contains(r#""shape":"default""#), "{got}");
            drop(shell);
        })
        .unwrap();
    }

    /// A shape the pointer already shows sends no request: redisplay sets the frame's shape again and again with no
    /// input (a mouse-face under a resting pointer), and each request costs the compositor a cursor update.
    #[test]
    fn an_unchanged_shape_sends_one_request() {
        saman::entry(|b| {
            let (rec, mut shell, id) = setup(b, "mutter");
            rec.control(b, r#"{"cmd":"pointer","pos":[10,10]}"#);
            wait_event(&mut shell, Kind::PointerEnter);
            for _ in 0..3 {
                shell.set_cursor(id, NHSHELL_CURSOR_TEXT).unwrap();
            }
            // a different shape after them: once it is in the log, so is every request before it
            shell.set_cursor(id, NHSHELL_CURSOR_POINTER).unwrap();
            let deadline = Instant::now() + Duration::from_secs(3);
            let log = loop {
                let log = rec.control(b, r#"{"cmd":"input_log","since":1}"#);
                if log.contains(r#""shape":"pointer""#) {
                    break log;
                }
                assert!(Instant::now() < deadline, "no pointer shape in {log}");
                stund::sleep_blocking(Duration::from_millis(10));
            };
            assert_eq!(log.matches(r#""shape":"text""#).count(), 1, "{log}");
        })
        .unwrap();
    }

    /// Move, resize and menus carry the serial of the latest press.
    #[test]
    fn move_resize_and_menu_carry_press_serial() {
        type Ask = fn(&mut WaylandShell, u64);
        let asks: [(&str, &str, Ask); 4] = [
            ("move", "", |s, id| s.move_window(id).unwrap()),
            ("move", "", |s, id| s.move_window(id).unwrap()),
            ("resize", r#""edges":"bottom_right""#, |s, id| {
                let edges = skel::api::NHSHELL_EDGE_BOTTOM | skel::api::NHSHELL_EDGE_RIGHT;
                s.resize(id, edges).unwrap();
            }),
            ("show_window_menu", r#""location":[7,8]"#, |s, id| {
                s.show_menu(id, 7, 8).unwrap();
            }),
        ];
        saman::entry(|b| {
            let (rec, mut shell, id) = setup(b, "mutter");
            rec.control(b, r#"{"cmd":"pointer","pos":[10,10]}"#);
            let mut seen = Vec::new();
            for (what, detail, ask) in asks {
                rec.control(b, r#"{"cmd":"button","button":272,"state":"press"}"#);
                wait_for(&mut shell, |e| {
                    e.kind() == Kind::Button && pointer_ev(e).state == NHSHELL_BUTTON_PRESSED
                });
                let press = shell.latest_press_serial();
                assert_ne!(press, 0);
                ask(&mut shell, id);
                let request = format!(r#""req":"xdg_toplevel.{what}""#);
                let deadline = Instant::now() + Duration::from_secs(3);
                loop {
                    let log = rec.control(b, r#"{"cmd":"input_log","since":1}"#);
                    if let Some(at) = log.rfind(&request)
                        && number(&log[at..], "serial") == Some(u64::from(press))
                    {
                        assert!(log.contains(detail), "{what} with no {detail}: {log}");
                        break;
                    }
                    assert!(Instant::now() < deadline, "no {what} with serial {press}");
                    stund::sleep_blocking(Duration::from_millis(10));
                }
                assert!(!seen.contains(&press), "each press has its own serial");
                seen.push(press);
                rec.control(b, r#"{"cmd":"button","button":272,"state":"release"}"#);
            }
        })
        .unwrap();
    }
}
