//! Two windows on two projects: the index, the branch, the files that are not saved and the question about languages are
//! each window's own project's (docs/develop/ui.md, "The project of a part"). test-pattern: the `App` of `start.rs`, on a
//! hub that is not there, with real folders; what the hub would tell of a project is put in as its answer comes.

use drgnx::frame::App;
use drgnx::index::View;
use lykill::{KeyCode, KeyEvent, Named};
use runstav::methods::lsp::{Problem, Span};
use runstav::methods::search::IndexState;
use runstav::methods::shelf::{Missing, MissingLanguage};
use serde_json::json;
use std::path::{Path, PathBuf};

use crate::common;
use crate::cursor::start_of;
use crate::explorer::{Wire, app_at, pool, until};
use crate::moved::keys;
use crate::packs::{followed, moved};
use crate::pane::{read_done, until_app};
use crate::start::{app_with, folder};
use crate::thumb::views;

/// Window 1 on the project `alpha` and window 2 on `beta`; TEST gets their roots.
fn two_projects(test: impl FnOnce(&saman::Blocking, &saman::Executor, &mut App, &Path, &Path)) {
    saman::entry(|b| {
        let rt = saman::Executor::new(2).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let (alpha, beta) = (
            folder(b, dir.path(), "alpha"),
            folder(b, dir.path(), "beta"),
        );
        let mut app = app_with(b, &rt, dir.path(), &[], &[]);
        open_two(b, &mut app, &alpha, &beta);
        test(b, &rt, &mut app, &alpha, &beta);
        drop((app, rt));
    })
    .unwrap();
}

fn open_two(b: &saman::Blocking, app: &mut App, alpha: &Path, beta: &Path) {
    common::configure(app, 1, (1440, 900));
    app.open_now(b, alpha).unwrap();
    app.add_window(2, (1440, 900), 120);
    common::configure(app, 2, (1440, 900));
    app.show_project_in_for_test(b, 2, beta).unwrap();
    common::settle(app, b);
    common::turn(app, b, 1);
    common::draw(app, b, 2);
}

fn text(app: &mut App, b: &saman::Blocking, os: u64) -> String {
    common::draw(app, b, os);
    app.window_text(os)
}

fn read_of(root: &Path, state: IndexState) -> View {
    View {
        root: root.to_string_lossy().into_owned(),
        state,
        files: 1,
        chunks: 1,
        gaps: String::new(),
        version: None,
    }
}

#[test]
fn each_window_has_the_index_of_its_own_project() {
    two_projects(|_, _, app, alpha, beta| {
        app.index_came_for_test(read_of(alpha, IndexState::Idle));
        app.index_came_for_test(read_of(beta, IndexState::Running));
        assert_eq!(app.index_state(1).unwrap().state, IndexState::Idle);
        assert_eq!(app.index_state(2).unwrap().state, IndexState::Running);
        // a read of a project that no window shows is dropped
        app.index_came_for_test(read_of(&alpha.join("gone"), IndexState::Running));
        assert_eq!(app.index_state(1).unwrap().state, IndexState::Idle);
    });
}

#[test]
fn each_status_line_says_the_branch_of_its_own_project() {
    two_projects(|b, _, app, alpha, beta| {
        app.branch_came_for_test(alpha, "first-branch");
        app.branch_came_for_test(beta, "second-branch");
        let one = text(app, b, 1);
        assert!(one.contains("first-branch"), "{one}");
        assert!(!one.contains("second-branch"), "{one}");
        let two = text(app, b, 2);
        assert!(two.contains("second-branch"), "{two}");
        assert!(!two.contains("first-branch"), "{two}");
    });
}

fn open_file(
    b: &saman::Blocking,
    rt: &saman::Executor,
    app: &mut App,
    os: u64,
    root: &Path,
    name: &str,
) -> PathBuf {
    let file = root.join(name);
    eitri::fs::write(b, &file, "one\n").unwrap();
    app.pin_file_tab(os, &file).unwrap();
    common::draw(app, b, os);
    read_done(b, rt, app, &file);
    file
}

