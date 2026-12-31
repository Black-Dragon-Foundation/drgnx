//! Run and Debug at a stop (docs/guide/debugging.md): every button of the toolbar is inside the panel, also in the
//! narrowest one. test-pattern: real socket (the stub hub of `erindi::stub`).

use drgnx::frame::App;
use serde_json::{Value, json};

use crate::common;
use crate::explorer::{Wire, app_at, pool, until};
use crate::pane::until_app;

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
