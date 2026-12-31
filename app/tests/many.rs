//! Several cursors in a file: how they are made, what a key does at each of them, and what the user sees of them
//! (docs/develop/text-pane.md, "Several cursors"). test-pattern: real socket (the stub hub of `erindi::stub`); the files
//! are real ones in a temp folder, the keys and the pointer come in as records and queued keys, and what the user sees is
//! read from the app's window.

use drgnx::frame::App;
use skel::event::{NHSHELL_MOD_ALT, NHSHELL_MOD_SHIFT, Record, ShellEvent};
use std::path::Path;

use crate::common::{self, Told};
use crate::cursor::{at, copy, end_of, in_file, keys, start_of};
use crate::explorer::{click_row, opened, pool, tree};
use crate::pane::{notices, read_done, until_app};
use crate::thumb::{button, motion, press_at, views};
use crate::typing::{run, titled};

/// How many cursors the status bar says.
#[track_caller]
fn count(app: &mut App, want: usize) {
    let text = app.window_text(1);
    let got = text
        .split(" cursors")
        .next()
        .filter(|s| s.len() < text.len());
    let got = got.map(|s| {
        let digits: Vec<char> = s.chars().rev().take_while(char::is_ascii_digit).collect();
        digits.into_iter().rev().collect::<String>()
    });
    let want = (want > 1).then(|| want.to_string());
    assert_eq!(got, want, "{text}");
}

fn mods(app: &mut App, mods: u32) {
    app.step(Record::new(ShellEvent::Modifiers { mods }, 1, 0))
        .expect("the modifiers");
}

/// Where the caret of column COL (from 1) of the first line is, from left to right. The cursor is there then.
fn x_of(app: &mut App, b: &saman::Blocking, col: usize) -> f32 {
    keys(app, b, &["ctrl+home"]);
    for _ in 1..col {
        keys(app, b, &["right"]);
    }
    // the input method hears of the caret that the last frame drew
    common::turn_only(app, b);
    common::told()
        .into_iter()
        .filter_map(|t| match t {
            Told::Caret(1, r) => Some(r[0] as f32),
            _ => None,
        })
        .next_back()
        .expect("the input method hears of the caret")
}

const THREE: &str = "one two\nthree four\nfive six";

run!(each_move_acts_on_all_cursors, THREE, |b, rt, app, file| {
    keys(&mut app, b, &["alt+shift+down", "ctrl+alt+down"]);
    count(&mut app, 3);
    at(&mut app, 3, 1);
    keys(&mut app, b, &["ctrl+right"]);
    common::type_keys(&mut app, b, 1, "|");
    assert_eq!(app.window_rows(1), ["one| two", "three| four", "five| six"]);
    keys(&mut app, b, &["end", "shift+left"]);
    assert_eq!(copy(&mut app, b), ["o\nr\nx"]);
    common::type_keys(&mut app, b, 1, "!");
    assert_eq!(app.window_rows(1), ["one| tw!", "three| fou!", "five| si!"]);
    keys(&mut app, b, &["home", "delete", "right", "backspace"]);
    assert_eq!(app.window_rows(1), ["e| tw!", "ree| fou!", "ve| si!"]);
    // one step each, and the cursors come back with the text
    keys(&mut app, b, &["escape"]);
    count(&mut app, 1);
    keys(&mut app, b, &["ctrl+z", "ctrl+z", "ctrl+z"]);
    assert_eq!(app.window_rows(1), ["one| two", "three| four", "five| six"]);
    count(&mut app, 3);
    keys(&mut app, b, &["ctrl+z"]);
    assert_eq!(app.window_rows(1), ["one two", "three four", "five six"]);
    count(&mut app, 3);
    assert!(app.unsaved_tabs().is_empty());
});

run!(
    up_and_down_keep_the_column_that_each_cursor_wants,
    "abcdef\nab\nabcdef\nabcd\nabcdef",
    |b, rt, app, file| {
        // one cursor in column 5, one in column 6
        let view = views(&mut app)[0];
        let x = x_of(&mut app, b, 6);
        keys(&mut app, b, &["left"]);
        mods(&mut app, NHSHELL_MOD_ALT);
        common::click(&mut app, b, 1, (x, start_of(view, 2).1));
        mods(&mut app, 0);
        count(&mut app, 2);
        at(&mut app, 3, 6);
        keys(&mut app, b, &["down", "down"]);
        common::type_keys(&mut app, b, 1, "|");
        assert_eq!(
            app.window_rows(1),
            ["abcdef", "ab", "abcd|ef", "abcd", "abcde|f"]
        );
    }
);