#[test]
fn the_question_about_languages_is_over_the_files_of_the_project_that_lacks_them() {
    two_projects(|b, rt, app, alpha, beta| {
        let language = |id: &str| MissingLanguage {
            id: id.to_owned(),
            name: id.to_owned(),
            files: 3,
            size: 1,
            needs_compiler: false,
            servers: Vec::new(),
            uses: Vec::new(),
        };
        let missing = Missing {
            languages: vec![language("rust"), language("python")],
        };
        app.missing_came_for_test(alpha, missing);
        open_file(b, rt, app, 1, alpha, "a.txt");
        open_file(b, rt, app, 2, beta, "b.txt");
        let asks = "languages in this project";
        let one = text(app, b, 1);
        assert!(one.contains(asks), "{one}");
        let two = text(app, b, 2);
        assert!(!two.contains(asks), "{two}");
    });
}

// The user was asked again for languages that they had installed.
#[test]
fn an_installed_language_is_not_asked_for_again_and_a_removed_one_is_lacking_again() {
    saman::entry(|b| {
        let rt = saman::Executor::new(2).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let stub = Wire::start(&rt);
        let shelf = |mu: &str, nu: &str| {
            let row = |id: &str, name: &str, state: &str| {
                json!({ "id": id, "name": name, "ours": true, "state": state, "size": 1,
                    "needs_compiler": false })
            };
            json!({ "rows": [row("mu", "Madeup", mu), row("nu", "Othery", nu)] })
        };
        let lacks = |ids: &[&str]| {
            let of = |id: &&str| {
                json!({ "id": id, "name": id, "files": 1, "size": 1, "needs_compiler": false })
            };
            json!({ "languages": ids.iter().map(of).collect::<Vec<_>>() })
        };
        stub.answer("extensions/shelf", shelf("absent", "absent"));
        stub.answer("extensions/missing", lacks(&["mu", "nu"]));
        stub.answer("extensions/install", shelf("installed", "failed"));
        let root = folder(b, dir.path(), "proj");
        let mut app = app_at(b, &rt, dir.path(), stub.socket());
        common::configure(&mut app, 1, (1440, 900));
        app.open_now(b, &root).unwrap();
        let run = |app: &mut App, id: &str| {
            app.run_id(b, 1, id, serde_json::Value::Null);
            common::turn(app, b, 1);
        };
        let until_text = |app: &mut App, words: &str, there: bool| {
            until_app(b, &rt, app, |app: &mut App| {
                common::turn(app, b, 1);
                common::draw(app, b, 1);
                app.window_text(1).contains(words) == there
            });
        };
        let question = "Install the languages of this project?";
        let one = "1 language in this project has no colours yet.";
        run(&mut app, "extensions.open");
        until_text(&mut app, question, true);

        // one of the two comes: only the other is lacking
        stub.answer("extensions/shelf", shelf("installed", "failed"));
        stub.answer("extensions/missing", lacks(&["nu"]));
        run(&mut app, "extensions.sheet-go");
        until_text(&mut app, "1 language is not installed", true);
        open_file(b, &rt, &mut app, 1, &root, "a.txt");
        until_text(&mut app, one, true);

        // both are there: no strip, and the command makes no question
        stub.answer("extensions/refresh", shelf("installed", "installed"));
        stub.answer("extensions/missing", lacks(&[]));
        run(&mut app, "extensions.refresh");
        until_text(&mut app, "no colours yet", false);
        run(&mut app, "extensions.choose");
        common::draw(&mut app, b, 1);
        let all = app.window_text(1);
        assert!(!all.contains(question), "{all}");
        assert!(!all.contains("not installed"), "{all}");

        // an answer to an older question brings nothing back
        let old = ["mu", "nu"].map(|id| MissingLanguage {
            id: id.to_owned(),
            name: id.to_owned(),
            files: 1,
            size: 1,
            needs_compiler: false,
            servers: Vec::new(),
            uses: Vec::new(),
        });
        app.late_missing_came_for_test(
            &root,
            Missing {
                languages: old.to_vec(),
            },
        );
        common::turn(&mut app, b, 1);
        common::draw(&mut app, b, 1);
        let all = app.window_text(1);
        assert!(!all.contains("no colours yet"), "{all}");

        // one is removed: the strip comes back for it, and no question by itself
        stub.answer("extensions/refresh", shelf("absent", "installed"));
        stub.answer("extensions/missing", lacks(&["mu"]));
        run(&mut app, "extensions.open");
        run(&mut app, "extensions.refresh");
        open_file(b, &rt, &mut app, 1, &root, "a.txt");
        until_text(&mut app, one, true);
        let all = app.window_text(1);
        assert!(!all.contains(question), "{all}");
        drop((app, stub, rt));
    })
    .unwrap();
}

