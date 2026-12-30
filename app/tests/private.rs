//! What the journal of a file keeps once all of its text is saved: nothing of a private file, as the hub says which one is
//! (docs/develop/documents.md). test-pattern: real socket (the stub hub of `erindi::stub`); the files and the journals are
//! real ones in a temp folder, and what a journal has is read from the bytes of its segments.

use drgnx::frame::App;
use runstav::methods::files::Privacy;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

use crate::common;
use crate::cursor::{in_file, keys, start_of};
use crate::explorer::{Wire, app_at, lose_unseen, pool, until};
use crate::pane::{notices, rows_are, until_app};
use crate::thumb::views;
use crate::typing::save;

const ASKS: &str = "files/private";

/// The folder of the journal of FILE, whose app has its folders in DIR.
fn journal(dir: &Path, file: &Path) -> PathBuf {
    let root = runstav::paths::file_journals_in(&dir.join("streams"));
    skra::Journal::folder(&root, skra::doc_id_of(file))
}

/// Whether some file of the journal of FILE has WORD.
fn has(b: &saman::Blocking, dir: &Path, file: &Path, word: &str) -> bool {
    let word = word.as_bytes();
    eitri::fs::read_dir(b, journal(dir, file))
        .unwrap()
        .map(|e| eitri::fs::read(b, e.unwrap().path()).unwrap())
        .any(|bytes| bytes.windows(word.len()).any(|w| w == word))
}

fn says(word: &str) -> Value {
    json!({ "files": [word] })
}

/// WORD goes in at the cursor as one step, so its bytes stand together in the journal.
fn put(b: &saman::Blocking, app: &mut App, word: &str) {
    common::set_clipboard(word);
    keys(app, b, &["ctrl+v"]);
}

/// The app takes what the hub said, until the journal of FILE has no WORD.
fn until_gone(
    b: &saman::Blocking,
    rt: &saman::Executor,
    app: &mut App,
    (dir, file): (&Path, &Path),
    word: &str,
) {
    until_app(b, rt, app, |app| {
        app.flush_io();
        !has(b, dir, file, word)
    });
}

/// The app has the answer to the next question, and did what it says.
fn answered(b: &saman::Blocking, rt: &saman::Executor, app: &mut App) {
    until_app(b, rt, app, |app| app.journals_asked() == 0);
    app.flush_io();
}

macro_rules! run {
    ($name:ident, |$b:ident, $rt:ident, $dir:ident, $stub:ident, $app:ident, $file:ident| $body:block) => {
        #[test]
        fn $name() {
            saman::entry(|$b| {
                let $rt = pool();
                let temp = tempfile::tempdir().unwrap();
                let $dir = temp.path();
                let (mut wire, mut $app, $file) = in_file($b, &$rt, $dir, "TOKEN=abc");
                let $stub: &mut Wire = &mut wire;
                $body
                drop((wire, $app, $rt, $file));
            })
            .unwrap();
        }
    };
}

run!(
    the_journal_of_a_private_file_has_none_of_its_text_after_each_save,
    |b, rt, dir, stub, app, file| {
        for word in ["ignored", "denied"] {
            stub.answer(ASKS, says(word));
            put(b, &mut app, word);
            app.keep_unsaved(b).unwrap();
            assert!(has(b, dir, &file, word), "it is not saved");
            save(b, &rt, &mut app);
            until_gone(b, &rt, &mut app, (dir, &file), word);
            assert!(!has(b, dir, &file, "TOKEN"));
        }
        // the undo of this run is still there, and is kept until it is saved
        keys(&mut app, b, &["ctrl+z"]);
        app.keep_unsaved(b).unwrap();
        assert!(has(b, dir, &file, "TOKEN"));
        let ask = rt.block_on(until(stub, ASKS));
        assert_eq!(ask["params"]["paths"], json!([file.to_str().unwrap()]));
    }
);

run!(
    with_no_word_nothing_is_removed_and_the_next_connection_asks_again,
    |b, rt, dir, stub, app, file| {
        stub.answer(ASKS, says("not-known"));
        put(b, &mut app, "typed ");
        save(b, &rt, &mut app);
        answered(b, &rt, &mut app);
        assert!(has(b, dir, &file, "typed "));
        stub.answer(ASKS, says("ignored"));
        lose_unseen(&rt, stub);
        until_gone(b, &rt, &mut app, (dir, &file), "typed ");
        assert!(!has(b, dir, &file, "TOKEN"));
    }
);

