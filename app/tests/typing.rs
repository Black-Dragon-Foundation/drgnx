//! Typing in a file: one cursor, one selection, undo, the clipboard, an input method, save, and the marks of a file that is
//! not saved (docs/develop/text-pane.md). test-pattern: real socket (the stub hub of `erindi::stub`); the files are real
//! ones in a temp folder, the keys come in as queued keys, and what the user sees is read from the app's window.

use drgnx::frame::App;
use serde_json::json;
use std::path::Path;

use crate::common::{self, Told};
use crate::cursor::{at, end_of, in_file, keys, start_of};
use crate::explorer::{app_at, opened, pool, tree};
use crate::pane::{notices, read_done, rows_are, started, started_holding, until_app};
use crate::thumb::{file_of, views};

macro_rules! run {
    ($name:ident, $text:expr, |$b:ident, $rt:ident, $app:ident, $file:ident| $body:block) => {
        #[test]
        fn $name() {
            saman::entry(|$b| {
                let $rt = pool();
                let dir = tempfile::tempdir().unwrap();
                let (stub, mut $app, $file) = in_file($b, &$rt, dir.path(), $text);
                // a choice that takes a text out of its window asks the hub about the file first
                stub.answer("files/private", serde_json::json!({ "files": ["normal"] }));
                $body
                drop((stub, $app, $rt, $file));
            })
            .unwrap();
        }
    };
}
pub(crate) use run;

pub(crate) fn on_disk(b: &saman::Blocking, file: &Path) -> String {
    eitri::fs::read_to_string(b, file).unwrap()
}

/// The save that ctrl+s starts is on the disk and taken.
pub(crate) fn save(b: &saman::Blocking, rt: &saman::Executor, app: &mut App) {
    keys(app, b, &["ctrl+s"]);
    until_app(b, rt, app, |app| app.unsaved_tabs().is_empty());
}

/// The notices whose title is TITLE.
pub(crate) fn titled(app: &App, title: &str) -> Vec<(String, String)> {
    notices(app).into_iter().filter(|n| n.0 == title).collect()
}

#[test]
fn typed_text_goes_in_and_the_tab_the_explorer_and_the_status_bar_say_not_saved() {
    saman::entry(|b| {
        let rt = pool();
        let dir = tempfile::tempdir().unwrap();
        let (stub, mut app, root) = opened(b, &rt, dir.path(), tree(&["src"], &["a.txt"]));
        eitri::fs::create_dir_all(b, root.join("src")).unwrap();
        for name in ["a.txt", "src/b.txt"] {
            eitri::fs::write(b, root.join(name), "one\ntwo\n").unwrap();
        }
        app.pin_file_tab(1, &root.join("a.txt")).unwrap();
        read_done(b, &rt, &mut app, &root.join("a.txt"));
        assert!(!app.window_text(1).contains("Not saved"));
        let view = views(&mut app)[0];
        common::click(&mut app, b, 1, start_of(view, 0));
        common::type_keys(&mut app, b, 1, "xy z");
        assert_eq!(app.window_rows(1), ["xy zone", "two"]);
        at(&mut app, 1, 5);
        assert_eq!(app.unsaved_tabs(), ["a.txt"]);
        assert_eq!(app.unsaved_rows(), ["a.txt"]);
        assert!(app.window_text(1).contains("Not saved"));
        // a file in a closed folder marks the folder
        app.pin_file_tab(1, &root.join("src/b.txt")).unwrap();
        read_done(b, &rt, &mut app, &root.join("src/b.txt"));
        assert!(
            !app.window_text(1).contains("Not saved"),
            "the words are of the file that shows"
        );
        let view = views(&mut app)[0];
        common::click(&mut app, b, 1, start_of(view, 1));
        common::type_keys(&mut app, b, 1, "q");
        assert_eq!(app.unsaved_rows(), ["src/", "a.txt"]);
        assert_eq!(app.unsaved_tabs(), ["a.txt", "b.txt"]);
        // nothing went to the disk by itself
        assert_eq!(on_disk(b, &root.join("a.txt")), "one\ntwo\n");
        drop((stub, app, rt));
    })
    .unwrap();
}