// The user's case: the extension's folder was there and only the parser was missing. The shelf says `installed`.
#[test]
fn one_without_its_parser_is_asked_for_and_one_install_clears_both_projects() {
    saman::entry(|b| {
        let rt = saman::Executor::new(2).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let stub = Wire::start(&rt);
        stub.answer("extensions/shelf", made_shelf("installed", true));
        stub.answer("extensions/missing", made_lacks(&["mu"]));
        stub.answer("extensions/install", made_shelf("installed", false));
        let (alpha, beta) = (
            folder(b, dir.path(), "alpha"),
            folder(b, dir.path(), "beta"),
        );
        let mut app = app_at(b, &rt, dir.path(), stub.socket());
        open_two(b, &mut app, &alpha, &beta);
        app.run_id(b, 1, "extensions.open", serde_json::Value::Null);
        says_in(b, &rt, &mut app, 1, QUESTION, true);
        // the shelf is here: it says `installed`, and that there is no parser
        says_in(b, &rt, &mut app, 1, "No parser yet", true);
        for (os, root) in [(1, &alpha), (2, &beta)] {
            open_file(b, &rt, &mut app, os, root, "a.txt");
            says_in(b, &rt, &mut app, os, NO_COLOURS, true);
        }
        stub.answer("extensions/missing", made_lacks(&[]));
        app.run_id(b, 1, "extensions.sheet-go", serde_json::Value::Null);
        for os in [1, 2] {
            says_in(b, &rt, &mut app, os, NO_COLOURS, false);
        }
        app.run_id(b, 1, "extensions.choose", serde_json::Value::Null);
        common::turn(&mut app, b, 1);
        common::draw(&mut app, b, 1);
        let all = app.window_text(1);
        assert!(!all.contains(QUESTION), "{all}");
        drop((app, stub, rt));
    })
    .unwrap();
}

// The command line, or another editor: the packs' store changes, and the new shelf says it is there.
#[test]
fn an_install_from_outside_the_window_takes_the_strip_away() {
    saman::entry(|b| {
        let rt = saman::Executor::new(2).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let mut stub = Wire::start(&rt);
        stub.answer("extensions/shelf", made_shelf("absent", false));
        stub.answer("extensions/missing", made_lacks(&["mu"]));
        let root = folder(b, dir.path(), "proj");
        let mut app = app_at(b, &rt, dir.path(), stub.socket());
        common::configure(&mut app, 1, (1440, 900));
        app.open_now(b, &root).unwrap();
        followed(&rt, &mut stub);
        // the first change of the store: the editor learns what stands
        moved(&stub, 1);
        open_file(b, &rt, &mut app, 1, &root, "a.txt");
        says_in(b, &rt, &mut app, 1, NO_COLOURS, true);
        rt.block_on(until(&mut stub, "extensions/shelf"));
        stub.answer("extensions/shelf", made_shelf("installed", false));
        stub.answer("extensions/missing", made_lacks(&[]));
        moved(&stub, 2);
        says_in(b, &rt, &mut app, 1, NO_COLOURS, false);
        drop((app, stub, rt));
    })
    .unwrap();
}

const QUESTION: &str = "Install the languages of this project?";
const NO_COLOURS: &str = "has no colours yet";

