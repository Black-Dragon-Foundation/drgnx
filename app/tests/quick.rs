//! Quick open over the hub's `search/files` (`drgnx::quick`), on the stub hub and on the path that the user drives.
//! test-pattern: real socket (the stub hub of `erindi::stub`); the test answers each request itself, so the order of the
//! answers is fixed.

use drgnx::frame::App;
use drgnx::palette::Mode;
use lykill::{KeyCode, KeyEvent, Named};
use serde_json::{Value, json};

use crate::common::{self, key, type_keys};
use crate::explorer::{Wire, app_at, listing, lose_unseen, pool, told_listed, until, woken};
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
    app.open_now(b, &root).unwrap();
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
    hold_answer(b, rt, stub, app, request, files);
    common::turn(app, b, 1);
}

/// The answer reaches the editor; no turn runs and no frame is drawn.
fn hold_answer(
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
}

fn names(files: &[&str]) -> Vec<String> {
    files.iter().map(|f| (*f).to_owned()).collect()
}

/// The tab of the file NAME is open: the centre says the name a second time.
fn opened(app: &mut App, name: &str) -> bool {
    app.project()
        .is_some_and(|p| app.pane_state(&p.root().join(name)).is_some())
        && app.window_text(1).matches(name).count() > 1
}

/// Take what the link tells until WANT accepts a message.
fn pump(
    b: &saman::Blocking,
    rt: &saman::Executor,
    app: &mut App,
    want: impl Fn(&drgnx::link::Msg) -> bool,
) {
    rt.drive(async {
        stund::timeout(std::time::Duration::from_secs(10), async {
            loop {
                woken(app).await;
                let (_, msgs) = app.poll_hub_told(b).unwrap();
                if msgs.iter().any(&want) {
                    return;
                }
            }
        })
        .await
        .expect("the message never reached the UI thread");
    });
    common::turn(app, b, 1);
}

