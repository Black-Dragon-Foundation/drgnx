//! Two windows on two projects (docs/develop/ui.md, "The project of a part"): what one window does never reaches the
//! project of the other. test-pattern: real socket (the stub hub of `erindi::stub`); the files are real ones in a temp
//! folder.

use std::path::{Path, PathBuf};
use std::time::Duration;

use drgnx::frame::App;
use serde_json::{Value, json};

use crate::common;
use crate::cursor::start_of as caret_at;
use crate::explorer::{Wire, pool, until, woken};
use crate::moved::views_of;
use crate::pane::{read_done, started, until_app};
use crate::typing::on_disk;

const SIZE: (i32, i32) = (1440, 900);

/// A second window, which opens the folder `other` in DIR; its file `b.txt` is in a tab there. The file's path.
fn second_project(b: &saman::Blocking, rt: &saman::Executor, app: &mut App, dir: &Path) -> PathBuf {
    let root = dir.join("other");
    eitri::fs::create_dir_all(b, &root).unwrap();
    let root = eitri::fs::canonicalize(b, root).unwrap();
    let file = root.join("b.txt");
    eitri::fs::write(b, &file, "two\n").unwrap();
    app.add_window(2, SIZE, 120);
    common::configure(app, 2, SIZE);
    common::draw(app, b, 2);
    app.open_path(2, &root);
    until_app(b, rt, app, |app| {
        app.project_at(2).is_some_and(|p| p.root() == root)
    });
    app.pin_file_tab(2, &file).unwrap();
    common::draw(app, b, 2);
    until_app(b, rt, app, |app| app.pane_state(&file) == Some("ready"));
    common::draw(app, b, 2);
    file
}

/// The user clicks at the start of the text of window OS, which gives the view the keys, and types TEXT.
fn type_in(app: &mut App, b: &saman::Blocking, os: u64, text: &str) {
    let view = views_of(app, os)[0];
    common::click(app, b, os, caret_at(view, 0));
    common::type_keys(app, b, os, text);
}

fn run(app: &mut App, b: &saman::Blocking, os: u64, id: &str) {
    app.run_id(b, os, id, Value::Null);
    common::turn(app, b, os);
}

/// The start that F5 in window OS sends.
fn start_of(
    b: &saman::Blocking,
    rt: &saman::Executor,
    app: &mut App,
    stub: &mut Wire,
    os: u64,
) -> Value {
    run(app, b, os, "debug.continue");
    let bound = stund::Instant::now() + Duration::from_secs(10);
    // the start goes out only after the app took the configurations
    while stub.waiting("debug/start") == 0 {
        assert!(stund::Instant::now() < bound, "window {os} never started");
        let tick = Duration::from_millis(50);
        rt.drive(async {
            let _told = stund::timeout(tick, woken(app)).await;
            let _came = stund::timeout(tick, stub.arrives()).await;
        });
        app.poll_hub(b).expect("what the link told");
    }
    rt.drive(until(stub, "debug/start"))
}

// Proves: a save and an undo in one window act on the text of its own project; the text and the file of the other
// project's window stay as they were.
#[test]
fn a_save_and_an_undo_never_reach_the_other_project() {
    saman::entry(|b| {
        let rt = pool();
        let dir = tempfile::tempdir().unwrap();
        let (stub, mut app, one) = started(b, &rt, dir.path(), ("a.txt", b"one\n", false));
        stub.answer("files/private", json!({ "files": ["normal"] }));
        read_done(b, &rt, &mut app, &one);
        type_in(&mut app, b, 1, "x");
        assert_eq!(app.window_rows(1), ["xone"], "the typed text went in");
        let two = second_project(b, &rt, &mut app, dir.path());
        type_in(&mut app, b, 2, "y");
        assert_eq!(app.window_rows(1), ["xone"]);
        assert_eq!(app.window_rows(2), ["ytwo"]);

        run(&mut app, b, 1, "file.save");
        until_app(b, &rt, &mut app, |_| on_disk(b, &one) == "xone\n");
        common::draw(&mut app, b, 2);
        assert_eq!(on_disk(b, &two), "two\n", "the other project was written");
        assert_eq!(app.window_rows(2), ["ytwo"]);
        assert!(!app.unsaved_tabs().is_empty(), "the other text is saved");

        run(&mut app, b, 2, "edit.undo");
        common::draw(&mut app, b, 2);
        common::draw(&mut app, b, 1);
        assert_eq!(app.window_rows(2), ["two"]);
        assert_eq!(
            app.window_rows(1),
            ["xone"],
            "the undo reached the other project"
        );
        assert_eq!(on_disk(b, &one), "xone\n");
        drop((stub, app, rt));
    })
    .unwrap();
}

