//! The list of completions through the app (docs/guide/completion.md).
//! test-pattern: real socket (the stub hub of `erindi::stub`); the file is a real one in a temp folder, and what the
//! user sees is read from the app.

use drgnx::frame::App;
use lykill::{KeyCode, KeyEvent, Named};
use serde_json::json;
use skel::event::{NHSHELL_BUTTON_PRESSED, PointerEv, ShellEvent};

use crate::common;
use crate::explorer::pool;
use crate::pane::{read_done, started, until_app};
use crate::thumb::{button, motion, pointer, press_at, views};

/// An editor on a Rust file that holds TEXT: in plain text the list opens only with its key.
fn code_file(
    b: &saman::Blocking,
    rt: &saman::Executor,
    dir: &std::path::Path,
    text: &str,
) -> (crate::explorer::Wire, App, std::path::PathBuf) {
    let (stub, mut app, file) = started(b, rt, dir, ("main.rs", text.as_bytes(), false));
    answered_by_the_test(&stub);
    read_done(b, rt, &mut app, &file);
    common::jumping_wheel(&app, b);
    (stub, app, file)
}

/// The stub answers every method by itself, with no server's shape: these wait for the test's answer.
fn answered_by_the_test(stub: &crate::explorer::Wire) {
    for method in ["lsp/completion", "lsp/signature", "complete/text"] {
        stub.hold(method);
    }
}

/// Runs TEST on an editor whose file has the two lines of TEXT, with the cursor in an empty third line.
fn on_a_file(test: impl Fn(&saman::Blocking, &mut App)) {
    saman::entry(|b| {
        let rt = pool();
        let dir = tempfile::tempdir().unwrap();
        let text = "next_wait newest\nNextWave\n";
        let (stub, mut app, file) = code_file(b, &rt, dir.path(), text);
        let view = views(&mut app)[0];
        // under the last line
        let at = (view.x.0 + 200.0, view.y.0 + 300.0);
        motion(&mut app, 1, at);
        press_at(&mut app, 1, at);
        button(&mut app, 1, at, false);
        common::draw(&mut app, b, 1);
        test(b, &mut app);
        drop((stub, app, rt, file));
    })
    .unwrap();
}

fn typed(app: &mut App, b: &saman::Blocking, text: &str) {
    for c in text.chars() {
        common::key(app, b, 1, KeyEvent::ch(c));
        common::draw(app, b, 1);
    }
}

fn press(app: &mut App, b: &saman::Blocking, key: Named) {
    common::key(app, b, 1, KeyEvent::plain(KeyCode::Named(key)));
    common::draw(app, b, 1);
}

fn right_click(app: &mut App, b: &saman::Blocking, at: (f32, f32)) {
    motion(app, 1, at);
    // the secondary button
    for state in [NHSHELL_BUTTON_PRESSED, 0] {
        let ev = PointerEv {
            x: f64::from(at.0),
            y: f64::from(at.1),
            button: 0x111,
            state,
        };
        pointer(app, 1, ShellEvent::Button(ev));
        common::turn(app, b, 1);
    }
}

#[test]
fn a_right_click_closes_the_list() {
    on_a_file(|b, app| {
        typed(app, b, "ne");
        assert!(!words(app).is_empty());
        right_click(app, b, (10.0, 10.0));
        assert!(words(app).is_empty());
    });
}

#[test]
fn a_list_that_was_asked_for_takes_tab_also_on_a_complete_word() {
    on_a_file(|b, app| {
        typed(app, b, "newest");
        assert!(words(app).is_empty());
        common::key(app, b, 1, KeyEvent::ctrl(' '));
        common::draw(app, b, 1);
        assert_eq!(app.completion_rows(1), [("newest".to_owned(), true)]);
    });
}

#[test]
fn a_tab_that_was_pressed_before_the_list_showed_indents() {
    on_a_file(|b, app| {
        typed(app, b, "n");
        app.queue_key(1, KeyEvent::ch('e'));
        app.queue_key(1, KeyEvent::plain(KeyCode::Named(Named::Tab)));
        common::turn(app, b, 1);
        assert!(words(app).is_empty());
        assert!(last_row(app).starts_with("ne"));
        assert!(!last_row(app).contains("next_wait"));
    });
}

