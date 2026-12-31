//! The Clipboard view, and how a copy, a cut, a kill, a deletion and the text of another program get to it
//! (docs/develop/clipboard.md). test-pattern: real socket (the stub hub of `erindi::stub`); the files and the store are real
//! ones in a temp folder, the keys come in as queued keys, the other program is the desktop of `common`, and what the user
//! sees is read from the app's window.

use drgnx::frame::{App, Changed, WindowAct};
use drgnx::settings::Files;
use mynd::LpRect;
use serde_json::{Value, json};
use skra::pieces::{How, Keep, Limits, NewPiece, Origin, PieceIds, PieceLog};
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::clipboard::bytes_have;
use crate::common;
use crate::cursor::{in_file, keys, start_of};
use crate::explorer::{Wire, pool, until};
use crate::pane::{read_done, rows_are, until_app};
use crate::thumb::views;
use crate::typing::{on_disk, run, save};

const ASKS: &str = "files/private";
const OPEN: &str = "ctrl+alt+v";
const TWO: &str = "alpha beta\ngamma";

fn says(word: &str) -> Value {
    json!({ "files": [word] })
}

/// The texts of the pieces, the newest first.
fn texts(app: &App) -> Vec<String> {
    let rows = app.pieces().rows();
    rows.iter().map(|p| p.text.to_string()).collect()
}

#[track_caller]
fn shows(app: &mut App, os: u64, what: &str) {
    let all = app.window_text(os);
    assert!(all.contains(what), "no {what:?}: {all}");
}

#[track_caller]
fn hides(app: &mut App, os: u64, what: &str) {
    let all = app.window_text(os);
    assert!(!all.contains(what), "{what:?}: {all}");
}

/// The command ID in window OS, and its turn.
fn command(app: &mut App, b: &saman::Blocking, os: u64, id: &str) {
    app.run_id(b, os, id, Value::Null);
    common::turn(app, b, os);
}

