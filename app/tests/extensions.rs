//! The Extensions page against the hub (docs/develop/packs.md, "Announced extensions"). test-pattern: real socket
//! (the stub hub of `erindi::stub`); what the hub answers is made by the test.

use drgnx::frame::App;
use serde_json::{Value, json};

use crate::common;
use crate::explorer::{Wire, pool, until};
use crate::pane::{started, until_app};

const ADDRESS: &str = "https://example.org/someone/gleam";

fn command(app: &mut App, b: &saman::Blocking, id: &str) {
    app.run_id(b, 1, id, Value::Null);
    common::draw(app, b, 1);
}

/// The methods that the editor called since the last look.
fn called(stub: &mut Wire) -> Vec<String> {
    std::iter::from_fn(|| stub.try_next())
        .filter_map(|r| r["method"].as_str().map(str::to_owned))
        .collect()
}

/// A click on the first button WORDS of the window as it is drawn now.
fn press(app: &mut App, b: &saman::Blocking, words: &str) {
    common::draw(app, b, 1);
    let at = app
        .window_boxes(1)
        .into_iter()
        .find(|x| x.kind == "button" && x.text == words)
        .unwrap_or_else(|| panic!("no button {words}"))
        .rect;
    common::click(app, b, 1, (at.x.0 + at.w.0 / 2.0, at.y.0 + at.h.0 / 2.0));
}

/// Catches: a page that only says to get the list again, with no button that does it.
#[test]
fn get_the_list_is_a_button_under_the_message_and_says_that_it_runs() {
    saman::entry(|b| {
        let rt = pool();
        let dir = tempfile::tempdir().unwrap();
        let (mut stub, mut app, _) = started(b, &rt, dir.path(), ("a.txt", b"text\n", false));
        stub.answer(
            "extensions/shelf",
            json!({"list": null, "rows": [], "other": [], "gone": true}),
        );
        stub.hold("extensions/refresh");
        command(&mut app, b, "extensions.open");
        until_app(b, &rt, &mut app, |app| {
            app.window_text(1).contains("No list here")
        });
        press(&mut app, b, "Get the list");
        rt.drive(until(&mut stub, "extensions/refresh"));
        common::draw(&mut app, b, 1);
        assert!(
            app.window_text(1).contains("Getting\u{2026}"),
            "{}",
            app.window_text(1)
        );
        drop((app, stub));
    })
    .unwrap();
}

/// Catches: a Keep that removes the extension all the same.
#[test]
fn keep_sends_no_removal_to_the_hub() {
    saman::entry(|b| {
        let rt = pool();
        let dir = tempfile::tempdir().unwrap();
        let (mut stub, mut app, _) = started(b, &rt, dir.path(), ("a.txt", b"text\n", false));
        let row = json!({"id": "echo", "name": "Echo Agent", "ours": false, "state": "installed",
            "version": "1.0", "size": 20000, "needs_compiler": false, "kinds": ["agent"]});
        let list = json!({"number": 4, "date": "2026-12-31", "from_release": false});
        stub.answer("extensions/shelf", json!({"list": list, "rows": [row]}));
        let card = json!({"id": "echo", "name": "Echo Agent", "summary": "A made agent.", "version": "1.0",
            "license": "MIT", "address": ADDRESS, "commit": "c1", "hash": "h1", "size": 10, "ours": false});
        stub.answer("extensions/page", json!({"card": card, "versions": [], "keeps": true}));
        command(&mut app, b, "extensions.open");
        until_app(b, &rt, &mut app, |app| {
            app.window_text(1).contains("Echo Agent")
        });
        let row = app
            .window_boxes(1)
            .into_iter()
            .find(|x| x.text == "Echo Agent")
            .expect("the row")
            .rect;
        common::click(&mut app, b, 1, (row.x.0 + row.w.0 / 2.0, row.y.0 + row.h.0 / 2.0));
        until_app(b, &rt, &mut app, |app| {
            app.window_boxes(1).iter().any(|x| x.text == "Remove")
        });
        press(&mut app, b, "Remove");
        until_app(b, &rt, &mut app, |app| {
            app.window_boxes(1).iter().any(|x| x.text == "Keep")
        });
        let asked = called(&mut stub);
        assert!(!asked.iter().any(|m| m == "extensions/remove"), "{asked:?}");

        press(&mut app, b, "Keep");
        // a call after it on the same line: a removal of Keep would be there before it
        command(&mut app, b, "extensions.refresh");
        let mut asked = Vec::new();
        while asked.last().is_none_or(|m| m != "extensions/refresh") {
            let call = rt.drive(stub.next()).expect("a call");
            asked.extend(call["method"].as_str().map(str::to_owned));
        }
        assert!(!asked.iter().any(|m| m == "extensions/remove"), "{asked:?}");
        drop((app, stub));
    })
    .unwrap();
}

/// Catches: an announced extension that is fetched before the press, installed by its id, or added before the yes to
/// its card.
#[test]
fn add_of_an_announced_one_reads_its_card_and_adds_only_after_the_yes() {
    saman::entry(|b| {
        let rt = pool();
        let dir = tempfile::tempdir().unwrap();
        let (mut stub, mut app, _) = started(b, &rt, dir.path(), ("a.txt", b"text\n", false));
        let other = json!({"id": "gleam", "name": "Gleam", "summary": "Words.", "address": ADDRESS});
        let list = json!({"number": 4, "date": "2026-12-31", "from_release": false});
        stub.answer(
            "extensions/shelf",
            json!({"list": list, "rows": [], "other": [other]}),
        );
        stub.answer(
            "extensions/inspect",
            json!({"id": "gleam", "name": "Gleam", "summary": "Words.", "version": "1", "license": "MIT",
                "address": ADDRESS, "commit": "c1", "hash": "h1", "size": 10, "ours": false}),
        );
        command(&mut app, b, "extensions.open");
        command(&mut app, b, "extensions.available");
        until_app(b, &rt, &mut app, |app| {
            app.window_text(1).contains("Not checked by drgnx")
        });
        let asked = called(&mut stub);
        assert!(!asked.iter().any(|m| m == "extensions/inspect"), "{asked:?}");

        press(&mut app, b, "Add\u{2026}");
        let call = rt.drive(until(&mut stub, "extensions/inspect"));
        assert_eq!(call["params"], json!({"address": ADDRESS}));
        until_app(b, &rt, &mut app, |app| {
            app.window_text(1).contains("We did not check this.")
        });
        let asked = called(&mut stub);
        let installs = |m: &String| m == "extensions/add" || m == "extensions/install";
        assert!(!asked.iter().any(installs), "{asked:?}");

        press(&mut app, b, "Add");
        let call = rt.drive(until(&mut stub, "extensions/add"));
        assert_eq!(
            call["params"],
            json!({"address": ADDRESS, "commit": "c1", "hash": "h1", "endings": []})
        );
        drop((app, stub));
    })
    .unwrap();
}
