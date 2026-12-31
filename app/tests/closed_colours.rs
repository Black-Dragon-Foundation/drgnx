//! The colours of a file whose parser is not ours (`drgnx::closed_colours`), against the stub hub: what is asked,
//! and that no text of a private file is. test-pattern: real socket (the stub hub of `erindi::stub`).

use crate::common;
use crate::explorer::{Wire, pool, until, woken};
use crate::pane::started;
use drgnx::frame::App;
use serde_json::{Value, json};
use std::sync::Arc;

const OPEN: &str = "colours/open";
const ROWS: &str = "colours/rows";
const CLOSE: &str = "colours/close";

/// The languages with `demo`, whose parser is not ours, at the version HASH, and the views coloured.
fn foreign(app: &mut App, hash: &str) {
    app.take_languages_for_test(demo(hash));
    app.colour_now(skald::registry::Grammars::default(), 1 << 20)
        .unwrap();
}

/// The languages with `demo`, whose parser is not ours, at the version HASH.
fn demo(hash: &str) -> Arc<skald::builtin::Languages> {
    let top = "schema = 1\nid = \"demo\"\nname = \"Demo\"\nversion = \"1\"\nlicense = \"MIT\"\n\
               [parts]\nlanguage = \"pack.toml\"\n";
    let part = format!(
        "schema = 1\nsummary = \"s\"\n[files]\nextensions = [\"demo\"]\n[[grammars]]\nname = \"demo\"\n\
         repo = \"https://example.invalid/g\"\ncommit = \"{}\"\n",
        "1".repeat(40)
    );
    let files = [("extension.toml", top.to_owned()), ("pack.toml", part)];
    let languages = skald::builtin::Languages::first()
        .with_foreign(&[("demo", &files)])
        .with_hash("demo", hash);
    Arc::new(languages)
}

/// Turns the app until the stub has a request of METHOD, and takes it.
fn asked(
    b: &saman::Blocking,
    rt: &saman::Executor,
    app: &mut App,
    stub: &mut Wire,
    method: &str,
) -> Value {
    for _ in 0..200 {
        common::turn(app, b, 1);
        if stub.waiting(method) > 0 {
            return rt.drive(until(stub, method));
        }
        settle(b, rt, app);
    }
    panic!("no {method}: {}", app.window_text(1));
}

/// What the hub and the pool have for the app is taken, for a short time at most.
fn settle(b: &saman::Blocking, rt: &saman::Executor, app: &mut App) {
    let short = std::time::Duration::from_millis(20);
    if rt.drive(stund::timeout(short, woken(app))).is_ok() {
        app.poll_hub_told(b).unwrap();
    }
}

fn opened(
    b: &saman::Blocking,
    rt: &saman::Executor,
    dir: &std::path::Path,
    word: &str,
) -> (Wire, App) {
    let (stub, mut app, _file) = started(b, rt, dir, ("a.demo", b"one\ntwo\n", false));
    stub.answer("files/private", json!({ "files": [word] }));
    stub.answer(OPEN, json!({}));
    stub.answer(
        ROWS,
        // each row of the text, as the hub answers: the editor asks again for one that is left out
        json!({"version": 0, "rows": [
            {"row": 0, "spans": [[0, 3, 0]]},
            {"row": 1, "spans": []},
            {"row": 2, "spans": []},
        ]}),
    );
    stub.answer(CLOSE, json!({}));
    crate::pane::read_done(b, rt, &mut app, &_file);
    foreign(&mut app, "hash-demo");
    common::draw(&mut app, b, 1);
    (stub, app)
}

#[test]
fn a_private_file_sends_no_text_to_the_closed_process() {
    saman::entry(|b| {
        let rt = pool();
        let dir = tempfile::tempdir().unwrap();
        let (mut stub, mut app) = opened(b, &rt, dir.path(), "ignored");
        let said = |app: &mut App| {
            app.notices().window(0, 50).entries.iter().any(|e| {
                e.notice
                    .text
                    .contains("Private: its text does not go to this extension.")
            })
        };
        for _ in 0..200 {
            common::turn(&mut app, b, 1);
            if said(&mut app) {
                break;
            }
            settle(b, &rt, &mut app);
        }
        assert!(said(&mut app), "{}", app.window_text(1));
        common::type_keys(&mut app, b, 1, "x");
        for _ in 0..10 {
            common::turn(&mut app, b, 1);
            settle(b, &rt, &mut app);
        }
        assert_eq!((stub.waiting(OPEN), stub.waiting(ROWS)), (0, 0));
        drop((stub, app, rt));
    })
    .unwrap();
}

