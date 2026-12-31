//! The pointer on a screen with an output scale, with a zoom, in two windows and on a window that changes screen
//! (docs/develop/ui.md, "The window, its frames and the pointer"). The shell gives the pointer's place in device px, so
//! each test puts the pointer at a point of the documents times the window's effective scale.
//! test-pattern: real socket (the stub hub of `erindi::stub`); the files are real ones in a temp folder, the pointer
//! comes in as records through `App::step`, and what the user sees is read from the app's window.

use drgnx::chrome::Mode;
use drgnx::frame::App;
use skel::event::{
    NHSHELL_BUTTON_PRESSED, NHSHELL_SCROLL_FINGER, OutputEv, PointerEv, Record, ScaleEv, ScrollEv,
    ShellEvent,
};

use crate::chrome::{self, W};
use crate::common;
use crate::cursor::{copy, end_of, start_of};
use crate::explorer::pool;
use crate::thumb::{button, file_of, motion, numbered_lines, press_at, views};

/// The output scales (times 120) and the steps of the window's zoom (10 % each).
const CASES: [(u32, u32); 7] = [
    (120, 0),
    (150, 0),
    (180, 0),
    (240, 0),
    (120, 3),
    (150, 3),
    (240, 3),
];

/// The cases for the chrome, whose docks fold in a window that the zoom makes too small.
const CHROME_CASES: [(u32, u32); 5] = [(120, 0), (150, 0), (180, 0), (240, 0), (240, 1)];

/// Window ID takes the output scale SCALE120 from the compositor, is zoomed by STEPS and draws.
fn scaled(app: &mut App, b: &saman::Blocking, id: u64, (scale120, steps): (u32, u32)) {
    on_a_display(app, id);
    app.step(Record::new(ShellEvent::Scale(ScaleEv { scale120 }), id, 0))
        .expect("the scale");
    app.command(b, id, "zoom.window-reset").expect("the zoom");
    for _ in 0..steps {
        app.command(b, id, "zoom.window-in").expect("the zoom");
    }
    common::draw(app, b, id);
}

/// Window ID is on a display, so that it has a zoom of its own (a window's zoom is kept for its display). As on Wayland,
/// the display's record says an integer scale.
pub(crate) fn on_a_display(app: &mut App, id: u64) {
    let display = OutputEv {
        id: 1,
        w: 1920,
        h: 1080,
        scale120: 240,
        ..OutputEv::default()
    };
    for (window, ev) in [
        (0, ShellEvent::OutputAdd(display)),
        (id, ShellEvent::EnterOutput(display)),
    ] {
        app.step(Record::new(ev, window, 0)).expect("the display");
    }
}

/// The point P of window ID's documents as the shell says it: device px.
fn device(app: &App, id: u64, p: (f32, f32)) -> (f32, f32) {
    let k = app.displays().scale(id).expect("a window").effective();
    (p.0 * k, p.1 * k)
}

/// Runs TEST on an editor with one file of TEXT for each case.
fn each_case(text: &str, test: impl Fn(&saman::Blocking, &mut App, (u32, u32))) {
    saman::entry(|b| {
        for case in CASES {
            let rt = pool();
            let dir = tempfile::tempdir().unwrap();
            let (stub, mut app, file) = file_of(b, &rt, dir.path(), text);
            scaled(&mut app, b, 1, case);
            test(b, &mut app, case);
            drop((stub, app, rt, file));
        }
    })
    .unwrap();
}

/// The number of the line at the top of window ID's first view.
fn top(app: &mut App, id: u64) -> usize {
    let row = app.window_rows(id)[0].clone();
    row.strip_prefix("line ")
        .and_then(|n| n.parse().ok())
        .unwrap_or_else(|| panic!("not a numbered row: {row}"))
}

/// A point near the lower right corner of window ID's first view, in the documents' px.
fn corner(app: &mut App, id: u64) -> (f32, f32) {
    let view = app
        .window_boxes(id)
        .into_iter()
        .filter(|x| x.kind == "view")
        .map(|x| x.rect)
        .min_by(|a, b| a.x.0.total_cmp(&b.x.0))
        .expect("a view");
    (view.x.0 + view.w.0 - 30.0, view.y.0 + view.h.0 - 30.0)
}

