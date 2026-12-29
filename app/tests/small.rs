//! The small list of the clipboard over a text (docs/develop/clipboard.md, "The small list"). test-pattern: real socket (the
//! stub hub of `erindi::stub`); the files are real ones in a temp folder, the keys come in as queued keys, the other program
//! is the desktop of `common`, and what the user sees is read from the app's window and its list.

use drgnx::frame::{App, WindowAct};
use serde_json::Value;

use crate::common;
use crate::cursor::{in_file, keys, start_of};
use crate::explorer::pool;
use crate::pane::until_app;
use crate::thumb::views;
use crate::typing::{on_disk, run};

const OLDER: &str = "ctrl+shift+v";
const TWO: &str = "alpha beta\ngamma";

fn texts(app: &App) -> Vec<String> {
    let rows = app.pieces().rows();
    rows.iter().map(|p| p.text.to_string()).collect()
}

#[track_caller]
fn list_shows(app: &mut App, what: &str) {
    let all = app.small_text(1);
    assert!(all.contains(what), "no {what:?}: {all}");
}

#[track_caller]
fn list_hides(app: &mut App, what: &str) {
    let all = app.small_text(1);
    assert!(!all.contains(what), "{what:?}: {all}");
}

fn is_open(app: &mut App) -> bool {
    !app.small_boxes(1).is_empty()
}

/// Copies each line of [`TWO`], the first one first; the cursor is at the end.
fn copy_two(app: &mut App, b: &saman::Blocking) {
    let line = ["shift+end", "ctrl+c"];
    keys(app, b, &line);
    keys(app, b, &["down", "home"]);
    keys(app, b, &line);
    keys(app, b, &["end"]);
    assert_eq!(texts(app), ["gamma", "alpha beta"]);
}

/// The text of another program comes when the test gives it.
fn slow_offer(app: &mut App, b: &saman::Blocking) -> common::SlowClip {
    let clip = common::slow_clipboard();
    common::offer(app, b, 1);
    clip
}

run!(
    two_pastes_from_the_list_give_two_texts,
    TWO,
    |b, rt, app, file| {
        copy_two(&mut app, b);
        keys(&mut app, b, &[OLDER]);
        list_shows(&mut app, "alpha beta");
        keys(&mut app, b, &["enter"]);
        assert!(!is_open(&mut app));
        assert_eq!(app.window_rows(1), ["alpha beta", "gammaalpha beta"]);
        keys(&mut app, b, &[OLDER, "up", "enter"]);
        assert_eq!(app.window_rows(1), ["alpha beta", "gammaalpha betagamma"]);
        // the keys are in the text, and each paste is one step
        common::type_keys(&mut app, b, 1, "!");
        keys(&mut app, b, &["ctrl+z", "ctrl+z"]);
        assert_eq!(app.window_rows(1), ["alpha beta", "gammaalpha beta"]);
    }
);

run!(
    the_key_that_opens_the_list_goes_on_to_older_pieces,
    TWO,
    |b, rt, app, file| {
        copy_two(&mut app, b);
        keys(&mut app, b, &[OLDER, "up", OLDER, "enter"]);
        assert_eq!(app.window_rows(1), ["alpha beta", "gammaalpha beta"]);
    }
);

run!(
    replace_the_last_paste_replaces_only_a_paste_directly_before,
    TWO,
    |b, rt, app, file| {
        copy_two(&mut app, b);
        keys(&mut app, b, &["ctrl+v"]);
        assert_eq!(app.window_rows(1), ["alpha beta", "gammagamma"]);
        keys(&mut app, b, &[OLDER]);
        list_shows(&mut app, "Replace the last paste");
        keys(&mut app, b, &["alt+r"]);
        assert_eq!(app.window_rows(1), ["alpha beta", "gammaalpha beta"]);
        // it is one paste, and there is nothing of the first one
        keys(&mut app, b, &["ctrl+z"]);
        assert_eq!(app.window_rows(1), ["alpha beta", "gamma"]);
        keys(&mut app, b, &["ctrl+v"]);
        common::type_keys(&mut app, b, 1, "!");
        keys(&mut app, b, &[OLDER]);
        list_hides(&mut app, "Replace the last paste");
        keys(&mut app, b, &["alt+r", "escape"]);
        assert_eq!(app.window_rows(1), ["alpha beta", "gammagamma!"]);
    }
);

run!(
    a_preview_is_not_in_the_document_the_journal_or_another_pane,
    "one\ntwo",
    |b, rt, app, file| {
        app.split_file_tab(1, &file).unwrap();
        common::draw(&mut app, b, 1);
        let left = views(&mut app)[0];
        common::click(&mut app, b, 1, start_of(left, 0));
        keys(&mut app, b, &["shift+end", "ctrl+c", "end", OLDER]);
        common::turn(&mut app, b, 1);
        assert_eq!(app.window_rows(1), ["oneone", "two", "one", "two"]);
        assert!(app.unsaved_tabs().is_empty());
        assert_eq!(app.journals_asked(), 0);
        assert_eq!(on_disk(b, &file), "one\ntwo");
        keys(&mut app, b, &["escape"]);
        assert_eq!(app.window_rows(1), ["one", "two", "one", "two"]);
        assert!(app.unsaved_tabs().is_empty());
    }
);