run!(
    alt_click_on_a_cursor_takes_it_away_but_never_the_last_one,
    THREE,
    |b, rt, app, file| {
        let view = views(&mut app)[0];
        keys(&mut app, b, &["alt+shift+down", "alt+shift+down"]);
        mods(&mut app, NHSHELL_MOD_ALT);
        // the main one, with a drag that selects nothing
        press_at(&mut app, 1, start_of(view, 2));
        motion(&mut app, 1, end_of(view, 1));
        button(&mut app, 1, end_of(view, 1), false);
        common::turn(&mut app, b, 1);
        count(&mut app, 2);
        at(&mut app, 2, 1);
        assert!(copy(&mut app, b).is_empty());
        common::click(&mut app, b, 1, start_of(view, 0));
        count(&mut app, 1);
        common::click(&mut app, b, 1, start_of(view, 1));
        count(&mut app, 1);
        mods(&mut app, 0);
        common::type_keys(&mut app, b, 1, "x");
        assert_eq!(app.window_rows(1), ["one two", "xthree four", "five six"]);
    }
);

run!(
    cursors_that_meet_become_one,
    "ab\ncd",
    |b, rt, app, file| {
        keys(&mut app, b, &["alt+shift+down"]);
        count(&mut app, 2);
        keys(&mut app, b, &["ctrl+home"]);
        count(&mut app, 1);
        common::type_keys(&mut app, b, 1, "x");
        assert_eq!(app.window_rows(1), ["xab", "cd"]);
        // two selections that only touch stay two; one that grows into the other joins it
        keys(&mut app, b, &["ctrl+home", "alt+shift+down", "shift+down"]);
        count(&mut app, 2);
        keys(&mut app, b, &["shift+down"]);
        count(&mut app, 1);
        assert_eq!(copy(&mut app, b), ["xab\ncd"]);
    }
);

run!(
    a_column_selection_is_one_selection_for_each_row_that_reaches_the_column,
    "abcdef\nab\nabcdefgh\n\nabcdef",
    |b, rt, app, file| {
        let view = views(&mut app)[0];
        let (from, to) = (x_of(&mut app, b, 4), x_of(&mut app, b, 6));
        let row = |n| start_of(view, n).1;
        mods(&mut app, NHSHELL_MOD_ALT | NHSHELL_MOD_SHIFT);
        press_at(&mut app, 1, (from + 1.0, row(0)));
        motion(&mut app, 1, (to + 1.0, row(4)));
        button(&mut app, 1, (to + 1.0, row(4)), false);
        mods(&mut app, 0);
        common::turn(&mut app, b, 1);
        count(&mut app, 3);
        assert_eq!(copy(&mut app, b), ["de\nde\nde"]);
        common::type_keys(&mut app, b, 1, "x");
        assert_eq!(app.window_rows(1), ["abcxf", "ab", "abcxfgh", "", "abcxf"]);
        keys(&mut app, b, &["ctrl+z"]);
        assert_eq!(app.window_rows(1)[2], "abcdefgh");
    }
);

run!(
    paste_gives_one_part_to_each_cursor_when_the_counts_are_equal,
    THREE,
    |b, rt, app, file| {
        keys(&mut app, b, &["alt+shift+down", "alt+shift+down"]);
        keys(
            &mut app,
            b,
            &["ctrl+shift+right", "ctrl+x", "end", "ctrl+v"],
        );
        assert_eq!(app.window_rows(1), [" twoone", " fourthree", " sixfive"]);
        keys(&mut app, b, &["ctrl+z"]);
        assert_eq!(app.window_rows(1), [" two", " four", " six"]);
        // another number of rows: each cursor gets all of it
        common::set_clipboard("-+");
        // Home goes to the first letter, and from there to the start
        keys(&mut app, b, &["home", "home", "ctrl+v"]);
        assert_eq!(app.window_rows(1), ["-+ two", "-+ four", "-+ six"]);
        // a row for each, from another program
        common::set_clipboard("1\n2\n3\n");
        keys(&mut app, b, &["home", "ctrl+v"]);
        assert_eq!(app.window_rows(1), ["1-+ two", "2-+ four", "3-+ six"]);
    }
);

