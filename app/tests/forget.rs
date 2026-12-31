//! The page that deletes a text at each place that has it (docs/develop/history.md, "Delete a text").
//! test-pattern: real socket (the stub hub of `erindi::stub`, which stands for the hub's own part: that is in
//! `laekr`'s tests); the files, the journals, the packs and the pieces are real ones in a temp folder, and what is left is
//! read from the bytes of all files under it.

use std::path::{Path, PathBuf};

use drgnx::frame::App;
use drgnx::settings::Files;
use serde_json::{Value, json};

use crate::common;
use crate::cursor::{keys, start_of};
use crate::explorer::{Wire, pool, until};
use crate::pane::{read_done, until_app};
use crate::thumb::views;
use crate::typing::save;

const PRIVATE: &str = "files/private";
const FORGET: &str = "history/forget-text";
/// The text that goes. No rule for secrets knows it, so the editor keeps it as any other text.
const GOES: &str = "the-word-of-the-day";

/// The files under DIR that have TEXT in their bytes, also in the names of a folder below.
pub(crate) fn files_with(b: &saman::Blocking, dir: &Path, text: &str) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut folders = vec![dir.to_path_buf()];
    while let Some(folder) = folders.pop() {
        for e in eitri::fs::read_dir(b, &folder).unwrap() {
            let e = e.unwrap();
            let kind = e.file_type().unwrap();
            if kind.is_dir() {
                folders.push(e.path());
            } else if kind.is_file() {
                let bytes = eitri::fs::read(b, e.path()).unwrap();
                // a pack of the history is compressed; the other files are not
                let bytes = skra::history::unpacked(&bytes).unwrap_or(bytes);
                if bytes.windows(text.len()).any(|w| w == text.as_bytes()) {
                    out.push(e.path());
                }
            }
        }
    }
    out
}

/// What the hub says of a text: it has RECORDS of it, and git has a commit.
fn told(records: u64) -> Value {
    let files = json!([{
        "id": "00000000000000aa", "path": "/p/a.txt", "records": records, "live": false,
    }]);
    json!({
        "files": if records > 0 { files } else { json!([]) },
        "commits": [{ "path": "/p/a.txt", "sha": "7310cfb0", "summary": "first" }],
        "snapshots": ["s1"],
        "copies": [],
        "clean": true,
    })
}

struct Bench {
    stub: Wire,
    app: App,
    /// The file that is open, its cursor at the start.
    file: PathBuf,
}