/// The pointer comes to the point P of window ID's documents and the wheel turns by one notch; then a frame.
fn notch(app: &mut App, b: &saman::Blocking, id: u64, p: (f32, f32)) {
    motion(app, id, device(app, id, p));
    scroll(
        app,
        b,
        id,
        ScrollEv {
            v120y: 120,
            ..ScrollEv::default()
        },
    );
}

fn scroll(app: &mut App, b: &saman::Blocking, id: u64, ev: ScrollEv) {
    feed(app, id, ev);
    common::draw(app, b, id);
}

/// The record EV comes to window ID; no frame.
fn feed(app: &mut App, id: u64, ev: ScrollEv) {
    app.step(Record::new(ShellEvent::Scroll(ev), id, 0))
        .expect("the scroll");
}

/// The height of a row of code in the window's logical px for CASE: a row is a whole number of device px (21 logical px
/// of the setting), so a way of the fingers passes more or fewer rows by the scale.
fn row_lp((scale120, steps): (u32, u32)) -> f64 {
    let eff = f64::from(scale120) / 120.0 * (1.0 + 0.1 * f64::from(steps));
    (21.0 * eff).round() / eff
}

/// The lines that one notch moves, by the setting.
fn notch_lines(app: &App) -> usize {
    let lines: i64 = app.settings().get("ui.scroll.wheel-lines").unwrap();
    usize::try_from(lines).unwrap()
}

/// The factor of a touchpad's movement, by the setting.
fn touchpad_speed(app: &App) -> f64 {
    app.settings().get("ui.scroll.touchpad-speed").unwrap()
}

fn set(app: &App, b: &saman::Blocking, key: &str, value: serde_json::Value) {
    app.settings()
        .set_override(b, key, value, None, "test")
        .unwrap();
}

/// The left button goes down or up at AT (device px) in window 1 at the time TIME_NS.
fn timed(app: &mut App, at: (f32, f32), pressed: bool, time_ns: u64) {
    let ev = PointerEv {
        x: f64::from(at.0),
        y: f64::from(at.1),
        button: 0x110,
        state: if pressed { NHSHELL_BUTTON_PRESSED } else { 0 },
    };
    app.step(Record::new(ShellEvent::Button(ev), 1, time_ns))
        .expect("the button");
}

#[test]
fn a_click_puts_the_cursor_on_the_line_that_is_under_the_pointer() {
    each_case(&numbered_lines(200), |b, app, case| {
        let view = views(app)[0];
        let p = device(app, 1, start_of(view, 12));
        press_at(app, 1, p);
        button(app, 1, p, false);
        common::draw(app, b, 1);
        let text = app.window_text(1);
        assert!(text.contains("Ln 13, Col 1"), "{case:?}: {text}");
    });
}

#[test]
fn the_wheel_moves_the_pane_that_is_under_the_pointer() {
    each_case(&numbered_lines(2000), |b, app, case| {
        let file = app.window_rows(1);
        assert_eq!(file[0], "line 0", "{case:?}");
        let p = corner(app, 1);
        notch(app, b, 1, p);
        assert_eq!(top(app, 1), notch_lines(app), "{case:?}");
    });
}

#[test]
fn the_wheel_moves_one_of_two_panes() {
    saman::entry(|b| {
        for case in CASES {
            let rt = pool();
            let dir = tempfile::tempdir().unwrap();
            let (stub, mut app, file) = file_of(b, &rt, dir.path(), &numbered_lines(2000));
            app.split_file_tab(1, &file).unwrap();
            common::draw(&mut app, b, 1);
            scaled(&mut app, b, 1, case);
            let p = corner(&mut app, 1);
            notch(&mut app, b, 1, p);
            let rows = app.window_rows(1);
            let still = rows.iter().filter(|r| *r == "line 0").count();
            let lines = notch_lines(&app);
            assert_eq!((top(&mut app, 1), still), (lines, 1), "{case:?}: {rows:?}");
            drop((stub, app, rt));
        }
    })
    .unwrap();
}