run!(
    a_late_outside_text_never_moves_the_selected_row,
    TWO,
    |b, rt, app, file| {
        copy_two(&mut app, b);
        let clip = slow_offer(&mut app, b);
        keys(&mut app, b, &[OLDER, "up"]);
        clip.give.send(Ok("theirs".to_owned())).unwrap();
        until_app(b, &rt, &mut app, |app| texts(app).len() == 3);
        common::turn(&mut app, b, 1);
        list_shows(&mut app, "theirs");
        keys(&mut app, b, &["enter"]);
        assert_eq!(app.window_rows(1), ["alpha beta", "gammagamma"]);
    }
);

run!(
    an_enter_before_the_outside_text_waits_for_it,
    TWO,
    |b, rt, app, file| {
        copy_two(&mut app, b);
        let clip = slow_offer(&mut app, b);
        keys(&mut app, b, &[OLDER, "enter"]);
        list_shows(&mut app, "Pasting from another program");
        assert_eq!(app.window_rows(1), ["alpha beta", "gamma"]);
        clip.give.send(Ok("theirs".to_owned())).unwrap();
        // the first row is what a paste takes, so the row after it goes in; its preview has the same text, so the list has
        // to be closed
        until_app(b, &rt, &mut app, |app| {
            common::turn(app, b, 1);
            !is_open(app) && app.window_rows(1) == ["alpha beta", "gammagamma"]
        });
    }
);

run!(
    escape_leaves_text_cursors_scroll_and_clipboard_as_before,
    TWO,
    |b, rt, app, file| {
        copy_two(&mut app, b);
        keys(&mut app, b, &["ctrl+alt+up"]);
        common::acts();
        keys(&mut app, b, &[OLDER, "up", "down", "escape"]);
        assert!(!is_open(&mut app));
        assert_eq!(app.window_rows(1), ["alpha beta", "gamma"]);
        let copies = common::acts().into_iter().filter(|(_, act)| {
            matches!(
                act,
                WindowAct::Copy(_) | WindowAct::CopyText { .. } | WindowAct::Uncopy
            )
        });
        assert_eq!(copies.count(), 0);
        common::type_keys(&mut app, b, 1, "!");
        assert_eq!(app.window_rows(1), ["alpha! beta", "gamma!"]);
    }
);

#[test]
fn a_preview_of_2000_lines_shows_what_fits_and_says_the_rest() {
    saman::entry(|b| {
        let rt = pool();
        let dir = tempfile::tempdir().unwrap();
        let text: Vec<String> = (1..=2000).map(|n| format!("line {n}")).collect();
        let (stub, mut app, _) = in_file(b, &rt, dir.path(), &text.join("\n"));
        keys(&mut app, b, &["ctrl+a", "ctrl+c", "ctrl+home", OLDER]);
        common::turn(&mut app, b, 1);
        let rows = app.window_rows(1);
        assert_eq!(rows[0], "line 1");
        assert!(rows.iter().any(|r| r.ends_with(" more lines")), "{rows:?}");
        drop((stub, app, rt));
    })
    .unwrap();
}

run!(
    a_letter_searches_and_tab_steps_through_the_filters,
    TWO,
    |b, rt, app, file| {
        copy_two(&mut app, b);
        keys(&mut app, b, &[OLDER, "tab"]);
        list_shows(&mut app, "Nothing deleted yet.");
        keys(&mut app, b, &["tab"]);
        list_shows(&mut app, "Nothing pinned yet.");
        keys(&mut app, b, &["tab"]);
        list_shows(&mut app, "alpha beta");
        common::type_keys(&mut app, b, 1, "gam");
        list_hides(&mut app, "alpha beta");
        keys(&mut app, b, &["enter"]);
        assert_eq!(app.window_rows(1), ["alpha beta", "gammagamma"]);
    }
);

run!(
    a_piece_that_was_deleted_in_the_list_comes_back,
    TWO,
    |b, rt, app, file| {
        copy_two(&mut app, b);
        keys(&mut app, b, &[OLDER, "shift+delete"]);
        until_app(b, &rt, &mut app, |app| {
            common::turn(app, b, 1);
            app.small_text(1).contains("Bring back")
        });
        assert_eq!(texts(&app), ["gamma"]);
        keys(&mut app, b, &["enter"]);
        assert_eq!(texts(&app), ["gamma", "alpha beta"], "at its old place");
        assert!(
            is_open(&mut app),
            "it was a row that came back, and no paste"
        );
    }
);