run!(
    a_composed_text_goes_to_all_cursors_as_one_step,
    "a\nb",
    |b, rt, app, file| {
        keys(&mut app, b, &["alt+shift+down"]);
        common::compose(&mut app, b, 1, false, "\u{304B}");
        assert!(app.unsaved_tabs().is_empty());
        common::compose(&mut app, b, 1, true, "\u{4EEE}");
        assert_eq!(app.window_rows(1), ["\u{4EEE}a", "\u{4EEE}b"]);
        keys(&mut app, b, &["ctrl+z"]);
        assert_eq!(app.window_rows(1), ["a", "b"]);
        count(&mut app, 2);
    }
);

run!(
    cursor_undo_gives_the_last_cursors_back_and_an_edit_clears_it,
    THREE,
    |b, rt, app, file| {
        keys(&mut app, b, &["alt+shift+down", "alt+shift+down", "end"]);
        keys(&mut app, b, &["ctrl+u"]);
        count(&mut app, 3);
        at(&mut app, 3, 1);
        keys(&mut app, b, &["ctrl+u"]);
        count(&mut app, 2);
        at(&mut app, 2, 1);
        common::type_keys(&mut app, b, 1, "x");
        keys(&mut app, b, &["ctrl+u"]);
        count(&mut app, 2);
        at(&mut app, 2, 2);
        assert_eq!(app.window_rows(1), ["xone two", "xthree four", "five six"]);
    }
);

run!(
    two_panes_keep_their_own_cursors,
    &crate::thumb::numbered_lines(200),
    |b, rt, app, file| {
        app.split_file_tab(1, &file).unwrap();
        common::draw(&mut app, b, 1);
        let both = views(&mut app);
        common::click(&mut app, b, 1, end_of(both[1], 2));
        common::click(&mut app, b, 1, start_of(both[0], 0));
        keys(&mut app, b, &["alt+shift+down"]);
        count(&mut app, 2);
        keys(&mut app, b, &["enter"]);
        // the thumb of the other pane: its cursor went down with its text
        let bar = (both[1].x.0 + both[1].w.0 - 6.0, both[1].y.0 + 5.0);
        common::click(&mut app, b, 1, bar);
        count(&mut app, 1);
        at(&mut app, 5, 7);
    }
);

run!(
    more_than_the_limit_changes_nothing_and_says_so,
    &"a\n".repeat(10_001),
    |b, rt, app, file| {
        keys(&mut app, b, &["shift+right", "alt+f3"]);
        assert_eq!(
            titled(&app, "No cursors were added"),
            [(
                "No cursors were added".to_owned(),
                "\u{201c}a\u{201d} is in this file 10,001 times. The limit is 10,000 cursors (editor.cursor.most)."
                    .to_owned()
            )]
        );
        count(&mut app, 1);
        assert_eq!(copy(&mut app, b), ["a"]);
        keys(&mut app, b, &["ctrl+a", "alt+shift+i"]);
        assert_eq!(
            titled(&app, "No cursors were added")[0].1,
            "This asks for 10,001 cursors. The limit is 10,000 cursors (editor.cursor.most)."
        );
        count(&mut app, 1);
        assert_eq!(copy(&mut app, b)[0].len(), 20_002);
    }
);

run!(
    the_next_match_of_a_word_is_a_whole_word,
    "foo bar foo barfoo\nfoo",
    |b, rt, app, file| {
        keys(&mut app, b, &["ctrl+d"]);
        assert_eq!(copy(&mut app, b), ["foo"]);
        keys(&mut app, b, &["ctrl+d"]);
        count(&mut app, 2);
        at(&mut app, 1, 12);
        keys(&mut app, b, &["ctrl+d", "ctrl+d"]);
        count(&mut app, 3);
        common::type_keys(&mut app, b, 1, "x");
        assert_eq!(app.window_rows(1), ["x bar x barfoo", "x"]);
        keys(&mut app, b, &["ctrl+z", "escape", "escape", "ctrl+home"]);
        // the skip leaves the place out
        keys(&mut app, b, &["ctrl+d", "ctrl+d", "ctrl+k", "ctrl+d"]);
        count(&mut app, 2);
        common::type_keys(&mut app, b, 1, "y");
        assert_eq!(app.window_rows(1), ["y bar foo barfoo", "y"]);
        keys(&mut app, b, &["ctrl+z", "escape", "escape"]);
        // a selection is looked for as it is, also in a word
        keys(&mut app, b, &["ctrl+home", "shift+end", "home"]);
        keys(&mut app, b, &["shift+right", "shift+right", "alt+f3"]);
        count(&mut app, 4);
    }
);

