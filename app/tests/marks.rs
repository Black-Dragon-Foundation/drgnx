//! What the user makes of the pieces: marks for a paste of several, a pin, a name, another text, and a copy that goes to the
//! end of the last one (docs/develop/clipboard.md). test-pattern: real socket (the stub hub of `erindi::stub`); the files are
//! real ones in a temp folder, the keys come in as queued keys, and what the user sees is read from the app's window.

use drgnx::frame::App;
use skra::pieces::PieceState;
use std::path::PathBuf;

use crate::common;
use crate::cursor::{in_file, keys, start_of};
use crate::explorer::pool;
use crate::pane::read_done;
use crate::thumb::views;
use crate::typing::run;

const OPEN: &str = "ctrl+alt+v";
const OLDER: &str = "ctrl+shift+v";
const TWO: &str = "alpha beta\ngamma";

fn texts(app: &App) -> Vec<String> {
    let rows = app.pieces().rows();
    rows.iter().map(|p| p.text.to_string()).collect()
}

fn is_pinned(app: &App, text: &str) -> bool {
    let rows = app.pieces().rows();
    let mut with = rows.iter().filter(|p| *p.text == *text);
    with.any(|p| p.state == PieceState::Pinned)
}

#[track_caller]
fn shows(app: &mut App, what: &str) {
    let all = app.window_text(1);
    assert!(all.contains(what), "no {what:?}: {all}");
}

#[track_caller]
fn hides(app: &mut App, what: &str) {
    let all = app.window_text(1);
    assert!(!all.contains(what), "{what:?}: {all}");
}

#[track_caller]
fn list_shows(app: &mut App, what: &str) {
    let all = app.small_text(1);
    assert!(all.contains(what), "no {what:?}: {all}");
}

/// Copies each line of the text, the first one first; the cursor is at the end.
fn copy_lines(app: &mut App, b: &saman::Blocking, lines: usize) {
    for n in 0..lines {
        if n > 0 {
            keys(app, b, &["down", "home"]);
        }
        keys(app, b, &["shift+end", "ctrl+c"]);
    }
    keys(app, b, &["end"]);
    assert_eq!(texts(app).len(), lines);
}

/// The selected row and the one below it get a mark, in this order.
fn mark_two(app: &mut App, b: &saman::Blocking) {
    common::type_keys(app, b, 1, " ");
    keys(app, b, &["down"]);
    common::type_keys(app, b, 1, " ");
}

/// The file NAME of TEXT beside FILE is open, and has the keys at its start.
fn open_beside(
    app: &mut App,
    b: &saman::Blocking,
    rt: &saman::Executor,
    file: &std::path::Path,
    (name, text): (&str, &str),
) -> PathBuf {
    let next = file.with_file_name(name);
    eitri::fs::write(b, &next, text).unwrap();
    app.pin_file_tab(1, &next).unwrap();
    read_done(b, rt, app, &next);
    common::draw(app, b, 1);
    let view = views(app)[0];
    common::click(app, b, 1, start_of(view, 0));
    next
}

// Proves: with as many cursors as marks each cursor gets the piece of its number, and one undo takes all of them away.
run!(
    marks_give_one_piece_to_each_cursor_when_the_counts_are_equal,
    TWO,
    |b, rt, app, file| {
        copy_lines(&mut app, b, 2);
        keys(&mut app, b, &["ctrl+alt+up", OPEN]);
        mark_two(&mut app, b);
        shows(&mut app, "Marked, second.");
        shows(&mut app, "Paste 2 pieces, one for each cursor");
        keys(&mut app, b, &["enter"]);
        assert_eq!(app.window_rows(1), ["alphagamma beta", "gammaalpha beta"]);
        keys(&mut app, b, &["ctrl+z"]);
        assert_eq!(app.window_rows(1), ["alpha beta", "gamma"]);
        keys(&mut app, b, &[OPEN]);
        hides(&mut app, "Paste 2 pieces");
    }
);

// Proves: with other counts all marked pieces go to the cursor, in the order of the marks and each on a line of its own.
run!(
    marked_pieces_go_in_one_after_the_other_when_the_counts_differ,
    TWO,
    |b, rt, app, file| {
        copy_lines(&mut app, b, 2);
        keys(&mut app, b, &[OPEN]);
        mark_two(&mut app, b);
        shows(&mut app, "Paste 2 pieces");
        hides(&mut app, "one for each cursor");
        keys(&mut app, b, &["enter"]);
        let pasted = ["alpha beta", "gammagamma", "alpha beta"];
        assert_eq!(app.window_rows(1), pasted);
        keys(&mut app, b, &["ctrl+z"]);
        assert_eq!(app.window_rows(1), ["alpha beta", "gamma"]);
    }
);

