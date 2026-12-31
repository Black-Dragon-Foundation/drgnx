//! The tiles of a window: a command acts on the window that asked, and a mode ends with a key.
//! test-pattern: the `App` on a hub that is not there, two windows on it, the user's door (a press and a key, then the
//! turn and the frame).

use std::path::Path;

use drgnx::frame::App;
use drgnx::settings::Files;
use lykill::{KeyCode, KeyEvent, Named};

use crate::common::{draw, key, press};

const A: u64 = 1;
const B: u64 = 2;

fn two_windows(b: &saman::Blocking, ex: &saman::Executor, d: &Path) -> App {
    let pool = ex.handle();
    let hub = erindi::Hub::open_at(d.join("none.sock"), erindi::Opts::default(), &pool);
    let mut app = App::open(b, &Files::in_dir(d), hub, pool).expect("the app");
    for id in [A, B] {
        app.add_window(id, (1400, 900), 120);
        draw(&mut app, b, id);
    }
    app
}

/// Proves: a split makes a second tile in the window that asked, and none in the other window.
#[test]
fn a_split_is_of_its_own_window() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let ex = saman::Executor::new(1).unwrap();
        let mut app = two_windows(b, &ex, d.path());
        press(&mut app, b, B, "tile.split-right", None);
        assert_eq!(app.group_ids(B).len(), 2);
        assert_eq!(app.group_ids(A).len(), 1);
    })
    .unwrap();
}

/// Proves: "New window for this project" makes one more window, with one tile of its own.
#[test]
fn a_new_window_for_the_project_is_made() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let ex = saman::Executor::new(1).unwrap();
        let mut app = two_windows(b, &ex, d.path());
        press(&mut app, b, A, "window.new-for-project", None);
        assert_eq!(app.window_ids().len(), 3);
        assert_eq!(app.group_ids(100).len(), 1);
    })
    .unwrap();
}

/// Proves: in resize mode an arrow moves a border, and Escape ends the mode.
#[test]
fn an_arrow_in_resize_mode_moves_the_border() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let ex = saman::Executor::new(1).unwrap();
        let mut app = two_windows(b, &ex, d.path());
        press(&mut app, b, A, "tile.split-right", None);
        press(&mut app, b, A, "tile.resize", None);
        let widths = |app: &App| -> Vec<f32> { app.cards(A).iter().map(|r| r.w.0).collect() };
        let arrow = KeyEvent::plain(KeyCode::Named(Named::Left));
        let before = widths(&app);
        key(&mut app, b, A, arrow);
        let after = widths(&app);
        assert_ne!(before, after);
        key(
            &mut app,
            b,
            A,
            KeyEvent::plain(KeyCode::Named(Named::Escape)),
        );
        key(&mut app, b, A, arrow);
        assert_eq!(widths(&app), after, "the mode is over");
    })
    .unwrap();
}

/// Proves: a second Escape that has nothing to close shows the letters, and the next Escape closes them.
#[test]
fn two_escapes_show_the_letters() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let ex = saman::Executor::new(1).unwrap();
        let mut app = two_windows(b, &ex, d.path());
        press(&mut app, b, A, "tile.split-right", None);
        let tiles = app.group_ids(A);
        let escape = KeyEvent::plain(KeyCode::Named(Named::Escape));
        key(&mut app, b, A, escape);
        assert!(app.letters_text(A).is_empty(), "one Escape shows nothing");
        key(&mut app, b, A, escape);
        assert!(app.letters_text(A).contains("(current)"));
        key(&mut app, b, A, escape);
        assert!(app.letters_text(A).is_empty(), "Escape closes the letters");
        assert_eq!(app.group_ids(A), tiles);
    })
    .unwrap();
}