#[test]
fn the_explorer_keeps_the_row_of_a_deleted_file_while_a_tab_has_its_text() {
    saman::entry(|b| {
        let rt = pool();
        let dir = tempfile::tempdir().unwrap();
        // b.txt is made after the listing, which has it no more when it is deleted again; git has a letter for a.txt
        let listed = json!({"total": 2, "entries": [
            {"name": "a.txt", "folder": false, "git": "modified"},
            {"name": "c.txt", "folder": false},
        ]});
        let (stub, mut app, root) = opened(b, &rt, dir.path(), listed);
        for name in ["a.txt", "b.txt"] {
            let file = root.join(name);
            eitri::fs::write(b, &file, "one").unwrap();
            app.pin_file_tab(1, &file).unwrap();
            read_done(b, &rt, &mut app, &file);
            let view = views(&mut app)[0];
            common::click(&mut app, b, 1, start_of(view, 0));
            common::type_keys(&mut app, b, 1, "my ");
        }
        assert!(app.gone_rows().is_empty());
        for name in ["a.txt", "b.txt"] {
            eitri::fs::remove_file(b, root.join(name)).unwrap();
        }
        until_app(b, &rt, &mut app, |app| app.gone_rows().len() == 2);
        assert_eq!(app.gone_rows(), ["a.txt", "b.txt"]);
        assert_eq!(app.unsaved_rows(), ["a.txt", "b.txt"]);
        // a row that the listing still has keeps its letter; one that it has no more has none, and is there still
        common::draw(&mut app, b, 1);
        let boxes = app.window_boxes(1);
        let list = boxes
            .iter()
            .find(|x| x.kind == "list")
            .expect("the list")
            .rect;
        let rows = boxes.iter().filter(|x| {
            let r = x.rect;
            x.kind == "text" && r.x.0 < list.x.0 + list.w.0 && r.y.0 >= list.y.0
        });
        let said: Vec<&str> = rows.map(|x| x.text.as_str()).collect();
        let of = |text: &str| said.iter().filter(|t| **t == text).count();
        assert_eq!((of("a.txt"), of("b.txt"), of("M")), (1, 1, 1), "{said:?}");
        assert_eq!(["D", "U", "A"].map(of), [0, 0, 0], "{said:?}");
        // the file is there again
        eitri::fs::write(b, root.join("a.txt"), "one").unwrap();
        until_app(b, &rt, &mut app, |app| app.gone_rows() == ["b.txt"]);
        drop((stub, app, rt));
    })
    .unwrap();
}

run!(
    ctrl_s_saves_and_the_marks_go,
    "one\ntwo",
    |b, rt, app, file| {
        common::type_keys(&mut app, b, 1, "my ");
        assert_eq!(app.unsaved_tabs(), ["long.txt"]);
        save(b, &rt, &mut app);
        assert_eq!(on_disk(b, &file), "my one\ntwo");
        assert!(!app.window_text(1).contains("Not saved"));
        // the save is not a change by another program, and typing goes on
        common::type_keys(&mut app, b, 1, "o");
        assert_eq!(app.window_rows(1), ["my oone", "two"]);
        assert_eq!(app.unsaved_tabs(), ["long.txt"]);
        assert!(notices(&app).is_empty(), "{:?}", notices(&app));
    }
);

run!(
    backspace_and_delete_take_a_whole_character_and_join_lines,
    "e\u{301}x\n\u{1F468}\u{200D}\u{1F469}y\nend",
    |b, rt, app, file| {
        keys(&mut app, b, &["right", "backspace"]);
        assert_eq!(app.window_rows(1)[0], "x");
        keys(&mut app, b, &["down", "home", "delete"]);
        assert_eq!(app.window_rows(1)[1], "y");
        keys(&mut app, b, &["backspace"]);
        assert_eq!(app.window_rows(1), ["xy", "end"]);
        at(&mut app, 1, 2);
        keys(&mut app, b, &["end", "delete"]);
        assert_eq!(app.window_rows(1), ["xyend"]);
        // at the two ends there is nothing to take
        keys(
            &mut app,
            b,
            &["ctrl+home", "backspace", "ctrl+end", "delete"],
        );
        assert_eq!(app.window_rows(1), ["xyend"]);
    }
);

