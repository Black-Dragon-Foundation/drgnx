//! The History of a file and of a project: its rows, what Enter does with the selected one, and the commands that delete a
//! history (docs/develop/history.md, "The views").
//! test-pattern: real socket (the stub hub of `erindi::stub`); the files, the journals and the packs are real ones in a temp
//! folder, the keys come in as queued keys, and what the user sees is read from the app's window.

use std::path::{Path, PathBuf};

use drgnx::frame::App;
use serde_json::{Value, json};

use crate::common;
use crate::cursor::keys;
use crate::explorer::{Wire, pool};
use crate::forget::files_with;
use crate::pane::until_app;
use crate::pieces::{project_file, stored};
use crate::typing::{on_disk, save};

const PRIVATE: &str = "files/private";
const TEXT: &str = "one\ntwo\nthree";
/// The text that a history has and the file has not.
const GOES: &str = "the-word-of-the-day";

macro_rules! run {
    ($name:ident, $settings:expr, |$b:ident, $rt:ident, $dir:ident, $stub:ident, $app:ident, $file:ident| $body:block) => {
        #[test]
        fn $name() {
            saman::entry(|$b| {
                let $rt = pool();
                let temp = tempfile::tempdir().unwrap();
                let $dir = temp.path();
                let settings: Option<String> = $settings($b, $dir);
                if let Some(text) = settings {
                    eitri::fs::write($b, $dir.join("settings.toml"), text).unwrap();
                }
                let (mut wire, mut $app) = stored($b, &$rt, $dir, ("long.txt", TEXT));
                let $file = project_file($b, $dir, "long.txt");
                let $stub: &mut Wire = &mut wire;
                $stub.answer(PRIVATE, json!({ "files": ["normal"] }));
                $body
                drop((wire, $app, $rt, $file));
            })
            .unwrap();
        }
    };
}

fn plain(_: &saman::Blocking, _: &Path) -> Option<String> {
    None
}

/// The files of the history that have [`GOES`]: the project has its own files, and the journals theirs.
fn kept(b: &saman::Blocking, dir: &Path) -> Vec<PathBuf> {
    let mut with = files_with(b, dir, GOES);
    with.retain(|p| !p.starts_with(dir.join("proj")) && !p.starts_with(dir.join("streams")));
    with
}

fn command(app: &mut App, b: &saman::Blocking, id: &str) {
    app.run_id(b, 1, id, Value::Null);
    common::turn(app, b, 1);
}

/// The view has the answer to what the user asked last: its rows, the selected one with a `>`.
fn rows(b: &saman::Blocking, rt: &saman::Executor, app: &mut App) -> Vec<String> {
    until_app(b, rt, app, |app| {
        common::turn(app, b, 1);
        app.past_rows(1).is_some_and(|(rests, _)| rests)
    });
    app.past_rows(1).map(|(_, rows)| rows).unwrap_or_default()
}

/// Up or down until the selected row has WORDS: a view opens at its first change, which can be below them.
#[track_caller]
fn pick(b: &saman::Blocking, rt: &saman::Executor, app: &mut App, words: &str) {
    let all = rows(b, rt, app);
    for _ in 0..all.len() {
        let now = rows(b, rt, app);
        let on = now.iter().position(|r| r.starts_with('>'));
        if on.is_some_and(|on| now[on].contains(words)) {
            return;
        }
        let to = now.iter().position(|r| r.contains(words));
        keys(app, b, &[if to < on { "up" } else { "down" }]);
    }
    panic!("no row {words}: {all:#?}");
}

/// The window shows WORDS.
fn says(b: &saman::Blocking, rt: &saman::Executor, app: &mut App, words: &str) {
    until_app(b, rt, app, |app| {
        common::turn(app, b, 1);
        app.window_text(1).contains(words)
    });
}

/// The text shows again and is TEXT.
fn text_is(b: &saman::Blocking, rt: &saman::Executor, app: &mut App, text: &[&str]) {
    until_app(b, rt, app, |app| {
        common::turn(app, b, 1);
        app.past_rows(1).is_none() && app.window_rows(1) == text
    });
}