#[test]
fn the_rows_of_the_server_stand_before_the_words_and_bring_their_import() {
    saman::entry(|b| {
        let rt = pool();
        let dir = tempfile::tempdir().unwrap();
        let (mut stub, mut app, file) = code_file(b, &rt, dir.path(), "next_wait\n\n");
        let view = views(&mut app)[0];
        let at = (view.x.0 + 200.0, view.y.0 + 300.0);
        motion(&mut app, 1, at);
        press_at(&mut app, 1, at);
        button(&mut app, 1, at, false);
        common::draw(&mut app, b, 1);
        typed(&mut app, b, "ne");
        let asked = rt.drive(crate::code::requested(&mut stub, "lsp/completion"));
        let place = |line, column| json!({"path": file, "line": line, "column": column,
            "end_line": line, "end_column": column});
        let item = json!({"label": "nearest", "detail": null, "insert": "nearest", "kind": "function",
            "edits": [{"text": "use near;\n", "path": file, "line": 0, "column": 0,
                "end_line": 0, "end_column": 0}],
            "resolve": {}});
        assert_eq!(asked["params"]["column"], place(2, 2)["column"]);
        stub.push(&json!({"id": asked["id"], "result":
            {"server": "s", "view": 1, "items": [item]}}));
        until_app(b, &rt, &mut app, |app| words(app).len() > 1);
        // the marked word stays where it is until the next key
        assert_eq!(words(&app), ["next_wait", "nearest"]);
        press(&mut app, b, Named::Down);
        press(&mut app, b, Named::Tab);
        assert_eq!(app.window_rows(1)[0], "use near;");
        assert_eq!(last_row(&mut app), "nearest");
        drop((stub, app, rt, file));
    })
    .unwrap();
}

/// Runs TEST on an editor with an empty line in a Rust file, the cursor in it.
fn on_a_rust_file(
    test: impl Fn(&saman::Blocking, &saman::Executor, &mut erindi::stub::Stub, &mut App),
) {
    saman::entry(|b| {
        let rt = pool();
        let dir = tempfile::tempdir().unwrap();
        let (mut stub, mut app, file) = started(b, &rt, dir.path(), ("main.rs", b"", false));
        answered_by_the_test(&stub);
        read_done(b, &rt, &mut app, &file);
        let view = views(&mut app)[0];
        let at = (view.x.0 + 200.0, view.y.0 + 300.0);
        motion(&mut app, 1, at);
        press_at(&mut app, 1, at);
        button(&mut app, 1, at, false);
        common::draw(&mut app, b, 1);
        test(b, &rt, &mut stub, &mut app);
        drop((stub, app, file));
    })
    .unwrap();
}

#[test]
fn a_call_shows_its_signature_and_escape_takes_it() {
    on_a_rust_file(|b, rt, stub, app| {
        typed(app, b, "f(");
        let asked = rt.drive(crate::code::requested(stub, "lsp/signature"));
        stub.push(
            &json!({"id": asked["id"], "result": {"server": "s", "view": 1,
            "signatures": ["fn f(a: u8, b: u8)"], "signature": 0, "argument": "a: u8"}}),
        );
        until_app(b, rt, app, |app| app.signature_words(1).is_some());
        let shown = ("fn f(a: u8, b: u8)".to_owned(), "a: u8".to_owned());
        assert_eq!(app.signature_words(1), Some(shown));
        press(app, b, Named::Escape);
        assert_eq!(app.signature_words(1), None);
    });
}

#[test]
fn tab_goes_through_the_places_of_a_snippet() {
    on_a_rust_file(|b, rt, stub, app| {
        typed(app, b, "fi");
        let asked = rt.drive(crate::code::requested(stub, "lsp/completion"));
        let item = json!({"label": "fill", "detail": null, "insert": "fill(x, y)", "kind": "function",
            "resolve": {}, "places": [{"stop": 1, "at": 5, "len": 1}, {"stop": 2, "at": 8, "len": 1},
                {"stop": 0, "at": 10, "len": 0}]});
        stub.push(&json!({"id": asked["id"], "result":
            {"server": "s", "view": 1, "items": [item]}}));
        until_app(b, rt, app, |app| words(app) == ["fill"]);
        // the list came after the key: it has no mark until an arrow chooses its row
        press(app, b, Named::Down);
        press(app, b, Named::Tab);
        assert_eq!(app.window_rows(1)[0], "fill(x, y)");
        typed(app, b, "a");
        press(app, b, Named::Tab);
        typed(app, b, "b");
        press(app, b, Named::Tab);
        typed(app, b, ";");
        assert_eq!(app.window_rows(1)[0], "fill(a, b);");
    });
}