run!(
    escape_leaves_the_main_cursor_and_then_ends_its_selection,
    THREE,
    |b, rt, app, file| {
        keys(&mut app, b, &["shift+down", "shift+down", "shift+end"]);
        keys(&mut app, b, &["alt+shift+i", "shift+home"]);
        count(&mut app, 3);
        assert_eq!(copy(&mut app, b), [THREE]);
        keys(&mut app, b, &["escape"]);
        count(&mut app, 1);
        assert_eq!(copy(&mut app, b), ["five six"]);
        keys(&mut app, b, &["escape"]);
        assert!(copy(&mut app, b).is_empty());
    }
);

run!(
    the_status_bar_says_how_many_cursors_are_outside_the_view,
    &crate::thumb::numbered_lines(1500),
    |b, rt, app, file| {
        keys(&mut app, b, &["ctrl+a", "alt+shift+i"]);
        let text = app.window_text(1);
        let said = text.split("1,500 cursors").nth(1).expect("the count");
        let said = said.trim_start_matches([' ', ',']);
        let outside = said.split(' ').next().unwrap().replace(',', "");
        let outside: usize = outside.parse().expect(said);
        let rows = app.window_rows(1).len();
        assert!(
            (1500 - rows..1500).contains(&outside),
            "{outside} of 1500 with {rows} rows"
        );
        keys(&mut app, b, &["escape"]);
        count(&mut app, 1);
    }
);

#[test]
fn a_key_in_a_preview_tab_keeps_the_tab() {
    saman::entry(|b| {
        let rt = pool();
        let dir = tempfile::tempdir().unwrap();
        let files = tree(&[], &["one.rs", "two.rs"]);
        let (stub, mut app, root) = opened(b, &rt, dir.path(), files);
        let show = |app: &mut App, name: &str| {
            let file = root.join(name);
            eitri::fs::write(b, &file, name).unwrap();
            click_row(b, app, name);
            read_done(b, &rt, app, &file);
        };
        show(&mut app, "one.rs");
        let view = views(&mut app)[0];
        common::click(&mut app, b, 1, start_of(view, 0));
        common::type_keys(&mut app, b, 1, "x");
        show(&mut app, "two.rs");
        assert_eq!(app.window_rows(1), ["two.rs"]);
        assert_eq!(app.unsaved_tabs(), ["one.rs"], "the tab is there");
        assert!(notices(&app).is_empty(), "{:?}", notices(&app));
        drop((stub, app, rt));
    })
    .unwrap();
}

/// What the keys CHORDS cost on this thread, with the frame that shows them: the pieces of the text that the app reads, the
/// places that it carries through edits, and the cursors that it looks at.
fn costs(app: &mut App, b: &saman::Blocking, chords: &[&str]) -> [u64; 3] {
    let now = || [vefr::reads(), vefr::carries(), skjal::walked()];
    let before = now();
    keys(app, b, chords);
    let after = now();
    [0, 1, 2].map(|i| after[i] - before[i])
}

/// An editor with a file of LINES lines, MARKED of them with the word `mark`, the cursor in the middle of it, one key
/// pressed.
fn warm(
    b: &saman::Blocking,
    rt: &saman::Executor,
    dir: &Path,
    (lines, marked): (usize, usize),
) -> (crate::explorer::Wire, App) {
    let text: String = (0..lines)
        .map(|n| match n % (lines / marked) {
            0 => "    let value = mark(12); // of it\n",
            _ => "    let value = other(1); // of it\n",
        })
        .collect();
    let (stub, mut app, _file) = in_file(b, rt, dir, &text);
    let line = serde_json::json!({ "line": lines / 2 });
    app.run_id(b, 1, "view.goto-line", line);
    common::draw(&mut app, b, 1);
    keys(&mut app, b, &["right", "x"]);
    (stub, app)
}

