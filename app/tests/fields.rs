//! The edit keys in the one-line fields (docs/guide/typing.md, "In a field"): paste, copy, cut, select all, delete by word
//! and undo with the keys of both profiles, the text of another program that comes late, and the menu of a field.
//! test-pattern: real socket (the stub hub of `erindi::stub`); the keys and the pointer come in as records and queued
//! keys, the other program is a channel of the test, and what the user sees is read from the app's window.

use drgnx::frame::{App, WindowAct};
use serde_json::Value;
use skel::event::{NHSHELL_BUTTON_PRESSED, PointerEv, Record, ShellEvent};

use crate::common;
use crate::cursor::{in_file, keys};
use crate::explorer::pool;
use crate::key_profile::choose;
use crate::pane::{notices, until_app};
use crate::thumb::{motion, pointer};
use crate::typing::run;

/// The chords of one profile.
struct Keys {
    profile: &'static str,
    paste: &'static str,
    select_all: &'static [&'static str],
    copy: &'static str,
    cut: &'static str,
    word: &'static str,
    undo: &'static str,
}

const BOTH: [Keys; 2] = [
    Keys {
        profile: "vscode",
        paste: "ctrl+v",
        select_all: &["ctrl+a"],
        copy: "ctrl+c",
        cut: "ctrl+x",
        word: "ctrl+backspace",
        undo: "ctrl+z",
    },
    Keys {
        profile: "emacs",
        paste: "C-y",
        select_all: &["C-x", "h"],
        copy: "M-w",
        cut: "C-w",
        word: "M-backspace",
        undo: "C-/",
    },
];

fn open_palette(app: &mut App, b: &saman::Blocking) {
    app.run_id(b, 1, "palette.open", Value::Null);
    common::turn(app, b, 1);
}

/// The value of the palette's field.
fn palette_field(app: &mut App) -> String {
    let boxes = app.palette_boxes(1);
    let field = boxes.into_iter().find(|x| x.kind == "input");
    field.expect("the palette's field").text
}

/// What CHORD puts on the clipboard.
fn copied(app: &mut App, b: &saman::Blocking, chord: &str) -> Vec<String> {
    common::acts();
    keys(app, b, &[chord]);
    let acts = common::acts().into_iter();
    acts.filter_map(|(_, act)| match act {
        WindowAct::CopyText { text, .. } => Some(text.to_string()),
        _ => None,
    })
    .collect()
}

run!(
    the_field_of_the_palette_has_the_edit_keys_of_both_profiles,
    "one",
    |b, rt, app, file| {
        for k in &BOTH {
            choose(&mut app, b, k.profile);
            common::set_clipboard("red\r\nblue\u{7}\n");
            open_palette(&mut app, b);
            common::type_keys(&mut app, b, 1, "a ");
            keys(&mut app, b, &[k.paste]);
            assert_eq!(palette_field(&mut app), "a red blue", "{}", k.profile);
            keys(&mut app, b, &[k.word]);
            assert_eq!(palette_field(&mut app), "a red ", "{}", k.profile);
            keys(&mut app, b, &[k.undo]);
            assert_eq!(palette_field(&mut app), "a red blue", "{}", k.profile);
            // nothing is selected: a copy of the field has nothing
            assert!(copied(&mut app, b, k.copy).is_empty(), "{}", k.profile);
            keys(&mut app, b, k.select_all);
            assert_eq!(copied(&mut app, b, k.copy), ["a red blue"], "{}", k.profile);
            assert_eq!(copied(&mut app, b, k.cut), ["a red blue"], "{}", k.profile);
            assert_eq!(palette_field(&mut app), "", "{}", k.profile);
            // the editor's own text comes back, and takes the place of a selection
            keys(&mut app, b, &[k.paste]);
            keys(&mut app, b, k.select_all);
            keys(&mut app, b, &[k.paste]);
            assert_eq!(palette_field(&mut app), "a red blue", "{}", k.profile);
            keys(&mut app, b, k.select_all);
            common::type_keys(&mut app, b, 1, "z");
            assert_eq!(palette_field(&mut app), "z", "{}", k.profile);
            keys(&mut app, b, k.select_all);
            keys(&mut app, b, &["backspace"]);
            assert_eq!(palette_field(&mut app), "", "{}", k.profile);
            keys(&mut app, b, &["escape"]);
        }
        // the file under the card stayed as it was
        assert_eq!(app.window_rows(1), ["one"]);
        assert!(notices(&app).is_empty(), "{:?}", notices(&app));
    }
);

