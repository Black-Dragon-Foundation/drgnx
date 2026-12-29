//! The strip over a text whose file changed (docs/develop/text-pane.md, "The strip"): what it says, what each button does,
//! the compare view, the marks of the lines that came from the disk, the notice of the files that no pane shows, and the
//! list of kept texts. test-pattern: real socket (the stub hub of `erindi::stub`); the files and the kept texts are real
//! ones in a temp folder, and a branch is the `HEAD` file of a folder of git that no git runs in.

use drgnx::frame::{App, WindowAct};
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;

use crate::common;
use crate::cursor::{at, in_file, keys, start_of};
use crate::explorer::pool;
use crate::pane::{notices, read_done, rows_are, started, until_app};
use crate::thumb::views;
use crate::typing::{on_disk, run, save, titled};

const KEPT: &str = "The file stays as it is";

/// The window says TEXT.
fn says(b: &saman::Blocking, rt: &saman::Executor, app: &mut App, text: &str) {
    until_app(b, rt, app, |app| app.window_text(1).contains(text));
}

/// The strip asks no more.
fn quiet(b: &saman::Blocking, rt: &saman::Executor, app: &mut App) {
    until_app(b, rt, app, |app| {
        !app.window_text(1).contains("Your unsaved text")
    });
    common::draw(app, b, 1);
}

fn command(app: &mut App, b: &saman::Blocking, id: &str) {
    app.run_id(b, 1, id, serde_json::Value::Null);
    common::draw(app, b, 1);
}

fn saves_end(b: &saman::Blocking, rt: &saman::Executor, app: &mut App) {
    until_app(b, rt, app, |app| app.saves_pending() == 0);
    common::draw(app, b, 1);
}

run!(
    the_same_lines_changed_and_the_strip_asks_before_a_save,
    "one\ntwo",
    |b, rt, app, file| {
        common::type_keys(&mut app, b, 1, "my ");
        eitri::fs::write(b, &file, "theirs\ntwo").unwrap();
        says(
            b,
            &rt,
            &mut app,
            "changed on disk. Your unsaved text is kept.",
        );
        let said = app.window_text(1);
        for words in [
            "See both",
            "Keep mine",
            "Keep the file's",
            "Changed on disk",
        ] {
            assert!(said.contains(words), "{words}: {said}");
        }
        assert!(notices(&app).is_empty(), "the pane shows the strip");
        // typing goes on, a new line too, and the strip stays
        common::type_keys(&mut app, b, 1, "s");
        keys(&mut app, b, &["enter"]);
        assert_eq!(app.window_rows(1), ["my s", "one", "two"]);
        assert!(app.window_text(1).contains("See both"));
        // a save writes nothing: the keys go to the first button, the status bar says why, and Esc brings them back
        keys(&mut app, b, &["ctrl+s"]);
        assert_eq!(app.saves_pending(), 0);
        assert_eq!(on_disk(b, &file), "theirs\ntwo");
        let refused = "Not saved: the file changed. Choose in the strip above.";
        assert!(app.window_text(1).contains(refused));
        keys(&mut app, b, &["escape"]);
        common::type_keys(&mut app, b, 1, "x");
        assert_eq!(app.window_rows(1), ["my s", "xone", "two"]);
        // letters in the strip are the text's: none is lost, and the blank presses no button
        keys(&mut app, b, &["ctrl+s"]);
        common::type_keys(&mut app, b, 1, " y");
        assert_eq!(app.window_rows(1), ["my s", "x yone", "two"]);
        assert!(app.window_text(1).contains("See both"), "it still asks");
        // the first button, then Tab to the second one: "Keep mine"
        keys(&mut app, b, &["ctrl+f6", "tab", "enter"]);
        quiet(b, &rt, &mut app);
        assert_eq!(on_disk(b, &file), "theirs\ntwo", "nothing is written yet");
        assert_eq!(app.unsaved_tabs(), ["long.txt"]);
        assert!(!app.window_text(1).contains(refused));
        assert!(notices(&app).is_empty(), "{:?}", notices(&app));
        common::type_keys(&mut app, b, 1, "z");
        save(b, &rt, &mut app);
        assert_eq!(on_disk(b, &file), "my s\nx yzone\ntwo");
    }
);