/// The shelf with one made language, `mu`, as STATE says it.
fn made_shelf(state: &str, parser_missing: bool) -> serde_json::Value {
    json!({ "rows": [{ "id": "mu", "name": "Madeup", "ours": true, "state": state, "size": 1,
        "needs_compiler": false, "parser_missing": parser_missing }] })
}

fn made_lacks(ids: &[&str]) -> serde_json::Value {
    let of =
        |id: &&str| json!({ "id": id, "name": id, "files": 1, "size": 1, "needs_compiler": false });
    json!({ "languages": ids.iter().map(of).collect::<Vec<_>>() })
}

/// Waits until window OS says WORDS, or no more says them.
fn says_in(
    b: &saman::Blocking,
    rt: &saman::Executor,
    app: &mut App,
    os: u64,
    words: &str,
    there: bool,
) {
    until_app(b, rt, app, |app: &mut App| {
        common::turn(app, b, os);
        common::draw(app, b, os);
        app.window_text(os).contains(words) == there
    });
}

/// The user types into the file that shows in window 1.
fn type_into(b: &saman::Blocking, app: &mut App, text: &str) {
    let view = views(app)[0];
    common::click(app, b, 1, start_of(view, 0));
    common::type_keys(app, b, 1, text);
}

#[test]
fn the_files_that_are_not_saved_come_back_to_the_window_of_their_project() {
    saman::entry(|b| {
        let rt = saman::Executor::new(2).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let (alpha, beta) = (
            folder(b, dir.path(), "alpha"),
            folder(b, dir.path(), "beta"),
        );
        let mut first = app_with(b, &rt, dir.path(), &[], &[]);
        common::configure(&mut first, 1, (1440, 900));
        for (root, name) in [(&alpha, "kept-alpha.txt"), (&beta, "kept-beta.txt")] {
            first.open_now(b, root).unwrap();
            open_file(b, &rt, &mut first, 1, root, name);
            type_into(b, &mut first, "new ");
            first.keep_unsaved(b).unwrap();
        }
        drop(first);
        let mut app = app_with(b, &rt, dir.path(), &[], &[]);
        open_two(b, &mut app, &alpha, &beta);
        until_app(b, &rt, &mut app, |app: &mut App| {
            common::turn(app, b, 1);
            common::draw(app, b, 2);
            app.window_text(1).contains("kept-alpha.txt")
                && app.window_text(2).contains("kept-beta.txt")
        });
        assert!(!app.window_text(1).contains("kept-beta.txt"));
        assert!(!app.window_text(2).contains("kept-alpha.txt"));
        drop((app, rt));
    })
    .unwrap();
}

#[test]
fn the_extensions_page_says_what_the_project_of_its_window_turns_off() {
    two_projects(|b, _, app, alpha, beta| {
        app.extensions_page_for_test(1).unwrap();
        app.extensions_page_for_test(2).unwrap();
        for os in [1, 2] {
            common::draw(app, b, os);
        }
        // no turn from here on: a hub that is not there answers that it has no such setting
        app.off_came_for_test(alpha, &["rust"]);
        app.off_came_for_test(beta, &[]);
        let (on, off) = ("Turn on in this project", "Turn off in this project");
        let one = text(app, b, 1);
        assert!(one.contains(on) && !one.contains(off), "{one}");
        let two = text(app, b, 2);
        assert!(two.contains(off) && !two.contains(on), "{two}");
    });
}

// What is installed is on the machine: a window with no project has the list and the page, and nothing that is said of
// a project.
#[test]
fn a_window_with_no_project_has_the_installed_languages() {
    saman::entry(|b| {
        let rt = pool();
        let dir = tempfile::tempdir().unwrap();
        let stub = Wire::start(&rt);
        stub.answer(
            "extensions/shelf",
            json!({ "rows": [{ "id": "mu", "name": "Madeup", "ours": true, "state": "installed",
                "version": "1.0", "size": 1000, "needs_compiler": false }] }),
        );
        let mut app = app_at(b, &rt, dir.path(), stub.socket());
        common::configure(&mut app, 1, (1440, 900));
        app.run_id(b, 1, "extensions.open", serde_json::Value::Null);
        common::turn(&mut app, b, 1);
        common::draw(&mut app, b, 1);
        until_app(b, &rt, &mut app, |app: &mut App| {
            common::turn(app, b, 1);
            common::draw(app, b, 1);
            app.window_text(1).contains("Madeup")
        });
        let list = text(&mut app, b, 1);
        assert!(list.contains("Installed 1"), "{list}");
        app.extensions_page_for_test(1).unwrap();
        // also a word of the hub on no project turns nothing into a button of a project
        app.off_came_for_test(Path::new(""), &["rust"]);
        let page = text(&mut app, b, 1);
        assert!(page.contains("Remove"), "{page}");
        assert!(!page.contains("in this project"), "{page}");
        drop((app, stub, rt));
    })
    .unwrap();
}

