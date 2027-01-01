//! Run and Debug at a stop (docs/guide/debugging.md): every button of the toolbar is inside the panel, also in the
//! narrowest one. test-pattern: real socket (the stub hub of `erindi::stub`).

use drgnx::frame::App;
use serde_json::{Value, json};

use crate::common;
use crate::explorer::{Wire, app_at, opened, pool, tree, until};
use crate::pane::{read_done, until_app};

const SAID: &str = "log: a message that is far too long for the row of a breakpoint";

fn width_of(app: &mut App, text: &str) -> f32 {
    let boxes = app.window_boxes(1);
    boxes.iter().find(|x| x.text == text).expect(text).rect.w.0
}

/// The head of the view (its left and right edges) and the buttons of the toolbar under it. The box of an icon button
/// holds its label.
fn toolbar(app: &mut App) -> ((f32, f32), Vec<(f32, f32)>) {
    let boxes = app.window_boxes(1);
    let by = |id| boxes.iter().find(|x| Some(x.id) == id).expect("a block");
    let named = |text: &str| boxes.iter().find(|x| x.text == text).expect(text);
    let head = by(by(named("Run and Debug").parent).parent);
    let bar = by(named("Step over").parent);
    let buttons = boxes
        .iter()
        .filter(|x| x.parent == Some(bar.id) && x.kind == "button")
        .map(|x| (x.rect.x.0, x.rect.x.0 + x.rect.w.0))
        .collect();
    ((head.rect.x.0, head.rect.x.0 + head.rect.w.0), buttons)
}

fn all_inside(app: &mut App) -> (f32, f32) {
    let ((left, right), buttons) = toolbar(app);
    assert_eq!(buttons.len(), 6, "{buttons:?}");
    for (from, to) in &buttons {
        assert!(
            *from >= left && *to <= right + 0.01 && to > from,
            "a button is outside the panel ({left}..{right}): {buttons:?}"
        );
    }
    (left, right)
}

// Proves: a control that the hub refuses is said in the view of the project that asked.
#[test]
fn a_refused_step_is_said_in_the_view() {
    saman::entry(|b| {
        let rt = pool();
        let dir = tempfile::tempdir().unwrap();
        let mut stub = Wire::start(&rt);
        stub.hold("explorer/list");
        stub.hold("debug/control");
        stub.answer("debug/configs", json!({ "configs": [] }));
        stub.answer("debug/runs/list", json!({ "runs": [] }));
        stub.answer(
            "debug/state",
            json!({
                "sessions": [{
                    "id": "s1", "name": "Solve", "state": "stopped", "adapter": "lldb",
                    "stop": {
                        "epoch": 1, "thread": 1, "reason": "breakpoint", "frame": 1,
                        "threads": [{ "id": 1, "name": "main" }], "frames": [], "scopes": [],
                    },
                }],
                "watches": [], "functions": [], "filters": [], "breakpoints": [],
            }),
        );
        let root = dir.path().join("proj");
        eitri::fs::create_dir_all(b, &root).unwrap();
        let root = eitri::fs::canonicalize(b, root).unwrap();
        let mut app = app_at(b, &rt, dir.path(), stub.socket());
        common::configure(&mut app, 1, (1440, 900));
        app.open_now(b, &root).unwrap();
        app.run_id(b, 1, "debug.focus", Value::Null);
        common::turn(&mut app, b, 1);
        common::draw(&mut app, b, 1);
        until_app(b, &rt, &mut app, |app| {
            app.window_boxes(1).iter().any(|x| x.text == "Step over")
        });
        app.run_id(b, 1, "debug.step-over", Value::Null);
        common::turn(&mut app, b, 1);
        let sent = rt.drive(until(&mut stub, "debug/control"));
        stub.push(&json!({"id": sent["id"], "error": {
            "code": "refused", "message": "the adapter did not take the step"}}));
        until_app(b, &rt, &mut app, |app| {
            app.window_text(1).contains("did not take the step")
        });
        drop((stub, app, rt));
    })
    .unwrap();
}