run!(
    enter_makes_a_line_and_typing_over_a_selection_replaces_it,
    "alpha beta",
    |b, rt, app, file| {
        keys(&mut app, b, &["ctrl+right", "enter"]);
        assert_eq!(app.window_rows(1), ["alpha", " beta"]);
        at(&mut app, 2, 1);
        keys(&mut app, b, &["ctrl+a"]);
        common::type_keys(&mut app, b, 1, "n");
        assert_eq!(app.window_rows(1), ["n"]);
        at(&mut app, 1, 2);
        keys(&mut app, b, &["shift+left", "backspace"]);
        at(&mut app, 1, 1);
        common::type_keys(&mut app, b, 1, "ok");
        assert_eq!(app.window_rows(1), ["ok"]);
    }
);

run!(
    enter_keeps_the_line_ending_of_the_file,
    "ab\r\ncd\r\n",
    |b, rt, app, file| {
        keys(&mut app, b, &["end", "enter"]);
        common::type_keys(&mut app, b, 1, "x");
        common::set_clipboard("p\nq\n");
        keys(&mut app, b, &["ctrl+v"]);
        assert_eq!(app.unsaved_tabs(), ["long.txt"]);
        save(b, &rt, &mut app);
        assert_eq!(on_disk(b, &file), "ab\r\nxp\r\nq\r\n\r\ncd\r\n");
        // backspace at the start of a line takes the whole ending
        keys(&mut app, b, &["backspace"]);
        assert_eq!(app.unsaved_tabs(), ["long.txt"]);
        save(b, &rt, &mut app);
        assert_eq!(on_disk(b, &file), "ab\r\nxp\r\nq\r\ncd\r\n");
    }
);

run!(an_empty_file_takes_text, "", |b, rt, app, file| {
    common::type_keys(&mut app, b, 1, "a");
    keys(&mut app, b, &["enter"]);
    common::type_keys(&mut app, b, 1, "b");
    at(&mut app, 2, 2);
    save(b, &rt, &mut app);
    // no newline is added at the end
    assert_eq!(on_disk(b, &file), "a\nb");
});

run!(
    the_cursor_goes_to_the_line_after_the_last_newline,
    "one\n",
    |b, rt, app, file| {
        keys(&mut app, b, &["ctrl+end"]);
        at(&mut app, 2, 1);
        common::type_keys(&mut app, b, 1, "two");
        assert_eq!(app.window_rows(1), ["one", "two"]);
    }
);

run!(
    undo_and_redo_by_keys_put_the_cursor_back,
    "alpha beta",
    |b, rt, app, file| {
        keys(&mut app, b, &["shift+end"]);
        common::type_keys(&mut app, b, 1, "new");
        keys(&mut app, b, &["enter"]);
        common::type_keys(&mut app, b, 1, "line");
        assert_eq!(app.window_rows(1), ["new", "line"]);
        // a word is one step, a new line ends it
        keys(&mut app, b, &["ctrl+z"]);
        assert_eq!(app.window_rows(1)[0], "new");
        at(&mut app, 2, 1);
        keys(&mut app, b, &["ctrl+z", "ctrl+z"]);
        assert_eq!(app.window_rows(1), ["alpha beta"]);
        assert_eq!(crate::cursor::copy(&mut app, b), ["alpha beta"]);
        // the text is the file's again: nothing is unsaved
        assert!(app.unsaved_tabs().is_empty());
        assert!(!app.window_text(1).contains("Not saved"));
        keys(&mut app, b, &["ctrl+shift+z", "ctrl+y", "ctrl+y"]);
        assert_eq!(app.window_rows(1), ["new", "line"]);
        at(&mut app, 2, 5);
        assert_eq!(app.unsaved_tabs(), ["long.txt"]);
        // new typing ends redo
        keys(&mut app, b, &["ctrl+z"]);
        common::type_keys(&mut app, b, 1, "x");
        keys(&mut app, b, &["ctrl+y"]);
        assert_eq!(app.window_rows(1), ["new", "x"]);
    }
);