// Proves: a file that becomes private between two saves keeps nothing, also when the word on the first save comes after the
// second one is on the disk and before the editor has heard of that.
run!(
    the_word_on_a_save_is_not_used_for_the_next_one,
    |b, rt, dir, stub, app, file| {
        stub.hold(ASKS);
        put(b, &mut app, "first ");
        save(b, &rt, &mut app);
        until_app(b, &rt, &mut app, |app| app.saves_pending() == 0);
        // the question on its way is the last one of this save
        while app.journals_ask_again() {
            app.journals_told(&file, Privacy::NotKnown);
        }
        assert_eq!(app.journals_asked(), 1);
        put(b, &mut app, "second ");
        keys(&mut app, b, &["ctrl+s"]);
        app.settle_saves();
        stub.answer(ASKS, says("denied"));
        app.journals_told(&file, Privacy::Normal);
        app.flush_io();
        until_gone(b, &rt, &mut app, (dir, &file), "second ");
        assert!(!has(b, dir, &file, "first ") && !has(b, dir, &file, "TOKEN"));
    }
);

run!(
    a_file_that_is_private_now_loses_what_a_normal_one_kept,
    |b, rt, dir, stub, app, file| {
        stub.answer(ASKS, says("normal"));
        put(b, &mut app, "typed ");
        save(b, &rt, &mut app);
        until_app(b, &rt, &mut app, |app| app.saves_pending() == 0);
        answered(b, &rt, &mut app);
        assert!(has(b, dir, &file, "typed "));
        app.journals_told(&file, Privacy::Denied);
        app.flush_io();
        assert!(!has(b, dir, &file, "typed ") && !has(b, dir, &file, "TOKEN"));
    }
);

run!(
    a_normal_file_keeps_what_the_hub_has_not_read,
    |b, rt, dir, stub, app, file| {
        stub.answer(ASKS, says("normal"));
        put(b, &mut app, "typed ");
        save(b, &rt, &mut app);
        answered(b, &rt, &mut app);
        assert!(has(b, dir, &file, "typed "));
        // its journal is settled: a new connection has nothing to ask
        lose_unseen(&rt, stub);
        app.poll_hub(b).unwrap();
        assert_eq!(app.journals_asked(), 0);
        assert!(stub.try_next().is_none_or(|r| r["method"] != ASKS));
    }
);

run!(
    a_part_of_the_journal_that_the_hub_has_not_read_stays_after_a_later_save,
    |b, rt, dir, stub, app, file| {
        let parts = |b: &saman::Blocking| -> Vec<std::ffi::OsString> {
            let all = eitri::fs::read_dir(b, journal(dir, &file)).unwrap();
            let names = all.map(|e| e.unwrap().file_name());
            names.filter(|n| n != "lock").collect()
        };
        stub.answer(ASKS, says("normal"));
        put(b, &mut app, "typed ");
        save(b, &rt, &mut app);
        answered(b, &rt, &mut app);
        let old = parts(b);
        // the file is opened again, so its journal has a second part
        app.close_file_tab(1, &file).unwrap();
        common::draw(&mut app, b, 1);
        app.pin_file_tab(1, &file).unwrap();
        rows_are(b, &rt, &mut app, &["typed TOKEN=abc"]);
        let view = views(&mut app)[0];
        common::click(&mut app, b, 1, start_of(view, 0));
        put(b, &mut app, "new ");
        save(b, &rt, &mut app);
        answered(b, &rt, &mut app);
        let now = parts(b);
        assert!(now.len() > old.len(), "{old:?} {now:?}");
        assert!(old.iter().all(|p| now.contains(p)), "{old:?} {now:?}");
    }
);

run!(
    a_text_that_is_the_files_again_with_no_save_leaves_the_journal,
    |b, rt, dir, stub, app, file| {
        stub.answer(ASKS, says("denied"));
        put(b, &mut app, "typed");
        app.keep_unsaved(b).unwrap();
        assert!(has(b, dir, &file, "typed"));
        keys(&mut app, b, &["ctrl+z"]);
        until_gone(b, &rt, &mut app, (dir, &file), "typed");
    }
);

run!(
    a_file_that_closes_before_the_word_comes_leaves_no_text,
    |b, rt, dir, stub, app, file| {
        stub.hold(ASKS);
        put(b, &mut app, "typed ");
        save(b, &rt, &mut app);
        // the paste asks for its piece of the Clipboard, and the save for the journal
        let asks = [(), ()].map(|()| rt.block_on(until(stub, ASKS)));
        app.close_file_tab(1, &file).unwrap();
        common::draw(&mut app, b, 1);
        assert!(has(b, dir, &file, "typed "));
        stub.answer(ASKS, says("ignored"));
        for ask in asks {
            stub.push(&json!({ "id": ask["id"], "result": says("ignored") }));
        }
        until_gone(b, &rt, &mut app, (dir, &file), "typed ");
        assert!(!has(b, dir, &file, "TOKEN"));
    }
);