// Proves: the console comes by itself at the first output and leaves the keys in the text, and a user who closed it
// is not shown it again by that session.
#[test]
fn the_console_comes_once_for_a_session_and_takes_no_keys() {
    saman::entry(|b| {
        let rt = pool();
        let dir = tempfile::tempdir().unwrap();
        let (stub, mut app, root) = opened(b, &rt, dir.path(), tree(&[], &["a.rs"]));
        stub.answer("debug/configs", json!({ "configs": [] }));
        stub.answer("debug/runs/list", json!({ "runs": [] }));
        stub.answer(
            "debug/state",
            json!({
                "sessions": [{ "id": "s1", "name": "Solve", "state": "running", "adapter": "lldb" }],
                "watches": [], "functions": [], "filters": [], "breakpoints": [],
            }),
        );
        app.run_id(b, 1, "debug.focus", Value::Null);
        common::turn(&mut app, b, 1);
        common::draw(&mut app, b, 1);
        until_app(b, &rt, &mut app, |app| {
            app.window_text(1).contains("Solve")
        });
        let file = root.join("a.rs");
        eitri::fs::write(b, &file, "one\ntwo\n").unwrap();
        app.pin_file_tab(1, &file).unwrap();
        read_done(b, &rt, &mut app, &file);
        common::turn(&mut app, b, 1);
        common::draw(&mut app, b, 1);
        // the user writes in the text
        common::click(&mut app, b, 1, (700.0, 300.0));
        common::draw(&mut app, b, 1);
        let had = app.keys_in(1);
        assert_eq!(had, Some((file.clone(), true)));
        let output = |text: &str| {
            json!({"event": "debug-output",
                "data": {"session": "s1", "lines": [{"text": text, "category": "stdout"}]}})
        };
        stub.push(&output("first words"));
        until_app(b, &rt, &mut app, |app| {
            app.window_text(1).contains("first words")
        });
        assert_eq!(app.keys_in(1), had, "the console took the keys");
        stub.push(&output("second words"));
        until_app(b, &rt, &mut app, |app| {
            app.window_text(1).contains("second words")
        });
        let boxes = app.window_boxes(1);
        let tabs: Vec<_> = boxes.iter().filter(|x| x.text == "Debug Console").collect();
        assert_eq!(tabs.len(), 1, "{tabs:?}");
        let tab = tabs[0].rect;
        let close = boxes
            .iter()
            .filter(|x| x.text == "Close" && x.rect.x.0 >= tab.x.0)
            .filter(|x| (x.rect.y.0 - tab.y.0).abs() < 20.0)
            .min_by(|a, b| a.rect.x.0.total_cmp(&b.rect.x.0))
            .expect("the close button of the console's tab")
            .rect;
        let at = (close.x.0 + close.w.0 / 2.0, close.y.0 + close.h.0 / 2.0);
        common::click(&mut app, b, 1, at);
        common::draw(&mut app, b, 1);
        assert!(!app.window_text(1).contains("Debug Console"));
        stub.push(&output("third words"));
        stub.push(&json!({"event": "debug-notice", "data": {"message": "after the third"}}));
        until_app(b, &rt, &mut app, |app| {
            app.window_text(1).contains("after the third")
        });
        assert!(!app.window_text(1).contains("Debug Console"));
        drop((stub, app, rt));
    })
    .unwrap();
}