run!(
    an_undo_with_nothing_to_take_back_says_so_until_the_next_key,
    "one",
    |b, rt, app, file| {
        let says = |app: &mut App, words: &str| app.window_text(1).contains(words);
        keys(&mut app, b, &["ctrl+z", "ctrl+z"]);
        assert!(says(&mut app, "Nothing to undo"));
        keys(&mut app, b, &["ctrl+y"]);
        assert!(says(&mut app, "Nothing to redo"));
        assert!(!says(&mut app, "Nothing to undo"));
        keys(&mut app, b, &["right"]);
        assert!(!says(&mut app, "Nothing to"));
        // a click and a typed letter take it away too
        let start = crate::cursor::start_of(crate::thumb::views(&mut app)[0], 0);
        keys(&mut app, b, &["ctrl+z"]);
        common::click(&mut app, b, 1, start);
        assert!(!says(&mut app, "Nothing to"));
        keys(&mut app, b, &["ctrl+z"]);
        assert!(says(&mut app, "Nothing to undo"));
        common::type_keys(&mut app, b, 1, "a");
        assert!(!says(&mut app, "Nothing to"));
        assert_eq!(app.window_rows(1), ["aone"]);
        let said = crate::pane::notices(&app);
        assert!(said.is_empty(), "{said:?}");
    }
);

run!(
    a_move_of_the_cursor_ends_the_undo_step,
    "ab",
    |b, rt, app, file| {
        common::type_keys(&mut app, b, 1, "12");
        keys(&mut app, b, &["right"]);
        common::type_keys(&mut app, b, 1, "34");
        assert_eq!(app.window_rows(1), ["12a34b"]);
        keys(&mut app, b, &["ctrl+z"]);
        assert_eq!(app.window_rows(1), ["12ab"]);
        keys(&mut app, b, &["ctrl+z"]);
        assert_eq!(app.window_rows(1), ["ab"]);
    }
);

run!(
    copy_cut_paste_round_trip_through_the_shell_clipboard,
    "alpha beta",
    |b, rt, app, file| {
        keys(&mut app, b, &["ctrl+shift+right", "ctrl+x"]);
        assert_eq!(app.window_rows(1), [" beta"]);
        keys(&mut app, b, &["end", "ctrl+v"]);
        assert_eq!(app.window_rows(1), [" betaalpha"]);
        // a cut with nothing selected takes nothing, as a copy does
        keys(&mut app, b, &["ctrl+x"]);
        assert_eq!(app.window_rows(1), [" betaalpha"]);
        keys(&mut app, b, &["ctrl+z"]);
        assert_eq!(app.window_rows(1), [" beta"]);
    }
);

run!(
    a_paste_of_many_lines_is_one_undo,
    "end",
    |b, rt, app, file| {
        common::type_keys(&mut app, b, 1, "a");
        common::set_clipboard("1\r\n2\n3\n");
        keys(&mut app, b, &["ctrl+v"]);
        assert_eq!(app.window_rows(1), ["a1", "2", "3", "end"]);
        at(&mut app, 4, 1);
        keys(&mut app, b, &["ctrl+z"]);
        assert_eq!(app.window_rows(1), ["aend"]);
    }
);

run!(
    keys_after_a_paste_in_one_turn_come_after_it,
    "",
    |b, rt, app, file| {
        common::set_clipboard("mid");
        for chord in ["a", "ctrl+v", "b", "ctrl+v", "c"] {
            app.queue_key(1, lykill::parse_chord(chord).unwrap()[0]);
        }
        common::turn(&mut app, b, 1);
        assert_eq!(app.window_rows(1), ["amidbmidc"]);
    }
);