run!(
    keys_that_come_before_a_frame_go_from_the_strip_to_the_text,
    "one",
    |b, rt, app, file| {
        common::type_keys(&mut app, b, 1, "my ");
        eitri::fs::write(b, &file, "theirs").unwrap();
        says(b, &rt, &mut app, "See both");
        keys(&mut app, b, &["ctrl+s"]);
        // no frame between them: the letters, and a command that changes the text
        for chord in ["a", "b", "backspace", "c"] {
            app.queue_key(1, lykill::parse_chord(chord).unwrap()[0]);
        }
        common::turn(&mut app, b, 1);
        assert_eq!(app.window_rows(1), ["my acone"]);
        assert_eq!(on_disk(b, &file), "theirs");
    }
);

run!(
    keep_mine_takes_the_other_lines_of_the_file_and_one_undo_asks_again,
    "one\ntwo\nthree\nfour\n",
    |b, rt, app, file| {
        common::type_keys(&mut app, b, 1, "my ");
        let theirs = "ONE\ntwo\nthree\nFOUR\n";
        eitri::fs::write(b, &file, theirs).unwrap();
        says(b, &rt, &mut app, "Keep mine");
        command(&mut app, b, "file.keep-mine");
        quiet(b, &rt, &mut app);
        assert_eq!(app.window_rows(1)[..4], ["my one", "two", "three", "FOUR"]);
        assert_eq!(on_disk(b, &file), theirs, "nothing is written yet");
        assert_eq!(app.unsaved_tabs(), ["long.txt"]);
        keys(&mut app, b, &["ctrl+z"]);
        says(b, &rt, &mut app, "Keep mine");
        assert_eq!(app.window_rows(1)[..4], ["my one", "two", "three", "four"]);
        command(&mut app, b, "file.keep-mine");
        quiet(b, &rt, &mut app);
        save(b, &rt, &mut app);
        assert_eq!(on_disk(b, &file), "my one\ntwo\nthree\nFOUR\n");
    }
);

run!(
    the_compare_view_shows_the_two_texts_and_goes_back,
    "one\ntwo\nthree\nfour\nfive\n",
    |b, rt, app, file| {
        keys(&mut app, b, &["down"]);
        common::type_keys(&mut app, b, 1, "my ");
        eitri::fs::write(b, &file, "one\nZWEI\nthree\nfour\nfive\n").unwrap();
        says(b, &rt, &mut app, "See both");
        command(&mut app, b, "file.compare");
        says(b, &rt, &mut app, "ZWEI");
        let said = app.window_text(1);
        assert!(
            said.contains("@@ 1 \u{b7} the file \u{2192} your text"),
            "{said}"
        );
        assert!(said.contains("See both"), "the strip stays");
        assert!(app.window_rows(1).is_empty(), "the text does not show");
        // each row at its place: the number, the sign and the text
        let boxes = app.window_boxes(1);
        let at = |text: &str| {
            let mut all = boxes.iter().filter(|x| x.kind == "text");
            all.find(|x| x.text == text)
                .unwrap_or_else(|| panic!("no {text}: {said}"))
                .rect
        };
        let (minus, theirs, mine) = (at("\u{2212}"), at("ZWEI"), at("my two"));
        assert_eq!(theirs.x.0 - minus.x.0, 18.0);
        assert_eq!(mine.y.0 - theirs.y.0, 21.0);
        // the file changes again: the view is of the text of now
        eitri::fs::write(b, &file, "one\nDEUX\nthree\nfour\nfive\n").unwrap();
        says(b, &rt, &mut app, "DEUX");
        assert!(!app.window_text(1).contains("ZWEI"));
        // the same button goes back
        command(&mut app, b, "file.compare");
        assert_eq!(app.window_rows(1)[1], "my two");
        // and Esc does
        command(&mut app, b, "file.compare");
        says(b, &rt, &mut app, "DEUX");
        keys(&mut app, b, &["escape"]);
        assert_eq!(app.window_rows(1)[1], "my two");
        common::type_keys(&mut app, b, 1, "!");
        assert_eq!(app.window_rows(1)[1], "my !two");
        // a choice ends the view with the question
        command(&mut app, b, "file.compare");
        says(b, &rt, &mut app, "DEUX");
        command(&mut app, b, "file.keep-mine");
        quiet(b, &rt, &mut app);
        assert_eq!(app.window_rows(1)[1], "my !two");
    }
);

