//! The keys that know lines and words: Tab and Shift+Tab, Enter with the indent, the deletes of a word and of the rest of
//! a line, and the commands on whole lines (docs/develop/text-pane.md, "Lines"). test-pattern: real socket (the stub hub of
//! `erindi::stub`); the file is a real one in a temp folder, and what the user sees is read from the app's window.

use drgnx::frame::App;

use crate::common;
use crate::cursor::{at, copy, in_file, keys};
use crate::explorer::pool;
use crate::typing::{on_disk, run, save};

/// The whole text of the file, as the clipboard gets it.
fn all(app: &mut App, b: &saman::Blocking) -> String {
    keys(app, b, &["ctrl+a"]);
    copy(app, b).pop().unwrap_or_default()
}

/// A text, the keys from its start, the text after them, and the line and column of the main cursor.
type Case = (
    &'static str,
    &'static [&'static str],
    &'static str,
    (usize, usize),
);

/// Each of CASES in the one file of APP; one undo of the last key gives the text before it back.
fn check(app: &mut App, b: &saman::Blocking, cases: &[Case]) {
    for (text, chords, want, (line, col)) in cases {
        keys(app, b, &["escape", "escape", "ctrl+a", "backspace"]);
        common::set_clipboard(text);
        keys(app, b, &["ctrl+v", "ctrl+home"]);
        keys(app, b, chords);
        at(app, *line, *col);
        keys(app, b, &["escape", "escape"]);
        assert_eq!(all(app, b), *want, "{chords:?} on {text:?}");
        if want != text {
            keys(app, b, &["ctrl+z"]);
            assert_eq!(all(app, b), *text, "the undo of {chords:?} on {text:?}");
        }
    }
}

run!(
    tab_goes_to_the_next_level_and_shift_tab_takes_one_away,
    "",
    |b, rt, app, file| {
        check(
            &mut app,
            b,
            &[
                ("ab", &["right", "tab"], "a   b", (1, 5)),
                // two spaces are a level of this file
                ("x\n  y", &["tab"], "  x\n  y", (1, 3)),
                ("x\n\ty", &["end", "tab"], "x\t\n\ty", (1, 3)),
                // the lines of a selection, but not the empty one and not the one that only starts in it
                (
                    "  a\n\n  b\nc",
                    &["shift+down", "shift+down", "shift+down", "tab"],
                    "    a\n\n    b\nc",
                    (4, 1),
                ),
                (
                    "      a\n    b",
                    &["end", "shift+tab"],
                    "    a\n    b",
                    (1, 6),
                ),
                ("a\n    b", &["shift+tab"], "a\n    b", (1, 1)),
                ("a\n    b", &["ctrl+]"], "    a\n    b", (1, 5)),
                ("    a", &["end", "ctrl+["], "a", (1, 2)),
                // a tab that goes over the level before gives way to blanks
                (
                    "a\n   b\n      c\n\td",
                    &["ctrl+end", "shift+tab"],
                    "a\n   b\n      c\n   d",
                    (4, 5),
                ),
            ],
        );
    }
);

run!(
    enter_keeps_the_indent_and_opens_a_pair_of_brackets,
    "",
    |b, rt, app, file| {
        check(
            &mut app,
            b,
            &[
                ("    a", &["end", "enter"], "    a\n    ", (2, 5)),
                ("  a b", &["end", "left", "enter"], "  a \n  b", (2, 3)),
                ("  ab", &["ctrl+home", "enter"], "\n  ab", (2, 1)),
                (
                    "f() {}",
                    &["end", "left", "enter"],
                    "f() {\n    \n}",
                    (2, 5),
                ),
                (
                    "  f()",
                    &["end", "left", "enter"],
                    "  f(\n    \n  )",
                    (2, 5),
                ),
                ("(}", &["right", "enter"], "(\n}", (2, 1)),
                // nothing after the bracket in its line
                ("  if (\nx", &["end", "enter"], "  if (\n    \nx", (2, 5)),
                // a line with only blanks keeps none of them
                ("  a\n  ", &["ctrl+end", "enter"], "  a\n\n  ", (3, 3)),
                (
                    "a\n    \nb",
                    &["down", "end", "enter"],
                    "a\n\n    \nb",
                    (3, 5),
                ),
            ],
        );
    }
);

run!(
    a_word_and_the_rest_of_a_line_go_with_one_key,
    "",
    |b, rt, app, file| {
        check(
            &mut app,
            b,
            &[
                ("one two", &["end", "ctrl+backspace"], "one ", (1, 5)),
                ("one two", &["ctrl+delete"], " two", (1, 1)),
                ("one two", &["shift+right", "ctrl+delete"], "ne two", (1, 1)),
                (
                    "one two\nx",
                    &["ctrl+right", "ctrl+k", "ctrl+k"],
                    "one\nx",
                    (1, 4),
                ),
                // at the end of a line the line end goes
                ("a\nb", &["end", "ctrl+k", "ctrl+k"], "ab", (1, 2)),
                ("a\nb", &["down", "ctrl+backspace"], "ab", (1, 2)),
            ],
        );
    }
);

