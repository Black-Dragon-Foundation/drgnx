//! Source Control and a merge (docs/guide/source-control.md): text with git's conflict marks is staged only after a
//! question. test-pattern: real socket (the stub hub of `erindi::stub`); the files are real ones in a temp folder.

use std::future::Future as _;
use std::task::Poll;
use std::time::Duration;

use drgnx::frame::App;
use serde_json::{Value, json};

use crate::common;
use crate::explorer::{Wire, app_at, pool, until, woken};
use crate::pane::{notices, until_app};

const MARKED: &str = "<<<<<<< ours\nmain\n=======\nside\n>>>>>>> theirs\n";

/// The editor on a project whose file a.txt has TEXT and is in conflict for git, with Source Control shown.
fn merging(
    b: &saman::Blocking,
    rt: &saman::Executor,
    dir: &std::path::Path,
    text: &str,
) -> (Wire, App) {
    let stub = Wire::start(rt);
    stub.hold("explorer/list");
    stub.answer(
        "git/changes",
        json!({ "branch": "main", "changes": [{ "path": "a.txt", "conflict": true }], "total": 1 }),
    );
    let root = dir.join("proj");
    eitri::fs::create_dir_all(b, &root).unwrap();
    let root = eitri::fs::canonicalize(b, root).unwrap();
    eitri::fs::write(b, root.join("a.txt"), text).unwrap();
    let mut app = app_at(b, rt, dir, stub.socket());
    common::configure(&mut app, 1, (1440, 900));
    app.open_now(b, &root).unwrap();
    // as the list of the views and the key run it: a press is for the buttons of a view
    app.run_id(b, 1, "scm.focus", Value::Null);
    common::turn(&mut app, b, 1);
    common::draw(&mut app, b, 1);
    until_app(b, rt, &mut app, |app| {
        app.window_text(1).contains("Merge Changes")
    });
    (stub, app)
}

/// Takes what the app's own work tells until STUB holds a request of METHOD: the app reads files off its thread before
/// it sends it, so both ends are waited for. One bound for the whole wait.
fn takes_until_asked(
    b: &saman::Blocking,
    rt: &saman::Executor,
    app: &mut App,
    stub: &mut Wire,
    method: &str,
) {
    let bound = stund::Instant::now() + Duration::from_secs(10);
    while stub.waiting(method) == 0 {
        common::turn(app, b, 1);
        let left = bound.saturating_duration_since(stund::Instant::now());
        let came = {
            let (app, stub) = (&*app, &mut *stub);
            rt.drive(async move {
                let mut told = std::pin::pin!(woken(app));
                let mut asked = std::pin::pin!(stub.arrives());
                let either = std::future::poll_fn(|cx| {
                    if told.as_mut().poll(cx).is_ready() || asked.as_mut().poll(cx).is_ready() {
                        Poll::Ready(())
                    } else {
                        Poll::Pending
                    }
                });
                stund::timeout(left, either).await
            })
        };
        assert!(came.is_ok(), "the hub never got {method}");
        app.poll_hub(b).expect("what the link told");
    }
}

// Proves: with a staged file that is on a page of the list that is not loaded, the button says that one file is staged
// and the commit does not ask for every change.
#[test]
fn a_staged_file_past_the_loaded_rows_is_not_a_commit_of_all() {
    saman::entry(|b| {
        let rt = pool();
        let dir = tempfile::tempdir().unwrap();
        let mut stub = Wire::start(&rt);
        stub.hold("explorer/list");
        stub.answer(
            "git/changes",
            json!({ "branch": "main", "changes": [{ "path": "a.txt", "unstaged": "M" }], "total": 2, "staged": 1 }),
        );
        let root = dir.path().join("proj");
        eitri::fs::create_dir_all(b, &root).unwrap();
        let root = eitri::fs::canonicalize(b, root).unwrap();
        let mut app = app_at(b, &rt, dir.path(), stub.socket());
        common::configure(&mut app, 1, (1440, 900));
        app.open_now(b, &root).unwrap();
        app.run_id(b, 1, "scm.focus", Value::Null);
        common::turn(&mut app, b, 1);
        common::draw(&mut app, b, 1);
        until_app(b, &rt, &mut app, |app| {
            app.window_text(1).contains("Commit 1 staged")
        });
        let boxes = app.window_boxes(1);
        let field = boxes.iter().find(|x| x.kind == "input").expect("the field").rect;
        let at = (field.x.0 + field.w.0 / 2.0, field.y.0 + field.h.0 / 2.0);
        common::click(&mut app, b, 1, at);
        common::type_keys(&mut app, b, 1, "part");
        common::draw(&mut app, b, 1);
        let at = common::middle(&mut app, 1, "Commit 1 staged");
        common::click(&mut app, b, 1, at);
        let sent = rt.drive(until(&mut stub, "git/commit"));
        assert_eq!(sent["params"]["all"], json!(false));
        assert_eq!(sent["params"]["message"], json!("part"));
        drop((stub, app, rt));
    })
    .unwrap();
}