/// An `X` before the first line, which is saved, and then a `Y` before the last one.
fn two_changes(b: &saman::Blocking, rt: &saman::Executor, app: &mut App) {
    keys(app, b, &["ctrl+home"]);
    common::type_keys(app, b, 1, "X");
    save(b, rt, app);
    keys(app, b, &["ctrl+end", "home"]);
    common::type_keys(app, b, 1, "Y");
}

// Proves: enter on a mark goes to it, and on a change to before it; the step is one undo.
run!(
    enter_on_a_mark_goes_to_it_and_on_a_change_before_it,
    plain,
    |b, rt, _dir, _stub, app, file| {
        two_changes(b, &rt, &mut app);
        keys(&mut app, b, &["ctrl+alt+z"]);
        let all = rows(b, &rt, &mut app);
        assert_eq!(all.len(), 3, "{all:#?}");
        assert!(
            all[0].starts_with("> ") && all[0].contains("you typed 1 character \u{b7} line 3"),
            "{all:#?}"
        );
        assert!(
            all[1].contains("saved") && all[2].contains("line 1"),
            "{all:#?}"
        );
        assert!(app.window_text(1).contains("Go back to before this change"));
        keys(&mut app, b, &["enter"]);
        text_is(b, &rt, &mut app, &["Xone", "two", "three"]);
        keys(&mut app, b, &["ctrl+z"]);
        text_is(b, &rt, &mut app, &["Xone", "two", "Ythree"]);

        keys(&mut app, b, &["ctrl+alt+z"]);
        pick(b, &rt, &mut app, "saved");
        assert!(app.window_text(1).contains("Go back to this save"));
        keys(&mut app, b, &["enter"]);
        text_is(b, &rt, &mut app, &["Xone", "two", "three"]);
        // the file on the disk is the user's to write
        assert_eq!(on_disk(b, &file), "Xone\ntwo\nthree");

        keys(&mut app, b, &["ctrl+alt+z"]);
        pick(b, &rt, &mut app, "line 1");
        keys(&mut app, b, &["enter"]);
        text_is(b, &rt, &mut app, &["one", "two", "three"]);
    }
);

// Proves: the same key goes to the older row, Escape gives the text back, and nothing changed.
run!(
    escape_leaves_the_text_as_it_is,
    plain,
    |b, rt, _dir, _stub, app, _file| {
        two_changes(b, &rt, &mut app);
        keys(&mut app, b, &["ctrl+alt+z"]);
        rows(b, &rt, &mut app);
        keys(&mut app, b, &["ctrl+alt+z"]);
        let all = rows(b, &rt, &mut app);
        assert!(all[1].starts_with("> "), "{all:#?}");
        keys(&mut app, b, &["ctrl+shift+z"]);
        let all = rows(b, &rt, &mut app);
        assert!(all[0].starts_with("> "), "{all:#?}");
        keys(&mut app, b, &["escape"]);
        text_is(b, &rt, &mut app, &["Xone", "two", "Ythree"]);
        // the keys are in the text again
        common::type_keys(&mut app, b, 1, "Z");
        text_is(b, &rt, &mut app, &["Xone", "two", "YZthree"]);
    }
);

// Proves: with a selection only its changes are in the list, and Enter changes nothing outside it.
run!(
    a_selection_has_a_history_of_its_own,
    plain,
    |b, rt, _dir, _stub, app, _file| {
        two_changes(b, &rt, &mut app);
        keys(&mut app, b, &["ctrl+home", "shift+end", "ctrl+alt+z"]);
        let all = rows(b, &rt, &mut app);
        assert!(all.iter().all(|r| !r.contains("line 3")), "{all:#?}");
        pick(b, &rt, &mut app, "line 1");
        keys(&mut app, b, &["enter"]);
        text_is(b, &rt, &mut app, &["one", "two", "Ythree"]);
    }
);