/// The x at the end of a line that says TITLE: of the question's title, or of a tab's.
fn x_beside(app: &mut App, title: &str) -> (f32, f32) {
    let boxes = app.window_boxes(1);
    let x = boxes
        .iter()
        .filter(|t| t.text == title)
        .find_map(|t| {
            boxes.iter().find(|x| {
                x.kind == "button" && x.text == "Close" && (x.rect.y.0 - t.rect.y.0).abs() < 20.0
            })
        })
        .unwrap()
        .rect;
    (x.x.0 + x.w.0 / 2.0, x.y.0 + x.h.0 / 2.0)
}

/// The lines of the question that runs stand in it: each of their texts and the bar has room, at 28 px a line.
fn lines_are_drawn(app: &mut App, title: &str) {
    let boxes = app.window_boxes(1);
    let at = boxes.iter().find(|x| x.text == title).unwrap().rect;
    let (left, right) = (at.x.0, at.x.0 + 368.0);
    let in_it = |words: &str| {
        let b = boxes
            .iter()
            .find(|x| x.text == words && x.rect.x.0 >= left)
            .unwrap_or_else(|| panic!("the question does not say {words}"));
        let r = b.rect;
        assert!(
            r.w.0 > 20.0 && r.x.0 + r.w.0 <= right + 1.0,
            "{words}: {r:?}"
        );
        r
    };
    in_it("waits for its turn");
    in_it("1.0 of 2.0 MB");
    let apart = in_it("Othery").y.0 - in_it("Madeup").y.0;
    assert!((apart - 28.0).abs() < 1.0, "{apart}");
    let bar = boxes.iter().any(|x| {
        let r = x.rect;
        (r.h.0 - mynd::kit::size::PROGRESS).abs() < 0.5 && r.x.0 >= left && r.w.0 > 40.0
    });
    assert!(bar, "no bar is drawn");
}