#[test]
fn a_touchpad_scroll_moves_the_text_by_the_way_of_the_fingers() {
    each_case(&numbered_lines(2000), |b, app, case| {
        let p = corner(app, 1);
        motion(app, 1, device(app, 1, p));
        // the delta is in the window's logical px, which the zoom does not change
        let zoom = 1.0 + 0.1 * f64::from(case.1);
        scroll(
            app,
            b,
            1,
            ScrollEv {
                dy: 21.0 * 5.5 * zoom,
                source: NHSHELL_SCROLL_FINGER,
                ..ScrollEv::default()
            },
        );
        // 1.0 of the setting is what other programs do: two and a half times the way of the fingers
        let by = (21.0 * 5.5 * 2.5 * touchpad_speed(app) / row_lp(case)) as usize;
        assert_eq!(top(app, 1), by, "{case:?}");
    });
}

#[test]
fn wheel_lines_sets_the_way_of_a_notch_in_each_window() {
    saman::entry(|b| {
        let rt = pool();
        let dir = tempfile::tempdir().unwrap();
        let (stub, mut app, file) = file_of(b, &rt, dir.path(), &numbered_lines(2000));
        app.add_window(2, (900, 600), 120);
        common::configure(&mut app, 2, (900, 600));
        app.pin_file_tab(2, &file).unwrap();
        common::draw(&mut app, b, 2);
        set(&app, b, "ui.scroll.wheel-lines", serde_json::json!(7));
        for id in [1, 2] {
            let p = corner(&mut app, id);
            notch(&mut app, b, id, p);
        }
        assert_eq!((top(&mut app, 1), top(&mut app, 2)), (7, 7));
        // with no restart and no new frame
        set(&app, b, "ui.scroll.wheel-lines", serde_json::json!(2));
        let p = corner(&mut app, 1);
        notch(&mut app, b, 1, p);
        assert_eq!(top(&mut app, 1), 9);
        drop((stub, app, rt));
    })
    .unwrap();
}

#[test]
fn the_touchpad_speed_moves_a_file_by_the_factor() {
    each_case(&numbered_lines(2000), |b, app, case| {
        set(app, b, "ui.scroll.touchpad-speed", serde_json::json!(3.0));
        let p = corner(app, 1);
        motion(app, 1, device(app, 1, p));
        let zoom = 1.0 + 0.1 * f64::from(case.1);
        let ev = ScrollEv {
            dy: 21.0 * 5.5 * zoom,
            source: NHSHELL_SCROLL_FINGER,
            ..ScrollEv::default()
        };
        scroll(app, b, 1, ev);
        // 5.5 lines of 21 px of the fingers, times 3 of the setting and 2.5
        let by = (21.0 * 5.5 * 3.0 * 2.5 / row_lp(case)) as usize;
        assert_eq!(top(app, 1), by, "{case:?}");
    });
}

// Proves: no record of the wheel or of a touchpad is lost or counted as one when many come between two frames.
#[test]
fn all_records_between_two_frames_move_the_text() {
    each_case(&numbered_lines(2000), |b, app, case| {
        let p = corner(app, 1);
        motion(app, 1, device(app, 1, p));
        let lines = notch_lines(app);
        let notches = |v120y| ScrollEv {
            v120y,
            ..ScrollEv::default()
        };
        for _ in 0..10 {
            feed(app, 1, notches(120));
        }
        common::draw(app, b, 1);
        assert_eq!(top(app, 1), 10 * lines, "ten notches, {case:?}");
        // a wheel with fine steps: sixteen of an eighth of a notch
        for _ in 0..16 {
            feed(app, 1, notches(15));
        }
        common::draw(app, b, 1);
        assert_eq!(top(app, 1), 12 * lines, "fine steps, {case:?}");
        // 31 records of a third of a line each, by the fingers
        let zoom = 1.0 + 0.1 * f64::from(case.1);
        let finger = ScrollEv {
            dy: 7.0 * zoom,
            source: NHSHELL_SCROLL_FINGER,
            ..ScrollEv::default()
        };
        let way = 31.0 * 7.0 * 2.5 * touchpad_speed(app) / row_lp(case);
        for _ in 0..31 {
            feed(app, 1, finger);
        }
        common::draw(app, b, 1);
        assert_eq!(top(app, 1), 12 * lines + way as usize, "fingers, {case:?}");
    });
}