// Proves: a breakpoint in a file that is outside every open project goes to the project of the window that shows the
// file, not to the one that was opened last.
#[test]
fn a_breakpoint_outside_the_projects_is_of_the_window_that_shows_the_file() {
    saman::entry(|b| {
        let rt = pool();
        let dir = tempfile::tempdir().unwrap();
        let (mut stub, mut app, one) = started(b, &rt, dir.path(), ("a.txt", b"one\n", false));
        read_done(b, &rt, &mut app, &one);
        rt.block_on(until(&mut stub, "explorer/list"));
        let two = second_project(b, &rt, &mut app, dir.path());
        let library = dir.path().join("library");
        eitri::fs::create_dir_all(b, &library).unwrap();
        let file = eitri::fs::canonicalize(b, library).unwrap().join("c.rs");
        eitri::fs::write(b, &file, "fn c() {}\n").unwrap();
        for (os, project) in [(1, &one), (2, &two)] {
            app.pin_file_tab(os, &file).unwrap();
            common::draw(&mut app, b, os);
            until_app(b, &rt, &mut app, |app| {
                app.pane_state(&file) == Some("ready")
            });
            common::draw(&mut app, b, os);
            run(&mut app, b, os, "debug.toggle-breakpoint");
            let sent = rt.block_on(until(&mut stub, "debug/breakpoints"));
            let root = project.parent().unwrap().to_str().unwrap();
            assert_eq!(sent["params"]["root"], root, "window {os}");
        }
        drop((stub, app, rt));
    })
    .unwrap();
}

// Proves: a new terminal starts in the folder of its window's project.
#[test]
fn a_new_terminal_starts_in_the_folder_of_its_window() {
    saman::entry(|b| {
        let rt = pool();
        let dir = tempfile::tempdir().unwrap();
        let (mut stub, mut app, one) = started(b, &rt, dir.path(), ("a.txt", b"one\n", false));
        read_done(b, &rt, &mut app, &one);
        rt.block_on(until(&mut stub, "explorer/list"));
        let two = second_project(b, &rt, &mut app, dir.path());
        for (os, file) in [(2, &two), (1, &one)] {
            run(&mut app, b, os, "term.new");
            let sent = rt.block_on(until(&mut stub, "term/open"));
            let root = file.parent().unwrap().to_str().unwrap();
            assert_eq!(sent["params"]["dir"], root, "window {os}");
        }
        drop((stub, app, rt));
    })
    .unwrap();
}

// Proves: a debug session that a window starts is of its own project.
#[test]
fn a_debug_session_starts_in_the_project_of_its_window() {
    saman::entry(|b| {
        let rt = pool();
        let dir = tempfile::tempdir().unwrap();
        let (mut stub, mut app, one) = started(b, &rt, dir.path(), ("a.txt", b"one\n", false));
        let config = json!({"id": "launch:0", "name": "Run", "source": "launch", "type": "mock",
            "request": "launch", "needs_trust": false});
        stub.answer("debug/configs", json!({ "configs": [config] }));
        read_done(b, &rt, &mut app, &one);
        rt.block_on(until(&mut stub, "explorer/list"));
        let two = second_project(b, &rt, &mut app, dir.path());
        for (os, file) in [(2, &two), (1, &one)] {
            let sent = start_of(b, &rt, &mut app, &mut stub, os);
            let root = file.parent().unwrap().to_str().unwrap();
            assert_eq!(sent["params"]["root"], root, "window {os}");
        }
        drop((stub, app, rt));
    })
    .unwrap();
}