run!(
    the_text_that_the_user_lets_go_is_in_the_list_of_kept_texts,
    "one\ntwo",
    |b, rt, app, file| {
        common::type_keys(&mut app, b, 1, "my ");
        eitri::fs::write(b, &file, "theirs\ntwo").unwrap();
        says(b, &rt, &mut app, "See both");
        command(&mut app, b, "file.keep-disk");
        rows_are(b, &rt, &mut app, &["theirs", "two"]);
        // the text comes first, and the end of the choice tells the tabs
        until_app(b, &rt, &mut app, |app| app.unsaved_tabs().is_empty());
        assert_eq!(
            titled(&app, KEPT),
            [(KEPT.to_owned(), "Your text is in Kept texts.".to_owned())]
        );
        // the button of the notice opens the list, and the notice goes
        common::draw(&mut app, b, 1);
        let boxes = app.notice_boxes(1);
        let show = boxes.iter().find(|x| x.text == "Show it");
        let show = show.unwrap_or_else(|| panic!("no button: {boxes:?}")).rect;
        let middle = (show.x.0 + show.w.0 / 2.0, show.y.0 + show.h.0 / 2.0);
        common::click(&mut app, b, 1, middle);
        assert!(notices(&app).is_empty(), "{:?}", notices(&app));
        common::draw(&mut app, b, 1);
        assert!(app.notice_boxes(1).iter().all(|x| x.text != "Show it"));
        until_app(b, &rt, &mut app, |app| {
            app.palette_text(1).contains("long.txt")
        });
        let said = app.palette_text(1);
        for words in [
            "1 line \u{b7} you kept the file",
            "today ",
            "compare with the file",
        ] {
            assert!(said.contains(words), "{words}: {said}");
        }
        // the key of a copy takes the text, and the list stays
        common::acts();
        keys(&mut app, b, &["ctrl+c"]);
        let copied = std::cell::RefCell::new(Vec::new());
        until_app(b, &rt, &mut app, |app| {
            // the turn gives the text to the desktop, as the run loop does after each message
            common::turn(app, b, 1);
            copied.borrow_mut().extend(common::acts());
            !copied.borrow().is_empty()
        });
        let want = WindowAct::CopyText {
            text: "my one\ntwo".into(),
            secret: false,
        };
        assert_eq!(copied.into_inner(), [(1, want)]);
        assert!(app.palette_mode(1).is_some());
        // Enter compares it with the file
        keys(&mut app, b, &["enter"]);
        assert!(app.palette_mode(1).is_none());
        says(b, &rt, &mut app, "the file \u{2192} your kept text");
        let said = app.window_text(1);
        assert!(said.contains("my one") && said.contains("theirs"), "{said}");
        keys(&mut app, b, &["escape"]);
        assert_eq!(app.window_rows(1), ["theirs", "two"]);
    }
);

run!(
    lines_from_the_disk_have_marks_until_the_cursor_comes_to_them,
    "one\ntwo\nthree\nfour\nfive\nsix\n",
    |b, rt, app, file| {
        common::type_keys(&mut app, b, 1, "my ");
        eitri::fs::write(b, &file, "one\ntwo\n3\n4\nfive\n").unwrap();
        rows_are(b, &rt, &mut app, &["my one", "two", "3", "4", "five"]);
        let said = app.window_text(1);
        assert!(said.contains("3 lines changed on disk"), "{said}");
        assert!(said.contains("Not saved") && !said.contains("Keep mine"));
        at(&mut app, 1, 4);
        keys(&mut app, b, &["down"]);
        assert!(app.window_text(1).contains("3 lines changed on disk"));
        keys(&mut app, b, &["down"]);
        let said = app.window_text(1);
        assert!(said.contains("1 line changed on disk"), "{said}");
        // an undo takes back what the user typed, and no line of the disk
        keys(&mut app, b, &["ctrl+z"]);
        assert_eq!(app.window_rows(1), ["one", "two", "3", "4", "five"]);
        keys(&mut app, b, &["ctrl+y"]);
        save(b, &rt, &mut app);
        assert_eq!(on_disk(b, &file), "my one\ntwo\n3\n4\nfive\n");
        assert!(!app.window_text(1).contains("changed on disk"));
    }
);

run!(
    a_file_that_is_gone_is_put_back_or_its_tab_closes,
    "one",
    |b, rt, app, file| {
        common::type_keys(&mut app, b, 1, "my ");
        eitri::fs::remove_file(b, &file).unwrap();
        says(b, &rt, &mut app, "is not on disk any more.");
        assert!(app.window_text(1).contains("Deleted on disk"));
        keys(&mut app, b, &["ctrl+f6", "enter"]);
        quiet(b, &rt, &mut app);
        assert!(
            !eitri::fs::exists(b, &file).unwrap(),
            "written when the user saves"
        );
        save(b, &rt, &mut app);
        assert_eq!(on_disk(b, &file), "my one");
        // and once more, with the other choice
        common::type_keys(&mut app, b, 1, "new ");
        eitri::fs::remove_file(b, &file).unwrap();
        says(b, &rt, &mut app, "Close the tab");
        command(&mut app, b, "file.close-changed");
        until_app(b, &rt, &mut app, |app| app.unsaved_tabs().is_empty());
        until_app(b, &rt, &mut app, |app| {
            !app.window_text(1).contains("Close the tab")
        });
        command(&mut app, b, "file.show-kept");
        until_app(b, &rt, &mut app, |app| {
            app.palette_text(1)
                .contains("1 line \u{b7} the file was deleted")
        });
    }
);