// Proves: a change is taken out, all later ones stay, and one undo gives the same text.
run!(
    take_out_then_undo_gives_the_same_text,
    plain,
    |b, rt, _dir, _stub, app, _file| {
        two_changes(b, &rt, &mut app);
        keys(&mut app, b, &["ctrl+alt+z"]);
        pick(b, &rt, &mut app, "line 1");
        keys(&mut app, b, &["shift+right"]);
        rows(b, &rt, &mut app);
        assert!(app.window_text(1).contains("Take out this change"));
        keys(&mut app, b, &["enter"]);
        text_is(b, &rt, &mut app, &["one", "two", "Ythree"]);
        keys(&mut app, b, &["ctrl+z"]);
        text_is(b, &rt, &mut app, &["Xone", "two", "Ythree"]);
    }
);

// Proves: a change that is out already cannot be taken out one more time, and Enter does nothing there.
run!(
    an_undone_change_cannot_be_taken_out,
    plain,
    |b, rt, _dir, _stub, app, _file| {
        two_changes(b, &rt, &mut app);
        keys(&mut app, b, &["ctrl+z", "ctrl+alt+z"]);
        pick(b, &rt, &mut app, "undone: you typed");
        keys(&mut app, b, &["shift+right"]);
        rows(b, &rt, &mut app);
        says(b, &rt, &mut app, "This change is undone already.");
        keys(&mut app, b, &["enter"]);
        rows(b, &rt, &mut app);
        keys(&mut app, b, &["escape"]);
        text_is(b, &rt, &mut app, &["Xone", "two", "three"]);
    }
);

// Proves: a place that a later change touches waits for an answer, and nothing is written before the last one.
run!(
    take_out_asks_when_a_later_change_touches_it_and_never_writes_before,
    plain,
    |b, rt, _dir, _stub, app, _file| {
        keys(&mut app, b, &["ctrl+home", "down", "end"]);
        common::set_clipboard("AAA");
        keys(&mut app, b, &["ctrl+v"]);
        save(b, &rt, &mut app);
        keys(&mut app, b, &["left", "shift+left"]);
        common::type_keys(&mut app, b, 1, "B");
        keys(&mut app, b, &["ctrl+alt+z"]);
        pick(b, &rt, &mut app, "you pasted 3 characters");
        keys(&mut app, b, &["shift+right"]);
        rows(b, &rt, &mut app);
        says(b, &rt, &mut app, "Line 2 was changed again at");
        let take = common::middle(&mut app, 1, "Take the old text");
        common::click(&mut app, b, 1, take);
        rows(b, &rt, &mut app);
        assert!(!app.window_text(1).contains("was changed again at"));
        // it is a picture until now
        keys(&mut app, b, &["escape"]);
        text_is(b, &rt, &mut app, &["one", "twoABA", "three"]);
    }
);

// Proves: what another program changes at another place is in the result, and Enter works.
run!(
    a_change_at_another_place_moves_the_result_and_enter_works,
    plain,
    |b, rt, _dir, _stub, app, file| {
        two_changes(b, &rt, &mut app);
        save(b, &rt, &mut app);
        keys(&mut app, b, &["ctrl+alt+z"]);
        pick(b, &rt, &mut app, "line 3");
        eitri::fs::write(b, &file, "Xone\nnew\ntwo\nYthree").unwrap();
        until_app(b, &rt, &mut app, |app| {
            common::turn(app, b, 1);
            app.window_rows(1).iter().any(|r| r == "new")
        });
        rows(b, &rt, &mut app);
        assert!(!app.window_text(1).contains("The text changed here."));
        keys(&mut app, b, &["enter"]);
        text_is(b, &rt, &mut app, &["Xone", "new", "two", "three"]);
    }
);

// Proves: a change at the place that shows is said, the first Enter only accepts it, and the next one works.
run!(
    a_change_at_the_same_place_asks_to_look_again,
    plain,
    |b, rt, _dir, _stub, app, file| {
        two_changes(b, &rt, &mut app);
        save(b, &rt, &mut app);
        keys(&mut app, b, &["ctrl+alt+z"]);
        pick(b, &rt, &mut app, "line 3");
        eitri::fs::write(b, &file, "Xone\ntwo\nYthree!").unwrap();
        says(b, &rt, &mut app, "The text changed here. Look again.");
        rows(b, &rt, &mut app);
        keys(&mut app, b, &["enter"]);
        rows(b, &rt, &mut app);
        assert!(!app.window_text(1).contains("The text changed here."));
        keys(&mut app, b, &["enter"]);
        text_is(b, &rt, &mut app, &["Xone", "two", "three"]);
    }
);

