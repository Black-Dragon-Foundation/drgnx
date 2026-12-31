//! Rename and format on save through the app (docs/guide/code.md).
//! test-pattern: real socket (the stub hub of `erindi::stub`); the files are real ones in a temp folder, and the
//! server's answers are fixed by the test.

use drgnx::frame::App;
use erindi::stub::Stub;
use lykill::{KeyCode, KeyEvent, Named};
use serde_json::{Value, json};
use std::path::Path;

use crate::common;
use crate::explorer::pool;
use crate::pane::until_app;
use crate::thumb::{button, file_of, motion, press_at, views};

const TEXT: &str = "old one\nold two\n";

/// The next request of METHOD; the others are dropped, and one that never comes fails the test.
pub(crate) async fn requested(stub: &mut Stub, method: &str) -> Value {
    let wanted = async {
        loop {
            let r = stub.next().await;
            if r["method"] == method {
                return r;
            }
        }
    };
    stund::timeout(std::time::Duration::from_secs(10), wanted)
        .await
        .unwrap_or_else(|_| panic!("the hub stub never got a `{method}` request"))
}

/// The cursor goes into the first word of the file.
fn at_the_word(app: &mut App, b: &saman::Blocking) {
    let view = views(app)[0];
    let at = (view.x.0 + 60.0, view.y.0 + 8.0);
    motion(app, 1, at);
    press_at(app, 1, at);
    button(app, 1, at, false);
    common::draw(app, b, 1);
}

fn key(app: &mut App, b: &saman::Blocking, ev: KeyEvent) {
    common::key(app, b, 1, ev);
    common::draw(app, b, 1);
}

fn press(app: &mut App, b: &saman::Blocking, named: Named) {
    key(app, b, KeyEvent::plain(KeyCode::Named(named)));
}

/// One edit of `old` at the start of LINE of PATH.
fn edit(path: &Path, line: u32) -> Value {
    json!({"path": path, "line": line, "column": 0, "end_line": line, "end_column": 3, "text": "new"})
}

/// F2, the server's yes, the name `new` and Enter; the server's edits of the two lines of FILE with the mark MARK.
fn rename_to_new(
    b: &saman::Blocking,
    rt: &saman::Executor,
    stub: &mut Stub,
    app: &mut App,
    file: &Path,
    mark: &str,
) {
    // the stub answers every method by itself, with no server's shape: this one waits for the test's answer
    stub.hold("lsp/rename");
    at_the_word(app, b);
    key(app, b, KeyEvent::plain(KeyCode::Named(Named::F(2))));
    let asked = rt.drive(requested(stub, "lsp/rename"));
    assert_eq!(asked["params"]["name"], Value::Null, "first whether it can");
    stub.push(&json!({"id": asked["id"], "result":
        {"server": "s", "view": 1, "text": "old", "places": []}}));
    until_app(b, rt, app, |app| !app.code_rows(1).is_empty());
    assert_eq!(app.code_rows(1), ["New name: old\u{258f}"]);
    for c in "new".chars() {
        key(app, b, KeyEvent::ch(c));
    }
    press(app, b, Named::Enter);
    let asked = rt.drive(requested(stub, "lsp/rename"));
    assert_eq!(asked["params"]["name"], "new");
    stub.push(
        &json!({"id": asked["id"], "result": {"server": "s", "view": 1,
        "edits": [edit(file, 0), edit(file, 1)], "versions": [{"path": file, "mark": mark}]}}),
    );
    until_app(b, rt, app, |app| app.code_rows(1).len() > 1);
}