/// A press and a release of the left button in window 1 at AT, at the time MS.
fn press_at_time(app: &mut App, b: &saman::Blocking, at: (f32, f32), ms: u64) {
    motion(app, 1, at);
    for state in [NHSHELL_BUTTON_PRESSED, 0] {
        let ev = PointerEv {
            x: f64::from(at.0),
            y: f64::from(at.1),
            button: 0x110,
            state,
        };
        app.step(Record::new(ShellEvent::Button(ev), 1, ms * 1_000_000))
            .expect("the button");
        common::turn(app, b, 1);
    }
}

run!(
    the_cursor_of_a_field_moves_and_selects_by_the_keys_and_the_pointer,
    "one",
    |b, rt, app, file| {
        for (k, word_left, select_right) in [
            (&BOTH[0], "ctrl+left", "shift+right"),
            (&BOTH[1], "M-b", "C-S-right"),
        ] {
            choose(&mut app, b, k.profile);
            app.run_id(b, 1, "explorer.filter", Value::Null);
            common::turn(&mut app, b, 1);
            common::type_keys(&mut app, b, 1, "alpha beta");
            keys(&mut app, b, &[word_left]);
            common::type_keys(&mut app, b, 1, "x");
            assert_eq!(filter_value(&mut app), "alpha xbeta", "{}", k.profile);
            keys(&mut app, b, &[k.undo]);
            assert_eq!(filter_value(&mut app), "alpha beta", "{}", k.profile);
            keys(&mut app, b, &["home", "delete"]);
            assert_eq!(filter_value(&mut app), "lpha beta", "{}", k.profile);
            keys(&mut app, b, &["end", "left", "backspace"]);
            assert_eq!(filter_value(&mut app), "lpha bea", "{}", k.profile);
            keys(&mut app, b, &["home", select_right]);
            let taken = copied(&mut app, b, k.copy);
            assert_eq!(taken.len(), 1, "{}: {taken:?}", k.profile);

            // two presses take the word under the pointer, three the whole text
            let boxes = app.window_boxes(1);
            let field = boxes.iter().find(|x| x.kind == "input").expect("the field");
            let r = field.rect;
            // before the middle of the first letter, which is narrow (`l`)
            let left = (r.x.0 + 0.5, r.y.0 + r.h.0 / 2.0);
            let start = if k.profile == "vscode" { 1_000 } else { 10_000 };
            for i in 0..2 {
                press_at_time(&mut app, b, left, start + i * 10);
            }
            assert_eq!(copied(&mut app, b, k.copy), ["lpha"], "{}", k.profile);
            press_at_time(&mut app, b, left, start + 20);
            assert_eq!(copied(&mut app, b, k.copy), ["lpha bea"], "{}", k.profile);
            press_at_time(&mut app, b, left, start + 2_000);
            common::type_keys(&mut app, b, 1, "a");
            assert_eq!(filter_value(&mut app), "alpha bea", "{}", k.profile);
            keys(&mut app, b, k.select_all);
            keys(&mut app, b, &["backspace", "escape"]);
        }
    }
);