// Proves: the keys alone open an exception's whole message, mark a scope and a variable, which then show their
// buttons, and open the menu of the variable.
#[test]
fn the_keys_alone_read_the_exception_and_reach_a_variable() {
    saman::entry(|b| {
        let rt = pool();
        let dir = tempfile::tempdir().unwrap();
        let (stub, mut app, _root) = opened(b, &rt, dir.path(), tree(&[], &["a.rs"]));
        stub.answer("debug/configs", json!({ "configs": [] }));
        stub.answer("debug/runs/list", json!({ "runs": [] }));
        let message = format!("{}and then the last words", "a long story ".repeat(12));
        stub.answer(
            "debug/state",
            json!({
                "sessions": [{
                    "id": "s1", "name": "Solve", "state": "stopped", "adapter": "debugpy",
                    "stop": {
                        "epoch": 1, "thread": 1, "reason": "exception", "frame": 1,
                        "threads": [{ "id": 1, "name": "main" }], "frames": [],
                        "exception": { "type": "ValueError", "message": message },
                        "scopes": [{
                            "name": "Locals", "reference": 5, "expensive": false,
                            "variables": [{ "name": "mass", "value": "12" }],
                        }],
                    },
                }],
                "watches": [], "functions": [], "filters": [], "breakpoints": [],
            }),
        );
        app.run_id(b, 1, "debug.focus", Value::Null);
        common::turn(&mut app, b, 1);
        common::draw(&mut app, b, 1);
        until_app(b, &rt, &mut app, |app| {
            app.window_text(1).contains("ValueError")
        });
        let press = |app: &mut App, chord: &str| {
            let ev = lykill::parse_chord(chord).expect("a chord")[0];
            common::key(app, b, 1, ev);
            common::turn(app, b, 1);
            common::draw(app, b, 1);
        };
        let shows = |app: &mut App, what: &str| app.window_boxes(1).iter().any(|x| x.text == what);
        assert!(!app.window_text(1).contains("last words"));
        // a button is an icon: "eye" breaks on a change, "workflow" draws the objects
        assert!(!shows(&mut app, "eye"));
        // the head "Start another", then the exception
        press(&mut app, "home");
        press(&mut app, "down");
        press(&mut app, "enter");
        assert!(
            app.window_text(1).contains("last words"),
            "{}",
            app.window_text(1)
        );
        press(&mut app, "enter");
        assert!(!app.window_text(1).contains("last words"));
        press(&mut app, "down");
        press(&mut app, "down");
        assert!(shows(&mut app, "workflow"), "{}", app.window_text(1));
        assert!(!shows(&mut app, "eye"));
        press(&mut app, "down");
        assert!(shows(&mut app, "eye"), "{}", app.window_text(1));
        assert!(!shows(&mut app, "workflow"));
        press(&mut app, "shift+f10");
        let words: Vec<String> = app.menu_rows(1).into_iter().map(|r| r.0).collect();
        assert!(words.iter().any(|w| w == "Copy expression"), "{words:?}");
        drop((stub, app, rt));
    })
    .unwrap();
}

/// The text of each event of the log, as it is written.
struct Catch(std::sync::Arc<std::sync::Mutex<String>>);

impl tracing::field::Visit for &Catch {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        use std::fmt::Write as _;
        let mut log = saman::lock(&self.0);
        writeln!(log, "{field}={value:?}").unwrap();
    }
}

impl tracing::Subscriber for Catch {
    fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
        true
    }
    fn new_span(&self, span: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        span.record(&mut &*self);
        tracing::span::Id::from_u64(1)
    }
    fn record(&self, _: &tracing::span::Id, values: &tracing::span::Record<'_>) {
        values.record(&mut &*self);
    }
    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
    fn event(&self, event: &tracing::Event<'_>) {
        event.record(&mut &*self);
    }
    fn enter(&self, _: &tracing::span::Id) {}
    fn exit(&self, _: &tracing::span::Id) {}
}

/// The files under DIR whose bytes hold WORDS.
fn files_with(b: &saman::Blocking, dir: &std::path::Path, words: &str) -> Vec<std::path::PathBuf> {
    let mut found = Vec::new();
    for entry in eitri::fs::read_dir(b, dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if entry.file_type().is_ok_and(|t| t.is_dir()) {
            found.extend(files_with(b, &path, words));
        } else if let Ok(bytes) = eitri::fs::read(b, &path)
            && bytes.windows(words.len()).any(|w| w == words.as_bytes())
        {
            found.push(path);
        }
    }
    found
}