run!(
    a_piece_gets_the_indent_of_its_place_when_the_user_asks,
    "a\n  b\n    z",
    |b, rt, app, file| {
        keys(&mut app, b, &["shift+down", "shift+end", "ctrl+c"]);
        keys(&mut app, b, &["ctrl+end", "ctrl+k", "ctrl+v"]);
        let there = ["a", "  b", "    za", "    b"];
        assert_eq!(app.window_rows(1), there);
        keys(&mut app, b, &["ctrl+z", OLDER]);
        list_shows(&mut app, "Indent as copied");
        keys(&mut app, b, &["alt+i"]);
        list_shows(&mut app, "Indent as here");
        keys(&mut app, b, &["enter"]);
        assert_eq!(app.window_rows(1), there);
        // and as it was copied when nobody asks
        keys(&mut app, b, &["ctrl+z", OLDER, "enter"]);
        assert_eq!(app.window_rows(1), ["a", "  b", "    za", "  b"]);
    }
);

run!(
    a_click_beside_the_list_closes_it_and_does_nothing_more,
    TWO,
    |b, rt, app, file| {
        copy_two(&mut app, b);
        keys(&mut app, b, &[OLDER]);
        let view = views(&mut app)[0];
        common::click(&mut app, b, 1, start_of(view, 0));
        assert!(!is_open(&mut app));
        common::type_keys(&mut app, b, 1, "!");
        assert_eq!(app.window_rows(1), ["alpha beta", "gamma!"]);
    }
);

run!(
    a_piece_goes_into_a_field_as_one_line,
    "one\ntwo",
    |b, rt, app, file| {
        keys(&mut app, b, &["ctrl+a", "ctrl+c"]);
        app.run_id(b, 1, "explorer.filter", Value::Null);
        common::turn(&mut app, b, 1);
        keys(&mut app, b, &[OLDER, "enter"]);
        assert!(!is_open(&mut app));
        assert!(app.window_text(1).contains("one two"));
        assert_eq!(app.window_rows(1), ["one", "two"]);
        // the keys are in the field again
        common::type_keys(&mut app, b, 1, "!");
        assert!(app.window_text(1).contains("one two!"));
    }
);

run!(
    the_whole_clipboard_opens_with_the_words_and_the_row_of_the_list,
    TWO,
    |b, rt, app, file| {
        copy_two(&mut app, b);
        keys(&mut app, b, &[OLDER]);
        common::type_keys(&mut app, b, 1, "a");
        keys(&mut app, b, &["down", "ctrl+enter"]);
        assert!(!is_open(&mut app));
        assert_eq!(app.window_rows(1), ["alpha beta"], "the text of the row");
        common::type_keys(&mut app, b, 1, "m");
        assert_eq!(app.window_rows(1), ["gamma"], "the words are `am` now");
    }
);

run!(
    with_emacs_keys_an_older_piece_takes_the_place_of_the_last_paste,
    TWO,
    |b, rt, app, file| {
        copy_two(&mut app, b);
        app.use_profile("emacs").unwrap();
        keys(&mut app, b, &["ctrl+y"]);
        assert_eq!(app.window_rows(1), ["alpha beta", "gammagamma"]);
        keys(&mut app, b, &["alt+y"]);
        assert_eq!(app.window_rows(1), ["alpha beta", "gammaalpha beta"]);
        assert!(is_open(&mut app));
        // after the last one comes the first one
        keys(&mut app, b, &["alt+y"]);
        assert_eq!(app.window_rows(1), ["alpha beta", "gammagamma"]);
        keys(&mut app, b, &["alt+y"]);
        // the list has no keys: the next one is for the text, and the list goes
        common::type_keys(&mut app, b, 1, "!");
        assert!(!is_open(&mut app));
        assert_eq!(app.window_rows(1), ["alpha beta", "gammaalpha beta!"]);
        // the next paste takes the piece that was chosen
        keys(&mut app, b, &["ctrl+y"]);
        assert_eq!(
            app.window_rows(1),
            ["alpha beta", "gammaalpha beta!alpha beta"]
        );
        // after something else the list opens, and takes the keys
        common::type_keys(&mut app, b, 1, "?");
        keys(&mut app, b, &["alt+y", "ctrl+g"]);
        assert_eq!(
            app.window_rows(1),
            ["alpha beta", "gammaalpha beta!alpha beta?"]
        );
        // and a new kill is the next paste again
        keys(&mut app, b, &["home", "alt+d", "end", "ctrl+y"]);
        assert_eq!(app.window_rows(1)[1], " beta!alpha beta?gammaalpha");
    }
);

run!(
    a_second_key_opens_no_list_over_the_palette,
    TWO,
    |b, rt, app, file| {
        copy_two(&mut app, b);
        app.run_id(b, 1, "palette.open", Value::Null);
        common::turn(&mut app, b, 1);
        app.run_id(b, 1, "edit.paste-older", Value::Null);
        common::turn(&mut app, b, 1);
        assert!(!is_open(&mut app));
    }
);