#[test]
fn a_thumb_drag_moves_the_text() {
    each_case(&numbered_lines(2000), |b, app, case| {
        let view = views(app)[0];
        let on_bar = |down: f32| (view.x.0 + view.w.0 - 6.0, view.y.0 + down);
        press_at(app, 1, device(app, 1, on_bar(10.0)));
        motion(app, 1, device(app, 1, on_bar(view.h.0 / 2.0)));
        common::draw(app, b, 1);
        let line = top(app, 1);
        assert!((600..1400).contains(&line), "{case:?}: line {line}");
    });
}

#[test]
fn a_selection_ends_where_the_button_comes_up() {
    let text = "alpha beta\nsecond line here\nthird\n\nlast";
    each_case(text, |b, app, case| {
        let view = views(app)[0];
        // past the 2 px that the divider beside the view reaches over its edge
        let (x, y) = start_of(view, 0);
        press_at(app, 1, device(app, 1, (x + 2.0, y)));
        let to = device(app, 1, end_of(view, 2));
        motion(app, 1, to);
        button(app, 1, to, false);
        common::draw(app, b, 1);
        assert_eq!(
            copy(app, b),
            vec!["alpha beta\nsecond line here\nthird".to_owned()],
            "{case:?}"
        );
    });
}

#[test]
fn two_presses_a_few_window_px_apart_select_a_word() {
    let word = "x".repeat(300);
    let text = format!("{word} tail\n");
    each_case(&text, |b, app, case| {
        let view = views(app)[0];
        let p = device(app, 1, (view.x.0 + view.w.0 * 0.6, view.y.0 + 10.0));
        // 3 px of the window, which the zoom does not change
        let near = (p.0 + 3.0 * case.0 as f32 / 120.0, p.1);
        motion(app, 1, p);
        timed(app, p, true, 1_000_000_000);
        timed(app, p, false, 1_000_000_000);
        motion(app, 1, near);
        timed(app, near, true, 1_100_000_000);
        timed(app, near, false, 1_100_000_000);
        common::draw(app, b, 1);
        assert_eq!(copy(app, b), vec![word.clone()], "{case:?}");
    });
}

#[test]
fn a_tab_is_dragged_to_the_group_under_the_pointer() {
    saman::entry(|b| {
        for case in CHROME_CASES {
            let (mut app, _dir) = chrome::two_groups(b);
            scaled(&mut app, b, W, case);
            let c = app.cards(W);
            let (a, o) = (c[1], c[2]);
            let from = device(&app, W, (a.x.0 + 40.0, a.y.0 + 19.0));
            let over = device(&app, W, (o.x.0 + o.w.0 / 2.0, o.y.0 + o.h.0 / 2.0));
            press_at(&mut app, W, from);
            motion(&mut app, W, (from.0 + 30.0, from.1 + 30.0));
            motion(&mut app, W, over);
            button(&mut app, W, over, false);
            common::turn_only(&mut app, b);
            assert_eq!(app.group_ids(W).len(), 1, "{case:?}: the drop");
        }
    })
    .unwrap();
}