// Proves: a pause of the user leaves a time of which nothing is known. A change of before it shows alone, and Enter does
// not write it.
run!(
    beyond_a_gap_a_state_can_be_copied_and_not_restored,
    plain,
    |b, rt, dir, _stub, app, _file| {
        keys(&mut app, b, &["ctrl+home"]);
        common::type_keys(&mut app, b, 1, "X");
        save(b, &rt, &mut app);
        command(&mut app, b, "history.pause");
        common::type_keys(&mut app, b, 1, GOES);
        save(b, &rt, &mut app);
        command(&mut app, b, "history.pause");
        keys(&mut app, b, &["ctrl+end"]);
        common::type_keys(&mut app, b, 1, "Y");
        save(b, &rt, &mut app);
        keys(&mut app, b, &["ctrl+alt+z"]);
        let all = rows(b, &rt, &mut app);
        assert!(all.iter().any(|r| r.contains("nothing ")), "{all:#?}");
        pick(b, &rt, &mut app, "you typed 1 character \u{b7} line 1");
        says(b, &rt, &mut app, "Nothing was kept");
        keys(&mut app, b, &["enter"]);
        rows(b, &rt, &mut app);
        keys(&mut app, b, &["escape"]);
        let first = format!("X{GOES}one");
        text_is(b, &rt, &mut app, &[&first, "two", "threeY"]);
        assert!(kept(b, dir).is_empty());
    }
);

// Proves: a file that `history.leave-out` names has no history, and the view says why.
run!(
    a_file_that_the_settings_leave_out_has_no_history,
    |b, dir| {
        let root = eitri::fs::canonicalize(b, dir).unwrap();
        Some(format!(
            "history.leave-out = [{:?}]\n",
            root.to_str().unwrap()
        ))
    },
    |b, rt, dir, _stub, app, _file| {
        common::type_keys(&mut app, b, 1, GOES);
        save(b, &rt, &mut app);
        keys(&mut app, b, &["shift+home", "delete"]);
        save(b, &rt, &mut app);
        keys(&mut app, b, &["ctrl+alt+z"]);
        rows(b, &rt, &mut app);
        says(b, &rt, &mut app, "You switched it off.");
        assert!(kept(b, dir).is_empty());
    }
);

// Proves: the history of a file that becomes a private one goes, and the view says why it is empty.
run!(
    the_history_of_a_file_that_becomes_private_goes,
    plain,
    |b, rt, dir, stub, app, _file| {
        common::type_keys(&mut app, b, 1, GOES);
        save(b, &rt, &mut app);
        keys(&mut app, b, &["shift+home", "delete"]);
        stub.answer(PRIVATE, json!({ "files": ["denied"] }));
        save(b, &rt, &mut app);
        until_app(b, &rt, &mut app, |app| {
            common::turn(app, b, 1);
            app.flush_io();
            kept(b, dir).is_empty()
        });
        keys(&mut app, b, &["ctrl+alt+z"]);
        rows(b, &rt, &mut app);
        says(b, &rt, &mut app, "It is a secret file.");
    }
);

// Proves: a history is deleted only after a question whose first answer keeps it, and then it is in no file.
run!(
    the_history_of_a_file_is_deleted_after_one_question,
    plain,
    |b, rt, dir, _stub, app, _file| {
        delete_after_a_question(
            b,
            &rt,
            &mut app,
            dir,
            "history.forget-file",
            "Delete the history of long.txt?",
        );
        text_is_after_forget(b, &rt, &mut app);
    }
);

run!(
    the_history_of_a_project_is_deleted_after_one_question,
    plain,
    |b, rt, dir, _stub, app, _file| {
        delete_after_a_question(
            b,
            &rt,
            &mut app,
            dir,
            "history.forget-project",
            "Delete the history of all files of ",
        );
        text_is_after_forget(b, &rt, &mut app);
    }
);

