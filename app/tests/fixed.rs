//! The values that were fixed numbers and are settings (docs/develop/settings.md, "Fixed values").
//! test-pattern: real socket (the stub hub of `erindi::stub`); the files are real ones in a temp folder.

use drgnx::frame::App;
use serde_json::{Value, json};

use crate::cursor::{in_file, keys};
use crate::explorer::pool;
use crate::typing::{run, titled};

/// Every key with the value that the editor had before it was a setting, and a value outside its bounds.
const KEYS: [(&str, u64, u64); 29] = [
    ("editor.tab-size", 4, 17),
    ("editor.cursor.blink-time", 530, 99),
    ("editor.cursor.width", 2, 7),
    ("editor.cursor.most", 10_000, 100_001),
    ("editor.copy-limit", 8, 17),
    ("keys.chord-wait", 2000, 199),
    ("ui.double-click-time", 500, 99),
    ("ui.double-click-distance", 4, 33),
    ("ui.drag-distance", 4, 33),
    ("ui.left-panel.fold-below", 800, 399),
    ("notices.shown", 3, 11),
    ("notices.listed", 50, 201),
    ("recent.projects", 50, 201),
    ("recent.files", 50, 501),
    ("recent.commands", 20, 101),
    ("recent.closed-tabs", 20, 101),
    ("palette.found", 200, 1001),
    ("history.found", 1000, 2001),
    ("places.projects", 50, 201),
    ("places.windows", 8, 33),
    ("compare.lines-before", 1, 101),
    ("compare.lines-after", 2, 101),
    ("agents.panel.last-steps", 3, 101),
    ("agents.panel.change-lines", 2, 101),
    ("agents.panel.message-rows", 8, 101),
    ("agents.panel.output-lines", 200, 2001),
    ("agents.panel.earlier", 50, 201),
    ("agents.panel.last-lines", 4, 21),
    ("keys.chord-wait", 2000, 10_001),
];

fn set(app: &mut App, b: &saman::Blocking, key: &str, value: Value) {
    app.settings()
        .set_override(b, key, value, None, "test")
        .unwrap();
    app.poll_settings().unwrap();
}

#[test]
fn every_new_key_ships_with_the_value_of_before() {
    saman::entry(|b| {
        let mut app = App::new(b).unwrap();
        let s = app.settings();
        for (key, was, _) in KEYS {
            let now = s.get::<i64>(key).unwrap();
            assert_eq!(now.unsigned_abs(), was, "{key}");
        }
        assert!(s.get::<bool>("editor.line-numbers").unwrap());
        assert!(s.get::<bool>("debug.inline-values").unwrap());
        assert!(s.get::<bool>("tabs.preview").unwrap());
        // the approved page has the blink on
        assert!(s.get::<bool>("editor.cursor.blink").unwrap());
        // the desktop's ask for less motion wins over the setting, and ends with it
        assert!(app.cursor_blinks());
        assert!(app.less_motion_told(true));
        assert!(!app.cursor_blinks());
        assert!(app.less_motion_told(false));
        assert!(app.cursor_blinks());
    })
    .unwrap();
}

#[test]
fn a_value_out_of_its_bounds_is_refused_with_the_bounds() {
    saman::entry(|b| {
        let app = App::new(b).unwrap();
        for (key, _, out) in KEYS {
            let refused = app
                .settings()
                .set_override(b, key, json!(out), None, "test");
            assert!(refused.is_err(), "{key} {out}");
        }
    })
    .unwrap();
}

run!(
    tab_size_is_the_indent_of_a_text_that_has_none,
    "one",
    |b, rt, app, file| {
        set(&mut app, b, "editor.tab-size", json!(2));
        keys(&mut app, b, &["ctrl+home", "tab"]);
        assert_eq!(app.window_rows(1), ["  one"]);
        assert!(app.window_text(1).contains("Spaces 2"));
    }
);

run!(
    a_command_over_the_most_cursors_adds_none_and_names_the_setting,
    &"a\n".repeat(101),
    |b, rt, app, file| {
        set(&mut app, b, "editor.cursor.most", json!(100));
        // a cursor at the end of each selected line
        keys(&mut app, b, &["ctrl+a", "alt+shift+i"]);
        assert_eq!(
            titled(&app, "No cursors were added")[0].1,
            "This asks for 101 cursors. The limit is 100 cursors (editor.cursor.most)."
        );
    }
);