#[test]
fn a_start_asks_for_the_journals_of_the_last_time_also_when_the_file_shows() {
    saman::entry(|b| {
        let temp = tempfile::tempdir().unwrap();
        let (first, dir) = (&temp.path().join("first"), &temp.path().join("next"));
        let rt = pool();
        let (stub, mut app, file) = in_file(b, &rt, first, "TOKEN=abc");
        // the editor ends before the hub says anything: what is on the disk now is all that is left of it
        stub.hold(ASKS);
        put(b, &mut app, "typed ");
        save(b, &rt, &mut app);
        assert!(has(b, first, &file, "typed "));
        let (from, to) = (journal(first, &file), journal(dir, &file));
        eitri::fs::create_dir_all(b, &to).unwrap();
        for e in eitri::fs::read_dir(b, &from).unwrap() {
            let name = e.unwrap().file_name();
            let bytes = eitri::fs::read(b, from.join(&name)).unwrap();
            eitri::fs::write(b, to.join(&name), bytes).unwrap();
        }
        drop((app, stub));
        let stub = Wire::start(&rt);
        stub.answer(ASKS, says("ignored"));
        let mut app = app_at(b, &rt, dir, stub.socket());
        common::configure(&mut app, 1, (1440, 900));
        app.open_now(b, file.parent().unwrap()).unwrap();
        app.pin_file_tab(1, &file).unwrap();
        until_gone(b, &rt, &mut app, (dir, &file), "typed ");
        assert!(!has(b, dir, &file, "TOKEN"));
        rows_are(b, &rt, &mut app, &["typed TOKEN=abc"]);
        // the first key finds the journal as it is now
        app.poll_hub(b).unwrap();
        let view = views(&mut app)[0];
        common::click(&mut app, b, 1, start_of(view, 0));
        put(b, &mut app, "new ");
        app.keep_unsaved(b).unwrap();
        assert!(has(b, dir, &file, "new "));
        assert!(notices(&app).is_empty(), "{:?}", notices(&app));
        drop((app, stub, rt));
    })
    .unwrap();
}

/// The file's own text of each kept text of the editor whose folders are in DIR, the newest first.
fn kept_bases(b: &saman::Blocking, dir: &Path) -> Vec<Vec<u8>> {
    let root = runstav::paths::file_journals_in(&dir.join("streams"));
    let list = skra::KeptText::list(b, &root).unwrap();
    list.texts
        .iter()
        .map(|(id, _)| skra::KeptText::read(b, &root, id).unwrap())
        .map(|kept| kept.base.expect("a file's text").text)
        .collect()
}

/// A text with a secret inside is kept nowhere, whatever the file's name: the text of the file that it was made on, and
/// the user's own.
#[test]
fn a_text_with_a_secret_inside_is_kept_nowhere() {
    // made up, and in two parts so that no scanner takes the source for a key
    const SECRET: &str = concat!("AKIA", "ABCDEFGHIJKLMNOP");
    saman::entry(|b| {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let rt = pool();
        let (mut stub, mut app, file) = in_file(b, &rt, dir, SECRET);
        stub.answer(ASKS, says("normal"));
        let gone = json!({
            "files": [], "commits": [], "snapshots": [], "copies": [], "clean": true,
        });
        stub.answer("history/forget-text", gone);
        // first only the file's text has it, then only the user's
        for (typed, theirs) in [("mine", "clean"), (SECRET, "other")] {
            keys(&mut app, b, &["ctrl+a"]);
            put(b, &mut app, typed);
            eitri::fs::write(b, &file, theirs).unwrap();
            eitri::fs::write(b, &file, theirs).unwrap();
            says_in_strip(b, &rt, &mut app, "See both");
            app.run_id(b, 1, "file.keep-disk", Value::Null);
            says_in_strip(b, &rt, &mut app, "has a secret inside.");
            let said = app.window_text(1);
            for words in [
                "So drgnx does not keep your unsaved text for you",
                "drgnx deletes what you typed from its history too.",
            ] {
                assert!(said.contains(words), "{words}: {said}");
            }
            assert!(!said.contains("keeps no copy"), "{said}");
            assert!(!app.unsaved_tabs().is_empty());
            app.run_id(b, 1, "file.keep-disk", Value::Null);
            rows_are(b, &rt, &mut app, &[theirs]);
            until_app(b, &rt, &mut app, |app| app.unsaved_tabs().is_empty());
            assert_eq!(kept_bases(b, dir), Vec::<Vec<u8>>::new(), "{theirs}");
            // what the journal and the hub took of the typing goes too
            until_gone(b, &rt, &mut app, (dir, &file), typed);
            let ask = rt.block_on(until(&mut stub, "history/forget-text"));
            let params = &ask["params"];
            assert_eq!(params["delete"], json!(true));
            assert_eq!(params["writer"].as_str().map(str::len), Some(32));
            assert!(params["from_seq"].as_u64().is_some(), "{params}");
        }
        drop((stub, app, rt, file));
    })
    .unwrap();
}
/// The strip says TEXT.
fn says_in_strip(b: &saman::Blocking, rt: &saman::Executor, app: &mut App, text: &str) {
    until_app(b, rt, app, |app| app.window_text(1).contains(text));
}

