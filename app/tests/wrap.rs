//! Wrap and the way to the side through the app: the settings, the command, a touchpad and the wheel with shift
//! (docs/guide/reading-files.md). test-pattern: real socket (the stub hub of `erindi::stub`); the files are real ones in
//! a temp folder, the pointer comes in as records through `App::step`, and what the user sees is read from the app's
//! window.

use drgnx::frame::App;
use serde_json::{Value, json};
use skel::event::{NHSHELL_MOD_SHIFT, Record, ScrollEv, ShellEvent};

use crate::common;
use crate::explorer::pool;
use crate::thumb::{button, file_of, motion, press_at, views};

/// The height of a line of code.
const LINE: f32 = 21.0;

/// The setting KEY is VALUE, and the app takes the change.
fn set(app: &mut App, b: &saman::Blocking, key: &str, value: Value) {
    app.settings()
        .set_override(b, key, value, None, "test")
        .unwrap();
    app.poll_settings().expect("the change");
    common::turn(app, b, 1);
}

/// A plain text wraps at first: a test of the way to the side of a long line turns that off.
pub(crate) fn no_wrap(app: &mut App, b: &saman::Blocking) {
    set(app, b, "editor.wrap-languages", json!([]));
}

#[test]
fn the_settings_and_the_command_say_which_file_wraps() {
    saman::entry(|b| {
        let rt = pool();
        let dir = tempfile::tempdir().unwrap();
        let long = "word ".repeat(200);
        let text = format!("{long}\nend\n");
        let (stub, mut app, _file) = file_of(b, &rt, dir.path(), &text);
        let wraps = |app: &mut App| app.window_rows(1)[1] != "end";
        assert!(wraps(&mut app), "a plain text wraps at first");
        set(&mut app, b, "editor.wrap-languages", json!([]));
        assert!(!wraps(&mut app));
        set(&mut app, b, "editor.wrap", json!(true));
        assert!(wraps(&mut app), "every file");
        app.run_id(b, 1, "view.toggle-wrap", Value::Null);
        common::turn(&mut app, b, 1);
        assert!(!wraps(&mut app), "not this one");
        // the user's choice for the file holds over a change of the setting
        set(&mut app, b, "editor.wrap", json!(false));
        set(&mut app, b, "editor.wrap", json!(true));
        assert!(!wraps(&mut app));
        app.run_id(b, 1, "view.toggle-wrap", Value::Null);
        common::turn(&mut app, b, 1);
        assert!(wraps(&mut app));
        drop((stub, app, rt));
    })
    .unwrap();
}

/// The column of the cursor that the status bar says, after a click in row ROW of the view, 100 px from its left.
fn column_under(app: &mut App, b: &saman::Blocking, row: usize) -> usize {
    let view = views(app)[0];
    let at = (view.x.0 + 100.0, view.y.0 + LINE * row as f32 + 10.0);
    press_at(app, 1, at);
    button(app, 1, at, false);
    common::turn(app, b, 1);
    let text = app.window_text(1);
    let said = text.split("Col ").nth(1).expect("the column");
    let digits: String = said.chars().take_while(char::is_ascii_digit).collect();
    digits.parse().expect("a number")
}

/// The wheel or the touchpad movement EV over the view, and its turn.
fn scroll(app: &mut App, b: &saman::Blocking, ev: ScrollEv) {
    let view = views(app)[0];
    motion(app, 1, (view.x.0 + 100.0, view.y.0 + 50.0));
    app.step(Record::new(ShellEvent::Scroll(ev), 1, 0))
        .expect("the scroll");
    common::turn(app, b, 1);
}

#[test]
fn a_touchpad_and_the_wheel_with_shift_move_a_wide_file_to_the_side() {
    saman::entry(|b| {
        let rt = pool();
        let dir = tempfile::tempdir().unwrap();
        let text = format!("{}\n", "x".repeat(600)).repeat(200);
        let (stub, mut app, _file) = file_of(b, &rt, dir.path(), &text);
        no_wrap(&mut app, b);
        let first = column_under(&mut app, b, 0);

        scroll(
            &mut app,
            b,
            ScrollEv {
                dx: 200.0,
                ..ScrollEv::default()
            },
        );
        let by_fingers = column_under(&mut app, b, 1);
        assert!(by_fingers > first + 10, "{first} {by_fingers}");

        app.step(Record::new(
            ShellEvent::Modifiers {
                mods: NHSHELL_MOD_SHIFT,
            },
            1,
            0,
        ))
        .expect("shift");
        scroll(
            &mut app,
            b,
            ScrollEv {
                v120y: 120,
                ..ScrollEv::default()
            },
        );
        app.step(Record::new(ShellEvent::Modifiers { mods: 0 }, 1, 0))
            .expect("shift goes up");
        let by_wheel = column_under(&mut app, b, 2);
        assert!(by_wheel > by_fingers, "{by_fingers} {by_wheel}");
        drop((stub, app, rt));
    })
    .unwrap();
}