const KEYS: [&str; 14] = [
    "a",
    "backspace",
    "delete",
    "enter",
    "tab",
    "shift+tab",
    "ctrl+backspace",
    "down",
    "shift+up",
    "ctrl+right",
    "alt+down",
    "ctrl+shift+k",
    "ctrl+z",
    "ctrl+y",
];

#[test]
fn a_key_reads_as_much_of_a_long_file_as_of_a_short_one() {
    saman::entry(|b| {
        let rt = pool();
        let dirs = [(); 2].map(|()| tempfile::tempdir().unwrap());
        let (stub, mut short) = warm(b, &rt, dirs[0].path(), (1_000, 1));
        let (wire, mut long) = warm(b, &rt, dirs[1].path(), (100_000, 1));
        for key in KEYS {
            let [few, ..] = costs(&mut short, b, &[key]);
            let [many, ..] = costs(&mut long, b, &[key]);
            assert!(few > 0, "{key} reads nothing");
            // the long file is 1,900 pages: a key that walks over it reads more than that
            assert!(
                many <= few + few / 2 + 32,
                "{key} reads {many} pieces of the long file, {few} of the short one"
            );
        }
        drop((stub, short, wire, long, rt));
    })
    .unwrap();
}

#[test]
fn a_thousand_cursors_are_one_step_and_each_costs_as_much_as_one_of_a_hundred() {
    saman::entry(|b| {
        let rt = pool();
        let dirs = [(); 2].map(|()| tempfile::tempdir().unwrap());
        let mut cost = Vec::new();
        for (dir, cursors) in dirs.iter().zip([100, 1_000]) {
            let (stub, mut app) = warm(b, &rt, dir.path(), (100_000, cursors));
            // the word of the first line, and then each place of it
            keys(&mut app, b, &["ctrl+home", "end"]);
            keys(&mut app, b, &["left"; 14]);
            keys(&mut app, b, &["ctrl+shift+left", "alt+f3"]);
            until_app(b, &rt, &mut app, |app| !app.is_looking());
            assert_eq!(copy(&mut app, b)[0].len(), cursors * 5 - 1);
            let mut one = Vec::new();
            for key in KEYS {
                one.push(costs(&mut app, b, &[key]));
            }
            cost.push(one);
            drop((stub, app));
        }
        for ((key, few), many) in KEYS.iter().zip(&cost[0]).zip(&cost[1]) {
            for (what, (few, many)) in ["pieces", "places", "cursors"]
                .iter()
                .zip(few.iter().zip(many))
            {
                assert!(
                    *many <= few * 12 + 100,
                    "{key}: {many} {what} with 1,000 cursors, {few} with 100"
                );
            }
        }
        drop(rt);
    })
    .unwrap();
}

#[test]
fn a_look_through_a_large_file_is_not_on_the_ui_thread_and_an_old_one_counts_for_nothing() {
    saman::entry(|b| {
        let rt = pool();
        let dir = tempfile::tempdir().unwrap();
        let (stub, mut app) = warm(b, &rt, dir.path(), (100_000, 20));
        let to_the_word = |app: &mut App| {
            keys(app, b, &["escape", "escape", "ctrl+home", "end"]);
            keys(app, b, &["left"; 14]);
        };
        let ends = |app: &mut App| until_app(b, &rt, app, |app| !app.is_looking());
        to_the_word(&mut app);
        // the file is 1,900 pages
        let before = vefr::reads();
        keys(&mut app, b, &["alt+f3"]);
        let read = vefr::reads() - before;
        assert!(read < 300, "{read} pieces of text");
        ends(&mut app);
        count(&mut app, 20);
        // each of the keys counts, also the ones that come while the first one looks
        to_the_word(&mut app);
        keys(&mut app, b, &["ctrl+d", "ctrl+d", "ctrl+d", "ctrl+d"]);
        ends(&mut app);
        count(&mut app, 4);
        // the cursor went on before the answer came
        to_the_word(&mut app);
        for id in ["cursor.all-matches", "cursor.right"] {
            app.run_id(b, 1, id, serde_json::Value::Null);
        }
        assert!(app.is_looking());
        ends(&mut app);
        count(&mut app, 1);
        drop((stub, app, rt));
    })
    .unwrap();
}