// Proves: what is typed for a password leaves its field when the view closes, when a session ends and when the project
// closes; it is in no file that the editor keeps (drafts and restore) and in no line of its log.
#[test]
fn a_typed_password_leaves_the_field_and_is_written_nowhere() {
    const TYPED: &str = "swordfish-9931";
    let log = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
    let _log = tracing::subscriber::set_default(Catch(log.clone()));
    saman::entry(|b| {
        let rt = pool();
        let dir = tempfile::tempdir().unwrap();
        let (stub, mut app, root) = opened(b, &rt, dir.path(), tree(&[], &["a.rs"]));
        app.keep_unsaved(b).unwrap();
        stub.answer(
            "debug/configs",
            json!({ "configs": [{ "id": "launch:0", "name": "Solve", "source": "launch", "type": "lldb",
                "request": "launch", "needs_trust": false }] }),
        );
        stub.answer("debug/runs/list", json!({ "runs": [] }));
        let state = |sessions: Value| {
            json!({ "sessions": sessions, "watches": [], "functions": [], "filters": [], "breakpoints": [] })
        };
        let running = json!([{ "id": "s1", "name": "Other", "state": "running", "adapter": "lldb" }]);
        stub.answer("debug/state", state(running));
        stub.answer(
            "debug/start",
            json!({ "needs": [{ "input": { "id": "key", "description": "The key of the server", "password": true } }] }),
        );
        app.run_id(b, 1, "debug.focus", Value::Null);
        common::turn(&mut app, b, 1);
        common::draw(&mut app, b, 1);
        until_app(b, &rt, &mut app, |app| app.window_text(1).contains("Other"));
        let type_it = |app: &mut App| {
            app.run_id(b, 1, "debug.start", Value::Null);
            until_app(b, &rt, app, |app| app.window_text(1).contains("The key of the server"));
            // the field stands under the question; an empty field's hint is no block of text
            let boxes = app.window_boxes(1);
            let asked = boxes.iter().find(|x| x.text == "The key of the server").unwrap().rect;
            let at = (asked.x.0 + 40.0, asked.y.0 + asked.h.0 + 20.0);
            common::click(app, b, 1, at);
            common::type_keys(app, b, 1, TYPED);
            common::turn(app, b, 1);
            common::draw(app, b, 1);
            assert_eq!(app.debug_typed(1).as_deref(), Some(TYPED));
            app.keep_unsaved(b).unwrap();
        };
        let emptied = |app: &mut App, when: &str| {
            common::turn(app, b, 1);
            common::draw(app, b, 1);
            assert_eq!(app.debug_typed(1).as_deref(), Some(""), "{when}");
        };
        // the view closes
        type_it(&mut app);
        app.run_id(b, 1, "scm.focus", Value::Null);
        emptied(&mut app, "another view");
        app.run_id(b, 1, "debug.focus", Value::Null);
        emptied(&mut app, "back");
        app.run_id(b, 1, "debug.ask-cancel", Value::Null);
        // a session ends
        type_it(&mut app);
        stub.answer("debug/state", state(json!([])));
        stub.push(&json!({ "event": "debug-ended", "data": { "session": "s1" } }));
        until_app(b, &rt, &mut app, |app| app.debug_typed(1).as_deref() == Some(""));
        app.run_id(b, 1, "debug.ask-cancel", Value::Null);
        // another start, of a configuration that asks nothing
        type_it(&mut app);
        stub.answer("debug/start", json!({}));
        app.run_id(b, 1, "debug.start", Value::Null);
        assert_eq!(app.debug_typed(1).as_deref(), Some(""), "another start");
        stub.answer(
            "debug/start",
            json!({ "needs": [{ "input": { "id": "key", "description": "The key of the server", "password": true } }] }),
        );
        // a confirmed password goes when another start replaces its start, before the hub answered
        type_it(&mut app);
        stub.hold("debug/start");
        app.run_id(b, 1, "debug.ask-ok", Value::Null);
        assert_eq!(app.debug_secrets_held(1), 1);
        app.run_id(b, 1, "debug.start", Value::Null);
        assert_eq!(app.debug_secrets_held(1), 0, "replaced");
        common::turn(&mut app, b, 1);
        common::draw(&mut app, b, 1);
        stub.answer(
            "debug/start",
            json!({ "needs": [{ "input": { "id": "key", "description": "The key of the server", "password": true } }] }),
        );
        // the project closes
        type_it(&mut app);
        let other = dir.path().join("other");
        eitri::fs::create_dir_all(b, &other).unwrap();
        app.open_now(b, &other).unwrap();
        common::turn(&mut app, b, 1);
        common::draw(&mut app, b, 1);
        app.open_now(b, &root).unwrap();
        app.run_id(b, 1, "debug.focus", Value::Null);
        common::turn(&mut app, b, 1);
        assert!(app.debug_typed(1).is_none_or(|t| t.is_empty()));
        app.keep_unsaved(b).unwrap();
        assert_eq!(files_with(b, dir.path(), TYPED), Vec::<std::path::PathBuf>::new());
        drop((stub, app, rt));
    })
    .unwrap();
    assert!(!saman::lock(&log).contains(TYPED));
}