run!(
    whole_lines_go_move_and_are_copied,
    "",
    |b, rt, app, file| {
        check(
            &mut app,
            b,
            &[
                ("a\nb\nc", &["down", "ctrl+shift+k"], "a\nc", (2, 1)),
                ("a\nb", &["down", "ctrl+shift+k"], "a", (1, 1)),
                ("a\nb\nc", &["alt+down"], "b\na\nc", (2, 1)),
                ("a\nb", &["end", "alt+down"], "b\na", (2, 2)),
                ("a\nb", &["down", "end", "alt+up"], "b\na", (1, 2)),
                ("a\nb", &["down", "alt+down"], "a\nb", (2, 1)),
                ("a\nb", &["alt+up"], "a\nb", (1, 1)),
                (
                    "ab\nc",
                    &["right", "ctrl+shift+alt+down"],
                    "ab\nab\nc",
                    (2, 2),
                ),
                (
                    "ab\nc",
                    &["right", "ctrl+shift+alt+up"],
                    "ab\nab\nc",
                    (1, 2),
                ),
                ("a\n  b\nc", &["ctrl+k", "j"], "a b\nc", (1, 2)),
                ("a", &["ctrl+k", "j"], "a", (1, 1)),
                ("  a\nb", &["end", "ctrl+enter"], "  a\n  \nb", (2, 3)),
                ("  a\nb", &["end", "ctrl+shift+enter"], "  \n  a\nb", (1, 3)),
            ],
        );
    }
);

/// A second cursor in the line below.
const TWO: &str = "alt+shift+down";

run!(
    the_line_keys_act_once_on_each_line_of_all_cursors,
    "",
    |b, rt, app, file| {
        check(
            &mut app,
            b,
            &[
                ("a\nb\nc", &[TWO, "ctrl+shift+k"], "c", (1, 1)),
                ("a\nb\nc", &[TWO, "alt+down"], "c\na\nb", (3, 1)),
                ("a\nb\nc", &[TWO, "tab"], "    a\n    b\nc", (2, 5)),
                ("a\nb\nc", &[TWO, "ctrl+enter"], "a\n\nb\n\nc", (4, 1)),
                (
                    "  a\n  b",
                    &[TWO, "end", "enter"],
                    "  a\n  \n  b\n  ",
                    (4, 3),
                ),
                (
                    "x\n  \n  \ny",
                    &["down", TWO, "end", "enter"],
                    "x\n\n  \n\n  \ny",
                    (5, 3),
                ),
                (
                    "a b\nc d",
                    &[TWO, "end", "ctrl+backspace"],
                    "a \nc ",
                    (2, 3),
                ),
                // both cursors in one line
                (
                    "a\nbc",
                    &["down", "right", "ctrl+alt+up", "shift+down", "ctrl+shift+k"],
                    "",
                    (1, 1),
                ),
            ],
        );
    }
);

run!(
    a_moved_line_keeps_the_line_ending_of_the_file,
    "a\r\nb",
    |b, rt, app, file| {
        keys(&mut app, b, &["alt+down", "ctrl+shift+alt+up"]);
        assert_eq!(app.unsaved_tabs(), ["long.txt"]);
        save(b, &rt, &mut app);
        assert_eq!(on_disk(b, &file), "b\r\na\r\na");
    }
);

run!(
    the_emacs_keys_edit_words_and_lines,
    "one two\nx",
    |b, rt, app, file| {
        app.use_profile("emacs").unwrap();
        keys(&mut app, b, &["alt+d"]);
        assert_eq!(app.window_rows(1), [" two", "x"]);
        keys(&mut app, b, &["ctrl+k"]);
        assert_eq!(app.window_rows(1), ["", "x"]);
        keys(&mut app, b, &["ctrl+k", "tab"]);
        assert_eq!(app.window_rows(1), ["    x"]);
        keys(&mut app, b, &["alt+down", "ctrl+shift+backspace"]);
        assert_eq!(app.window_rows(1), [""]);
    }
);

run!(
    f6_moves_the_focus_out_of_the_text_where_tab_is_an_indent,
    "one",
    |b, rt, app, file| {
        keys(&mut app, b, &["f6"]);
        common::type_keys(&mut app, b, 1, "x");
        assert_eq!(app.window_rows(1), ["one"]);
        keys(&mut app, b, &["shift+f6"]);
        common::type_keys(&mut app, b, 1, "y");
        assert_eq!(app.window_rows(1), ["yone"]);
    }
);