/// A server formats with what the file uses, its tabs or its two spaces, asked by the command and by a save.
#[test]
fn a_format_asks_for_the_indent_that_the_file_uses() {
    saman::entry(|b| {
        for (text, size, spaces) in [("a\n  b\n    c\n", 2, true), ("a\n\tb\n\t\tc\n", 4, false)] {
            let rt = pool();
            let dir = tempfile::tempdir().unwrap();
            let (mut stub, mut app, _) = file_of(b, &rt, dir.path(), text);
            app.settings()
                .set_override(b, "format.on-save", json!(true), None, "test")
                .unwrap();
            app.poll_settings().expect("the change");
            stub.hold("lsp/format");
            at_the_word(&mut app, b);
            for (chord, saves) in [("shift+alt+f", false), ("ctrl+s", true)] {
                key(&mut app, b, lykill::parse_chord(chord).unwrap()[0]);
                if saves {
                    app.settle_saves();
                    common::turn(&mut app, b, 1);
                }
                let asked = rt.drive(requested(&mut stub, "lsp/format"));
                let p = &asked["params"];
                assert_eq!(
                    (&p["tab_size"], &p["spaces"]),
                    (&json!(size), &json!(spaces)),
                    "{chord} of {text:?}"
                );
                stub.push(&json!({"id": asked["id"], "result":
                    {"server": "s", "view": 1, "edits": []}}));
                until_app(b, &rt, &mut app, |app| {
                    !app.said_words(1).is_empty() || saves
                });
            }
            drop((stub, app, rt));
        }
    })
    .unwrap();
}

/// An empty file takes its indent from `.editorconfig`, for Tab, a new line and Format; a file with an indent of its own
/// keeps it.
#[test]
fn editorconfig_gives_an_empty_file_its_indent() {
    saman::entry(|b| {
        for (style, text, wrote, size, spaces) in [
            ("indent_style = tab", "", "\ta\n\t\tb", 4, false),
            (
                "indent_style = space\nindent_size = 2",
                "",
                "  a\n    b",
                2,
                true,
            ),
            (
                "indent_style = tab",
                "x\n   y\n",
                "   ax\n      b\n   y\n",
                3,
                true,
            ),
        ] {
            let rt = pool();
            let dir = tempfile::tempdir().unwrap();
            let config = format!("root = true\n[*]\n{style}\n");
            eitri::fs::write(b, dir.path().join(".editorconfig"), config).unwrap();
            let (mut stub, mut app, file) = file_of(b, &rt, dir.path(), text);
            stub.hold("lsp/format");
            at_the_word(&mut app, b);
            press(&mut app, b, Named::Home);
            press(&mut app, b, Named::Tab);
            key(&mut app, b, KeyEvent::ch('a'));
            if !text.is_empty() {
                press(&mut app, b, Named::End);
            }
            press(&mut app, b, Named::Enter);
            press(&mut app, b, Named::Tab);
            key(&mut app, b, KeyEvent::ch('b'));
            key(&mut app, b, KeyEvent::ctrl('s'));
            // until the app took the save's end: the tab is marked not saved until then, and Format says to save first
            until_app(b, &rt, &mut app, |app| app.saves_pending() == 0);
            assert_eq!(
                eitri::fs::read_to_string(b, &file).unwrap(),
                wrote,
                "{style}"
            );
            key(&mut app, b, lykill::parse_chord("shift+alt+f").unwrap()[0]);
            let asked = rt.drive(requested(&mut stub, "lsp/format"));
            let p = &asked["params"];
            assert_eq!(
                (&p["tab_size"], &p["spaces"]),
                (&json!(size), &json!(spaces)),
                "{style}"
            );
            drop((stub, app, rt));
        }
    })
    .unwrap();
}

/// Enter on a refused fix says why; beside one that can be applied, the mark starts on that one.
#[test]
fn enter_on_a_refused_fix_says_why() {
    saman::entry(|b| {
        let rt = pool();
        let dir = tempfile::tempdir().unwrap();
        let (mut stub, mut app, file) = file_of(b, &rt, dir.path(), TEXT);
        stub.hold("lsp/actions");
        at_the_word(&mut app, b);
        let why = "it changes a file outside the project";
        let refused = json!({"title": "no", "edits": [], "refused": why});
        let good = json!({"title": "yes", "edits": [edit(&file, 0)]});
        for actions in [vec![refused.clone()], vec![refused, good]] {
            let both = actions.len() > 1;
            key(&mut app, b, lykill::parse_chord("ctrl+.").unwrap()[0]);
            let asked = rt.drive(requested(&mut stub, "lsp/actions"));
            stub.push(&json!({"id": asked["id"], "result":
                {"server": "s", "view": 1, "actions": actions}}));
            until_app(b, &rt, &mut app, |app| !app.code_rows(1).is_empty());
            press(&mut app, b, Named::Enter);
            if both {
                assert_eq!(app.window_rows(1)[0], "new one", "the fix that applies");
            } else {
                assert_eq!(app.said_words(1), why);
                assert_eq!(app.window_rows(1)[0], "old one");
            }
        }
        drop((stub, app, rt));
    })
    .unwrap();
}