run!(
    composed_text_is_no_edit_until_it_is_accepted_and_then_one,
    "one",
    |b, rt, app, file| {
        common::type_keys(&mut app, b, 1, "a");
        keys(&mut app, b, &["ctrl+z"]);
        common::compose(&mut app, b, 1, false, "\u{304B}\u{306A}");
        assert!(app.unsaved_tabs().is_empty());
        common::compose(&mut app, b, 1, true, "\u{4EEE}\u{540D}");
        assert_eq!(app.window_rows(1), ["\u{4EEE}\u{540D}one"]);
        assert_eq!(app.unsaved_tabs(), ["long.txt"]);
        // the input method takes back what it has put in
        common::delete_surrounding(&mut app, b, 1, 3, 0);
        assert_eq!(app.window_rows(1), ["\u{4EEE}one"]);
        keys(&mut app, b, &["ctrl+z", "ctrl+z"]);
        assert_eq!(app.window_rows(1), ["one"]);
    }
);

run!(
    the_ime_cursor_rect_follows_the_caret,
    "one\ntwo",
    |b, rt, app, file| {
        let caret = |app: &mut App| {
            common::turn_only(app, b);
            common::told()
                .into_iter()
                .filter_map(|t| match t {
                    Told::Caret(1, r) => Some(r),
                    _ => None,
                })
                .next_back()
                .expect("the input method hears of the caret")
        };
        let first = caret(&mut app);
        common::type_keys(&mut app, b, 1, "abcd");
        let right = caret(&mut app);
        assert!(
            right[0] > first[0] + 20 && right[1] == first[1],
            "{first:?} {right:?}"
        );
        keys(&mut app, b, &["down"]);
        let down = caret(&mut app);
        assert!(down[1] >= right[1] + 20, "{right:?} {down:?}");
        assert_eq!(app.window_rows(1), ["abcdone", "two"]);
    }
);

#[test]
fn two_panes_and_two_windows_show_one_text_and_keep_their_own_cursors() {
    saman::entry(|b| {
        let rt = pool();
        let dir = tempfile::tempdir().unwrap();
        let (stub, mut app, file) = file_of(b, &rt, dir.path(), "one\ntwo\nthree");
        app.split_file_tab(1, &file).unwrap();
        app.add_window(2, (1440, 900), 120);
        common::configure(&mut app, 2, (1440, 900));
        app.pin_file_tab(2, &file).unwrap();
        common::draw(&mut app, b, 1);
        common::draw(&mut app, b, 2);
        let both = views(&mut app);
        assert_eq!(both.len(), 2);
        common::click(&mut app, b, 1, start_of(both[1], 2));
        common::click(&mut app, b, 1, start_of(both[0], 0));
        common::type_keys(&mut app, b, 1, "A");
        keys(&mut app, b, &["enter"]);
        common::draw(&mut app, b, 2);
        let text = ["A", "one", "two", "three"];
        assert_eq!(app.window_rows(1), [text, text].concat());
        assert_eq!(app.window_rows(2), text);
        // the other pane's cursor stays before "three", which moved down
        common::draw(&mut app, b, 1);
        let status = |app: &mut App, os| app.window_text(os);
        assert!(status(&mut app, 2).contains("Ln 1, Col 1"));
        assert!(status(&mut app, 2).contains("Not saved"));
        common::click(&mut app, b, 1, end_of(both[1], 3));
        common::type_keys(&mut app, b, 1, "!");
        common::draw(&mut app, b, 2);
        assert_eq!(app.window_rows(2)[3], "three!");
        drop((stub, app, rt));
    })
    .unwrap();
}

#[test]
fn a_restart_brings_the_unsaved_text_and_its_undo_back_with_one_notice() {
    saman::entry(|b| {
        let rt = pool();
        let dir = tempfile::tempdir().unwrap();
        let (stub, mut app, file) = in_file(b, &rt, dir.path(), "one\ntwo");
        common::type_keys(&mut app, b, 1, "my ");
        assert_eq!(app.window_rows(1), ["my one", "two"]);
        app.keep_unsaved(b).unwrap();
        drop(app);
        let mut app = app_at(b, &rt, dir.path(), stub.socket());
        common::configure(&mut app, 1, (1440, 900));
        app.open_now(b, file.parent().unwrap()).unwrap();
        // the file has its tab again, with its text
        until_app(b, &rt, &mut app, |app| {
            app.window_rows(1) == ["my one", "two"]
        });
        assert_eq!(app.unsaved_tabs(), ["long.txt"]);
        assert_eq!(
            titled(&app, "1 file is not saved"),
            [(
                "1 file is not saved".to_owned(),
                "Your text from the last time is back.".to_owned()
            )]
        );
        assert_eq!(on_disk(b, &file), "one\ntwo");
        at(&mut app, 1, 4);
        keys(&mut app, b, &["ctrl+z"]);
        rows_are(b, &rt, &mut app, &["one", "two"]);
        drop((stub, app, rt));
    })
    .unwrap();
}

