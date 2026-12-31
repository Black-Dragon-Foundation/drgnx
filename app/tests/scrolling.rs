//! Smooth scrolling through the app (docs/guide/reading-files.md): a file stands at each px, a notch of the wheel
//! glides, a touchpad runs out after the lift, and no picture is made after the end. The clock is the test's: a frame
//! is one refresh, and the test says how much time passed before it.
//! test-pattern: real socket (the stub hub of `erindi::stub`); the files are real ones in a temp folder, the pointer
//! comes in as records through `App::step`, and what the user sees is read from the app's window.

use drgnx::frame::App;
use serde_json::{Value, json};
use skel::event::{NHSHELL_SCROLL_FINGER, Record, ScrollEv, ShellEvent};
use std::sync::Arc;
use std::time::Duration;

use crate::common;
use crate::explorer::pool;
use crate::thumb::{button, file_of, motion, numbered_lines, press_at, views};

/// Runs TEST on an editor with a file of 2000 numbered lines, on a clock that only the test moves. The wheel glides.
fn on_a_still_clock(test: impl Fn(&saman::Blocking, &mut App, &stund::Manual)) {
    saman::entry(|b| {
        let clock = stund::Manual::default();
        let rt = pool();
        let dir = tempfile::tempdir().unwrap();
        let (stub, mut app, file) = file_of(b, &rt, dir.path(), &numbered_lines(2000));
        set(&app, b, "ui.scroll.glide", json!(true));
        stund::install(Arc::new(clock.clone()));
        let view = views(&mut app)[0];
        motion(&mut app, 1, (view.x.0 + 200.0, view.y.0 + 200.0));
        common::draw(&mut app, b, 1);
        test(b, &mut app, &clock);
        stund::uninstall();
        drop((stub, app, rt, file));
    })
    .unwrap();
}

fn set(app: &App, b: &saman::Blocking, key: &str, value: Value) {
    app.settings()
        .set_override(b, key, value, None, "test")
        .unwrap();
}

/// One refresh: the frame that is due, shown at once; whether one was due.
fn frame(app: &mut App, b: &saman::Blocking) -> bool {
    let Some(frame) = app.commit(b) else {
        return false;
    };
    common::shown(app, frame.window);
    true
}

/// TIME passes and the screen refreshes.
fn after(app: &mut App, b: &saman::Blocking, clock: &stund::Manual, time: Duration) -> bool {
    clock.advance(time);
    frame(app, b)
}

fn feed(app: &mut App, ev: ScrollEv) {
    app.step(Record::new(ShellEvent::Scroll(ev), 1, 0))
        .expect("the scroll");
}

/// The fingers move DY logical px down.
fn fingers(app: &mut App, dy: f64) {
    feed(
        app,
        ScrollEv {
            dy,
            source: NHSHELL_SCROLL_FINGER,
            ..ScrollEv::default()
        },
    );
}

/// The fingers lift.
fn lift(app: &mut App) {
    feed(
        app,
        ScrollEv {
            stop: 1,
            source: NHSHELL_SCROLL_FINGER,
            ..ScrollEv::default()
        },
    );
}

fn top(app: &mut App) -> usize {
    let row = app.window_rows(1)[0].clone();
    row.strip_prefix("line ")
        .and_then(|n| n.parse().ok())
        .unwrap_or_else(|| panic!("not a numbered row: {row}"))
}

/// The line that the status bar says after a click DOWN px under the view's top.
fn line_at(app: &mut App, b: &saman::Blocking, down: f32) -> String {
    let view = views(app)[0];
    let at = (view.x.0 + 200.0, view.y.0 + down);
    press_at(app, 1, at);
    button(app, 1, at, false);
    frame(app, b);
    let text = app.window_text(1);
    let said = text.split("Ln ").nth(1).expect("the line");
    said.split(',').next().unwrap().to_owned()
}

/// A touchpad puts a file between two rows, and a click finds the line that is under the pointer there.
#[test]
fn a_click_between_two_rows_finds_the_line_under_the_pointer() {
    on_a_still_clock(|b, app, _| {
        // 12 px of the fingers are 30 px of the text: a row of 21 and 9 of the next
        fingers(app, 12.0);
        frame(app, b);
        assert_eq!(top(app), 1);
        assert_eq!(line_at(app, b, 5.0), "2");
        assert_eq!(line_at(app, b, 15.0), "3");
    });
}

#[test]
fn a_notch_glides_to_its_place_and_then_no_picture_is_made() {
    on_a_still_clock(|b, app, clock| {
        set(app, b, "ui.scroll.wheel-lines", json!(5));
        feed(
            app,
            ScrollEv {
                v120y: 120,
                ..ScrollEv::default()
            },
        );
        assert!(frame(app, b));
        assert_eq!(top(app), 0, "no time has passed");
        assert!(after(app, b, clock, Duration::from_millis(35)));
        let midway = top(app);
        assert!((1..5).contains(&midway), "{midway}");
        assert!(after(app, b, clock, Duration::from_millis(500)));
        assert_eq!(top(app), 5);
        assert!(!after(app, b, clock, Duration::from_millis(16)), "at rest");
    });
}

#[test]
fn a_lift_runs_out_with_the_speed_of_the_fingers_and_a_key_stops_it() {
    on_a_still_clock(|b, app, clock| {
        for _ in 0..3 {
            fingers(app, 4.0);
            after(app, b, clock, Duration::from_millis(10));
        }
        // 30 px in 20 ms: 1500 px a second, which runs out over a quarter of that in px
        lift(app);
        assert!(frame(app, b));
        after(app, b, clock, Duration::from_secs(3));
        assert_eq!(top(app), (30 + 375) / 21);
        assert!(!after(app, b, clock, Duration::from_millis(16)), "at rest");

        for _ in 0..3 {
            fingers(app, 4.0);
            after(app, b, clock, Duration::from_millis(10));
        }
        lift(app);
        frame(app, b);
        after(app, b, clock, Duration::from_millis(50));
        common::key(app, b, 1, lykill::KeyEvent::ch('x'));
        frame(app, b);
        let stopped = top(app);
        after(app, b, clock, Duration::from_secs(3));
        assert_eq!(top(app), stopped, "a key stops the run-out");
    });
}

#[test]
fn without_the_glide_a_notch_jumps_and_a_lift_stops() {
    on_a_still_clock(|b, app, clock| {
        set(app, b, "ui.scroll.wheel-lines", json!(5));
        set(app, b, "ui.scroll.glide", json!(false));
        feed(
            app,
            ScrollEv {
                v120y: 120,
                ..ScrollEv::default()
            },
        );
        frame(app, b);
        assert_eq!(top(app), 5);
        fingers(app, 4.0);
        after(app, b, clock, Duration::from_millis(10));
        fingers(app, 4.0);
        lift(app);
        frame(app, b);
        after(app, b, clock, Duration::from_secs(1));
        assert_eq!(top(app), 5);
    });
}
