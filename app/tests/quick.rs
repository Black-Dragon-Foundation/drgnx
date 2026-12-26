//! Quick open over the hub's `search/files` (`drgnx::quick`), on the stub hub and on the path that the user drives.
//! test-pattern: real socket (the stub hub of `erindi::stub`); the test answers each request itself, so the order of the
//! answers is fixed.

use drgnx::frame::App;
use drgnx::palette::Mode;
use lykill::{KeyCode, KeyEvent, Named};
use serde_json::{Value, json};

use crate::common::{self, key, type_keys};
use crate::explorer::{Wire, app_at, listing, pool, told_listed, until, woken};
use std::path::PathBuf;

macro_rules! tests {
    ($(fn $name:ident($b:ident) $body:block)*) => {
        $(
            #[test]
            fn $name() {
                saman::entry(|$b: &saman::Blocking| {
                    let made = $body;
                    drop(made);
                })
                .unwrap();
            }
        )*
    };
}

fn named(n: Named) -> KeyEvent {
    KeyEvent::plain(KeyCode::Named(n))
}

/// A project with the files `held.rs` that the Explorer lists, and quick open over it.
fn open(b: &saman::Blocking, rt: &saman::Executor, dir: &std::path::Path) -> (Wire, App, PathBuf) {
    let stub = Wire::start(rt);
    let root = dir.join("proj");
    eitri::fs::create_dir_all(b, &root).unwrap();
    let root = eitri::fs::canonicalize(b, root).unwrap();
    stub.answer("explorer/list", listing(&["held.rs"]));
    stub.hold("search/files");
    let mut app = app_at(b, rt, dir, stub.socket());
    common::configure(&mut app, 1, (1440, 900));
    assert!(common::draw(&mut app, b, 1), "the first frame");
    app.open_path(b, &root).unwrap();
    common::draw(&mut app, b, 1);
    rt.drive(told_listed(b, &mut app));
    common::press(&mut app, b, 1, "palette.quick-open", None);
    assert_eq!(app.palette_mode(1), Some(Mode::Files));
    (stub, app, root)
}

/// The next `search/files` request.
fn asked(rt: &saman::Executor, stub: &mut Wire) -> Value {
    rt.drive(until(stub, "search/files"))
}

/// The hub answers REQUEST with FILES, and the editor takes it.
fn answer(
    b: &saman::Blocking,
    rt: &saman::Executor,
    stub: &Wire,
    app: &mut App,
    request: &Value,
    files: &[String],
) {
    stub.push(&json!({"id": request["id"], "result": {"files": files}}));
    rt.drive(async {
        stund::timeout(std::time::Duration::from_secs(10), async {
            loop {
                woken(app).await;
                let (_, msgs) = app.poll_hub_told(b).unwrap();
                if msgs.iter().any(|m| matches!(m, drgnx::link::Msg::Files(_))) {
                    return;
                }
            }
        })
        .await
        .expect("the answer never reached the UI thread");
    });
    common::turn(app, b, 1);
}

fn names(files: &[&str]) -> Vec<String> {
    files.iter().map(|f| (*f).to_owned()).collect()
}

/// The tab of the file NAME is open: the centre says the name a second time.
fn opened(app: &mut App, name: &str) -> bool {
    app.window_text(1).contains(name)
        && app
            .window_text(1)
            .contains("The text view is not built yet.")
}

tests! {
fn quick_open_asks_the_hub_one_query_at_a_time_and_shows_the_newest(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let (mut stub, mut app, root) = open(b, &rt, dir.path());
    let first = asked(&rt, &mut stub);
    assert_eq!(first["params"]["root"], json!(root.to_string_lossy()));
    assert_eq!(first["params"]["query"], json!(""));
    type_keys(&mut app, b, 1, "ab");
    assert!(stub.try_next().is_none_or(|r| r["method"] != "search/files"), "one request at a time");
    answer(b, &rt, &stub, &mut app, &first, &names(&["src/old.rs"]));
    assert!(!app.palette_text(1).contains("old.rs"), "an answer to an older query is dropped");
    let second = asked(&rt, &mut stub);
    assert_eq!(second["params"]["query"], json!("ab"), "only the newest query waits");
    answer(b, &rt, &stub, &mut app, &second, &names(&["src/ab.rs"]));
    assert!(app.palette_text(1).contains("ab.rs"), "{}", app.palette_text(1));
    (stub, app, rt)
}

fn enter_waits_for_the_answer_of_the_typed_query(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let (mut stub, mut app, _root) = open(b, &rt, dir.path());
    let first = asked(&rt, &mut stub);
    answer(b, &rt, &stub, &mut app, &first, &names(&["old.rs"]));
    type_keys(&mut app, b, 1, "n");
    let second = asked(&rt, &mut stub);
    assert!(app.palette_text(1).contains("old.rs"), "the rows stay until the answer comes");
    key(&mut app, b, 1, named(Named::Enter));
    assert_eq!(app.palette_mode(1), Some(Mode::Files), "a row of another query is not opened");
    answer(b, &rt, &stub, &mut app, &second, &names(&["new.rs", "other.rs"]));
    assert_eq!(app.palette_mode(1), None);
    assert!(opened(&mut app, "new.rs"), "{}", app.window_text(1));
    (stub, app, rt)
}

fn an_answer_after_the_card_closed_is_dropped_and_esc_ends_a_waiting_enter(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let (mut stub, mut app, _root) = open(b, &rt, dir.path());
    let first = asked(&rt, &mut stub);
    key(&mut app, b, 1, named(Named::Enter));
    key(&mut app, b, 1, named(Named::Escape));
    assert_eq!(app.palette_mode(1), None);
    answer(b, &rt, &stub, &mut app, &first, &names(&["late.rs"]));
    assert!(!opened(&mut app, "late.rs"), "{}", app.window_text(1));
    (stub, app, rt)
}

fn a_full_answer_says_that_there_are_more_files(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let (mut stub, mut app, _root) = open(b, &rt, dir.path());
    let first = asked(&rt, &mut stub);
    let many: Vec<String> = (0..200).map(|i| format!("f{i:03}.rs")).collect();
    answer(b, &rt, &stub, &mut app, &first, &many);
    assert!(app.palette_text(1).contains("first 200"), "{}", app.palette_text(1));
    (stub, app, rt)
}

fn an_error_of_the_hub_shows_with_the_files_the_explorer_holds(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let (mut stub, mut app, _root) = open(b, &rt, dir.path());
    let first = asked(&rt, &mut stub);
    stub.push(&json!({"id": first["id"], "error": {"code": "internal", "message": "the deny list is broken"}}));
    rt.block_on(async {
        stund::timeout(std::time::Duration::from_secs(10), async {
            loop {
                woken(&app).await;
                let (_, msgs) = app.poll_hub_told(b).unwrap();
                if msgs.iter().any(|m| matches!(m, drgnx::link::Msg::Files(_))) {
                    return;
                }
            }
        })
        .await
        .expect("the error never reached the UI thread");
    });
    common::turn(&mut app, b, 1);
    let text = app.palette_text(1);
    assert!(text.contains("the deny list is broken") && text.contains("held.rs"), "{text}");
    (stub, app, rt)
}

fn without_a_hub_quick_open_lists_the_held_files_and_says_so(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let mut app = app_at(b, &rt, dir.path(), dir.path().join("none.sock"));
    common::configure(&mut app, 1, (1440, 900));
    common::draw(&mut app, b, 1);
    common::press(&mut app, b, 1, "palette.quick-open", None);
    assert!(app.palette_text(1).contains("No project is open"), "{}", app.palette_text(1));
    (app, rt)
}
}