// Proves: `ctrl+z` in the search of a History takes back what was typed there, while there is something to take back.
run!(
    ctrl_z_in_the_search_of_a_history_repairs_the_word_first,
    plain,
    |b, rt, _dir, _stub, app, _file| {
        two_changes(b, &rt, &mut app);
        keys(&mut app, b, &["ctrl+alt+z"]);
        rows(b, &rt, &mut app);
        let search = |app: &mut App| {
            let boxes = app.window_boxes(1).into_iter();
            let mut found = boxes.filter(|x| x.kind == "input");
            found.next_back().expect("the search field")
        };
        let r = search(&mut app).rect;
        common::click(&mut app, b, 1, (r.x.0 + r.w.0 / 2.0, r.y.0 + r.h.0 / 2.0));
        common::type_keys(&mut app, b, 1, "qq");
        rows(b, &rt, &mut app);
        assert_eq!(search(&mut app).text, "qq");
        keys(&mut app, b, &["ctrl+z"]);
        rows(b, &rt, &mut app);
        assert_ne!(search(&mut app).text, "qq");
    }
);

fn delete_after_a_question(
    b: &saman::Blocking,
    rt: &saman::Executor,
    app: &mut App,
    dir: &std::path::Path,
    id: &str,
    asks: &str,
) {
    common::type_keys(app, b, 1, GOES);
    save(b, rt, app);
    keys(app, b, &["shift+home", "delete"]);
    save(b, rt, app);
    command(app, b, id);
    says(b, rt, app, asks);
    says(b, rt, app, "there is no way back");
    rows(b, rt, app);
    // the keys are on "Keep it"
    keys(app, b, &["enter"]);
    rows(b, rt, app);
    assert!(!app.window_text(1).contains(asks));
    assert!(!files_with(b, dir, GOES).is_empty(), "it is there still");
    command(app, b, id);
    says(b, rt, app, asks);
    rows(b, rt, app);
    keys(app, b, &["right", "enter"]);
    says(b, rt, app, "No change is kept for this");
    app.flush_io();
    assert!(kept(b, dir).is_empty());
}

/// The text of the file is not touched by the delete.
fn text_is_after_forget(b: &saman::Blocking, rt: &saman::Executor, app: &mut App) {
    keys(app, b, &["escape"]);
    text_is(b, rt, app, &["one", "two", "three"]);
}

/// The file is saved with another text than at its start, its tab is closed, and it is not there any more; the page of the
/// project shows its row.
fn deleted(b: &saman::Blocking, rt: &saman::Executor, app: &mut App, file: &std::path::Path) {
    two_changes(b, rt, app);
    save(b, rt, app);
    app.close_file_tab(1, file).unwrap();
    common::turn(app, b, 1);
    eitri::fs::remove_file(b, file).unwrap();
    command(app, b, "history.open-project");
    rows(b, rt, app);
    // the page opens with the keys in its search
    pick(b, rt, app, "long.txt \u{b7} deleted");
    assert!(app.window_text(1).contains("Make long.txt again"));
}

// Proves: the History of the project shows no old text of a file that is private now.
run!(
    the_history_of_a_project_leaves_out_a_private_file,
    plain,
    |b, rt, _dir, stub, app, file| {
        two_changes(b, &rt, &mut app);
        save(b, &rt, &mut app);
        command(&mut app, b, "history.open-project");
        let all = rows(b, &rt, &mut app);
        assert!(all.iter().any(|r| r.contains("long.txt")), "{all:#?}");
        keys(&mut app, b, &["escape"]);
        stub.answer(PRIVATE, json!({ "files": ["ignored"] }));
        command(&mut app, b, "history.open-project");
        let all = rows(b, &rt, &mut app);
        assert!(!all.iter().any(|r| r.contains("long.txt")), "{all:#?}");
    }
);

// Proves: a deleted file opens with its last text, which is not saved.
run!(
    a_deleted_file_comes_back,
    plain,
    |b, rt, _dir, _stub, app, file| {
        deleted(b, &rt, &mut app, &file);
        keys(&mut app, b, &["enter"]);
        text_is(b, &rt, &mut app, &["Xone", "two", "Ythree"]);
        assert_eq!(on_disk(b, &file), "");
        assert_eq!(app.unsaved_tabs().len(), 1);
    }
);