// Proves: a commit message that was typed is in the field again after the editor ended and started.
#[test]
fn a_commit_message_is_there_after_a_restart() {
    saman::entry(|b| {
        let rt = pool();
        let dir = tempfile::tempdir().unwrap();
        let stub = Wire::start(&rt);
        stub.hold("explorer/list");
        stub.answer(
            "git/changes",
            json!({ "branch": "main", "changes": [{ "path": "a.txt", "unstaged": "M" }], "total": 1 }),
        );
        let root = dir.path().join("proj");
        eitri::fs::create_dir_all(b, &root).unwrap();
        let root = eitri::fs::canonicalize(b, root).unwrap();
        let shown = |app: &mut App, b: &saman::Blocking| {
            common::configure(app, 1, (1440, 900));
            app.open_now(b, &root).unwrap();
            app.run_id(b, 1, "scm.focus", Value::Null);
            common::turn(app, b, 1);
            common::draw(app, b, 1);
        };
        let mut app = app_at(b, &rt, dir.path(), stub.socket());
        // as the editor does at its start: a message has its journal
        app.keep_unsaved(b).unwrap();
        shown(&mut app, b);
        until_app(b, &rt, &mut app, |app| {
            app.window_text(1).contains("Commit all 1")
        });
        let boxes = app.window_boxes(1);
        let field = boxes.iter().find(|x| x.kind == "input").expect("the field").rect;
        let at = (field.x.0 + field.w.0 / 2.0, field.y.0 + field.h.0 / 2.0);
        common::click(&mut app, b, 1, at);
        common::type_keys(&mut app, b, 1, "kept words");
        common::turn(&mut app, b, 1);
        app.keep_unsaved(b).unwrap();
        drop(app);
        // the repository is not read this time: the words are there all the same
        stub.hold("git/changes");
        let mut app = app_at(b, &rt, dir.path(), stub.socket());
        app.keep_unsaved(b).unwrap();
        shown(&mut app, b);
        until_app(b, &rt, &mut app, |app| {
            common::turn(app, b, 1);
            app.window_text(1).contains("kept words")
        });
        drop((stub, app, rt));
    })
    .unwrap();
}

// Proves: the answer to a commit whose project the window has left is not lost: after a yes the field is empty when the
// window comes back, after a no the words are there and the reason was said; and its Source Control is then let go.
#[test]
fn a_commit_that_ends_after_its_project_was_left_is_not_lost() {
    saman::entry(|b| {
        let rt = pool();
        let dir = tempfile::tempdir().unwrap();
        let mut stub = Wire::start(&rt);
        stub.hold("explorer/list");
        stub.hold("git/commit");
        stub.answer(
            "git/changes",
            json!({ "branch": "main", "changes": [{ "path": "a.txt", "unstaged": "M" }], "total": 1 }),
        );
        let [root, other] = ["proj", "other"].map(|name| {
            let folder = dir.path().join(name);
            eitri::fs::create_dir_all(b, &folder).unwrap();
            eitri::fs::canonicalize(b, folder).unwrap()
        });
        let mut app = app_at(b, &rt, dir.path(), stub.socket());
        common::configure(&mut app, 1, (1440, 900));
        let shows = |app: &mut App, b: &saman::Blocking, project: &std::path::Path| {
            app.open_now(b, project).unwrap();
            app.run_id(b, 1, "scm.focus", Value::Null);
            common::turn(app, b, 1);
            common::draw(app, b, 1);
            until_app(b, &rt, app, |app| {
                app.window_text(1).contains("Commit all 1")
            });
        };
        let types = |app: &mut App, b: &saman::Blocking, words: &str| {
            let boxes = app.window_boxes(1);
            let field = boxes.iter().find(|x| x.kind == "input").expect("the field").rect;
            let at = (field.x.0 + field.w.0 / 2.0, field.y.0 + field.h.0 / 2.0);
            common::click(app, b, 1, at);
            common::type_keys(app, b, 1, words);
            common::turn(app, b, 1);
        };

        shows(&mut app, b, &root);
        types(&mut app, b, "taken words");
        common::press(&mut app, b, 1, "scm.commit", None);
        let sent = rt.drive(until(&mut stub, "git/commit"));
        shows(&mut app, b, &other);
        assert_eq!(app.scm_held(), 2, "kept for the answer");
        stub.push(&json!({ "id": sent["id"], "result": { "sha": "7310cfb0" } }));
        // a turn lets the Source Control of the left project go, as the run loop's does
        let let_go = |app: &mut App| {
            common::turn(app, b, 1);
            app.scm_held() == 1
        };
        until_app(b, &rt, &mut app, let_go);
        shows(&mut app, b, &root);
        common::turn(&mut app, b, 1);
        assert_eq!(app.scm_message(1).as_deref(), Some(""));

        types(&mut app, b, "refused words");
        common::press(&mut app, b, 1, "scm.commit", None);
        let sent = rt.drive(until(&mut stub, "git/commit"));
        shows(&mut app, b, &other);
        stub.push(&json!({ "id": sent["id"], "error": { "code": "refused", "message": "the hook said no" } }));
        until_app(b, &rt, &mut app, |app| {
            notices(app).iter().any(|(t, x)| format!("{t} {x}").contains("hook said no"))
        });
        until_app(b, &rt, &mut app, let_go);
        shows(&mut app, b, &root);
        until_app(b, &rt, &mut app, |app| {
            common::turn(app, b, 1);
            app.scm_message(1).as_deref() == Some("refused words")
        });
        drop((stub, app, rt));
    })
    .unwrap();
}