run!(
    a_file_that_is_no_text_any_more_has_two_ways_out,
    "one",
    |b, rt, app, file| {
        common::type_keys(&mut app, b, 1, "my ");
        eitri::fs::write(b, &file, b"\x00\x01\xff").unwrap();
        says(
            b,
            &rt,
            &mut app,
            "It is not text now. Your text would replace the whole file.",
        );
        command(&mut app, b, "file.compare");
        says(b, &rt, &mut app, "the file before \u{2192} your text");
        command(&mut app, b, "file.keep-disk");
        // the choice ends on the app's thread with its notice: the strip can go before that
        until_app(b, &rt, &mut app, |app| titled(app, KEPT).len() == 1);
        until_app(b, &rt, &mut app, |app| app.unsaved_tabs().is_empty());
        assert!(!app.window_text(1).contains("It is not text now."));
        assert!(app.window_rows(1).is_empty(), "{:?}", app.window_rows(1));
    }
);

run!(
    a_file_that_may_not_be_read_is_looked_at_again,
    "one",
    |b, rt, app, file| {
        let mode = |m| std::fs::Permissions::from_mode(m);
        common::type_keys(&mut app, b, 1, "my ");
        eitri::fs::write(b, &file, "theirs").unwrap();
        eitri::fs::set_permissions(b, &file, mode(0o000)).unwrap();
        says(b, &rt, &mut app, "It cannot be read (no permission).");
        assert!(!app.window_text(1).contains("Keep mine"));
        eitri::fs::set_permissions(b, &file, mode(0o600)).unwrap();
        command(&mut app, b, "file.look-again");
        says(b, &rt, &mut app, "See both");
    }
);

#[test]
fn a_text_of_another_branch_waits_for_the_user_and_comes_back_with_its_branch() {
    saman::entry(|b| {
        let rt = pool();
        let dir = tempfile::tempdir().unwrap();
        let git = dir.path().join("proj/.git");
        eitri::fs::create_dir_all(b, &git).unwrap();
        let head = |branch: &str| {
            let text = format!("ref: refs/heads/{branch}\n");
            eitri::replace_file(b, &git.join("HEAD"), text.as_bytes()).unwrap();
        };
        head("main");
        let (stub, mut app, file) = in_file(b, &rt, dir.path(), "one\ntwo\n");
        stub.answer("files/private", serde_json::json!({ "files": ["normal"] }));
        common::type_keys(&mut app, b, 1, "my ");
        let switch = |branch: &str, text: &str| {
            head(branch);
            eitri::replace_file(b, &file, text.as_bytes()).unwrap();
        };
        switch("fix/replies", "one\nof fix\n");
        says(b, &rt, &mut app, "Your unsaved text is from main.");
        let said = app.window_text(1);
        for words in [
            "is different on",
            "fix/replies.",
            "Show the file",
            "Branch changed",
        ] {
            assert!(said.contains(words), "{words}: {said}");
        }
        assert_eq!(app.window_rows(1), ["my one", "two"]);
        command(&mut app, b, "file.keep-disk");
        rows_are(b, &rt, &mut app, &["one", "of fix"]);
        assert!(
            notices(&app).is_empty(),
            "it comes back by itself: {:?}",
            notices(&app)
        );
        switch("main", "one\ntwo\n");
        rows_are(b, &rt, &mut app, &["my one", "two"]);
        assert_eq!(app.unsaved_tabs(), ["long.txt"]);
        // the file is not on the next one
        head("empty");
        eitri::fs::remove_file(b, &file).unwrap();
        says(b, &rt, &mut app, "is not on");
        let said = app.window_text(1);
        assert!(
            said.contains("empty.") && said.contains("Keep my text"),
            "{said}"
        );
        drop((stub, app, rt));
    })
    .unwrap();
}

/// Types into the file NAME of the folder of FILE, in a tab that stays.
fn typed_in(b: &saman::Blocking, rt: &saman::Executor, app: &mut App, path: &Path) {
    app.pin_file_tab(1, path).unwrap();
    read_done(b, rt, app, path);
    let view = views(app)[0];
    common::click(app, b, 1, start_of(view, 0));
    common::type_keys(app, b, 1, "my ");
}