run!(
    closing_a_tab_asks_nothing_and_keeps_the_text,
    "one",
    |b, rt, app, file| {
        common::type_keys(&mut app, b, 1, "my ");
        assert_eq!(app.unsaved_tabs(), ["long.txt"]);
        app.intent(1, |d, w| {
            let tab = d.active_tab(w).expect("the tab");
            d.close(tab, smidja::Origin::User)
        })
        .expect("the tab closes");
        common::turn(&mut app, b, 1);
        assert!(app.unsaved_tabs().is_empty());
        app.pin_file_tab(1, &file).unwrap();
        // the text is there: no read, so no wake comes, only the frame of the tab that opened
        common::draw(&mut app, b, 1);
        rows_are(b, &rt, &mut app, &["my one"]);
        assert_eq!(app.unsaved_tabs(), ["long.txt"]);
        // its undo is there too
        let view = views(&mut app)[0];
        common::click(&mut app, b, 1, start_of(view, 0));
        keys(&mut app, b, &["ctrl+z"]);
        assert_eq!(app.window_rows(1), ["one"]);
    }
);

run!(
    closing_a_window_asks_nothing_and_another_one_says_it_once,
    "one",
    |b, rt, app, file| {
        app.add_window(2, (1440, 900), 120);
        common::configure(&mut app, 2, (1440, 900));
        common::draw(&mut app, b, 2);
        common::type_keys(&mut app, b, 1, "my ");
        common::press(&mut app, b, 2, "window.close", None);
        assert!(
            notices(&app).is_empty(),
            "window 2 showed no file: {:?}",
            notices(&app)
        );
        app.add_window(3, (1440, 900), 120);
        common::configure(&mut app, 3, (1440, 900));
        common::draw(&mut app, b, 3);
        app.press(1, "window.close", None);
        common::turn(&mut app, b, 3);
        assert_eq!(
            titled(&app, "1 file is not saved"),
            [(
                "1 file is not saved".to_owned(),
                "You closed window 1. Your text is kept.".to_owned()
            )]
        );
        app.run_id(b, 3, "file.open-unsaved", serde_json::Value::Null);
        common::draw(&mut app, b, 3);
        assert_eq!(app.window_rows(3), ["my one"]);
    }
);

#[test]
fn a_file_that_is_no_text_of_the_editor_refuses_typing_with_one_notice() {
    saman::entry(|b| {
        let rt = pool();
        let dir = tempfile::tempdir().unwrap();
        let (stub, mut app, file) = started(b, &rt, dir.path(), ("a.txt", b"caf\xe9\nok\n", false));
        read_done(b, &rt, &mut app, &file);
        let view = views(&mut app)[0];
        common::click(&mut app, b, 1, start_of(view, 0));
        let before = app.window_rows(1);
        common::type_keys(&mut app, b, 1, "xy");
        keys(&mut app, b, &["enter", "backspace", "ctrl+v", "ctrl+x"]);
        assert_eq!(app.window_rows(1), before);
        let said = titled(&app, "This file is read only");
        assert_eq!(said.len(), 1, "{:?}", notices(&app));
        assert!(said[0].1.contains("UTF-8"), "{said:?}");
        drop((stub, app, rt));
    })
    .unwrap();
}