/// A private file's text that the user lets go is kept nowhere: the strip asks once more and says that it is gone then, and
/// the key with the cap goes back. A normal file's text is kept with the file's own text, and nothing asks.
#[test]
fn the_text_of_a_private_file_is_asked_for_once_more_and_is_kept_nowhere() {
    const GONE: &str = "You cannot get it back.";
    saman::entry(|b| {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let rt = pool();
        let (stub, mut app, file) = in_file(b, &rt, dir, "TOKEN=abc");
        stub.answer(ASKS, says("denied"));
        put(b, &mut app, "mine");
        eitri::fs::write(b, &file, "TOKEN=def").unwrap();
        says_in_strip(b, &rt, &mut app, "See both");
        app.run_id(b, 1, "file.keep-disk", Value::Null);
        says_in_strip(b, &rt, &mut app, GONE);
        let said = app.window_text(1);
        for words in ["is a private file.", "Go back", "Lose my text"] {
            assert!(said.contains(words), "{words}: {said}");
        }
        assert_eq!(app.window_rows(1), ["mineTOKEN=abc"]);
        // the keys are on the button that goes back, and Esc goes back too
        for key in ["enter", "escape"] {
            keys(&mut app, b, &[key]);
            says_in_strip(b, &rt, &mut app, "See both");
            assert!(!app.window_text(1).contains(GONE), "{key}");
            assert_eq!(app.window_rows(1), ["mineTOKEN=abc"], "{key}");
            app.run_id(b, 1, "file.keep-disk", Value::Null);
            says_in_strip(b, &rt, &mut app, GONE);
        }
        app.run_id(b, 1, "file.keep-disk", Value::Null);
        rows_are(b, &rt, &mut app, &["TOKEN=def"]);
        until_app(b, &rt, &mut app, |app| app.unsaved_tabs().is_empty());
        until_gone(b, &rt, &mut app, (dir, &file), "mine");
        assert_eq!(kept_bases(b, dir), Vec::<Vec<u8>>::new());
        assert!(!app.window_text(1).contains("Kept texts"));

        stub.answer(ASKS, says("normal"));
        put(b, &mut app, "more");
        eitri::fs::write(b, &file, "TOKEN=ghi").unwrap();
        says_in_strip(b, &rt, &mut app, "See both");
        app.run_id(b, 1, "file.keep-disk", Value::Null);
        rows_are(b, &rt, &mut app, &["TOKEN=ghi"]);
        assert_eq!(kept_bases(b, dir), [b"TOKEN=def".to_vec()]);
        drop((stub, app, rt, file));
    })
    .unwrap();
}

/// The question before a text goes has its keys also with the Clipboard open beside the file.
#[test]
fn the_question_before_a_text_goes_keeps_its_keys_beside_the_clipboard() {
    const GONE: &str = "You cannot get it back.";
    saman::entry(|b| {
        let temp = tempfile::tempdir().unwrap();
        let rt = pool();
        let (stub, mut app, file) = in_file(b, &rt, temp.path(), "TOKEN=abc");
        stub.answer(ASKS, says("denied"));
        put(b, &mut app, "mine");
        eitri::fs::write(b, &file, "TOKEN=def").unwrap();
        says_in_strip(b, &rt, &mut app, "See both");
        for id in ["clipboard.open", "clipboard.filter-deleted"] {
            app.run_id(b, 1, id, Value::Null);
            crate::common::turn(&mut app, b, 1);
        }
        says_in_strip(b, &rt, &mut app, "Nothing deleted yet.");
        // in this window the Clipboard is a tab beside the file's; `escape` goes back to the file and its keys
        keys(&mut app, b, &["escape"]);
        app.run_id(b, 1, "file.keep-disk", Value::Null);
        says_in_strip(b, &rt, &mut app, GONE);
        keys(&mut app, b, &["enter"]);
        says_in_strip(b, &rt, &mut app, "See both");
        assert!(!app.window_text(1).contains(GONE));
        assert_eq!(app.unsaved_tabs(), ["long.txt"]);
        // the typed text came from another program's clipboard, so it may be a piece; nothing of the file's text is one
        let pieces = app.pieces().rows();
        assert!(pieces.iter().all(|p| !p.text.contains("TOKEN")));
        drop((stub, app, rt, file));
    })
    .unwrap();
}