#[test]
fn files_that_no_pane_shows_have_one_notice_and_a_list() {
    saman::entry(|b| {
        let rt = pool();
        let dir = tempfile::tempdir().unwrap();
        let (stub, mut app, file) = started(b, &rt, dir.path(), ("a.txt", b"one", false));
        read_done(b, &rt, &mut app, &file);
        let folder = file.parent().unwrap().to_path_buf();
        let (second, front) = (folder.join("b.txt"), folder.join("c.txt"));
        for path in [&second, &front] {
            eitri::fs::write(b, path, "one").unwrap();
        }
        for path in [&file, &second, &front] {
            typed_in(b, &rt, &mut app, path);
        }
        eitri::fs::write(b, &file, "theirs").unwrap();
        until_app(b, &rt, &mut app, |app| {
            !titled(app, "a.txt changed on disk").is_empty()
        });
        assert_eq!(
            titled(&app, "a.txt changed on disk")[0].1,
            "Your unsaved text is kept."
        );
        common::draw(&mut app, b, 1);
        let said = app.window_text(1);
        assert!(said.contains("Changed on disk"), "the status bar: {said}");
        assert!(!said.contains("See both"), "no strip over another file");
        eitri::fs::write(b, &second, "theirs").unwrap();
        let many = "2 files changed on disk";
        until_app(b, &rt, &mut app, |app| !titled(app, many).is_empty());
        assert_eq!(notices(&app).len(), 1, "{:?}", notices(&app));
        common::draw(&mut app, b, 1);
        assert!(app.window_text(1).contains("2 changed on disk"));
        command(&mut app, b, "file.open-changed");
        let said = app.palette_text(1);
        assert!(said.contains("a.txt") && said.contains("b.txt"), "{said}");
        // the list says all that the notice did: none stays behind it, or comes again for the same questions
        assert!(notices(&app).is_empty(), "{:?}", notices(&app));
        keys(&mut app, b, &["enter"]);
        says(b, &rt, &mut app, "See both");
        // the other one is a command away
        command(&mut app, b, "file.open-changed");
        until_app_text(&mut app, b, "b.txt");
        assert!(notices(&app).is_empty(), "{:?}", notices(&app));
        drop((stub, app, rt));
    })
    .unwrap();
}

/// The window shows a strip over the file NAME, with no wake: its text is open already.
fn until_app_text(app: &mut App, b: &saman::Blocking, name: &str) {
    common::turn(app, b, 1);
    let said = app.window_text(1);
    assert!(said.contains(name) && said.contains("See both"), "{said}");
}

run!(
    a_save_that_fails_has_a_strip_with_the_reason,
    "one",
    |b, rt, app, file| {
        let folder = file.parent().unwrap();
        let mode = |m| std::fs::Permissions::from_mode(m);
        common::type_keys(&mut app, b, 1, "my ");
        eitri::fs::set_permissions(b, folder, mode(0o500)).unwrap();
        keys(&mut app, b, &["ctrl+s"]);
        saves_end(b, &rt, &mut app);
        eitri::fs::set_permissions(b, folder, mode(0o700)).unwrap();
        let said = app.window_text(1);
        assert!(said.contains("is not saved:"), "{said}");
        assert!(said.contains("Your text is still here."), "{said}");
        assert!(notices(&app).is_empty(), "{:?}", notices(&app));
        // "Try again"
        keys(&mut app, b, &["ctrl+f6", "enter"]);
        saves_end(b, &rt, &mut app);
        assert_eq!(on_disk(b, &file), "my one");
        assert!(!app.window_text(1).contains("is not saved:"));
    }
);

#[test]
fn each_pane_of_the_file_has_the_strip_and_one_choice_ends_both() {
    saman::entry(|b| {
        let rt = pool();
        let dir = tempfile::tempdir().unwrap();
        let (stub, mut app, file) = in_file(b, &rt, dir.path(), "one");
        common::type_keys(&mut app, b, 1, "my ");
        app.split_file_tab(1, &file).unwrap();
        common::turn(&mut app, b, 1);
        eitri::fs::write(b, &file, "theirs").unwrap();
        says(b, &rt, &mut app, "See both");
        let strips = |app: &mut App| app.window_text(1).matches("See both").count();
        assert_eq!(strips(&mut app), 2);
        command(&mut app, b, "file.keep-mine");
        quiet(b, &rt, &mut app);
        assert_eq!(strips(&mut app), 0);
        drop((stub, app, rt));
    })
    .unwrap();
}