// Proves: Space takes the mark away again, and the marks after it move up.
run!(
    a_second_space_takes_the_mark_away,
    TWO,
    |b, rt, app, file| {
        copy_lines(&mut app, b, 2);
        keys(&mut app, b, &[OPEN]);
        mark_two(&mut app, b);
        keys(&mut app, b, &["up"]);
        common::type_keys(&mut app, b, 1, " ");
        shows(&mut app, "Not marked.");
        shows(&mut app, "Paste the marked piece");
        // the mark goes in, not the selected row
        keys(&mut app, b, &["enter"]);
        assert_eq!(app.window_rows(1), ["alpha beta", "gammaalpha beta"]);
    }
);

// Proves: the marks stay when the view closes, and the small list takes one after the other, in any file of the window.
run!(
    marked_pieces_go_one_after_another_into_three_files,
    "one\ntwo\nten",
    |b, rt, app, file| {
        copy_lines(&mut app, b, 3);
        keys(&mut app, b, &[OPEN]);
        mark_two(&mut app, b);
        keys(&mut app, b, &["down"]);
        common::type_keys(&mut app, b, 1, " ");
        shows(&mut app, "Marked, third.");
        for (n, text) in ["ten", "two", "one"].into_iter().enumerate() {
            let name = format!("{n}.txt");
            open_beside(&mut app, b, &rt, &file, (&name, ""));
            keys(&mut app, b, &[OLDER]);
            list_shows(&mut app, &format!("Paste {} of 3", n + 1));
            keys(&mut app, b, &["enter"]);
            assert_eq!(app.window_rows(1), [text]);
        }
        keys(&mut app, b, &[OLDER]);
        assert!(!app.small_text(1).contains(" of 3"), "a mark is left");
    }
);

// Proves: with no text to paste into, the marked pieces are copied as one text.
run!(
    marked_pieces_are_copied_when_no_text_is_open,
    TWO,
    |b, rt, app, file| {
        copy_lines(&mut app, b, 2);
        app.close_file_tab(1, &file).unwrap();
        keys(&mut app, b, &[OPEN]);
        mark_two(&mut app, b);
        shows(&mut app, "Copy 2 pieces");
        keys(&mut app, b, &["enter"]);
        let both = "gamma\nalpha beta".to_owned();
        assert_eq!(common::clipboard(), Some((both.clone(), false)));
        assert_eq!(texts(&app)[0], both);
    }
);

run!(
    append_makes_one_piece_of_two_copies,
    TWO,
    |b, rt, app, file| {
        keys(&mut app, b, &["shift+end", "ctrl+c", "down", "home"]);
        keys(&mut app, b, &["shift+end"]);
        app.run_id(b, 1, "edit.copy-append", serde_json::Value::Null);
        common::turn(&mut app, b, 1);
        assert_eq!(texts(&app), ["alpha betagamma"]);
        let joined = "alpha betagamma".to_owned();
        assert_eq!(common::clipboard(), Some((joined, false)));
    }
);

run!(
    the_target_is_the_last_text_of_this_window,
    "one",
    |b, rt, app, file| {
        keys(&mut app, b, &["shift+end", "ctrl+c"]);
        open_beside(&mut app, b, &rt, &file, ("b.txt", "two"));
        keys(&mut app, b, &[OPEN]);
        shows(&mut app, "Paste into b.txt");
        keys(&mut app, b, &["escape"]);
        app.pin_file_tab(1, &file).unwrap();
        common::draw(&mut app, b, 1);
        let view = views(&mut app)[0];
        common::click(&mut app, b, 1, start_of(view, 0));
        keys(&mut app, b, &[OPEN]);
        shows(&mut app, "Paste into long.txt");
    }
);

// Proves: a deletion that gets a pin is a piece from then on, and the pin can be taken away.
run!(
    a_deletion_with_a_pin_is_a_piece,
    "one\ntwo",
    |b, rt, app, file| {
        keys(&mut app, b, &["shift+end", "delete", OPEN]);
        assert_eq!(texts(&app), [""; 0]);
        keys(&mut app, b, &["alt+p"]);
        assert_eq!(texts(&app), ["one"]);
        assert!(is_pinned(&app, "one"));
        shows(&mut app, "Unpin");
        assert_eq!(common::clipboard(), None, "it is not copied");
        keys(&mut app, b, &["alt+p"]);
        assert!(!is_pinned(&app, "one"));
        assert_eq!(texts(&app), ["one"]);
    }
);

