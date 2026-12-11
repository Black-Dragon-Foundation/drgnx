//! T1 tests of touch and pinch against nh-recorder: touch points posted per touch frame, a cancel that ends every
//! point, the touch-down serial a popup grab may use, and the pinch's cumulative scale.  The harness is
//! `common/mod.rs`.

#![cfg(target_os = "linux")]

mod common;

use common::*;
use skel::api::*;
use skel::event::*;
use skel::wayland::WaylandShell;

/// (window, id, op, x, y) of a TOUCH record.
fn touch_of(e: &Record) -> (u64, i32, u32, f64, f64) {
    let ShellEvent::Touch(t) = e.event else {
        panic!("not a touch record: {e:?}");
    };
    (e.window, t.id, t.op, t.x, t.y)
}

fn touches(shell: &mut WaylandShell, ms: i64) -> Vec<(u64, i32, u32, f64, f64)> {
    collect(shell, ms)
        .iter()
        .filter(|e| e.kind() == Kind::Touch)
        .map(touch_of)
        .collect()
}

fn touch(b: &saman::Blocking, rec: &Recorder, op: &str, id: u32, at: (i32, i32), frame: bool) {
    let r = rec.control(
        b,
        &format!(
            r#"{{"cmd":"touch","op":"{op}","id":{id},"at":[{},{}],"frame":{frame}}}"#,
            at.0, at.1
        ),
    );
    assert!(r.contains("\"ok\":true"), "{r}");
}

#[allow(clippy::module_inception)]
mod touch {
    use super::*;

    /// Records wait for the touch frame: two downs without a frame post nothing; the motion's frame posts all three.
    #[test]
    fn points_posted_at_frame() {
        saman::entry(|b| {
            let rec = Recorder::start(b, "sway");
            let mut shell = rec.open(b);
            let top = mapped_window(&mut shell, 200, 100);
            collect(&mut shell, 50);
            touch(b, &rec, "down", 0, (5, 6), false);
            touch(b, &rec, "down", 1, (7, 8), false);
            let early = touches(&mut shell, 150);
            assert!(early.is_empty(), "nothing before the frame: {early:?}");
            touch(b, &rec, "motion", 0, (9, 10), true);
            let got = touches(&mut shell, 150);
            assert_eq!(
                got,
                [
                    (top, 0, NHSHELL_TOUCH_DOWN, 5.0, 6.0),
                    (top, 1, NHSHELL_TOUCH_DOWN, 7.0, 8.0),
                    (top, 0, NHSHELL_TOUCH_MOTION, 9.0, 10.0),
                ]
            );
            touch(b, &rec, "up", 0, (0, 0), true);
            let ev = wait_event(&mut shell, Kind::Touch);
            assert_eq!(
                touch_of(&ev),
                (top, 0, NHSHELL_TOUCH_UP, 9.0, 10.0),
                "up keeps the last position"
            );
        })
        .unwrap();
    }

    #[test]
    fn cancel_ends_every_point() {
        saman::entry(|b| {
            let rec = Recorder::start(b, "sway");
            let mut shell = rec.open(b);
            let top = mapped_window(&mut shell, 200, 100);
            touch(b, &rec, "down", 0, (5, 6), true);
            touch(b, &rec, "down", 1, (7, 8), true);
            wait_for(&mut shell, |e| {
                e.kind() == Kind::Touch && touch_of(e).1 == 1
            });
            // Smithay sends `cancel` only while a point has an event its frame has not closed yet: an unframed motion
            touch(b, &rec, "motion", 0, (5, 6), false);
            let r = rec.control(b, r#"{"cmd":"touch","op":"cancel"}"#);
            assert!(r.contains("\"ok\":true"), "{r}");
            let mut got = touches(&mut shell, 200);
            got.sort_by_key(|t| t.1);
            assert_eq!(
                got,
                [
                    (top, 0, NHSHELL_TOUCH_CANCEL, 5.0, 6.0),
                    (top, 1, NHSHELL_TOUCH_CANCEL, 7.0, 8.0),
                ]
            );
            // the points are gone: a new frame with nothing in it posts nothing
            touch(b, &rec, "motion", 0, (1, 1), true);
            let late = touches(&mut shell, 150);
            assert!(late.is_empty(), "{late:?}");
        })
        .unwrap();
    }

    /// A touch down is a press a popup grab may name.
    #[test]
    fn touch_serial_allows_a_grab() {
        saman::entry(|b| {
            let rec = Recorder::start(b, "sway");
            let mut shell = rec.open(b);
            let top = mapped_window(&mut shell, 200, 100);
            touch(b, &rec, "down", 0, (5, 6), true);
            wait_event(&mut shell, Kind::Touch);
            let p = shell
                .child_new(&ChildDesc {
                    kind: NHSHELL_KIND_POPUP,
                    parent: top,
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
                    flags: NHSHELL_WIN_GRAB,
                })
                .unwrap();
            rec.wait_window(b, &shell, p, |n| {
                n.contains("\"grab\":{\"serial_kind\":\"touch\"}")
            });
            assert!(shell.window_grabbed(p).unwrap());
        })
        .unwrap();
    }

    /// The pinch scale is cumulative since begin, as the protocol's is; END repeats the last one.  Positions and
    /// deltas are device pixels.
    #[test]
    fn pinch_scale_is_cumulative() {
        saman::entry(|b| {
            let rec = Recorder::start(b, "sway");
            let mut shell = rec.open(b);
            let top = mapped_window(&mut shell, 200, 100);
            rec.control_ok(b, &format!(r#"{{"cmd":"focus","surface":{top}}}"#));
            rec.control_ok(b, r#"{"cmd":"pointer","pos":[4,4]}"#);
            wait_for(&mut shell, |e| {
                e.kind() == Kind::PointerEnter || e.kind() == Kind::PointerMotion
            });
            for req in [
                r#"{"cmd":"pinch","op":"begin","fingers":2}"#,
                r#"{"cmd":"pinch","op":"update","dx":1,"dy":2,"scale":1.5,"rotation":10}"#,
                r#"{"cmd":"pinch","op":"update","dx":0,"dy":0,"scale":2.0,"rotation":0}"#,
                r#"{"cmd":"pinch","op":"end"}"#,
            ] {
                let r = rec.control(b, req);
                assert!(r.contains("\"ok\":true"), "{r}");
            }
            let mut got = Vec::new();
            while got.len() < 4 {
                let ev = wait_event(&mut shell, Kind::Pinch);
                assert_eq!(ev.window, top);
                let ShellEvent::Pinch(p) = ev.event else {
                    unreachable!()
                };
                assert_eq!((p.fingers, p.x, p.y), (2, 4.0, 4.0));
                got.push((p.phase, p.scale, p.dx, p.dy, p.rotation, p.cancelled));
            }
            assert_eq!(
                got,
                [
                    (NHSHELL_PINCH_BEGIN, 1.0, 0.0, 0.0, 0.0, 0),
                    (NHSHELL_PINCH_UPDATE, 1.5, 1.0, 2.0, 10.0, 0),
                    (NHSHELL_PINCH_UPDATE, 2.0, 0.0, 0.0, 0.0, 0),
                    (NHSHELL_PINCH_END, 2.0, 0.0, 0.0, 0.0, 0),
                ]
            );
        })
        .unwrap();
    }
}