#[test]
fn the_x_and_escape_take_the_question_away_and_the_installation_goes_on() {
    saman::entry(|b| {
        let rt = saman::Executor::new(2).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let mut stub = Wire::start(&rt);
        let shelf = |state: &str| {
            json!({ "rows": [
                { "id": "mu", "name": "Madeup", "ours": true, "state": state, "step": "fetch",
                    "size": 2_000_000, "got": 1_000_000, "needs_compiler": false },
                { "id": "nu", "name": "Othery", "ours": true, "state": state, "step": "wait",
                    "size": 2_000_000, "needs_compiler": false },
            ] })
        };
        stub.answer("extensions/shelf", shelf("absent"));
        stub.answer(
            "extensions/missing",
            json!({ "languages": [
                { "id": "mu", "name": "Madeup", "files": 3, "size": 2_000_000, "needs_compiler": false },
                { "id": "nu", "name": "Othery", "files": 1, "size": 2_000_000, "needs_compiler": false },
            ] }),
        );
        stub.answer("extensions/install", shelf("working"));
        let root = folder(b, dir.path(), "proj");
        let mut app = app_at(b, &rt, dir.path(), stub.socket());
        common::configure(&mut app, 1, (1440, 900));
        app.open_now(b, &root).unwrap();
        let run = |app: &mut App, id: &str| {
            app.run_id(b, 1, id, serde_json::Value::Null);
            common::turn(app, b, 1);
        };
        let says = |app: &mut App, words: &str| {
            until_app(b, &rt, app, |app: &mut App| {
                common::turn(app, b, 1);
                app.window_text(1).contains(words)
            });
        };
        run(&mut app, "extensions.open");
        says(&mut app, "Install the languages of this project?");
        stub.answer("extensions/shelf", shelf("working"));
        run(&mut app, "extensions.sheet-go");
        let title = "Languages for proj";
        says(&mut app, title);
        lines_are_drawn(&mut app, title);
        let gone = |app: &mut App| {
            let all = text(app, b, 1);
            assert!(!all.contains(title), "{all}");
            // the installation shows in the list and in the status bar
            assert!(all.contains("downloading"), "{all}");
            assert!(all.contains("Languages 0 of 2"), "{all}");
        };
        common::key(&mut app, b, 1, KeyEvent::plain(KeyCode::Named(Named::Escape)));
        gone(&mut app);
        let status = common::middle(&mut app, 1, "Languages 0 of 2");
        common::click(&mut app, b, 1, status);
        says(&mut app, title);
        // a page that is opened again asks what is lacking, and the answer leaves the question as it is
        // by the x of its tab: the command of a tab is its button's alone, and names no tab by itself
        let at = x_beside(&mut app, "Extensions");
        common::click(&mut app, b, 1, at);
        let shut = text(&mut app, b, 1);
        assert!(!shut.contains(title), "{shut}");
        run(&mut app, "extensions.open");
        let lacking = |(id, name): (&str, &str)| MissingLanguage {
            id: id.to_owned(),
            name: name.to_owned(),
            files: 1,
            size: 2_000_000,
            needs_compiler: false,
            servers: Vec::new(),
            uses: Vec::new(),
        };
        let languages = [("mu", "Madeup"), ("nu", "Othery")].map(lacking).to_vec();
        app.missing_came_for_test(&root, Missing { languages });
        common::turn(&mut app, b, 1);
        let again = text(&mut app, b, 1);
        assert!(again.contains(title), "{again}");
        assert!(!again.contains("Install the languages"), "{again}");
        let at = x_beside(&mut app, title);
        common::click(&mut app, b, 1, at);
        gone(&mut app);
        // a stop would have gone to the hub before the list that is asked for now
        run(&mut app, "extensions.refresh");
        rt.block_on(until(&mut stub, "extensions/refresh"));
        assert_eq!(stub.waiting("extensions/stop"), 0);
        drop((app, stub, rt));
    })
    .unwrap();
}