// Proves: the field for the name takes the keys, Enter saves the name with a pin, Esc saves nothing.
run!(
    a_piece_gets_a_name_and_is_found_by_it,
    TWO,
    |b, rt, app, file| {
        copy_lines(&mut app, b, 2);
        keys(&mut app, b, &[OPEN, "f2"]);
        common::type_keys(&mut app, b, 1, "the end");
        keys(&mut app, b, &["escape"]);
        assert!(!is_pinned(&app, "gamma"));
        keys(&mut app, b, &["f2"]);
        common::type_keys(&mut app, b, 1, "the end");
        shows(&mut app, "Save the name");
        keys(&mut app, b, &["enter"]);
        assert!(is_pinned(&app, "gamma"));
        hides(&mut app, "Save the name");
        // the keys are in the list again, and a letter searches
        common::type_keys(&mut app, b, 1, "end");
        assert_eq!(app.window_rows(1), ["gamma"]);
        hides(&mut app, "alpha beta");
        // an empty name takes the name away, and the pin stays; a field has no selection
        keys(&mut app, b, &["escape", "f2"]);
        keys(&mut app, b, &["backspace"; "the end".len()]);
        keys(&mut app, b, &["enter"]);
        assert!(is_pinned(&app, "gamma"));
        let rows = app.pieces().rows();
        assert!(rows.iter().all(|p| p.name.is_none()));
    }
);

// Proves: an edit makes a new piece and pastes it; the old one stays as it is.
run!(
    an_edited_piece_goes_in_and_the_old_one_stays,
    "one",
    |b, rt, app, file| {
        keys(&mut app, b, &["shift+end", "ctrl+c", "end", OPEN, "ctrl+e"]);
        common::type_keys(&mut app, b, 1, "g ");
        assert_eq!(app.window_rows(1), ["g one"]);
        // Enter is a new line in an edit
        keys(&mut app, b, &["enter"]);
        assert_eq!(app.window_rows(1), ["g ", "one"]);
        keys(&mut app, b, &["backspace", "ctrl+enter"]);
        assert_eq!(app.window_rows(1), ["oneg one"]);
        assert_eq!(texts(&app), ["g one", "one"]);
        assert_eq!(common::clipboard(), Some(("one".to_owned(), false)));
    }
);

// Proves: Esc drops an edit that has new words only after a question, whose first answer goes on with the edit; with no new
// word it asks nothing. Another row keeps the edit.
run!(
    escape_asks_before_it_drops_an_edit_and_another_row_keeps_it,
    TWO,
    |b, rt, app, file| {
        const ASKS: &str = "Drop your edit?";
        copy_lines(&mut app, b, 2);
        keys(&mut app, b, &[OPEN, "ctrl+e", "escape"]);
        hides(&mut app, ASKS);
        hides(&mut app, "Cancel");
        keys(&mut app, b, &["ctrl+e"]);
        common::type_keys(&mut app, b, 1, "x");
        for no in ["enter", "escape"] {
            keys(&mut app, b, &["escape"]);
            shows(&mut app, ASKS);
            shows(&mut app, "there is no way back");
            keys(&mut app, b, &[no]);
            hides(&mut app, ASKS);
            assert_eq!(app.window_rows(1), ["xgamma"], "{no}");
        }
        // the keys are in the text again
        common::type_keys(&mut app, b, 1, "y");
        assert_eq!(app.window_rows(1), ["xygamma"]);
        keys(&mut app, b, &["escape", "right", "enter"]);
        hides(&mut app, ASKS);
        assert_eq!(texts(&app), ["gamma", "alpha beta"]);
        assert_eq!(app.window_rows(1), ["gamma"]);
        // a text with no word left is a change too
        keys(&mut app, b, &["ctrl+e", "ctrl+a", "delete", "escape"]);
        shows(&mut app, ASKS);
        let yes = common::middle(&mut app, 1, "Drop the edit");
        common::click(&mut app, b, 1, yes);
        assert_eq!(app.window_rows(1), ["gamma"]);
        keys(&mut app, b, &["ctrl+e"]);
        common::type_keys(&mut app, b, 1, "x");
        let row = common::middle(&mut app, 1, "alpha beta");
        common::click(&mut app, b, 1, row);
        assert_eq!(app.window_rows(1), ["alpha beta"]);
        assert_eq!(texts(&app), ["xgamma", "gamma", "alpha beta"]);
    }
);

// Proves: an edit from the small list goes on in the Clipboard, with the same row.
run!(
    an_edit_from_the_small_list_opens_the_clipboard,
    TWO,
    |b, rt, app, file| {
        copy_lines(&mut app, b, 2);
        keys(&mut app, b, &[OLDER, "ctrl+e"]);
        assert!(app.small_boxes(1).is_empty());
        common::type_keys(&mut app, b, 1, "x");
        assert_eq!(app.window_rows(1), ["xalpha beta"]);
        keys(&mut app, b, &["ctrl+enter"]);
        assert_eq!(app.window_rows(1), ["alpha beta", "gammaxalpha beta"]);
    }
);