run!(
    a_text_that_comes_late_goes_into_the_field_that_still_has_the_keys,
    "one",
    |b, rt, app, file| {
        let clip = common::slow_clipboard();
        open_palette(&mut app, b);
        keys(&mut app, b, &["ctrl+v"]);
        common::type_keys(&mut app, b, 1, "b");
        assert_eq!(palette_field(&mut app), "b", "the keys go on");
        clip.give.send(Ok("X\nY".to_owned())).unwrap();
        until_app(b, &rt, &mut app, |app| palette_field(app) == "bX Y");
        // the card closes before the next text comes: it goes nowhere
        let clip = common::slow_clipboard();
        keys(&mut app, b, &["ctrl+v", "escape"]);
        clip.give.send(Ok("late".to_owned())).unwrap();
        until_app(b, &rt, &mut app, |_| !clip.wanted());
        common::turn(&mut app, b, 1);
        assert_eq!(app.window_rows(1), ["one"]);
        open_palette(&mut app, b);
        assert!(!palette_field(&mut app).contains("late"));
    }
);

run!(
    a_long_text_is_cut_and_the_user_hears_it,
    "one",
    |b, rt, app, file| {
        common::set_clipboard(&"a".repeat(5000));
        open_palette(&mut app, b);
        keys(&mut app, b, &["ctrl+v"]);
        assert_eq!(palette_field(&mut app).chars().count(), 4096);
        let said = notices(&app);
        assert!(
            said.iter().any(|n| n.0 == "Not all of the text was pasted"),
            "{said:?}"
        );
    }
);

/// The middle of the Explorer's filter field.
fn filter(app: &mut App) -> (f32, f32) {
    let boxes = app.window_boxes(1);
    let field = boxes.iter().find(|x| x.kind == "input").expect("the field");
    let r = field.rect;
    (r.x.0 + r.w.0 / 2.0, r.y.0 + r.h.0 / 2.0)
}

fn filter_value(app: &mut App) -> String {
    let boxes = app.window_boxes(1);
    let field = boxes.into_iter().find(|x| x.kind == "input");
    field.expect("the field").text
}

fn right_click(app: &mut App, b: &saman::Blocking, at: (f32, f32)) {
    motion(app, 1, at);
    for state in [NHSHELL_BUTTON_PRESSED, 0] {
        let ev = PointerEv {
            x: f64::from(at.0),
            y: f64::from(at.1),
            button: 0x111,
            state,
        };
        pointer(app, 1, ShellEvent::Button(ev));
        common::turn(app, b, 1);
    }
}

/// The words of the menu's rows that can run.
fn can_run(app: &App) -> Vec<String> {
    let rows = app.menu_rows(1).into_iter();
    rows.filter(|r| r.1).map(|r| r.0).collect()
}

fn choose_row(app: &mut App, b: &saman::Blocking, words: &str) {
    let boxes = app.menu_boxes(1);
    let row = boxes.iter().find(|x| x.kind == "text" && x.text == words);
    let r = row.unwrap_or_else(|| panic!("no row {words}")).rect;
    common::click(app, b, 1, (r.x.0 + r.w.0 / 2.0, r.y.0 + r.h.0 / 2.0));
}

run!(
    the_menu_of_a_filter_field_cuts_copies_and_pastes,
    "one",
    |b, rt, app, file| {
        common::set_clipboard("fr");
        app.run_id(b, 1, "explorer.filter", Value::Null);
        common::turn(&mut app, b, 1);
        let at = filter(&mut app);
        right_click(&mut app, b, at);
        let all: Vec<String> = app.menu_rows(1).into_iter().map(|r| r.0).collect();
        assert_eq!(
            all,
            [
                "Cut",
                "Copy",
                "Paste",
                "Paste an older piece\u{2026}",
                "Select all"
            ]
        );
        assert_eq!(can_run(&app), ["Paste", "Paste an older piece\u{2026}"]);
        let boxes = app.menu_boxes(1);
        assert!(boxes.iter().any(|x| x.text == "The field is empty"));
        choose_row(&mut app, b, "Paste");
        assert_eq!(filter_value(&mut app), "fr");
        right_click(&mut app, b, at);
        choose_row(&mut app, b, "Select all");
        right_click(&mut app, b, at);
        common::acts();
        choose_row(&mut app, b, "Cut");
        assert_eq!(filter_value(&mut app), "");
        assert_eq!(common::clipboard(), Some(("fr".to_owned(), false)));
    }
);