#[test]
fn each_reason_of_a_failed_installation_is_read_whole_and_said_one_time() {
    saman::entry(|b| {
        let rt = saman::Executor::new(2).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let stub = Wire::start(&rt);
        let long = "github.com did not give the repository: fatal: unable to access \
            'https://github.com/black-dragon-foundation/drgnx-ext-madeup/': Could not resolve host: github.com";
        let short = "The list has no ready parser for this computer yet.";
        let languages = [("mu", "Madeup", long), ("nu", "Othery", short), ("xi", "Thirdly", long)];
        let shelf = |failed: bool| {
            let rows: Vec<_> = languages
                .iter()
                .map(|(id, name, reason)| {
                    let state = if failed { "failed" } else { "absent" };
                    json!({ "id": id, "name": name, "ours": true, "state": state,
                        "reason": failed.then_some(reason), "size": 2_000_000, "needs_compiler": false })
                })
                .collect();
            json!({ "rows": rows })
        };
        let missing: Vec<_> = languages
            .iter()
            .map(|(id, name, _)| {
                json!({ "id": id, "name": name, "files": 1, "size": 2_000_000, "needs_compiler": false })
            })
            .collect();
        stub.answer("extensions/shelf", shelf(false));
        stub.answer("extensions/missing", json!({ "languages": missing }));
        stub.answer("extensions/install", shelf(true));
        let root = folder(b, dir.path(), "proj");
        let mut app = app_at(b, &rt, dir.path(), stub.socket());
        common::configure(&mut app, 1, (1440, 900));
        app.open_now(b, &root).unwrap();
        let run = |app: &mut App, id: &str| {
            app.run_id(b, 1, id, serde_json::Value::Null);
            common::turn(app, b, 1);
        };
        let says = |app: &mut App, words: &str| {
            until_app(b, &rt, app, |app: &mut App| {
                common::turn(app, b, 1);
                app.window_text(1).contains(words)
            });
        };
        run(&mut app, "extensions.open");
        says(&mut app, "Install the languages of this project?");
        stub.answer("extensions/shelf", shelf(true));
        run(&mut app, "extensions.sheet-go");
        let title = "3 languages are not installed";
        says(&mut app, title);
        common::draw(&mut app, b, 1);
        let boxes = app.window_boxes(1);
        let left = boxes.iter().find(|x| x.text == title).unwrap().rect.x.0;
        let of = |words: &str| -> Vec<_> {
            boxes
                .iter()
                .filter(|x| x.text == words && x.rect.x.0 >= left)
                .map(|x| x.rect)
                .collect()
        };
        for reason in [long, short] {
            let at = of(reason);
            assert_eq!(at.len(), 1, "{reason}: {at:?}");
            let r = at[0];
            assert!(r.w.0 > 100.0 && r.x.0 + r.w.0 <= left + 369.0, "{reason}: {r:?}");
        }
        // the long one takes the lines that it needs
        assert!(of(long)[0].h.0 > 30.0, "{:?}", of(long));
        // the two that share it stand together, and it is under the second
        let (first, second, other) = (of("Madeup")[0], of("Thirdly")[0], of("Othery")[0]);
        assert!(first.y.0 < second.y.0 && second.y.0 < of(long)[0].y.0);
        assert!(of(long)[0].y.0 < other.y.0 && other.y.0 < of(short)[0].y.0);
        let states = of("not installed");
        assert_eq!(states.len(), 3);
        assert!(states.iter().all(|r| r.w.0 > 20.0), "{states:?}");
        drop((app, stub, rt));
    })
    .unwrap();
}

fn problem(file: &Path, severity: &str) -> Problem {
    Problem {
        place: Span {
            path: file.to_string_lossy().into_owned(),
            line: 0,
            column: 0,
            end_line: 0,
            end_column: 1,
        },
        severity: severity.to_owned(),
        message: "made".to_owned(),
        source: None,
    }
}

#[test]
fn each_status_line_counts_the_problems_of_its_own_project() {
    two_projects(|_, _, app, alpha, beta| {
        let (one, two) = (alpha.join("a.rs"), beta.join("b.rs"));
        let errors = vec![problem(&one, "error"), problem(&one, "error")];
        app.problems_came_for_test(one.clone(), errors);
        app.problems_came_for_test(two.clone(), vec![problem(&two, "warning")]);
        assert_eq!(app.problem_counts_for_test(1), (2, 0));
        assert_eq!(app.problem_counts_for_test(2), (0, 1));
    });
}

#[test]
fn the_clipboard_of_a_window_names_the_project_of_a_piece_from_another() {
    two_projects(|b, rt, app, alpha, beta| {
        open_file(b, rt, app, 1, alpha, "from-alpha.txt");
        open_file(b, rt, app, 2, beta, "in-beta.txt");
        let view = views(app)[0];
        common::click(app, b, 1, start_of(view, 0));
        crate::cursor::keys(app, b, &["shift+end", "ctrl+c"]);
        keys(app, b, 2, "ctrl+alt+v");
        let other = "alpha \u{b7} from-alpha.txt";
        until_app(b, rt, app, |app: &mut App| {
            common::turn(app, b, 2);
            common::draw(app, b, 2);
            app.window_text(2).contains(other)
        });
        keys(app, b, 2, "escape");
        keys(app, b, 1, "ctrl+alt+v");
        until_app(b, rt, app, |app: &mut App| {
            common::turn(app, b, 1);
            common::draw(app, b, 1);
            app.window_text(1).contains("from-alpha.txt:1")
        });
        assert!(
            !app.window_text(1).contains(other),
            "{}",
            app.window_text(1)
        );
    });
}