#[test]
fn a_rename_says_its_count_first_and_is_one_undo_step() {
    saman::entry(|b| {
        let rt = pool();
        let dir = tempfile::tempdir().unwrap();
        let (mut stub, mut app, file) = file_of(b, &rt, dir.path(), TEXT);
        rename_to_new(b, &rt, &mut stub, &mut app, &file, &eitri::text_mark(TEXT));
        assert_eq!(app.code_rows(1)[0], "2 places in 1 file");
        assert_eq!(app.window_rows(1)[0], "old one", "nothing before the yes");
        press(&mut app, b, Named::Enter);
        until_app(b, &rt, &mut app, |app| !app.said_words(1).is_empty());
        assert_eq!(app.window_rows(1)[..2], ["new one", "new two"]);
        key(&mut app, b, KeyEvent::ctrl('z'));
        assert_eq!(app.window_rows(1)[..2], ["old one", "old two"]);
        drop((stub, app, rt));
    })
    .unwrap();
}

#[test]
fn a_file_that_changed_since_the_server_read_it_takes_no_rename() {
    saman::entry(|b| {
        let rt = pool();
        let dir = tempfile::tempdir().unwrap();
        let (mut stub, mut app, file) = file_of(b, &rt, dir.path(), TEXT);
        rename_to_new(
            b,
            &rt,
            &mut stub,
            &mut app,
            &file,
            &eitri::text_mark("old\n"),
        );
        press(&mut app, b, Named::Enter);
        until_app(b, &rt, &mut app, |app| !app.said_words(1).is_empty());
        assert!(app.said_words(1).starts_with("Nothing was renamed"));
        assert_eq!(app.window_rows(1)[..2], ["old one", "old two"]);
        drop((stub, app, rt));
    })
    .unwrap();
}

#[test]
fn a_save_formats_the_file_and_a_server_that_refuses_holds_nothing_back() {
    saman::entry(|b| {
        let rt = pool();
        let dir = tempfile::tempdir().unwrap();
        let (mut stub, mut app, file) = file_of(b, &rt, dir.path(), TEXT);
        app.settings()
            .set_override(b, "format.on-save", json!(true), None, "test")
            .unwrap();
        app.poll_settings().expect("the change");
        stub.hold("lsp/format");
        at_the_word(&mut app, b);
        key(&mut app, b, KeyEvent::ctrl('s'));
        // the server is asked in the turn after the save is on disk
        app.settle_saves();
        common::turn(&mut app, b, 1);
        let asked = rt.drive(requested(&mut stub, "lsp/format"));
        stub.push(&json!({"id": asked["id"], "result":
            {"server": "s", "view": 1, "edits": [edit(&file, 0)]}}));
        until_app(b, &rt, &mut app, |app| app.window_rows(1)[0] == "new one");
        app.settle_saves();
        assert_eq!(
            eitri::fs::read_to_string(b, &file).unwrap(),
            "new one\nold two\n"
        );
        key(&mut app, b, KeyEvent::ctrl('s'));
        app.settle_saves();
        common::turn(&mut app, b, 1);
        let asked = rt.drive(requested(&mut stub, "lsp/format"));
        stub.push(&json!({"id": asked["id"], "error":
            {"code": "unavailable", "message": "the server is starting"}}));
        until_app(b, &rt, &mut app, |app| !app.said_words(1).is_empty());
        assert!(app.said_words(1).starts_with("Saved without format"));
        drop((stub, app, rt));
    })
    .unwrap();
}