/// Turns the AI text on and answers the next question with TEXT.
fn offered(
    (b, rt): (&saman::Blocking, &saman::Executor),
    stub: &mut erindi::stub::Stub,
    app: &mut App,
    text: &str,
) -> serde_json::Value {
    let request = rt.drive(crate::code::requested(stub, "complete/text"));
    let seq = &request["params"]["seq"];
    stub.push(&json!({"id": request["id"], "result": {"seq": seq, "text": text}}));
    until_app(b, rt, app, |app| app.offer_words(1).is_some());
    request
}

fn ai_on(app: &mut App, b: &saman::Blocking) {
    app.settings()
        .set_override(b, "completion.ai", json!(true), None, "test")
        .unwrap();
    app.poll_settings().expect("the change");
}

fn alt_l(app: &mut App, b: &saman::Blocking) {
    let key = KeyEvent {
        alt: true,
        ..KeyEvent::ch('l')
    };
    common::key(app, b, 1, key);
    common::draw(app, b, 1);
}

#[test]
fn ai_text_is_asked_only_when_on_and_one_key_takes_it() {
    on_a_rust_file(|b, rt, stub, app| {
        typed(app, b, "=");
        ai_on(app, b);
        typed(app, b, " ");
        let request = offered((b, rt), stub, app, "total + 1;");
        assert_eq!(
            request["params"]["column"], 2,
            "nothing was asked while off"
        );
        assert_eq!(app.window_rows(1)[0], "= total + 1;", "it shows");
        // a letter of it asks nothing and keeps the rest
        typed(app, b, "t");
        assert_eq!(app.offer_words(1).as_deref(), Some("otal + 1;"));
        alt_l(app, b);
        assert_eq!(app.offer_words(1), None);
        assert_eq!(app.window_rows(1)[0], "= total + 1;");
        common::key(app, b, 1, KeyEvent::ctrl('z'));
        common::draw(app, b, 1);
        assert_eq!(app.window_rows(1)[0], "= t", "one step of undo");
    });
}

#[test]
fn tab_takes_ai_text_after_text_and_indents_on_a_line_of_blanks() {
    on_a_rust_file(|b, rt, stub, app| {
        ai_on(app, b);
        // one space: each typed character asks, and the answer is for the last question
        typed(app, b, " ");
        offered((b, rt), stub, app, "done();");
        press(app, b, Named::Tab);
        assert_eq!(app.offer_words(1), None);
        assert!(!app.window_rows(1)[0].contains("done"), "Tab indented");
        typed(app, b, "=");
        offered((b, rt), stub, app, "done();");
        press(app, b, Named::Tab);
        assert!(app.window_rows(1)[0].ends_with("=done();"));
    });
}

fn words(app: &App) -> Vec<String> {
    app.completion_rows(1).into_iter().map(|r| r.0).collect()
}

fn last_row(app: &mut App) -> String {
    app.window_rows(1).last().cloned().unwrap_or_default()
}

#[test]
fn two_letters_open_the_list_and_tab_takes_the_marked_row() {
    on_a_file(|b, app| {
        typed(app, b, "n");
        assert!(words(app).is_empty());
        typed(app, b, "e");
        // the same case and the same line: by the alphabet
        assert_eq!(app.completion_rows(1)[0], ("newest".to_owned(), true));
        typed(app, b, "we");
        assert_eq!(words(app), ["newest"]);
        press(app, b, Named::Tab);
        assert!(words(app).is_empty());
        assert_eq!(last_row(app), "newest");
    });
}

#[test]
fn enter_is_a_new_line_until_the_mark_was_moved() {
    on_a_file(|b, app| {
        typed(app, b, "ne");
        press(app, b, Named::Enter);
        assert!(words(app).is_empty());
        typed(app, b, "ne");
        press(app, b, Named::Down);
        let marked = app.completion_rows(1);
        let marked = marked.iter().find(|r| r.1).expect("a mark").0.clone();
        press(app, b, Named::Enter);
        assert_eq!(last_row(app), marked);
    });
}

#[test]
fn escape_closes_the_list_and_the_text_stays() {
    on_a_file(|b, app| {
        typed(app, b, "nw");
        assert_eq!(words(app), ["NextWave", "next_wait"]);
        press(app, b, Named::Escape);
        assert!(words(app).is_empty());
        assert_eq!(last_row(app), "nw");
    });
}
