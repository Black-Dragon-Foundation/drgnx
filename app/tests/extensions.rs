//! The Extensions page against the hub (docs/develop/packs.md, "Announced extensions"). test-pattern: real socket
//! (the stub hub of `erindi::stub`); what the hub answers is made by the test.

use drgnx::frame::App;
use serde_json::{Value, json};

use crate::common;
use crate::explorer::{Wire, pool, until};
use crate::pane::{click_word, started, until_app};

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

        click_word(&mut app, b, 1, "Add\u{2026}");
        let call = rt.drive(until(&mut stub, "extensions/inspect"));
        assert_eq!(call["params"], json!({"address": ADDRESS}));
        until_app(b, &rt, &mut app, |app| {
            app.window_text(1).contains("We did not check this.")
        });
        let asked = called(&mut stub);
        let installs = |m: &String| m == "extensions/add" || m == "extensions/install";
        assert!(!asked.iter().any(installs), "{asked:?}");

        click_word(&mut app, b, 1, "Add");
        let call = rt.drive(until(&mut stub, "extensions/add"));
        assert_eq!(
            call["params"],
            json!({"address": ADDRESS, "commit": "c1", "hash": "h1", "endings": []})
        );
        drop((app, stub));
    })
    .unwrap();
}