/// How often the clipboard was written since the last call.
fn clipboard_acts() -> usize {
    let acts = common::acts().into_iter();
    acts.filter(|(_, act)| {
        matches!(
            act,
            WindowAct::Copy(_) | WindowAct::CopyText { .. } | WindowAct::Uncopy
        )
    })
    .count()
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

fn store(dir: &Path) -> PathBuf {
    dir.join("pieces")
}

/// An editor whose pieces are on the disk ([`store`]), with the file NAME of TEXT; the cursor is at its start.
pub(crate) fn stored(
    b: &saman::Blocking,
    rt: &saman::Executor,
    dir: &Path,
    (name, text): (&str, &str),
) -> (Wire, App) {
    let stub = Wire::start(rt);
    stub.hold("explorer/list");
    let root = dir.join("proj");
    eitri::fs::create_dir_all(b, &root).unwrap();
    let root = eitri::fs::canonicalize(b, root).unwrap();
    let file = root.join(name);
    eitri::fs::write(b, &file, text).unwrap();
    let files = Files {
        pieces: Some(store(dir)),
        ..Files::in_dir(dir)
    };
    let pool = rt.handle();
    let hub = erindi::Hub::open_at(stub.socket(), erindi::Opts::default(), &pool);
    let mut app = App::open(b, &files, hub, pool).unwrap();
    app.add_window(1, (1024, 768), 120);
    common::configure(&mut app, 1, (1440, 900));
    app.open_now(b, &file).unwrap();
    app.open_named_file(1).unwrap();
    common::draw(&mut app, b, 1);
    read_done(b, rt, &mut app, &file);
    let view = views(&mut app)[0];
    common::click(&mut app, b, 1, start_of(view, 0));
    (stub, app)
}

/// The file NAME of the project of [`stored`].
pub(crate) fn project_file(b: &saman::Blocking, dir: &Path, name: &str) -> PathBuf {
    eitri::fs::canonicalize(b, dir.join("proj").join(name)).unwrap()
}

run!(
    enter_pastes_the_piece_where_the_cursor_was_and_the_keys_go_back,
    "one\ntwo",
    |b, rt, app, file| {
        keys(&mut app, b, &["shift+end", "ctrl+c", "down", "end", OPEN]);
        assert_eq!(app.window_rows(1), ["one"], "the text of the piece");
        shows(&mut app, 1, "Copied from long.txt, line 1");
        shows(&mut app, 1, "Paste into long.txt");
        keys(&mut app, b, &["enter"]);
        assert_eq!(app.window_rows(1), ["one", "twoone"]);
        common::type_keys(&mut app, b, 1, "!");
        assert_eq!(app.window_rows(1), ["one", "twoone!"]);
        assert_eq!(texts(&app), ["one"], "a paste of a piece makes none");
        // with Shift the keys stay
        keys(&mut app, b, &[OPEN, "shift+enter", "shift+enter"]);
        shows(&mut app, 1, "Pasted 1 line into long.txt.");
        keys(&mut app, b, &["escape"]);
        assert_eq!(app.window_rows(1), ["one", "twoone!oneone"]);
    }
);

run!(
    a_paste_of_a_piece_does_not_set_the_clipboard,
    "one",
    |b, rt, app, file| {
        keys(&mut app, b, &["shift+end", "ctrl+c", "end"]);
        common::set_clipboard("theirs");
        common::offer(&mut app, b, 1);
        assert_eq!(texts(&app), ["one"], "nobody asked for the text");
        keys(&mut app, b, &[OPEN]);
        assert_eq!(texts(&app), ["theirs", "one"]);
        assert_eq!(app.window_rows(1), ["theirs"], "the newest is selected");
        shows(&mut app, 1, "another program");
        common::acts();
        keys(&mut app, b, &["down", "enter"]);
        assert_eq!(app.window_rows(1), ["oneone"]);
        assert_eq!(clipboard_acts(), 0);
        assert_eq!(common::clipboard(), Some(("theirs".to_owned(), false)));
    }
);

run!(
    a_deletion_never_sets_the_clipboard,
    "one\ntwo",
    |b, rt, app, file| {
        common::set_clipboard("theirs");
        common::acts();
        keys(&mut app, b, &["shift+end", "delete"]);
        assert_eq!(texts(&app), [""; 0]);
        command(&mut app, b, 1, "clipboard.open");
        command(&mut app, b, 1, "clipboard.filter-deleted");
        assert_eq!(app.window_rows(1), ["one"]);
        shows(&mut app, 1, "Deleted from long.txt, line 1");
        keys(&mut app, b, &["shift+delete"]);
        shows(&mut app, 1, "It is still in the history of long.txt.");
        assert_eq!(clipboard_acts(), 0);
        // an undo takes the row away
        keys(&mut app, b, &["escape", "ctrl+z", OPEN]);
        shows(&mut app, 1, "Nothing deleted yet.");
    }
);

// Proves: a deletion is in the list after a save, and after its tab closed it comes from the history of the file; there it
// is not deleted alone.
#[test]
fn a_deletion_stays_after_a_save_and_after_its_tab_closes() {
    saman::entry(|b| {
        let rt = pool();
        let dir = tempfile::tempdir().unwrap();
        let (stub, mut app) = stored(b, &rt, dir.path(), ("a.txt", "one\ntwo"));
        stub.answer(ASKS, says("normal"));
        keys(&mut app, b, &["shift+end", "delete"]);
        save(b, &rt, &mut app);
        keys(&mut app, b, &[OPEN]);
        assert_eq!(app.window_rows(1), ["one"], "after a save");
        app.close_file_tab(1, &project_file(b, dir.path(), "a.txt"))
            .unwrap();
        until_app(b, &rt, &mut app, |app| {
            common::turn(app, b, 1);
            app.window_rows(1) == ["one"]
        });
        shows(&mut app, 1, "Deleted from a.txt, line 1");
        // no text of the window is there for a paste: Enter copies
        keys(&mut app, b, &["enter"]);
        assert_eq!(common::clipboard(), Some(("one".to_owned(), false)));
        command(&mut app, b, 1, "clipboard.filter-deleted");
        keys(&mut app, b, &["shift+delete"]);
        shows(&mut app, 1, "It is still in the history of a.txt.");
        assert_eq!(app.window_rows(1), ["one"]);
        drop((stub, app, rt));
    })
    .unwrap();
}

// Proves: with the pause nothing that is typed gets into the history or among the pieces.
#[test]
fn the_pause_keeps_nothing() {
    saman::entry(|b| {
        let rt = pool();
        let dir = tempfile::tempdir().unwrap();
        let (stub, mut app) = stored(b, &rt, dir.path(), ("a.txt", "one\ntwo"));
        stub.answer(ASKS, says("normal"));
        command(&mut app, b, 1, "history.pause");
        keys(&mut app, b, &["shift+end", "ctrl+c", "delete"]);
        let copied = Some(("one".to_owned(), false));
        assert_eq!(common::clipboard(), copied, "a copy is a copy");
        save(b, &rt, &mut app);
        app.close_file_tab(1, &project_file(b, dir.path(), "a.txt"))
            .unwrap();
        common::turn(&mut app, b, 1);
        assert_eq!(texts(&app), [""; 0]);
        common::set_clipboard("theirs");
        command(&mut app, b, 1, "clipboard.open");
        shows(&mut app, 1, "Nothing new is kept now.");
        assert_eq!(texts(&app), [""; 0]);
        command(&mut app, b, 1, "history.pause");
        hides(&mut app, 1, "Nothing new is kept now.");
        drop((stub, app, rt));
    })
    .unwrap();
}

run!(
    the_deleted_filter_says_how_long_a_text_stays,
    "one",
    |b, rt, app, file| {
        keys(&mut app, b, &["shift+end", "ctrl+c", OPEN]);
        command(&mut app, b, 1, "clipboard.filter-deleted");
        shows(&mut app, 1, "Nothing deleted yet.");
        shows(&mut app, 1, "Deleted text stays here for 90 days.");
    }
);

run!(
    a_deleted_piece_comes_back_and_the_clipboard_loses_it,
    "one",
    |b, rt, app, file| {
        keys(&mut app, b, &["shift+end", "ctrl+c", OPEN]);
        common::acts();
        keys(&mut app, b, &["shift+delete"]);
        shows(&mut app, 1, "Deleted. Enter brings it back.");
        assert_eq!(clipboard_acts(), 1);
        assert_eq!(common::clipboard(), None);
        until_app(b, &rt, &mut app, |app| {
            common::turn(app, b, 1);
            app.window_text(1).contains("Bring back")
        });
        assert_eq!(texts(&app), [""; 0]);
        keys(&mut app, b, &["enter"]);
        assert_eq!(texts(&app), ["one"]);
        assert_eq!(app.window_rows(1), ["one"], "it is the selected row");
    }
);

run!(
    two_words_can_be_searched_from_the_list,
    TWO,
    |b, rt, app, file| {
        copy_two(&mut app, b);
        keys(&mut app, b, &[OPEN]);
        shows(&mut app, 1, "alpha beta");
        common::type_keys(&mut app, b, 1, "alp bet");
        assert_eq!(app.window_rows(1), ["alpha beta"]);
        hides(&mut app, 1, "gamma");
        // Enter in the field pastes the first hit
        keys(&mut app, b, &["enter"]);
        assert_eq!(app.window_rows(1), ["alpha beta", "gammaalpha beta"]);
    }
);

run!(
    space_in_the_list_does_not_search,
    TWO,
    |b, rt, app, file| {
        copy_two(&mut app, b);
        keys(&mut app, b, &[OPEN]);
        common::type_keys(&mut app, b, 1, " ");
        shows(&mut app, 1, "alpha beta");
        // the keys are still in the list
        keys(&mut app, b, &["down"]);
        assert_eq!(app.window_rows(1), ["alpha beta"]);
        common::type_keys(&mut app, b, 1, "g");
        assert_eq!(app.window_rows(1), ["gamma"]);
    }
);

run!(
    a_composed_letter_starts_a_search,
    TWO,
    |b, rt, app, file| {
        copy_two(&mut app, b);
        keys(&mut app, b, &[OPEN]);
        common::compose(&mut app, b, 1, false, "a");
        shows(&mut app, 1, "gamma");
        common::compose(&mut app, b, 1, true, "alp");
        assert_eq!(app.window_rows(1), ["alpha beta"]);
        hides(&mut app, 1, "gamma");
    }
);

run!(
    escape_empties_the_search_and_then_goes_back,
    TWO,
    |b, rt, app, file| {
        copy_two(&mut app, b);
        keys(&mut app, b, &[OPEN]);
        common::type_keys(&mut app, b, 1, "zzz");
        shows(&mut app, 1, "No piece has \u{201c}zzz\u{201d}.");
        keys(&mut app, b, &["escape"]);
        hides(&mut app, 1, "No piece has");
        shows(&mut app, 1, "alpha beta");
        keys(&mut app, b, &["escape"]);
        common::type_keys(&mut app, b, 1, "!");
        assert_eq!(app.window_rows(1), ["alpha beta", "gamma!"]);
    }
);

run!(
    a_new_piece_does_not_move_the_selected_row,
    TWO,
    |b, rt, app, file| {
        copy_two(&mut app, b);
        keys(&mut app, b, &[OPEN, "down"]);
        assert_eq!(app.window_rows(1), ["alpha beta"]);
        common::set_clipboard("theirs");
        keys(&mut app, b, &[OPEN]);
        assert_eq!(texts(&app), ["theirs", "gamma", "alpha beta"]);
        assert_eq!(app.window_rows(1), ["alpha beta"]);
    }
);

run!(
    a_text_that_comes_late_is_selected_when_the_user_did_nothing,
    "one",
    |b, rt, app, file| {
        keys(&mut app, b, &["shift+end", "ctrl+c"]);
        let clip = common::slow_clipboard();
        keys(&mut app, b, &[OPEN]);
        assert_eq!(app.window_rows(1), ["one"], "nothing waits for it");
        clip.give.send(Ok("theirs".to_owned())).unwrap();
        until_app(b, &rt, &mut app, |app| texts(app).len() == 2);
        common::turn(&mut app, b, 1);
        assert_eq!(app.window_rows(1), ["theirs"]);
    }
);

run!(the_mouse_does_what_the_keys_do, TWO, |b, rt, app, file| {
    copy_two(&mut app, b);
    keys(&mut app, b, &[OPEN]);
    let row = common::middle(&mut app, 1, "alpha beta");
    common::click(&mut app, b, 1, row);
    assert_eq!(app.window_rows(1), ["alpha beta"]);
    let deleted = common::middle(&mut app, 1, "Deleted");
    common::click(&mut app, b, 1, deleted);
    shows(&mut app, 1, "Nothing deleted yet.");
    let all = common::middle(&mut app, 1, "All");
    common::click(&mut app, b, 1, all);
    assert_eq!(app.window_rows(1), ["gamma"]);
    let paste = common::middle(&mut app, 1, "Paste into long.txt");
    common::click(&mut app, b, 1, paste);
    assert_eq!(app.window_rows(1), ["alpha beta", "gammagamma"]);
});

run!(
    tab_goes_from_the_filters_to_the_list_and_back,
    "one\ntwo",
    |b, rt, app, file| {
        // a deletion alone: with the filter Copied there is nothing
        keys(&mut app, b, &["shift+end", "delete", OPEN]);
        keys(&mut app, b, &["shift+tab", "shift+tab", "right"]);
        shows(&mut app, 1, "Nothing copied yet.");
        keys(&mut app, b, &["left"]);
        hides(&mut app, 1, "Nothing copied yet.");
        keys(&mut app, b, &["tab", "tab", "enter"]);
        assert_eq!(app.window_rows(1), ["one", "two"]);
    }
);

#[test]
fn each_act_of_the_view_has_a_key_in_both_profiles() {
    let vscode = include_str!("../../crates/std/lykill/keys/vscode.toml");
    let emacs = include_str!("../../crates/std/lykill/keys/emacs.toml");
    // Enter, the arrows, Tab and the letters are keys of the view itself
    for act in [
        "open",
        "paste-stay",
        "copy",
        "show-place",
        "delete",
        "back",
        "replace",
        "indent",
        "mark",
        "name",
        "pin",
        "edit",
    ] {
        let row = format!("command = \"clipboard.{act}\"");
        assert!(vscode.contains(&row), "the vscode keys have no {act}");
        assert!(emacs.contains(&row), "the emacs keys have no {act}");
    }
}

run!(
    a_piece_shows_in_its_target_and_is_not_there_yet,
    "one\ntwo",
    |b, rt, app, file| {
        app.split_file_tab(1, &file).unwrap();
        common::draw(&mut app, b, 1);
        // the Clipboard is right, and the text that has the keys then is left
        keys(&mut app, b, &[OPEN]);
        let left = views(&mut app)[0];
        common::click(&mut app, b, 1, start_of(left, 0));
        keys(&mut app, b, &["shift+end", "ctrl+c", "end", OPEN]);
        // the list has the keys after the frame, and what shows then comes with the next one
        common::turn(&mut app, b, 1);
        shows(&mut app, 1, "Shown in long.txt, line 1, not pasted yet.");
        assert!(app.unsaved_tabs().is_empty());
        assert_eq!(on_disk(b, &file), "one\ntwo");
        keys(&mut app, b, &["enter"]);
        assert_eq!(app.window_rows(1)[..2], ["oneone", "two"]);
        assert!(!app.unsaved_tabs().is_empty());
        // one step
        keys(&mut app, b, &["ctrl+z"]);
        assert_eq!(app.window_rows(1)[..2], ["one", "two"]);
    }
);

/// The views of window OS.
fn views_of(app: &mut App, os: u64) -> Vec<LpRect> {
    let boxes = app.window_boxes(os).into_iter();
    boxes.filter(|x| x.kind == "view").map(|x| x.rect).collect()
}

run!(
    two_windows_have_one_list_two_searches_and_two_targets,
    TWO,
    |b, rt, app, file| {
        let other = file.with_file_name("other.txt");
        eitri::fs::write(b, &other, "theirs").unwrap();
        app.add_window(2, (1440, 900), 120);
        common::configure(&mut app, 2, (1440, 900));
        app.pin_file_tab(2, &other).unwrap();
        read_done(b, &rt, &mut app, &other);
        common::draw(&mut app, b, 2);
        let view = views_of(&mut app, 2)[0];
        common::click(&mut app, b, 2, start_of(view, 0));
        copy_two(&mut app, b);
        command(&mut app, b, 2, "clipboard.open");
        keys(&mut app, b, &[OPEN]);
        shows(&mut app, 1, "Paste into long.txt");
        shows(&mut app, 2, "Paste into other.txt");
        common::type_keys(&mut app, b, 1, "zzz");
        shows(&mut app, 1, "No piece has");
        hides(&mut app, 2, "No piece has");
        shows(&mut app, 2, "alpha beta");
        assert_eq!(app.window_rows(2), ["gamma"]);
        command(&mut app, b, 2, "clipboard.paste");
        assert_eq!(app.window_rows(2), ["gammatheirs"]);
        keys(&mut app, b, &["escape", "escape"]);
        assert_eq!(app.window_rows(1), ["alpha beta", "gamma"]);
    }
);

run!(
    this_project_is_the_project_of_the_window,
    "one",
    |b, rt, app, file| {
        keys(&mut app, b, &["shift+end", "ctrl+c", "end"]);
        common::set_clipboard("theirs");
        keys(&mut app, b, &[OPEN]);
        shows(&mut app, 1, "theirs");
        command(&mut app, b, 1, "clipboard.this-project");
        hides(&mut app, 1, "theirs");
        assert_eq!(app.window_rows(1), ["one"]);
        command(&mut app, b, 1, "clipboard.all-projects");
        command(&mut app, b, 1, "clipboard.filter-outside");
        assert_eq!(app.window_rows(1), ["theirs"]);
    }
);

run!(
    an_empty_list_of_this_project_says_which_texts_are_not_there,
    "one",
    |b, rt, app, file| {
        keys(&mut app, b, &["shift+end", "ctrl+c", OPEN]);
        command(&mut app, b, 1, "clipboard.this-project");
        assert_eq!(app.window_rows(1), ["one"], "the project has a piece");
        for (filter, says) in [
            ("deleted", "Nothing deleted in this project yet."),
            ("outside", "Nothing from outside in this project yet."),
        ] {
            command(&mut app, b, 1, &format!("clipboard.filter-{filter}"));
            shows(&mut app, 1, says);
            hides(&mut app, 1, "Nothing from this project yet.");
        }
    }
);

run!(
    in_a_narrow_tile_a_part_of_the_text_can_be_copied_and_there_is_a_way_back,
    "one\ntwo",
    |b, rt, app, file| {
        keys(&mut app, b, &["shift+down", "shift+end", "ctrl+c"]);
        common::configure(&mut app, 1, (700, 900));
        keys(&mut app, b, &[OPEN]);
        hides(&mut app, 1, "Back to the list");
        keys(&mut app, b, &["tab", "shift+end", "ctrl+c"]);
        assert_eq!(common::clipboard(), Some(("one".to_owned(), false)));
        let back = common::middle(&mut app, 1, "Back to the list");
        let boxes = app.window_boxes(1);
        let words = boxes.iter().find(|x| x.text == "Back to the list");
        assert_eq!(
            words.map(|x| x.kind),
            Some("text"),
            "the arrow has no words"
        );
        common::click(&mut app, b, 1, back);
        hides(&mut app, 1, "Back to the list");
        shows(&mut app, 1, "Paste into long.txt");
    }
);

run!(
    a_kill_never_sets_the_clipboard_and_is_the_next_paste,
    "one two three",
    |b, rt, app, file| {
        app.use_profile("emacs").unwrap();
        common::set_clipboard("theirs");
        common::acts();
        keys(&mut app, b, &["alt+d", "alt+d"]);
        assert_eq!(app.window_rows(1), [" three"]);
        assert_eq!(texts(&app), ["one two"], "one text");
        assert_eq!(clipboard_acts(), 0);
        assert_eq!(common::clipboard(), Some(("theirs".to_owned(), false)));
        keys(&mut app, b, &["ctrl+y"]);
        assert_eq!(app.window_rows(1), ["one two three"]);
        // backward: each word comes before the last one
        keys(&mut app, b, &["end", "alt+backspace", "alt+backspace"]);
        assert_eq!(texts(&app), ["two three", "one two"]);
        // a copy is newer than the kill
        keys(
            &mut app,
            b,
            &["home", "shift+end", "alt+w", "end", "ctrl+y"],
        );
        assert_eq!(app.window_rows(1), ["one one "]);
    }
);

run!(
    a_kill_at_another_place_is_another_text,
    "one two three",
    |b, rt, app, file| {
        app.use_profile("emacs").unwrap();
        keys(&mut app, b, &["alt+d", "end", "alt+backspace"]);
        assert_eq!(texts(&app), ["three", "one"]);
    }
);

run!(
    each_kill_of_the_emacs_keys_comes_back_and_the_earlier_ones_after_it,
    "one two\nthree four\nfive",
    |b, rt, app, file| {
        app.use_profile("emacs").unwrap();
        let all = ["one two", "three four", "five"];
        let steps: [(&str, &[&str]); 3] = [
            ("alt+d", &[" two", "three four", "five"]),
            ("ctrl+k", &["one", "three four", "five"]),
            ("ctrl+shift+backspace", &["three four", "five"]),
        ];
        for (kill, left) in steps {
            keys(&mut app, b, &[kill]);
            assert_eq!(app.window_rows(1), left, "{kill}");
            keys(&mut app, b, &["ctrl+y"]);
            assert_eq!(app.window_rows(1), all, "{kill}, then the paste");
        }
        assert_eq!(texts(&app), ["one two\n", " two", "one"]);
        keys(&mut app, b, &["alt+y"]);
        assert_eq!(app.window_rows(1), [" twothree four", "five"]);
        keys(&mut app, b, &["alt+y"]);
        assert_eq!(app.window_rows(1), ["onethree four", "five"]);
    }
);

run!(
    after_a_kill_and_a_return_of_the_keyboard_the_kill_is_still_the_newest,
    "one two",
    |b, rt, app, file| {
        app.use_profile("emacs").unwrap();
        common::set_clipboard("theirs");
        keys(&mut app, b, &["alt+d"]);
        // the desktop offers the same text again
        common::offer(&mut app, b, 1);
        keys(&mut app, b, &["ctrl+y"]);
        rows_are(b, &rt, &mut app, &["one two"]);
        assert_eq!(texts(&app), ["one"]);
    }
);

run!(
    a_new_copy_outside_after_a_kill_is_the_newest,
    "one two",
    |b, rt, app, file| {
        app.use_profile("emacs").unwrap();
        common::set_clipboard("theirs");
        keys(&mut app, b, &["alt+d"]);
        common::set_clipboard("newer");
        common::offer(&mut app, b, 1);
        keys(&mut app, b, &["ctrl+y"]);
        rows_are(b, &rt, &mut app, &["newer two"]);
        assert_eq!(texts(&app), ["newer", "one"]);
        // and it stays the newest one
        keys(&mut app, b, &["ctrl+y"]);
        rows_are(b, &rt, &mut app, &["newernewer two"]);
    }
);

run!(
    the_text_of_another_program_is_a_piece_when_it_is_pasted_and_a_secret_one_is_not,
    "one",
    |b, rt, app, file| {
        common::set_clipboard("theirs");
        keys(&mut app, b, &["ctrl+v"]);
        rows_are(b, &rt, &mut app, &["theirsone"]);
        assert_eq!(texts(&app), ["theirs"]);
        common::set_secret_clipboard("hunter2");
        common::offer(&mut app, b, 1);
        keys(&mut app, b, &["ctrl+v"]);
        rows_are(b, &rt, &mut app, &["theirshunter2one"]);
        assert_eq!(texts(&app), ["theirs"]);
        keys(&mut app, b, &[OPEN]);
        shows(&mut app, 1, "Secret text \u{b7} not kept");
        hides(&mut app, 1, "hunter2");
        // the row goes with the text
        common::set_clipboard("plain");
        common::offer(&mut app, b, 1);
        hides(&mut app, 1, "Secret text");
    }
);

run!(
    a_piece_that_was_deleted_does_not_come_back_at_the_next_open,
    "one",
    |b, rt, app, file| {
        common::set_clipboard("theirs");
        keys(&mut app, b, &[OPEN]);
        assert_eq!(texts(&app), ["theirs"]);
        keys(&mut app, b, &["shift+delete"]);
        until_app(b, &rt, &mut app, |app| texts(app).is_empty());
        keys(&mut app, b, &[OPEN]);
        assert_eq!(texts(&app), [""; 0]);
        let theirs = Some(("theirs".to_owned(), false));
        assert_eq!(common::clipboard(), theirs, "it is not ours");
    }
);

#[test]
fn an_idle_minute_wakes_nothing() {
    saman::entry(|b| {
        let rt = pool();
        let dir = tempfile::tempdir().unwrap();
        let (mut stub, mut app, _) = in_file(b, &rt, dir.path(), TWO);
        stub.hold(ASKS);
        let start = std::time::UNIX_EPOCH + Duration::from_secs(1_800_000_000);
        let clock = stund::Manual::with_wall(start);
        let _now = clock.on_this_thread();
        copy_two(&mut app, b);
        keys(&mut app, b, &[OPEN]);
        until_app(b, &rt, &mut app, |app| !app.pieces().waits());
        common::turn(&mut app, b, 1);
        while stub.try_next().is_some() {}
        // second by second, so that a failure says which message came, and when
        let (mut came, mut drawn) = (Vec::new(), Vec::new());
        for second in 1..=60 {
            clock.advance(Duration::from_secs(1));
            if common::turn_only(&mut app, b) != Changed::Nothing {
                drawn.push(second);
            }
            let (_, told) = app.poll_hub_told(b).unwrap();
            came.extend(told.iter().map(|m| {
                let words: String = format!("{m:?}").chars().take(300).collect();
                (second, words)
            }));
        }
        let asked: Vec<String> = std::iter::from_fn(|| stub.try_next())
            .map(|r| format!("{} {}", r["method"], r["params"]))
            .collect();
        assert!(
            came.is_empty() && drawn.is_empty(),
            "messages (second, message): {came:#?}\nframes at seconds {drawn:?}\nthe hub was asked: {asked:#?}"
        );
        drop((stub, app, rt));
    })
    .unwrap();
}

#[test]
fn with_no_answer_only_a_secret_name_gets_the_mark() {
    saman::entry(|b| {
        let rt = pool();
        let dir = tempfile::tempdir().unwrap();
        let (mut stub, mut app, file) = in_file(b, &rt, dir.path(), "TOKEN=abc");
        stub.hold(ASKS);
        let all = ["home", "shift+end", "ctrl+c"];
        keys(&mut app, b, &all);
        let text = || "TOKEN=abc".to_owned();
        assert_eq!(common::clipboard(), Some((text(), false)));
        let piece = app.pieces().rows()[0].clone();
        assert_eq!(piece.keep, Keep::Memory);
        assert!(app.pieces().asked(piece.id));
        let ask = rt.block_on(until(&mut stub, ASKS));
        assert_eq!(ask["params"]["paths"], json!([file.to_str().unwrap()]));
        // the answer corrects the piece, and the next copy
        stub.push(&json!({ "id": ask["id"], "result": says("denied") }));
        until_app(b, &rt, &mut app, |app| texts(app).is_empty());
        keys(&mut app, b, &all);
        assert_eq!(common::clipboard(), Some((text(), true)));
        assert_eq!(texts(&app), [""; 0]);
        drop((stub, app, rt));
    })
    .unwrap();
}

#[test]
fn a_secret_text_is_in_no_file_of_the_store() {
    saman::entry(|b| {
        let rt = pool();
        let dir = tempfile::tempdir().unwrap();
        let secret = ("server.pem", "hunter2-of-the-file");
        let (stub, mut app) = stored(b, &rt, dir.path(), secret);
        let mark = || common::clipboard().is_some_and(|(_, secret)| secret);
        keys(&mut app, b, &["shift+end", "ctrl+c"]);
        assert!(mark(), "a copy");
        // a text of another program that goes into such a file is no piece either
        common::set_clipboard("hunter2-of-a-page");
        common::offer(&mut app, b, 1);
        keys(&mut app, b, &["end", "ctrl+v", "shift+home", "ctrl+x"]);
        assert!(mark(), "a cut");
        common::set_secret_clipboard("hunter2-of-a-manager");
        common::offer(&mut app, b, 1);
        keys(&mut app, b, &["ctrl+v", OPEN]);
        assert_eq!(texts(&app), [""; 0]);
        app.end_pieces(b);
        assert!(!bytes_have(b, &store(dir.path()), "hunter2"));
        drop((stub, app, rt));
    })
    .unwrap();
}

/// A made-up key id: the content rule knows it, the name rule says nothing of its file.
const KEY: &str = concat!("AKIA", "ABCDEFGHIJKLMNOP");

// Proves: a text that holds a secret is no piece, whatever its file: a copy, a cut and a text of another program, and it
// is still pasted.
#[test]
fn a_copied_token_is_in_no_file_of_the_store() {
    saman::entry(|b| {
        let rt = pool();
        let dir = tempfile::tempdir().unwrap();
        let (stub, mut app) = stored(b, &rt, dir.path(), ("a.txt", KEY));
        stub.answer(ASKS, says("normal"));
        keys(&mut app, b, &["shift+end", "ctrl+c"]);
        assert_eq!(common::clipboard(), Some((KEY.to_owned(), false)));
        keys(&mut app, b, &["end", "enter", "ctrl+v"]);
        assert_eq!(app.window_rows(1), [KEY, KEY], "a copy is pasted");
        keys(&mut app, b, &["shift+home", "ctrl+x", "ctrl+v"]);
        assert_eq!(app.window_rows(1), [KEY, KEY], "and a cut");
        let outside = format!("{KEY} from a page");
        common::set_clipboard(&outside);
        common::offer(&mut app, b, 1);
        keys(&mut app, b, &["enter", "ctrl+v", OPEN]);
        assert_eq!(texts(&app), [""; 0]);
        shows(&mut app, 1, "Secret text \u{b7} not kept");
        app.end_pieces(b);
        assert!(!bytes_have(b, &store(dir.path()), KEY));
        drop((stub, app, rt));
    })
    .unwrap();
}

// Proves: a deletion that holds a secret is no row, while its text is open and after it closed. The one that stands beside
// it is.
#[test]
fn a_deleted_token_is_never_in_the_list() {
    saman::entry(|b| {
        let rt = pool();
        let dir = tempfile::tempdir().unwrap();
        let line = "a line of twenty letters and more";
        let text = format!("{KEY}\n{line}");
        let (stub, mut app) = stored(b, &rt, dir.path(), ("a.txt", &text));
        stub.answer(ASKS, says("normal"));
        keys(&mut app, b, &["shift+end", "delete", "down", "home"]);
        keys(&mut app, b, &["shift+end", "delete"]);
        save(b, &rt, &mut app);
        command(&mut app, b, 1, "clipboard.open");
        command(&mut app, b, 1, "clipboard.filter-deleted");
        shows(&mut app, 1, line);
        hides(&mut app, 1, KEY);
        app.close_file_tab(1, &project_file(b, dir.path(), "a.txt"))
            .unwrap();
        until_app(b, &rt, &mut app, |app| {
            common::turn(app, b, 1);
            app.window_rows(1) == [line]
        });
        hides(&mut app, 1, KEY);
        drop((stub, app, rt));
    })
    .unwrap();
}

// Proves: a text that was read from another program before its paste into a private file is no piece after it, and on no
// disk.
#[test]
fn an_outside_text_that_was_a_piece_before_its_paste_into_a_private_file_goes() {
    saman::entry(|b| {
        let rt = pool();
        let dir = tempfile::tempdir().unwrap();
        let (stub, mut app) = stored(b, &rt, dir.path(), ("plan.md", "x"));
        stub.answer(ASKS, says("denied"));
        common::set_clipboard("a-line-of-a-page");
        common::offer(&mut app, b, 1);
        // the list reads it
        keys(&mut app, b, &[OPEN]);
        assert_eq!(texts(&app), ["a-line-of-a-page"]);
        keys(&mut app, b, &["escape", "ctrl+v"]);
        rows_are(b, &rt, &mut app, &["a-line-of-a-pagex"]);
        until_app(b, &rt, &mut app, |app| texts(app).is_empty());
        app.end_pieces(b);
        assert!(!bytes_have(b, &store(dir.path()), "a-line-of-a-page"));
        drop((stub, app, rt));
    })
    .unwrap();
}

// Proves: "Delete all pieces" asks one time with the number; the pinned ones stay.
#[test]
fn delete_all_pieces_asks_one_time_and_leaves_the_pinned_ones() {
    saman::entry(|b| {
        let rt = pool();
        let dir = tempfile::tempdir().unwrap();
        let (stub, mut app) = stored(b, &rt, dir.path(), ("a.txt", TWO));
        stub.answer(ASKS, says("normal"));
        copy_two(&mut app, b);
        keys(&mut app, b, &["home", "shift+right", "ctrl+c", OPEN]);
        assert_eq!(texts(&app), ["g", "gamma", "alpha beta"]);
        command(&mut app, b, 1, "clipboard.pin");
        command(&mut app, b, 1, "clipboard.delete-all");
        shows(&mut app, 1, "2 pieces");
        // the answer that changes nothing has the keyboard
        keys(&mut app, b, &["enter"]);
        assert_eq!(texts(&app).len(), 3);
        command(&mut app, b, 1, "clipboard.delete-all");
        keys(&mut app, b, &["tab", "enter"]);
        until_app(b, &rt, &mut app, |app| texts(app) == ["g"]);
        app.end_pieces(b);
        assert!(!bytes_have(b, &store(dir.path()), "alpha beta"));
        drop((stub, app, rt));
    })
    .unwrap();
}

// Proves: a text of another program that goes into a file is judged as a copy from that file is: it is on the disk only
// when the hub says that the file is normal.
#[test]
fn a_paste_from_another_program_goes_by_the_file_that_got_it() {
    saman::entry(|b| {
        // none: the hub does not answer
        for word in [Some("denied"), Some("ignored"), None, Some("normal")] {
            let rt = pool();
            let dir = tempfile::tempdir().unwrap();
            // a name that says nothing: only the hub knows that the file is on the user's list
            let (stub, mut app) = stored(b, &rt, dir.path(), ("plan.md", "x"));
            match word {
                Some(word) => stub.answer(ASKS, says(word)),
                None => stub.hold(ASKS),
            }
            common::set_clipboard("a-line-of-a-page");
            common::offer(&mut app, b, 1);
            keys(&mut app, b, &["ctrl+v"]);
            rows_are(b, &rt, &mut app, &["a-line-of-a-pagex"]);
            let judged = |app: &App| {
                let rows = app.pieces().rows();
                rows.iter().all(|p| !app.pieces().asked(p.id))
            };
            match word {
                Some("denied") => until_app(b, &rt, &mut app, |app| texts(app).is_empty()),
                Some(_) => {
                    until_app(b, &rt, &mut app, |app| judged(app));
                    assert_eq!(texts(&app), ["a-line-of-a-page"], "{word:?}");
                }
                None => assert_eq!(texts(&app), ["a-line-of-a-page"]),
            }
            app.end_pieces(b);
            let disk = bytes_have(b, &store(dir.path()), "a-line-of-a-page");
            assert_eq!(disk, word == Some("normal"), "{word:?}");
            drop((stub, app, rt));
        }
    })
    .unwrap();
}

#[test]
fn the_text_of_a_normal_file_is_on_the_disk_after_the_answer() {
    saman::entry(|b| {
        let rt = pool();
        let dir = tempfile::tempdir().unwrap();
        let (stub, mut app) = stored(b, &rt, dir.path(), ("a.txt", "a-plain-text"));
        stub.answer(ASKS, says("normal"));
        keys(&mut app, b, &["shift+end", "ctrl+c"]);
        let id = app.pieces().rows()[0].id;
        until_app(b, &rt, &mut app, |app| !app.pieces().asked(id));
        app.end_pieces(b);
        assert!(bytes_have(b, &store(dir.path()), "a-plain-text"));
        drop((stub, app, rt));
    })
    .unwrap();
}

// Proves: the list never shows a deletion of a closed file that the hub calls private, whether its word comes before the
// close or after it.
#[test]
fn no_deletion_of_a_closed_private_file_stays_in_the_list() {
    saman::entry(|b| {
        for word in ["denied", "ignored"] {
            for known in [false, true] {
                let rt = pool();
                let dir = tempfile::tempdir().unwrap();
                let (mut stub, mut app) = stored(b, &rt, dir.path(), ("a.txt", "TOKEN=abc"));
                let file = project_file(b, dir.path(), "a.txt");
                if known {
                    stub.answer(ASKS, says(word));
                    common::type_keys(&mut app, b, 1, "my ");
                    save(b, &rt, &mut app);
                    until_app(b, &rt, &mut app, |app| app.journals_asked() == 0);
                } else {
                    stub.hold(ASKS);
                }
                keys(&mut app, b, &["shift+end", "delete"]);
                save(b, &rt, &mut app);
                command(&mut app, b, 1, "clipboard.open");
                command(&mut app, b, 1, "clipboard.filter-deleted");
                app.close_file_tab(1, &file).unwrap();
                common::turn(&mut app, b, 1);
                // the word for each ask that waits
                stub.answer(ASKS, says(word));
                let hub = std::cell::RefCell::new(&mut stub);
                until_app(b, &rt, &mut app, |app| {
                    let mut hub = hub.borrow_mut();
                    while let Some(ask) = hub.try_next() {
                        if ask["method"] == ASKS && !known {
                            hub.push(&json!({ "id": ask["id"], "result": says(word) }));
                        }
                    }
                    app.flush_io();
                    common::turn(app, b, 1);
                    // with no piece either the view says that nothing is here
                    let text = app.window_text(1);
                    let none = ["Nothing deleted yet.", "Nothing here yet"];
                    app.journals_asked() == 0 && none.iter().any(|n| text.contains(n))
                });
                drop((stub, app, rt));
            }
        }
    })
    .unwrap();
}

// Proves: the copy of a kept text is a copy from its file: of a private one it has the mark of a secret and is no piece.
#[test]
fn a_kept_text_of_a_private_file_has_the_mark_and_is_no_piece() {
    saman::entry(|b| {
        for (word, secret) in [("denied", true), ("normal", false)] {
            let rt = pool();
            let dir = tempfile::tempdir().unwrap();
            let (stub, mut app, file) = in_file(b, &rt, dir.path(), "TOKEN=abc\ntwo");
            // a private file has no kept text of its own: the text is kept while the file is normal, and the file is
            // private when the kept text is copied
            stub.answer(ASKS, says("normal"));
            let known = |app: &App| {
                let rows = app.pieces().rows();
                rows.iter().all(|p| !app.pieces().asked(p.id))
            };
            common::type_keys(&mut app, b, 1, "my ");
            eitri::fs::write(b, &file, "theirs\ntwo").unwrap();
            until_app(b, &rt, &mut app, |app| {
                app.window_text(1).contains("See both")
            });
            command(&mut app, b, 1, "file.keep-disk");
            rows_are(b, &rt, &mut app, &["theirs", "two"]);
            stub.answer(ASKS, says(word));
            keys(&mut app, b, &["shift+end", "ctrl+c", "home"]);
            until_app(b, &rt, &mut app, |app| known(app));
            command(&mut app, b, 1, "file.show-kept");
            until_app(b, &rt, &mut app, |app| {
                app.palette_text(1).contains("you kept the file")
            });
            keys(&mut app, b, &["ctrl+c"]);
            let kept = "my TOKEN=abc\ntwo".to_owned();
            let copied = Some((kept.clone(), secret));
            until_app(b, &rt, &mut app, |app| {
                common::turn(app, b, 1);
                common::clipboard() == copied
            });
            assert_eq!(texts(&app).first() == Some(&kept), !secret, "{word}");
            drop((stub, app, rt));
        }
    })
    .unwrap();
}

run!(
    a_kill_and_a_paste_with_the_strip_open_are_in_the_text_under_it,
    "one two three four five\nsix",
    |b, rt, app, file| {
        let theirs = "ONE two three four five\nsix";
        common::type_keys(&mut app, b, 1, "my ");
        eitri::fs::write(b, &file, theirs).unwrap();
        until_app(b, &rt, &mut app, |app| {
            app.window_text(1).contains("See both")
        });
        let kill = "edit.kill-word-forward";
        for id in [kill, kill] {
            command(&mut app, b, 1, id);
        }
        assert_eq!(app.window_rows(1), ["my  three four five", "six"]);
        assert_eq!(texts(&app), ["one two"]);
        keys(&mut app, b, &["ctrl+v"]);
        assert_eq!(app.window_rows(1), ["my one two three four five", "six"]);
        // and with the keys in the strip: two kills are still one text
        for id in ["strip.focus", kill, kill] {
            command(&mut app, b, 1, id);
        }
        assert_eq!(app.window_rows(1), ["my one two five", "six"]);
        assert_eq!(texts(&app), [" three four", "one two"]);
        command(&mut app, b, 1, "edit.paste");
        assert_eq!(app.window_rows(1), ["my one two three four five", "six"]);
        // a piece goes into the text, which shows again when the two were compared
        command(&mut app, b, 1, "file.compare");
        until_app(b, &rt, &mut app, |app| {
            app.window_text(1).contains("the file \u{2192} your text")
        });
        keys(&mut app, b, &[OPEN]);
        shows(&mut app, 1, "Paste into long.txt");
        keys(&mut app, b, &["enter"]);
        let twice = "my one two three four three four five";
        assert_eq!(app.window_rows(1), [twice, "six"]);
        shows(&mut app, 1, "See both");
        keys(&mut app, b, &["ctrl+z"]);
        assert_eq!(app.window_rows(1), ["my one two three four five", "six"]);
        assert_eq!(on_disk(b, &file), theirs);
    }
);

// Proves: a text that the user lets go leaves its deletions in the list: they are in the history of its file.
#[test]
fn the_deletions_of_a_text_that_the_user_lets_go_are_in_the_list() {
    saman::entry(|b| {
        let rt = pool();
        let dir = tempfile::tempdir().unwrap();
        let (stub, mut app) = stored(b, &rt, dir.path(), ("a.txt", "one\ntwo"));
        stub.answer(ASKS, says("normal"));
        let file = project_file(b, dir.path(), "a.txt");
        keys(&mut app, b, &["shift+end", "delete"]);
        save(b, &rt, &mut app);
        common::type_keys(&mut app, b, 1, "my ");
        eitri::fs::write(b, &file, b"\x00\x01\xff").unwrap();
        until_app(b, &rt, &mut app, |app| {
            app.window_text(1).contains("It is not text now.")
        });
        command(&mut app, b, 1, "clipboard.open");
        command(&mut app, b, 1, "clipboard.filter-deleted");
        command(&mut app, b, 1, "file.keep-disk");
        until_app(b, &rt, &mut app, |app| {
            app.flush_io();
            common::turn(app, b, 1);
            app.unsaved_tabs().is_empty() && app.window_rows(1) == ["one"]
        });
        drop((stub, app, rt));
    })
    .unwrap();
}

#[test]
fn a_pinned_piece_asks_before_it_goes() {
    saman::entry(|b| {
        let rt = pool();
        let dir = tempfile::tempdir().unwrap();
        let id = PieceIds::new_run(b).unwrap().next_id();
        let now = stund::wall().duration_since(std::time::UNIX_EPOCH);
        let now = now.unwrap().as_millis() as u64;
        let mut log = PieceLog::open(b, &store(dir.path()), Limits::default(), now);
        let new = NewPiece {
            id,
            how: How::Copied,
            origin: Origin::Field,
            parts: Vec::new(),
            text: "the footer".into(),
        };
        log.add(b, new, Keep::Disk, now);
        log.pin(b, id, true).unwrap();
        drop(log);
        let (stub, mut app) = stored(b, &rt, dir.path(), ("a.txt", "one"));
        until_app(b, &rt, &mut app, |app| !texts(app).is_empty());
        keys(&mut app, b, &[OPEN, "shift+delete"]);
        let asks = "Delete \u{201c}the footer\u{201d}?";
        shows(&mut app, 1, asks);
        // the answer that changes nothing has the keyboard
        keys(&mut app, b, &["enter"]);
        hides(&mut app, 1, asks);
        assert_eq!(texts(&app), ["the footer"]);
        keys(&mut app, b, &["shift+delete"]);
        shows(&mut app, 1, asks);
        keys(&mut app, b, &["escape"]);
        hides(&mut app, 1, asks);
        assert_eq!(texts(&app), ["the footer"]);
        keys(&mut app, b, &["shift+delete"]);
        let no = common::middle(&mut app, 1, "Keep it");
        common::click(&mut app, b, 1, no);
        assert_eq!(texts(&app), ["the footer"]);
        // the arrow goes to the other answer
        keys(&mut app, b, &["shift+delete", "right", "enter"]);
        until_app(b, &rt, &mut app, |app| texts(app).is_empty());
        drop((stub, app, rt));
    })
    .unwrap();
}

#[test]
fn no_agent_tool_wire_method_or_luau_type_reads_a_piece() {
    let registry = bod::Registry::linked().unwrap();
    let mut acts = 0;
    for command in registry.list() {
        let id = command.id.0.as_str();
        if id.starts_with("clipboard.") || id == "history.pause" {
            acts += 1;
            let users = matches!(
                command.exposure,
                bod::Exposure::Palette | bod::Exposure::KeyOnly
            );
            assert!(users, "{id} is not only the user's");
        }
    }
    assert_eq!(acts, 35);
}