#[test]
fn a_divider_follows_the_pointer() {
    saman::entry(|b| {
        for case in CHROME_CASES {
            let (mut app, _dir) = chrome::two_groups(b);
            scaled(&mut app, b, W, case);
            let left = app.cards(W)[0];
            let y = left.y.0 + left.h.0 / 2.0;
            let x = left.x.0 + left.w.0 + 3.0;
            let from = device(&app, W, (x, y));
            press_at(&mut app, W, from);
            let to = device(&app, W, (x + 60.0, y));
            motion(&mut app, W, to);
            button(&mut app, W, to, false);
            common::draw(&mut app, b, W);
            let now = app.cards(W)[0];
            // the card's edge comes to the pointer, which was 3 px past it at the press
            assert!(
                (now.w.0 - left.w.0 - 63.0).abs() <= 2.0,
                "{case:?}: {} then {}",
                left.w.0,
                now.w.0
            );
        }
    })
    .unwrap();
}

#[test]
fn the_hover_is_on_the_block_under_the_pointer() {
    saman::entry(|b| {
        for (scale120, steps) in CHROME_CASES {
            let dir = tempfile::tempdir().unwrap();
            let mut app = chrome::shown(b, (1440, 900));
            app.start_chrome(b, Mode::Overrides(dir.path().join("chrome")))
                .unwrap();
            common::draw(&mut app, b, W);
            scaled(&mut app, b, W, (120, steps));
            // the blocks of the chrome, found at the output scale 1, where device px are the window's
            let found: Vec<_> = (0..30)
                .flat_map(|y| (0..36).map(move |x| (x as f32 * 40.0 + 3.0, y as f32 * 30.0 + 7.0)))
                .filter_map(|p| {
                    let at = device(&app, W, p);
                    motion(&mut app, W, at);
                    app.hover_link().cloned().map(|s| (p, s))
                })
                .collect();
            assert!(found.len() > 3, "blocks of the chrome: {found:?}");
            motion(&mut app, W, (-50.0, -50.0));
            scaled(&mut app, b, W, (scale120, steps));
            for (p, site) in &found {
                let at = device(&app, W, *p);
                motion(&mut app, W, at);
                assert_eq!(app.hover_link(), Some(site), "scale {scale120}, at {p:?}");
            }
        }
    })
    .unwrap();
}

#[test]
fn two_windows_of_two_scales_each_take_their_own_pointer() {
    saman::entry(|b| {
        let rt = pool();
        let dir = tempfile::tempdir().unwrap();
        let (stub, mut app, file) = file_of(b, &rt, dir.path(), &numbered_lines(2000));
        app.add_window(2, (900, 600), 240);
        common::configure(&mut app, 2, (900, 600));
        app.pin_file_tab(2, &file).unwrap();
        common::draw(&mut app, b, 2);
        for id in [2, 1, 2] {
            let p = corner(&mut app, id);
            notch(&mut app, b, id, p);
        }
        let lines = notch_lines(&app);
        assert_eq!((top(&mut app, 1), top(&mut app, 2)), (lines, 2 * lines));
        drop((stub, app, rt));
    })
    .unwrap();
}

#[test]
fn a_window_that_changes_screen_keeps_the_pointers_place() {
    saman::entry(|b| {
        let rt = pool();
        let dir = tempfile::tempdir().unwrap();
        let (stub, mut app, _file) = file_of(b, &rt, dir.path(), &numbered_lines(2000));
        let p = corner(&mut app, 1);
        notch(&mut app, b, 1, p);
        let lines = notch_lines(&app);
        assert_eq!(top(&mut app, 1), lines, "the first screen");
        scaled(&mut app, b, 1, (240, 0));
        // the wheel says no place of its own: the pointer did not move
        scroll(
            &mut app,
            b,
            1,
            ScrollEv {
                v120y: 120,
                ..ScrollEv::default()
            },
        );
        assert_eq!(
            top(&mut app, 1),
            2 * lines,
            "the second screen, with no motion"
        );
        notch(&mut app, b, 1, p);
        assert_eq!(top(&mut app, 1), 3 * lines, "the second screen");
        scaled(&mut app, b, 1, (150, 0));
        notch(&mut app, b, 1, p);
        assert_eq!(top(&mut app, 1), 4 * lines, "the third screen");
        drop((stub, app, rt));
    })
    .unwrap();
}