/// The hub drops the connection, and the editor takes the one that comes back. It waits for what the editor took, not for
/// the link's state now: the link may be ready again before the editor read the message that says so.
fn lose_the_link(b: &saman::Blocking, rt: &saman::Executor, stub: &Wire, app: &mut App) {
    let before = app.connection_taken();
    stub.drop_connection();
    rt.drive(async {
        stund::timeout(std::time::Duration::from_secs(10), async {
            while app.connection_taken() == before {
                woken(app).await;
                app.poll_hub_told(b).unwrap();
            }
        })
        .await
        .expect("the editor never took a new connection");
    });
    common::turn(app, b, 1);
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
    // it is the last row, below what the card has room for
    let lines = app.palette_lines();
    let said = &lines.last().expect("a row").0;
    assert!(said.contains("first 200"), "{said}");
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

fn a_file_opened_by_quick_open_has_its_explorer_row_marked(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let (mut stub, mut app, _root) = open(b, &rt, dir.path());
    let request = asked(&rt, &mut stub);
    answer(b, &rt, &stub, &mut app, &request, &names(&["held.rs"]));
    assert_eq!(app.selected_explorer_row(1), None);
    key(&mut app, b, 1, named(Named::Enter));
    common::draw(&mut app, b, 1);
    assert_eq!(app.selected_explorer_row(1).as_deref(), Some("held.rs"));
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

fn enter_opens_no_row_of_an_older_query(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let (mut stub, mut app, _root) = open(b, &rt, dir.path());
    let first = asked(&rt, &mut stub);
    answer(b, &rt, &stub, &mut app, &first, &names(&["old.rs"]));
    type_keys(&mut app, b, 1, "m");
    let second = asked(&rt, &mut stub);
    type_keys(&mut app, b, 1, "a");
    key(&mut app, b, 1, named(Named::Enter));
    answer(b, &rt, &stub, &mut app, &second, &names(&["m.rs"]));
    assert_eq!(app.palette_mode(1), Some(Mode::Files), "{}", app.window_text(1));
    let third = asked(&rt, &mut stub);
    assert_eq!(third["params"]["query"], json!("ma"));
    answer(b, &rt, &stub, &mut app, &third, &names(&["ma.rs"]));
    assert!(opened(&mut app, "ma.rs"), "{}", app.window_text(1));
    (stub, app, rt)
}

fn an_error_is_not_kept_over_a_lost_link(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let (mut stub, mut app, _root) = open(b, &rt, dir.path());
    let first = asked(&rt, &mut stub);
    stub.push(&json!({"id": first["id"], "error": {"code": "internal", "message": "broken"}}));
    pump(b, &rt, &mut app, |m| matches!(m, drgnx::link::Msg::Files(_)));
    assert!(app.palette_text(1).contains("broken"), "{}", app.palette_text(1));
    lose_the_link(b, &rt, &stub, &mut app);
    let again = asked(&rt, &mut stub);
    assert_eq!(again["params"]["query"], json!(""));
    (stub, app, rt)
}

// Proves: when Save cannot run, Enter on its letters waits for the files and opens the first one, never one of an older
// text.
fn with_nothing_to_save_its_letters_wait_for_the_files(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let (mut stub, mut app, _root) = open(b, &rt, dir.path());
    let first = asked(&rt, &mut stub);
    answer(b, &rt, &stub, &mut app, &first, &names(&["held.rs"]));
    type_keys(&mut app, b, 1, "sav");
    let second = asked(&rt, &mut stub);
    key(&mut app, b, 1, named(Named::Enter));
    assert!(!opened(&mut app, "held.rs"), "{}", app.window_text(1));
    answer(b, &rt, &stub, &mut app, &second, &names(&["s.rs"]));
    let third = asked(&rt, &mut stub);
    answer(b, &rt, &stub, &mut app, &third, &names(&["save.rs"]));
    assert!(opened(&mut app, "save.rs"), "{}", app.window_text(1));
    (stub, app, rt)
}

// Proves: the row that the user marked keeps its mark when the files of the typed text come, wherever it stands then.
fn a_late_answer_does_not_change_the_marked_row(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let (mut stub, mut app, root) = open(b, &rt, dir.path());
    // a file shows, so there is something to save
    let shown = root.join("shown.rs");
    eitri::fs::write(b, &shown, "one\n").unwrap();
    let first = asked(&rt, &mut stub);
    answer(b, &rt, &stub, &mut app, &first, &names(&["shown.rs"]));
    key(&mut app, b, 1, named(Named::Enter));
    crate::pane::read_done(b, &rt, &mut app, &shown);
    common::press(&mut app, b, 1, "palette.quick-open", None);
    // no file of the empty text: such a row goes with the answer, and a mark on it cannot stay
    let first = asked(&rt, &mut stub);
    answer(b, &rt, &stub, &mut app, &first, &names(&[]));
    type_keys(&mut app, b, 1, "sav");
    let second = asked(&rt, &mut stub);
    answer(b, &rt, &stub, &mut app, &second, &names(&[]));
    let third = asked(&rt, &mut stub);
    let marked = |app: &App| {
        let rows = app.palette_lines().into_iter();
        rows.filter(|r| r.2).map(|r| r.0).next()
    };
    assert_eq!(marked(&app).as_deref(), Some("Save"));
    key(&mut app, b, 1, named(Named::Down));
    let before = marked(&app).expect("a row has the mark");
    assert_ne!(before, "Save");
    answer(b, &rt, &stub, &mut app, &third, &names(&["save.rs", "saved.rs"]));
    assert!(app.palette_text(1).contains("saved.rs"), "{}", app.palette_text(1));
    assert_eq!(marked(&app), Some(before));
    (stub, app, rt)
}

fn a_waiting_enter_ends_when_the_hub_goes_away(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let (mut stub, mut app, _root) = open(b, &rt, dir.path());
    let first = asked(&rt, &mut stub);
    answer(b, &rt, &stub, &mut app, &first, &names(&["old.rs"]));
    type_keys(&mut app, b, 1, "x");
    asked(&rt, &mut stub);
    key(&mut app, b, 1, named(Named::Enter));
    lose_the_link(b, &rt, &stub, &mut app);
    let again = asked(&rt, &mut stub);
    answer(b, &rt, &stub, &mut app, &again, &names(&["x.rs"]));
    assert_eq!(app.palette_mode(1), Some(Mode::Files), "{}", app.window_text(1));
    (stub, app, rt)
}

// the four below: a link that is lost and ready again before the window reads that it was lost

fn a_question_of_a_connection_that_was_lost_unseen_is_asked_again(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let (mut stub, mut app, _root) = open(b, &rt, dir.path());
    asked(&rt, &mut stub);
    lose_unseen(&rt, &mut stub);
    pump(b, &rt, &mut app, |m| matches!(m, drgnx::link::Msg::Hub));
    let again = asked(&rt, &mut stub);
    answer(b, &rt, &stub, &mut app, &again, &names(&["new.rs"]));
    assert!(app.palette_text(1).contains("new.rs"), "{}", app.palette_text(1));
    (stub, app, rt)
}

fn an_error_of_a_connection_that_was_lost_unseen_is_not_kept(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let (mut stub, mut app, _root) = open(b, &rt, dir.path());
    let first = asked(&rt, &mut stub);
    stub.push(&json!({"id": first["id"], "error": {"code": "internal", "message": "broken"}}));
    pump(b, &rt, &mut app, |m| matches!(m, drgnx::link::Msg::Files(_)));
    assert!(app.palette_text(1).contains("broken"), "{}", app.palette_text(1));
    lose_unseen(&rt, &mut stub);
    pump(b, &rt, &mut app, |m| matches!(m, drgnx::link::Msg::Hub));
    let again = asked(&rt, &mut stub);
    assert_eq!(again["params"]["query"], json!(""));
    (stub, app, rt)
}

fn the_explorer_lists_again_after_a_connection_that_was_lost_unseen(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let (mut stub, mut app, root) = open(b, &rt, dir.path());
    lose_unseen(&rt, &mut stub);
    pump(b, &rt, &mut app, |m| matches!(m, drgnx::link::Msg::Hub));
    let again = rt.drive(until(&mut stub, "explorer/list"));
    assert_eq!(again["params"]["dir"], json!(root.to_string_lossy()));
    assert_eq!(again["params"]["watch"], json!(true), "the hub watches it again");
    (stub, app, rt)
}

fn a_first_read_of_the_index_that_lost_its_link_is_made_again(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let mut stub = Wire::start(&rt);
    let root = dir.path().join("proj");
    eitri::fs::create_dir_all(b, &root).unwrap();
    let root = eitri::fs::canonicalize(b, root).unwrap();
    stub.answer("explorer/list", listing(&["held.rs"]));
    stub.hold("search/status");
    let mut app = app_at(b, &rt, dir.path(), stub.socket());
    app.open_now(b, &root).unwrap();
    rt.drive(until(&mut stub, "search/status"));
    lose_unseen(&rt, &mut stub);
    let again = rt.drive(until(&mut stub, "search/status"));
    assert_eq!(again["params"]["root"], json!(root.to_string_lossy()));
    (stub, app, rt)
}

fn quick_open_over_the_command_palette_starts_with_an_empty_field(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let (mut stub, mut app, _root) = open(b, &rt, dir.path());
    let first = asked(&rt, &mut stub);
    key(&mut app, b, 1, named(Named::Escape));
    common::press(&mut app, b, 1, "palette.open", None);
    type_keys(&mut app, b, 1, "open");
    let ctrl_p = KeyEvent {
        ctrl: true,
        ..KeyEvent::ch('p')
    };
    key(&mut app, b, 1, ctrl_p);
    assert_eq!(app.palette_mode(1), Some(Mode::Files));
    answer(b, &rt, &stub, &mut app, &first, &names(&["a.rs"]));
    let second = asked(&rt, &mut stub);
    answer(b, &rt, &stub, &mut app, &second, &names(&["a.rs"]));
    type_keys(&mut app, b, 1, "h");
    let third = asked(&rt, &mut stub);
    assert_eq!(third["params"]["query"], json!("h"), "{}", app.palette_text(1));
    assert!(!app.palette_text(1).contains("openh"), "{}", app.palette_text(1));
    (stub, app, rt)
}

fn enter_right_after_the_answer_runs_a_row_of_the_answer(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let (mut stub, mut app, _root) = open(b, &rt, dir.path());
    let first = asked(&rt, &mut stub);
    answer(b, &rt, &stub, &mut app, &first, &names(&["old.rs"]));
    type_keys(&mut app, b, 1, "n");
    let second = asked(&rt, &mut stub);
    hold_answer(b, &rt, &stub, &mut app, &second, &names(&["new.rs"]));
    key(&mut app, b, 1, named(Named::Enter));
    assert!(opened(&mut app, "new.rs"), "{}", app.window_text(1));
    (stub, app, rt)
}

fn a_waiting_enter_opens_the_row_the_user_moved_to(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let (mut stub, mut app, _root) = open(b, &rt, dir.path());
    let first = asked(&rt, &mut stub);
    answer(b, &rt, &stub, &mut app, &first, &names(&["a.rs", "b.rs"]));
    type_keys(&mut app, b, 1, "x");
    let second = asked(&rt, &mut stub);
    // no row has the mark while the files are on their way: the first Down marks the first one
    key(&mut app, b, 1, named(Named::Down));
    key(&mut app, b, 1, named(Named::Down));
    key(&mut app, b, 1, named(Named::Enter));
    answer(b, &rt, &stub, &mut app, &second, &names(&["c.rs", "b.rs"]));
    assert!(opened(&mut app, "b.rs"), "{}", app.window_text(1));
    (stub, app, rt)
}

fn a_project_that_changes_under_a_waiting_enter_opens_nothing(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let (mut stub, mut app, _root) = open(b, &rt, dir.path());
    let first = asked(&rt, &mut stub);
    key(&mut app, b, 1, named(Named::Enter));
    let other = dir.path().join("other");
    eitri::fs::create_dir_all(b, &other).unwrap();
    let other = eitri::fs::canonicalize(b, other).unwrap();
    app.open_now(b, &other).unwrap();
    common::turn(&mut app, b, 1);
    answer(b, &rt, &stub, &mut app, &first, &names(&["old.rs"]));
    assert!(!opened(&mut app, "old.rs"), "{}", app.window_text(1));
    let again = asked(&rt, &mut stub);
    assert_eq!(again["params"]["root"], json!(other.to_string_lossy()));
    (stub, app, rt)
}
}