// Proves: a change of a watch reaches the watch that was picked although the list's order changed since, and a write to
// memory that was typed at a stop is not sent once the program went on: the field says that the value is old.
#[test]
fn a_typed_change_goes_to_what_was_picked_or_nowhere() {
    saman::entry(|b| {
        let rt = pool();
        let dir = tempfile::tempdir().unwrap();
        let (mut stub, mut app, _root) = opened(b, &rt, dir.path(), tree(&[], &["a.rs"]));
        stub.answer("debug/configs", json!({ "configs": [] }));
        stub.answer("debug/runs/list", json!({ "runs": [] }));
        let stopped = |name: &str, watches: Value| {
            json!({
                "sessions": [{
                    "id": "s1", "name": name, "state": "stopped", "adapter": "lldb",
                    "stop": {
                        "epoch": 1, "thread": 1, "reason": "breakpoint", "frame": 1,
                        "threads": [{ "id": 1, "name": "main" }], "frames": [],
                        "scopes": [{
                            "name": "Locals", "reference": 5, "expensive": false,
                            "variables": [{ "name": "mass", "value": "12", "memory": "0x10" }],
                        }],
                    },
                }],
                "watches": watches, "functions": [], "filters": [], "breakpoints": [],
            })
        };
        stub.answer("debug/state", stopped("Solve", json!(["first", "second"])));
        app.run_id(b, 1, "debug.focus", Value::Null);
        common::turn(&mut app, b, 1);
        common::draw(&mut app, b, 1);
        until_app(b, &rt, &mut app, |app| app.window_text(1).contains("mass"));
        // down the rows until the menu's ITEM opens its field with WORDS
        let open = |app: &mut App, item: &str, words: &str| {
            let press = |app: &mut App, chord: &str| {
                let ev = lykill::parse_chord(chord).expect("a chord")[0];
                common::key(app, b, 1, ev);
                common::turn(app, b, 1);
                common::draw(app, b, 1);
            };
            app.run_id(b, 1, "debug.focus", Value::Null);
            press(app, "home");
            for _ in 0..12 {
                press(app, "shift+f10");
                let found = app.menu_boxes(1).into_iter().find(|x| x.text == item);
                if let Some(found) = found {
                    let r = found.rect;
                    common::click(app, b, 1, (r.x.0 + r.w.0 / 2.0, r.y.0 + r.h.0 / 2.0));
                    common::turn(app, b, 1);
                    common::draw(app, b, 1);
                    if app.window_text(1).contains(words) {
                        return;
                    }
                    app.run_id(b, 1, "debug.set-cancel", Value::Null);
                    app.run_id(b, 1, "debug.focus", Value::Null);
                } else {
                    press(app, "escape");
                }
                press(app, "down");
            }
            panic!("no row has {item}: {}", app.window_text(1));
        };
        open(&mut app, "Change the watch\u{2026}", "Change the watch second");
        stub.answer("debug/state", stopped("Solve again", json!(["second", "first"])));
        stub.push(&json!({ "event": "debug-ended", "data": { "session": "s2" } }));
        until_app(b, &rt, &mut app, |app| app.window_text(1).contains("Solve again"));
        common::type_keys(&mut app, b, 1, "x");
        app.run_id(b, 1, "debug.set-ok", Value::Null);
        let sent = loop {
            let sent = rt.drive(until(&mut stub, "debug/watch"));
            if sent["params"]["op"] == "edit" {
                break sent;
            }
        };
        assert_eq!(sent["params"]["index"], 0, "{sent}");

        open(
            &mut app,
            "Write to its memory\u{2026}",
            "Bytes to write where mass is",
        );
        common::type_keys(&mut app, b, 1, "0a");
        let running = json!({ "sessions": [{ "id": "s1", "name": "Gone on", "state": "running", "adapter": "lldb" }],
            "watches": [], "functions": [], "filters": [], "breakpoints": [] });
        stub.answer("debug/state", running);
        stub.push(&json!({ "event": "debug-ended", "data": { "session": "s2" } }));
        until_app(b, &rt, &mut app, |app| app.window_text(1).contains("Gone on"));
        app.run_id(b, 1, "debug.set-ok", Value::Null);
        common::turn(&mut app, b, 1);
        common::draw(&mut app, b, 1);
        assert!(
            app.window_text(1).contains("This value is old"),
            "{}",
            app.window_text(1)
        );
        assert_eq!(stub.waiting("debug/write-memory"), 0);
        drop((stub, app, rt));
    })
    .unwrap();
}