run!(
    the_end_of_a_save_wakes_an_editor_that_started_as_the_program_does,
    "one",
    |b, rt, app, file| {
        // the start makes the documents a second time: the wake of a save and the user's writer are in them too
        common::type_keys(&mut app, b, 1, "my ");
        keys(&mut app, b, &["ctrl+s"]);
        assert_eq!(app.saves_pending(), 1);
        until_app(b, &rt, &mut app, |app| app.saves_pending() == 0);
        assert_eq!(on_disk(b, &file), "my one");
        assert!(app.unsaved_tabs().is_empty());
        keys(&mut app, b, &["ctrl+z"]);
        assert_eq!(app.window_rows(1), ["one"], "the user's own step");
    }
);

run!(
    a_restart_of_the_chrome_keeps_the_text_its_undo_and_the_save,
    "one",
    |b, rt, app, file| {
        common::type_keys(&mut app, b, 1, "my ");
        app.start_chrome(b, drgnx::chrome::Mode::Shipped).unwrap();
        common::draw(&mut app, b, 1);
        rows_are(b, &rt, &mut app, &["my one"]);
        let view = views(&mut app)[0];
        common::click(&mut app, b, 1, start_of(view, 0));
        keys(&mut app, b, &["ctrl+z"]);
        assert_eq!(app.window_rows(1), ["one"]);
        keys(&mut app, b, &["ctrl+y"]);
        assert_eq!(app.window_rows(1), ["my one"]);
        save(b, &rt, &mut app);
        assert_eq!(on_disk(b, &file), "my one");
    }
);

/// A server that sends its problems by itself has none of a new text for a moment: the marks stay meanwhile.
#[test]
fn the_problems_stay_while_the_server_has_none_of_the_new_text() {
    saman::entry(|b| {
        let rt = pool();
        let dir = tempfile::tempdir().unwrap();
        let (mut stub, mut app, file) = started_holding(
            b,
            &rt,
            dir.path(),
            ("main.rs", b"one", false),
            &["lsp/diagnostics"],
        );
        read_done(b, &rt, &mut app, &file);
        // the question goes at a turn of the app, as the run loop makes one after each wake
        let asked_now = |app: &mut App| {
            common::turn(app, b, 1);
            app.problems_asked_for_test() > 0
        };
        until_app(b, &rt, &mut app, asked_now);
        let asked = rt.drive(crate::code::requested(&mut stub, "lsp/diagnostics"));
        let problem = json!({"path": file, "line": 0, "column": 0, "end_line": 0, "end_column": 1,
            "severity": "error", "message": "made", "source": null});
        stub.push(&json!({"id": asked["id"], "result":
            {"server": "s", "view": 1, "problems": [problem]}}));
        until_app(b, &rt, &mut app, |app| {
            app.problem_counts_for_test(1) == (1, 0)
        });
        common::type_keys(&mut app, b, 1, "x");
        save(b, &rt, &mut app);
        until_app(b, &rt, &mut app, asked_now);
        let asked = rt.drive(crate::code::requested(&mut stub, "lsp/diagnostics"));
        stub.push(&json!({"id": asked["id"], "result":
            {"server": "s", "view": 2, "problems": [], "pending": true}}));
        until_app(b, &rt, &mut app, |app| app.problems_asked_for_test() == 0);
        assert_eq!(app.problem_counts_for_test(1), (1, 0));
        drop((stub, app, rt));
    })
    .unwrap();
}

#[test]
fn typing_makes_no_hub_call() {
    saman::entry(|b| {
        let rt = pool();
        let dir = tempfile::tempdir().unwrap();
        let (mut stub, mut app, _file) = in_file(b, &rt, dir.path(), "one");
        while stub.try_next().is_some() {}
        common::type_keys(&mut app, b, 1, "hello");
        keys(&mut app, b, &["enter", "ctrl+z", "ctrl+y", "backspace"]);
        assert_eq!(app.window_rows(1), ["helloone"]);
        // the subscription and the problems of a file that was just shown go out by themselves, maybe after the drain
        while let Some(sent) = stub.try_next() {
            let method = sent["method"].as_str().unwrap_or_default();
            assert!(
                ["bus/subscribe", "lsp/diagnostics"].contains(&method),
                "{method}"
            );
        }
        drop((stub, app, rt));
    })
    .unwrap();
}