// Proves: "stage all" with a file that still has git's marks asks first, and stages only after the user's word.
#[test]
fn a_file_with_conflict_marks_is_staged_only_after_a_question() {
    saman::entry(|b| {
        let rt = pool();
        let dir = tempfile::tempdir().unwrap();
        let (mut stub, mut app) = merging(b, &rt, dir.path(), MARKED);
        common::press(&mut app, b, 1, "scm.stage-all", None);
        until_app(b, &rt, &mut app, |app| {
            app.window_text(1)
                .contains("Conflict marks are left in a.txt. Stage all?")
        });
        assert_eq!(stub.waiting("git/stage"), 0, "staged before the answer");
        let at = common::middle(&mut app, 1, "Stage anyway");
        common::click(&mut app, b, 1, at);
        let sent = rt.drive(until(&mut stub, "git/stage"));
        assert_eq!(sent["params"]["paths"], json!(["."]));
        drop((stub, app, rt));
    })
    .unwrap();
}

// Proves: the keys alone fold a section of the list and open the file of a row.
#[test]
fn the_keys_alone_fold_a_section_and_open_a_file() {
    saman::entry(|b| {
        let rt = pool();
        let dir = tempfile::tempdir().unwrap();
        let (stub, mut app) = merging(b, &rt, dir.path(), MARKED);
        let press = |app: &mut App, chord: &str| {
            let ev = lykill::parse_chord(chord).expect("a chord")[0];
            common::key(app, b, 1, ev);
            common::turn(app, b, 1);
            common::draw(app, b, 1);
        };
        let rows = |app: &mut App| {
            app.window_boxes(1)
                .iter()
                .filter(|x| x.text == "a.txt")
                .count()
        };
        assert_eq!(rows(&mut app), 1, "{}", app.window_text(1));
        press(&mut app, "home");
        press(&mut app, "enter");
        assert_eq!(rows(&mut app), 0, "folded");
        press(&mut app, "enter");
        assert_eq!(rows(&mut app), 1, "unfolded");
        press(&mut app, "down");
        press(&mut app, "enter");
        until_app(b, &rt, &mut app, |app| rows(app) > 1);
        drop((stub, app, rt));
    })
    .unwrap();
}

// Proves: a file in conflict whose marks are gone is staged with no question.
#[test]
fn a_repaired_file_is_staged_with_no_question() {
    saman::entry(|b| {
        let rt = pool();
        let dir = tempfile::tempdir().unwrap();
        let (mut stub, mut app) = merging(b, &rt, dir.path(), "both\n");
        common::press(&mut app, b, 1, "scm.stage-all", None);
        takes_until_asked(b, &rt, &mut app, &mut stub, "git/stage");
        let sent = rt.drive(until(&mut stub, "git/stage"));
        assert_eq!(sent["params"]["paths"], json!(["."]));
        assert!(!app.window_text(1).contains("Conflict marks"));
        drop((stub, app, rt));
    })
    .unwrap();
}