#[test]
fn the_text_goes_once_the_edits_follow_and_a_file_that_becomes_private_closes() {
    saman::entry(|b| {
        let rt = pool();
        let dir = tempfile::tempdir().unwrap();
        let (mut stub, mut app) = opened(b, &rt, dir.path(), "normal");
        let open = asked(b, &rt, &mut app, &mut stub, OPEN);
        assert_eq!(open["params"]["part"], "one\ntwo\n");
        assert_eq!(open["params"]["last"], true);
        assert_eq!(open["params"]["hash"], "hash-demo");
        let first = asked(b, &rt, &mut app, &mut stub, ROWS);
        assert_eq!(first["params"]["want"][0][0], 0);
        assert_eq!(first["params"]["edits"], json!([]));
        // the keys go into the text
        common::click(&mut app, b, 1, (700.0, 300.0));
        common::type_keys(&mut app, b, 1, "x");
        assert!(
            app.window_rows(1).iter().any(|row| row.contains('x')),
            "{:?}",
            app.window_rows(1)
        );
        let next = asked(b, &rt, &mut app, &mut stub, ROWS);
        assert_eq!(next["params"]["edits"][0]["ins"], "x", "{next}");
        assert_eq!(stub.waiting(OPEN), 0, "the text went once");

        stub.answer("files/private", json!({ "files": ["ignored"] }));
        common::type_keys(&mut app, b, 1, "y");
        asked(b, &rt, &mut app, &mut stub, CLOSE);
        for _ in 0..10 {
            common::turn(&mut app, b, 1);
            settle(b, &rt, &mut app);
        }
        // the ones that went before the file was private
        while stub.waiting(ROWS) > 0 {
            rt.drive(until(&mut stub, ROWS));
        }
        common::type_keys(&mut app, b, 1, "z");
        for _ in 0..10 {
            common::turn(&mut app, b, 1);
            settle(b, &rt, &mut app);
        }
        assert_eq!(stub.waiting(ROWS), 0, "a private file asks for nothing");
        assert_eq!(stub.waiting(OPEN), 0, "and its text does not go again");
        drop((stub, app, rt));
    })
    .unwrap();
}

/// Catches: the parser of the version before still asked after an update.
#[test]
fn an_updated_extension_opens_its_files_again_with_the_new_parser() {
    saman::entry(|b| {
        let rt = pool();
        let dir = tempfile::tempdir().unwrap();
        let (mut stub, mut app) = opened(b, &rt, dir.path(), "normal");
        let first = asked(b, &rt, &mut app, &mut stub, OPEN);
        assert_eq!(first["params"]["hash"], "hash-demo");
        asked(b, &rt, &mut app, &mut stub, ROWS);
        foreign(&mut app, "hash-newer");
        // in the editor the new languages come with a message that draws the window again (`Msg::Pane`, after the hub's
        // word on its packs); here a configure asks for that frame
        common::configure(&mut app, 1, (1440, 900));
        asked(b, &rt, &mut app, &mut stub, CLOSE);
        let open = asked(b, &rt, &mut app, &mut stub, OPEN);
        assert_eq!(open["params"]["hash"], "hash-newer");
        drop((stub, app, rt));
    })
    .unwrap();
}

/// Catches: a new version of an extension that is not seen while its file stays on the screen.
#[test]
fn a_new_version_opens_a_drawn_file_again() {
    saman::entry(|b| {
        let rt = pool();
        let dir = tempfile::tempdir().unwrap();
        let (mut stub, mut app) = opened(b, &rt, dir.path(), "normal");
        asked(b, &rt, &mut app, &mut stub, OPEN);
        asked(b, &rt, &mut app, &mut stub, ROWS);
        // the new version with no new colouring: the document stays drawn
        app.take_languages_for_test(demo("hash-newer"));
        common::draw(&mut app, b, 1);
        asked(b, &rt, &mut app, &mut stub, CLOSE);
        let open = asked(b, &rt, &mut app, &mut stub, OPEN);
        assert_eq!(open["params"]["hash"], "hash-newer");
        drop((stub, app, rt));
    })
    .unwrap();
}

#[test]
fn an_extension_that_goes_closes_its_files() {
    saman::entry(|b| {
        let rt = pool();
        let dir = tempfile::tempdir().unwrap();
        let (mut stub, mut app) = opened(b, &rt, dir.path(), "normal");
        asked(b, &rt, &mut app, &mut stub, ROWS);
        app.take_languages_for_test(Arc::new(skald::builtin::Languages::first()));
        common::draw(&mut app, b, 1);
        asked(b, &rt, &mut app, &mut stub, CLOSE);
        assert!(app.window_text(1).contains("Plain text"));
        drop((stub, app, rt));
    })
    .unwrap();
}