/// An editor with its stores under DIR and a file `a.txt` with TEXT in a project there.
fn bench(b: &saman::Blocking, rt: &saman::Executor, dir: &Path, text: &str) -> Bench {
    let stub = Wire::start(rt);
    stub.hold("explorer/list");
    stub.answer(PRIVATE, json!({ "files": ["normal"] }));
    stub.answer(FORGET, told(0));
    let root = dir.join("proj");
    eitri::fs::create_dir_all(b, &root).unwrap();
    let file = eitri::fs::canonicalize(b, &root).unwrap().join("a.txt");
    eitri::fs::write(b, &file, text).unwrap();
    let files = Files {
        pieces: Some(dir.join("pieces")),
        backups: Some(dir.join("backup")),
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
    Bench { stub, app, file }
}

fn command(app: &mut App, b: &saman::Blocking, id: &str) {
    app.run_id(b, 1, id, Value::Null);
    common::turn(app, b, 1);
}

/// The page is at rest: its rows.
fn rows(b: &saman::Blocking, rt: &saman::Executor, app: &mut App) -> Vec<String> {
    until_app(b, rt, app, |app| {
        common::turn(app, b, 1);
        app.forget_rows(1).is_some_and(|(rests, _)| rests)
    });
    app.forget_rows(1).map(|(_, rows)| rows).unwrap_or_default()
}

/// The text is typed, saved, copied and taken out again, so the history, the journal, the undo steps and the pieces have
/// it, and the file does not.
fn used(b: &saman::Blocking, rt: &saman::Executor, at: &mut Bench) {
    let app = &mut at.app;
    common::type_keys(app, b, 1, GOES);
    save(b, rt, app);
    keys(app, b, &["shift+home", "ctrl+c", "delete"]);
    save(b, rt, app);
}

/// The editor shows Source Control, which has one changed file.
fn source_control(b: &saman::Blocking, rt: &saman::Executor, app: &mut App) {
    command(app, b, "scm.focus");
    // the changes were read when the project opened, before this test gave the hub its answer
    command(app, b, "scm.refresh");
    common::draw(app, b, 1);
    until_app(b, rt, app, |app| {
        app.window_text(1).contains("Commit all 1")
    });
}

/// "Delete a text" for the first line of the open file: the rows of its page.
fn look_for_first_line(b: &saman::Blocking, rt: &saman::Executor, app: &mut App) -> Vec<String> {
    common::draw(app, b, 1);
    let view = views(app)[0];
    common::click(app, b, 1, start_of(view, 0));
    keys(app, b, &["shift+end"]);
    command(app, b, "history.forget-text");
    rows(b, rt, app)
}

// Proves: "Delete a text" finds a commit message that has the text, takes it out of the field and of its journal, and it
// does not come back after a restart.
#[test]
fn a_commit_message_is_deleted_and_does_not_come_back() {
    saman::entry(|b| {
        let rt = pool();
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let mut at = bench(b, &rt, dir, &format!("{GOES}\nend"));
        let changes = json!({ "branch": "main", "changes": [{ "path": "a.txt", "unstaged": "M" }], "total": 1 });
        at.stub.answer("git/changes", changes.clone());
        at.app.keep_unsaved(b).unwrap();
        source_control(b, &rt, &mut at.app);
        let boxes = at.app.window_boxes(1);
        let field = boxes.iter().find(|x| x.kind == "input").expect("the field").rect;
        let middle = (field.x.0 + field.w.0 / 2.0, field.y.0 + field.h.0 / 2.0);
        common::click(&mut at.app, b, 1, middle);
        common::type_keys(&mut at.app, b, 1, GOES);
        common::turn(&mut at.app, b, 1);
        assert_eq!(at.app.scm_message(1).as_deref(), Some(GOES));

        let of_message = |all: &[String]| all.iter().any(|r| r.contains("A message that is not sent"));
        let all = look_for_first_line(b, &rt, &mut at.app);
        assert!(of_message(&all), "{all:#?}");
        // what goes only as a whole is not selected at first: its row is the first one
        common::type_keys(&mut at.app, b, 1, " ");
        let all = rows(b, &rt, &mut at.app);
        assert!(all[0].starts_with("[x] A message"), "{all:#?}");
        keys(&mut at.app, b, &["ctrl+enter"]);
        let left = rows(b, &rt, &mut at.app);
        assert!(!of_message(&left), "{left:#?}");
        at.app.flush_io();
        common::turn(&mut at.app, b, 1);
        assert_eq!(at.app.scm_message(1).as_deref(), Some(""));

        at.app.keep_unsaved(b).unwrap();
        let Bench { stub, app, file } = at;
        drop(app);
        // a call of the old editor that no one answers holds its connection: the stub serves one at a time
        stub.drop_connection();
        let files = Files {
            pieces: Some(dir.join("pieces")),
            backups: Some(dir.join("backup")),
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
        read_done(b, &rt, &mut app, &file);
        app.keep_unsaved(b).unwrap();
        source_control(b, &rt, &mut app);
        app.flush_io();
        common::turn(&mut app, b, 1);
        assert_eq!(app.scm_message(1).as_deref(), Some(""));
        // the places are looked at again, from the disk
        let all = look_for_first_line(b, &rt, &mut app);
        assert!(!of_message(&all), "{all:#?}");
        drop((stub, app, rt));
    })
    .unwrap();
}

// Proves: "Delete a text" finds words of a field of the Work view that has the text, closes the field and clears its
// journal, and they do not come back after a restart.
#[test]
fn words_of_a_work_field_are_deleted_and_do_not_come_back() {
    saman::entry(|b| {
        let rt = pool();
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let mut at = bench(b, &rt, dir, &format!("{GOES}\nend"));
        at.app.keep_unsaved(b).unwrap();
        command(&mut at.app, b, "work.open");
        common::draw(&mut at.app, b, 1);
        command(&mut at.app, b, "work.new");
        common::draw(&mut at.app, b, 1);
        common::type_keys(&mut at.app, b, 1, GOES);
        until_app(b, &rt, &mut at.app, |app| {
            common::turn(app, b, 1);
            app.work_draft_text(1).is_some_and(|d| d.contains(GOES))
        });
        at.app.open_named_file(1).unwrap();
        common::draw(&mut at.app, b, 1);

        let of_words =
            |all: &[String]| all.iter().any(|r| r.contains("A message that is not sent"));
        let all = look_for_first_line(b, &rt, &mut at.app);
        assert!(of_words(&all), "{all:#?}");
        // what goes only as a whole is not selected at first: its row is the first one
        common::type_keys(&mut at.app, b, 1, " ");
        let all = rows(b, &rt, &mut at.app);
        assert!(all[0].starts_with("[x] A message"), "{all:#?}");
        keys(&mut at.app, b, &["ctrl+enter"]);
        let left = rows(b, &rt, &mut at.app);
        assert!(!of_words(&left), "{left:#?}");
        at.app.flush_io();
        common::turn(&mut at.app, b, 1);
        let held = at.app.work_draft_text(1).unwrap_or_default();
        assert!(!held.contains(GOES), "{held}");

        at.app.keep_unsaved(b).unwrap();
        let Bench { stub, app, file } = at;
        drop(app);
        let files = Files {
            pieces: Some(dir.join("pieces")),
            backups: Some(dir.join("backup")),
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
        read_done(b, &rt, &mut app, &file);
        app.keep_unsaved(b).unwrap();
        command(&mut app, b, "work.open");
        until_app(b, &rt, &mut app, |app| {
            common::turn(app, b, 1);
            app.work_draft_text(1).is_some()
        });
        common::draw(&mut app, b, 1);
        assert_eq!(app.work_draft_text(1).as_deref(), Some(""));
        // no field came back (the file itself still has the text)
        let text = app.window_text(1);
        assert!(!text.contains("Cancel"), "{text}");
        drop((stub, app, rt));
    })
    .unwrap();
}

// Proves: each place of the table is cleaned, or the page names it and says why the text stays there. After the delete no
// file of drgnx has the text, but the ones that are named.
#[test]
fn each_place_of_the_table_is_cleaned_or_named() {
    saman::entry(|b| {
        let rt = pool();
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let set = dir.join("backup/pre-9");
        eitri::fs::create_dir_all(b, &set).unwrap();
        eitri::fs::write(b, set.join("streams.db"), GOES).unwrap();
        let mut at = bench(b, &rt, dir, "\nend");
        used(b, &rt, &mut at);
        // the text stands in the text that is not saved too
        common::type_keys(&mut at.app, b, 1, GOES);
        keys(&mut at.app, b, &["shift+home"]);
        at.stub.answer(FORGET, told(3));
        command(&mut at.app, b, "history.forget-text");
        let all = rows(b, &rt, &mut at.app);
        let has = |row: &str| all.iter().any(|r| r.starts_with(row));
        for row in [
            "[x] Clipboard: 1 piece",
            "[x] History of a.txt: ",
            "[x] The hub: 3 records of a.txt",
            "- Unsaved text of a.txt: delete it in the window",
            "- Commit 7310cfb: git keeps it",
            "- Work of an agent, session s1: its steps and messages keep it",
            "- Backups that drgnx made before an update: 1 set",
        ] {
            assert!(has(row), "no {row}: {all:#?}");
        }
        // the hub was asked to look, by the user's own link
        let ask = rt.block_on(until(&mut at.stub, FORGET));
        assert_eq!(ask["params"]["delete"], json!(false));
        assert_eq!(ask["params"]["text"], json!(GOES));

        at.stub.answer(FORGET, told(0));
        keys(&mut at.app, b, &["ctrl+enter"]);
        let left = rows(b, &rt, &mut at.app);
        assert!(left.iter().all(|r| r.starts_with("- ")), "{left:#?}");
        assert!(at.app.window_text(1).contains("Deleted in 3 places."));
        let ask = rt.block_on(until(&mut at.stub, FORGET));
        assert_eq!(ask["params"]["delete"], json!(true));
        assert_eq!(ask["params"]["files"], json!(["00000000000000aa"]));
        assert!(at.app.pieces().rows().iter().all(|p| &*p.text != GOES));
        assert_eq!(common::clipboard(), None, "the clipboard was ours");

        // the unsaved text is in the journal, and nowhere else but in the backup
        at.app.end_pieces(b);
        at.app.flush_io();
        let with = files_with(b, dir, GOES);
        let journal = skra::Journal::folder(
            &runstav::paths::file_journals_in(&dir.join("streams")),
            skra::doc_id_of(&at.file),
        );
        assert!(
            with.iter()
                .all(|p| p.starts_with(&set) || p.starts_with(&journal)),
            "{with:?}"
        );
        // the user's text is not touched
        command(&mut at.app, b, "forget.back");
        assert_eq!(at.app.window_rows(1), [GOES, "end"]);
        drop((at, rt));
    })
    .unwrap();
}

// Proves: a text of 3 characters goes, also when it was typed key by key, and undo does not give it back.
#[test]
fn a_text_of_3_characters_and_a_folded_event_are_removed() {
    saman::entry(|b| {
        let rt = pool();
        let temp = tempfile::tempdir().unwrap();
        let mut at = bench(b, &rt, temp.path(), "\nend");
        let app = &mut at.app;
        common::type_keys(app, b, 1, "q7z");
        save(b, &rt, app);
        keys(app, b, &["shift+home", "delete"]);
        save(b, &rt, app);
        // nothing is selected: the page asks for the text
        command(app, b, "history.forget-text");
        common::type_keys(app, b, 1, "q7z");
        keys(app, b, &["enter"]);
        let all = rows(b, &rt, app);
        let history = |r: &String| r.starts_with("[x] History of a.txt");
        assert!(all.iter().any(history), "{all:#?}");
        keys(app, b, &["ctrl+enter"]);
        let left = rows(b, &rt, app);
        assert!(!left.iter().any(history), "{left:#?}");
        assert_eq!(files_with(b, temp.path(), "q7z"), Vec::<PathBuf>::new());
        keys(app, b, &["escape"]);
        keys(app, b, &["ctrl+z", "ctrl+z"]);
        assert!(!app.window_rows(1).iter().any(|r| r.contains("q7z")));
        drop((at, rt));
    })
    .unwrap();
}

// Proves: the way from a piece works when no file has the text any more.
#[test]
fn delete_it_everywhere_works_from_a_piece_with_no_text_left_in_the_file() {
    saman::entry(|b| {
        let rt = pool();
        let temp = tempfile::tempdir().unwrap();
        let mut at = bench(b, &rt, temp.path(), "\nend");
        used(b, &rt, &mut at);
        let app = &mut at.app;
        keys(app, b, &["ctrl+alt+v"]);
        command(app, b, "clipboard.delete-everywhere");
        let all = rows(b, &rt, app);
        assert!(all.iter().any(|r| r.starts_with("[x] Clipboard")));
        assert!(all.iter().any(|r| r.starts_with("[x] History of a.txt")));
        keys(app, b, &["ctrl+enter"]);
        rows(b, &rt, app);
        assert!(app.pieces().rows().is_empty());
        app.end_pieces(b);
        assert_eq!(files_with(b, temp.path(), GOES), Vec::<PathBuf>::new());
        drop((at, rt));
    })
    .unwrap();
}

// Proves: a place that the user takes off stays, and the hub that does not answer is named, not left out.
#[test]
fn a_place_that_is_not_selected_keeps_the_text_and_a_silent_hub_is_named() {
    saman::entry(|b| {
        let rt = pool();
        let temp = tempfile::tempdir().unwrap();
        let mut at = bench(b, &rt, temp.path(), "\nend");
        used(b, &rt, &mut at);
        // what the link cannot read is no answer
        at.stub.answer(FORGET, json!("nothing"));
        let app = &mut at.app;
        keys(app, b, &["ctrl+alt+v"]);
        command(app, b, "clipboard.delete-everywhere");
        let all = rows(b, &rt, app);
        assert!(
            all.contains(&"- The hub: drgnx could not look there".to_owned()),
            "{all:#?}"
        );
        // the first row is the clipboard's
        common::type_keys(app, b, 1, " ");
        let all = rows(b, &rt, app);
        assert!(all[0].starts_with("[ ] Clipboard"), "{all:#?}");
        keys(app, b, &["ctrl+enter"]);
        let left = rows(b, &rt, app);
        assert!(left[0].starts_with("[x] Clipboard"), "{left:#?}");
        assert_eq!(app.pieces().rows().len(), 1);
        let history = |r: &String| r.starts_with("[x] History");
        assert!(!left.iter().any(history), "{left:#?}");
        drop((at, rt));
    })
    .unwrap();
}

// Proves: a whole set goes only after a question, whose first answer changes nothing.
#[test]
fn a_whole_set_of_backups_goes_after_one_question() {
    saman::entry(|b| {
        let rt = pool();
        let temp = tempfile::tempdir().unwrap();
        let set = temp.path().join("backup/pre-9");
        eitri::fs::create_dir_all(b, &set).unwrap();
        let mut at = bench(b, &rt, temp.path(), "\nend");
        used(b, &rt, &mut at);
        let app = &mut at.app;
        keys(app, b, &["ctrl+alt+v"]);
        command(app, b, "clipboard.delete-everywhere");
        rows(b, &rt, app);
        let asks = "Delete the whole set of backups?";
        for (answer, there) in [("Keep them", true), ("Delete", false)] {
            let link = common::middle(app, 1, "Delete the whole set");
            common::click(app, b, 1, link);
            let says = app.window_text(1);
            assert!(says.contains(asks) && says.contains("There is no way back."));
            let button = common::middle(app, 1, answer);
            common::click(app, b, 1, button);
            rows(b, &rt, app);
            assert!(!app.window_text(1).contains(asks));
            assert_eq!(eitri::fs::present(b, &set), there, "{answer}");
        }
        drop((at, rt));
    })
    .unwrap();
}