// Proves: the six buttons of a stopped program are inside the panel at its default width and at the smallest one.
#[test]
fn the_buttons_of_a_stopped_program_are_all_inside_the_panel() {
    saman::entry(|b| {
        let rt = pool();
        let dir = tempfile::tempdir().unwrap();
        let stub = Wire::start(&rt);
        stub.hold("explorer/list");
        // what else the view reads when it shows; the stub's own answer to a method is not its wire form
        stub.answer("debug/configs", json!({ "configs": [] }));
        stub.answer("debug/runs/list", json!({ "runs": [] }));
        stub.answer(
            "debug/state",
            json!({
                "sessions": [{
                    "id": "s1", "name": "Solve", "state": "stopped", "adapter": "lldb",
                    "stop": {
                        "epoch": 1, "thread": 1, "reason": "breakpoint", "frame": 1,
                        "threads": [{ "id": 1, "name": "main" }], "frames": [], "scopes": [],
                    },
                }],
                "watches": [], "functions": [], "filters": [],
                "breakpoints": [{ "path": "/proj/src/solver.rs", "points": [
                    { "id": 1, "line": 517, "enabled": true,
                      "log": "a message that is far too long for the row of a breakpoint" },
                ]}],
            }),
        );
        let root = dir.path().join("proj");
        eitri::fs::create_dir_all(b, &root).unwrap();
        let root = eitri::fs::canonicalize(b, root).unwrap();
        let mut app = app_at(b, &rt, dir.path(), stub.socket());
        common::configure(&mut app, 1, (1440, 900));
        app.open_now(b, &root).unwrap();
        app.run_id(b, 1, "debug.focus", Value::Null);
        common::turn(&mut app, b, 1);
        common::draw(&mut app, b, 1);
        until_app(b, &rt, &mut app, |app| {
            app.window_boxes(1).iter().any(|x| x.text == "Step over")
        });
        let (left, right) = all_inside(&mut app);
        let file = width_of(&mut app, "solver.rs");
        let line = width_of(&mut app, "517");
        let said = width_of(&mut app, SAID);
        // the dock's edge dragged in, to the smallest width that it has
        let card = app.cards(1)[0];
        let edge = card.x.0 + card.w.0 + 3.0;
        common::drag(&mut app, b, 1, (edge, 400.0), (200.0, 400.0));
        common::turn(&mut app, b, 1);
        common::draw(&mut app, b, 1);
        let narrow = all_inside(&mut app);
        assert!(
            narrow.1 - narrow.0 < right - left,
            "the panel is not narrower"
        );
        // the log message gives up its room, the file and the line keep theirs
        assert_eq!(width_of(&mut app, "solver.rs"), file);
        assert_eq!(width_of(&mut app, "517"), line);
        assert!(width_of(&mut app, SAID) < said);
        drop((stub, app, rt));
    })
    .unwrap();
}