// Proves: a file that is there again meanwhile is not written.
run!(
    a_deleted_file_comes_back_only_if_its_path_is_free,
    plain,
    |b, rt, _dir, _stub, app, file| {
        deleted(b, &rt, &mut app, &file);
        eitri::fs::write(b, &file, "other").unwrap();
        keys(&mut app, b, &["enter"]);
        says(
            b,
            &rt,
            &mut app,
            "long.txt is there again. Nothing was written.",
        );
        assert_eq!(on_disk(b, &file), "other");
    }
);

// Proves: the undo of a selection leaves the newer change outside it, and stops with a word.
run!(
    an_undo_in_the_selection_leaves_all_other_text,
    plain,
    |b, rt, _dir, _stub, app, _file| {
        two_changes(b, &rt, &mut app);
        keys(&mut app, b, &["ctrl+home", "shift+end"]);
        command(&mut app, b, "edit.undo-in-selection");
        text_is(b, &rt, &mut app, &["one", "two", "Ythree"]);
        assert!(app.window_text(1).contains("Undo in the selection"));
        command(&mut app, b, "edit.undo-in-selection");
        says(b, &rt, &mut app, "Nothing to undo in the selection.");
        text_is(b, &rt, &mut app, &["one", "two", "Ythree"]);
    }
);

// Proves: the text of the last save comes back as one step.
run!(
    the_text_of_the_last_save_comes_back,
    plain,
    |b, rt, _dir, _stub, app, _file| {
        two_changes(b, &rt, &mut app);
        command(&mut app, b, "history.last-save");
        text_is(b, &rt, &mut app, &["Xone", "two", "three"]);
        keys(&mut app, b, &["ctrl+z"]);
        text_is(b, &rt, &mut app, &["Xone", "two", "Ythree"]);
        save(b, &rt, &mut app);
        command(&mut app, b, "history.last-save");
        says(b, &rt, &mut app, "Nothing changed since the last save.");
    }
);

// Proves: the place of a deleted text is its change in the History, and the last deleted text goes in again.
run!(
    the_origin_opens_the_text_or_the_change_that_has_it,
    plain,
    |b, rt, _dir, _stub, app, _file| {
        let long = "a long text that goes away";
        common::set_clipboard(long);
        keys(&mut app, b, &["ctrl+v"]);
        save(b, &rt, &mut app);
        keys(&mut app, b, &["shift+home", "delete"]);
        command(&mut app, b, "edit.paste-deleted");
        text_is(
            b,
            &rt,
            &mut app,
            &["a long text that goes awayone", "two", "three"],
        );
        keys(&mut app, b, &["ctrl+z", "ctrl+alt+v"]);
        command(&mut app, b, "clipboard.filter-deleted");
        command(&mut app, b, "clipboard.show-place");
        let all = rows(b, &rt, &mut app);
        let picked = all.iter().find(|r| r.starts_with('>'));
        assert!(
            picked.is_some_and(|r| r.contains("you deleted 26 characters")),
            "{all:#?}"
        );
    }
);

// Proves: a search that no piece has goes on in the History of the project with the same words.
run!(
    a_search_with_no_piece_goes_on_in_the_history,
    plain,
    |b, rt, _dir, _stub, app, _file| {
        common::type_keys(&mut app, b, 1, "ledger");
        save(b, &rt, &mut app);
        keys(&mut app, b, &["ctrl+alt+v"]);
        common::type_keys(&mut app, b, 1, "ledg");
        says(b, &rt, &mut app, "Look in History");
        keys(&mut app, b, &["enter"]);
        let all = rows(b, &rt, &mut app);
        assert_eq!(all.len(), 1, "{all:#?}");
        assert!(
            all[0].contains("you typed 6 characters \u{b7} long.txt"),
            "{all:#?}"
        );
        // Enter opens the file with its History at the change
        keys(&mut app, b, &["enter"]);
        until_app(b, &rt, &mut app, |app| {
            common::turn(app, b, 1);
            app.window_text(1).contains("Go back to before this change")
        });
    }
);