/// With the keys in the Clipboard beside the file, "Keep the file's" is of the file whose strip shows.
#[test]
fn keep_the_files_from_the_clipboard_is_of_the_file_that_shows_its_strip() {
    const GONE: &str = "You cannot get it back.";
    saman::entry(|b| {
        let temp = tempfile::tempdir().unwrap();
        let rt = pool();
        let (stub, mut app, file) = in_file(b, &rt, temp.path(), "TOKEN=abc");
        stub.answer(ASKS, says("denied"));
        put(b, &mut app, "mine");
        eitri::fs::write(b, &file, "TOKEN=def").unwrap();
        says_in_strip(b, &rt, &mut app, "See both");
        let run = |app: &mut App, id: &str| {
            app.run_id(b, 1, id, Value::Null);
            crate::common::turn(app, b, 1);
        };
        run(&mut app, "clipboard.open");
        // the Clipboard goes into a group of its own, so the file shows beside it
        let group = app.group_ids(1)[0];
        app.intent(1, |d, _| {
            d.split(group, smidja::Side::Right, smidja::Origin::User)
        })
        .unwrap();
        crate::common::turn(&mut app, b, 1);
        run(&mut app, "clipboard.open");
        says_in_strip(b, &rt, &mut app, "See both");
        run(&mut app, "file.keep-disk");
        says_in_strip(b, &rt, &mut app, GONE);
        assert_eq!(app.unsaved_tabs(), ["long.txt"]);
        run(&mut app, "clipboard.open");
        run(&mut app, "file.keep-disk");
        until_app(b, &rt, &mut app, |app| app.unsaved_tabs().is_empty());
        drop((stub, app, rt, file));
    })
    .unwrap();
}

/// A Clipboard tab that covers the file counts for its strip too: a file is open, and "Keep the file's" is of that one.
#[test]
fn keep_the_files_is_of_the_file_that_the_clipboard_covers() {
    const GONE: &str = "You cannot get it back.";
    saman::entry(|b| {
        let temp = tempfile::tempdir().unwrap();
        let rt = pool();
        let (stub, mut app, file) = in_file(b, &rt, temp.path(), "TOKEN=abc");
        stub.answer(ASKS, says("denied"));
        put(b, &mut app, "mine");
        eitri::fs::write(b, &file, "TOKEN=def").unwrap();
        says_in_strip(b, &rt, &mut app, "See both");
        app.run_id(b, 1, "clipboard.open", Value::Null);
        crate::common::turn(&mut app, b, 1);
        assert!(!app.window_text(1).contains("See both"), "it is covered");
        app.run_id(b, 1, "file.keep-disk", Value::Null);
        assert!(!app.window_text(1).contains("No file is open"));
        keys(&mut app, b, &["escape"]);
        says_in_strip(b, &rt, &mut app, GONE);
        assert_eq!(app.unsaved_tabs(), ["long.txt"]);
        drop((stub, app, rt, file));
    })
    .unwrap();
}

/// With no word of the hub nobody knows whether the file is private: the same is asked, also before its tab closes.
#[test]
fn a_file_that_nobody_can_judge_is_asked_for_before_its_tab_closes() {
    saman::entry(|b| {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let rt = pool();
        let (stub, mut app, file) = in_file(b, &rt, dir, "TOKEN=abc");
        put(b, &mut app, "mine");
        eitri::fs::remove_file(b, &file).unwrap();
        says_in_strip(b, &rt, &mut app, "Close the tab");
        app.run_id(b, 1, "file.close-changed", Value::Null);
        says_in_strip(b, &rt, &mut app, "may be a private file.");
        assert!(!app.window_text(1).contains("Close the tab"));
        assert_eq!(app.unsaved_tabs(), ["long.txt"]);
        app.run_id(b, 1, "file.close-changed", Value::Null);
        until_app(b, &rt, &mut app, |app| app.unsaved_tabs().is_empty());
        app.flush_io();
        assert_eq!(kept_bases(b, dir), Vec::<Vec<u8>>::new());
        drop((stub, app, rt, file));
    })
    .unwrap();
}
