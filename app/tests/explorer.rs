//! The Explorer on the real hub link (`drgnx::explorer`): the project's root listed with a watch, and a change of the bus
//! store `explorer` listing the folder again. test-pattern: real socket (the stub hub of `erindi::stub`); the hub's
//! answers are fixed by the test and its bus changes pushed as the hub would.

use drgnx::frame::{App, Changed, WindowAct};
use drgnx::link::Msg;
use drgnx::settings::Files;
use erindi::stub::Stub;
use serde_json::{Value, json};
use skel::event::{Record, ShellEvent};

use crate::common;
use std::os::fd::AsFd;
use std::path::{Path, PathBuf};

/// Each test is a sync body on the test's own thread, which holds the blocking token B (`saman::entry`), as the editor's
/// UI thread does. The body ends with what it made, the apps before their pool, dropped in that order.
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

fn pool() -> saman::Executor {
    saman::Executor::new(1).unwrap()
}

fn app_at(b: &saman::Blocking, rt: &saman::Executor, dir: &Path, socket: PathBuf) -> App {
    let pool = rt.handle();
    let hub = erindi::Hub::open_at(socket, erindi::Opts::default(), &pool);
    let mut app = App::open(b, &Files::in_dir(dir), hub, pool).unwrap();
    app.add_window(1, (1024, 768), 120);
    app
}

async fn woken(app: &App) {
    let fd = app.inbox_fd().as_fd().try_clone_to_owned().unwrap();
    tokio::net::UnixStream::from_std(std::os::unix::net::UnixStream::from(fd))
        .unwrap()
        .readable()
        .await
        .unwrap();
}

/// Waits for the hub link to tell the UI thread the message WANT accepts, each message on the way handled as the run
/// loop handles it. One bound for the whole wait.
async fn told(b: &saman::Blocking, app: &mut App, want: impl Fn(&Msg) -> bool) {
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
    .expect("the hub link never told the UI thread the message the test waits for");
}

fn is_listed(m: &Msg) -> bool {
    matches!(m, Msg::Listed(_))
}

/// Waits (one bound) until the hub link has listed the root, drawing after each change as the run loop does.
async fn told_listed(b: &saman::Blocking, app: &mut App) {
    stund::timeout(std::time::Duration::from_secs(10), async {
        loop {
            woken(app).await;
            let (changed, msgs) = app.poll_hub_told(b).unwrap();
            if changed != Changed::Nothing {
                common::draw(app, b, 1);
            }
            if msgs.iter().any(is_listed) {
                return;
            }
        }
    })
    .await
    .expect("the hub link never listed the root");
}

/// The hub stub with the requests it got that no wait has taken yet: the link sends from several tasks, so the order of
/// its requests is not fixed, and a wait for one request must never throw another away.
struct Wire {
    stub: Stub,
    queue: Vec<Value>,
}

impl Wire {
    fn start(rt: &saman::Executor) -> Wire {
        Wire {
            stub: rt.block_on(Stub::start(false)),
            queue: Vec::new(),
        }
    }
}

impl std::ops::Deref for Wire {
    type Target = Stub;
    fn deref(&self) -> &Stub {
        &self.stub
    }
}

impl std::ops::DerefMut for Wire {
    fn deref_mut(&mut self) -> &mut Stub {
        &mut self.stub
    }
}

/// The first request that PICK takes (the oldest one the wire got and no wait took, or the next to come); the others
/// stay for later waits. One bound: a request that never comes fails the test with WHAT, never a wait with no end.
async fn take(wire: &mut Wire, what: &str, pick: impl Fn(&Value) -> bool) -> Value {
    if let Some(i) = wire.queue.iter().position(&pick) {
        return wire.queue.remove(i);
    }
    stund::timeout(std::time::Duration::from_secs(10), async {
        loop {
            let r = wire.stub.next().await;
            if pick(&r) {
                return r;
            }
            wire.queue.push(r);
        }
    })
    .await
    .unwrap_or_else(|_| panic!("the hub stub never got {what}"))
}

/// The next request of METHOD.
async fn until(wire: &mut Wire, method: &str) -> Value {
    take(wire, &format!("a `{method}` request"), |r| {
        r["method"] == method
    })
    .await
}

/// The first `explorer/list` request and the first `bus/subscribe` that follows the store `explorer`.
async fn list_and_follow(wire: &mut Wire) -> (Value, Value) {
    let list = until(wire, "explorer/list").await;
    let follow = take(
        wire,
        "a `bus/subscribe` that follows the store `explorer`",
        |r| {
            r["method"] == "bus/subscribe"
                && r["params"]["cursors"]
                    .as_array()
                    .is_some_and(|c| c.iter().any(|c| c["store"] == "explorer"))
        },
    )
    .await;
    (list, follow)
}

fn listing(names: &[&str]) -> Value {
    let entries: Vec<Value> = names
        .iter()
        .map(|n| json!({"name": n, "folder": false}))
        .collect();
    json!({"entries": entries, "total": names.len()})
}

fn lines(app: &mut App) -> Vec<String> {
    app.explorer_rows().iter().map(|f| f.line()).collect()
}

/// The user asks the palette for "Open a file": the files light.
fn ask_for_a_file(b: &saman::Blocking, app: &mut App) {
    use lykill::{KeyCode, KeyEvent, Named};
    common::key(app, b, 1, KeyEvent::plain(KeyCode::Named(Named::F(1))));
    common::type_keys(app, b, 1, "open a file");
    common::key(app, b, 1, KeyEvent::plain(KeyCode::Named(Named::Enter)));
    // without this, a test that ends a pick passes when no pick started
    assert_eq!(
        app.picking().as_deref(),
        Some("File"),
        "the palette asks for a file"
    );
}
tests! {
fn a_folder_the_hub_could_not_list_offers_to_copy_its_path(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let stub = Wire::start(&rt);
    let root = dir.path().join("proj");
    eitri::fs::create_dir_all(b, &root).unwrap();
    let root = eitri::fs::canonicalize(b, root).unwrap();
    // an answer that is no listing
    stub.answer("explorer/list", json!({"nonsense": true}));
    let mut app = app_at(b, &rt, dir.path(), stub.socket());
    common::configure(&mut app, 1, (1440, 900));
    assert!(common::draw(&mut app, b, 1), "the first frame");
    assert!(app.open_path(b, &root).unwrap().redraws());
    common::draw(&mut app, b, 1);
    rt.block_on(told_listed(b, &mut app));
    common::draw(&mut app, b, 1);
    let boxes = app.window_boxes(1);
    let button = boxes
        .iter()
        .find(|x| x.text == "Copy path")
        .unwrap_or_else(|| panic!("no button: {}", app.window_text(1)));
    let r = button.rect;
    let at = (r.x.0 + r.w.0 / 2.0, r.y.0 + r.h.0 / 2.0);
    common::click(&mut app, b, 1, at);
    assert_eq!(
        app.take_shell_acts(),
        vec![(1, WindowAct::Copy(root.display().to_string()))]
    );
    (stub, app, rt)
}
fn a_frame_waits_for_its_done_and_says_so(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let stub = Wire::start(&rt);
    let mut app = app_at(b, &rt, dir.path(), stub.socket());
    common::configure(&mut app, 1, (1440, 900));
    assert!(!app.frame_in_flight(1), "nothing was drawn yet");
    assert!(app.commit(b).is_some(), "the first frame");
    // the frame is not shown yet: a change draws nothing, and the window says it waits
    assert!(app.frame_in_flight(1));
    assert!(app.open_path(b, dir.path()).unwrap().redraws());
    assert!(app.commit(b).is_none(), "no frame while one waits");
    assert!(app.frame_in_flight(1));
    // `common::draw` steps the FrameDone, and the next frame is drawn
    app.step(Record::new(
        ShellEvent::FrameDone(skel::event::FrameDoneEv::default()),
        1,
        0,
    ))
    .unwrap();
    assert!(!app.frame_in_flight(1));
    assert!(common::draw(&mut app, b, 1), "the change is drawn once the frame is shown");
    (stub, app, rt)
}

fn with_no_project_no_dock_has_a_card(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let stub = Wire::start(&rt);
    let mut app = app_at(b, &rt, dir.path(), stub.socket());
    common::configure(&mut app, 1, (1440, 900));
    assert!(common::draw(&mut app, b, 1), "the first frame");
    // with no project the Explorer and the Agent have no card (the views spec): never a blank one
    let text = app.window_text(1);
    assert!(!text.contains("Explorer"), "a card with no project: {text}");
    assert_eq!(app.cards(1).len(), 1, "the editor card only: {text}");
    (stub, app, rt)
}

fn the_left_dock_shows_the_explorer_of_the_open_project(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let stub = Wire::start(&rt);
    let root = dir.path().join("proj");
    eitri::fs::create_dir_all(b, &root).unwrap();
    let root = eitri::fs::canonicalize(b, root).unwrap();
    stub.answer("explorer/list", listing(&["only-in-the-dock.rs"]));
    let mut app = app_at(b, &rt, dir.path(), stub.socket());
    // the window has its first frame, as the live one has; wide enough that the left dock is not folded (the fold table)
    common::configure(&mut app, 1, (1440, 900));
    assert!(common::draw(&mut app, b, 1), "the first frame");
    // no project: no dock has a card, only the editor
    assert!(!app.window_text(1).contains("only-in-the-dock.rs"));
    let before = app.cards(1).len();
    let text_before = app.window_text(1);
    assert_eq!(before, 1, "the cards before the project opens; the text: {text_before}");
    // the run loop draws after a step that changed something
    assert!(app.open_path(b, &root).unwrap().redraws());
    common::draw(&mut app, b, 1);
    rt.block_on(stund::timeout(std::time::Duration::from_secs(10), async {
        loop {
            woken(&app).await;
            let (changed, msgs) = app.poll_hub_told(b).unwrap();
            if changed != Changed::Nothing {
                common::draw(&mut app, b, 1);
            }
            if msgs.iter().any(is_listed) {
                return;
            }
        }
    }))
    .expect("the hub link never listed the root");
    // the window's own text holds the Explorer's rows, and its head
    let text = app.window_text(1);
    let (after, rows) = (app.cards(1).len(), lines(&mut app));
    assert!(text.contains("only-in-the-dock.rs"), "the dock shows: {text} (cards {after}; rows {rows:?})");
    assert!(text.contains("proj"), "the dock's head shows the project: {text}");
    (stub, app, rt)
}

fn a_click_on_an_explorer_file_gives_the_path_a_palette_command_waits_for(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let stub = Wire::start(&rt);
    // the folder `sub` is the project; its file's project is `proj`, the folder above with a `.git`
    let proj = dir.path().join("proj");
    eitri::fs::create_dir_all(b, proj.join("sub")).unwrap();
    eitri::fs::create_dir_all(b, proj.join(".git")).unwrap();
    let proj = eitri::fs::canonicalize(b, proj).unwrap();
    let sub = proj.join("sub");
    eitri::replace_file(b, &sub.join("only.rs"), b"fn main() {}").unwrap();
    stub.answer("explorer/list", listing(&["only.rs"]));
    let mut app = app_at(b, &rt, dir.path(), stub.socket());
    common::configure(&mut app, 1, (1440, 900));
    assert!(common::draw(&mut app, b, 1), "the first frame");
    assert!(app.open_path(b, &sub).unwrap().redraws());
    common::draw(&mut app, b, 1);
    rt.block_on(told_listed(b, &mut app));
    assert_eq!(app.project().unwrap().root(), sub);
    // the palette: `file.open` asks for a file, so the palette closes and the files light
    ask_for_a_file(b, &mut app);
    assert_eq!(app.picking().as_deref(), Some("File"));
    // the click on the file's row, found by moving down the dock's column (a click on no lit row ends the pick, so it
    // is asked again)
    let mut y = 40.0;
    while app.project().unwrap().root() == sub && y < 800.0 {
        if app.picking().is_none() {
            ask_for_a_file(b, &mut app);
        }
        common::click(&mut app, b, 1, (120.0, y));
        y += 6.0;
    }
    assert_eq!(app.picking(), None, "a click on the Explorer's file row gave it");
    assert_eq!(app.project().unwrap().root(), proj, "`file.open` ran with the file clicked");
    (stub, app, rt)
}

fn a_click_on_a_file_shows_it_in_the_preview_tab_and_the_centre_says_there_is_no_text_view(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let stub = Wire::start(&rt);
    let root = dir.path().join("proj");
    eitri::fs::create_dir_all(b, &root).unwrap();
    let root = eitri::fs::canonicalize(b, root).unwrap();
    stub.answer("explorer/list", listing(&["only.rs"]));
    let mut app = app_at(b, &rt, dir.path(), stub.socket());
    common::configure(&mut app, 1, (1440, 900));
    assert!(common::draw(&mut app, b, 1), "the first frame");
    app.open_path(b, &root).unwrap();
    common::draw(&mut app, b, 1);
    rt.block_on(told_listed(b, &mut app));

    let said = "The text view is not built yet.";
    let mut y = 40.0;
    while !app.window_text(1).contains(said) && y < 800.0 {
        common::click(&mut app, b, 1, (120.0, y));
        y += 6.0;
    }
    let text = app.window_text(1);
    assert!(text.contains(said) && text.matches("only.rs").count() > 1, "{text}");
    (stub, app, rt)
}

fn a_pick_ends_with_esc_and_with_a_click_on_no_lit_row_and_the_windows_buttons_work(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let stub = Wire::start(&rt);
    let root = dir.path().join("proj");
    eitri::fs::create_dir_all(b, &root).unwrap();
    let root = eitri::fs::canonicalize(b, root).unwrap();
    stub.answer("explorer/list", listing(&["only.rs"]));
    let mut app = app_at(b, &rt, dir.path(), stub.socket());
    common::configure(&mut app, 1, (1440, 900));
    assert!(common::draw(&mut app, b, 1), "the first frame");
    app.open_path(b, &root).unwrap();
    common::draw(&mut app, b, 1);
    rt.block_on(told_listed(b, &mut app));

    ask_for_a_file(b, &mut app);
    common::key(&mut app, b, 1, lykill::KeyEvent::plain(lykill::KeyCode::Named(lykill::Named::Escape)));
    assert_eq!(app.picking(), None, "Esc ends the pick");

    ask_for_a_file(b, &mut app);
    common::click(&mut app, b, 1, (900.0, 500.0));
    assert_eq!(app.picking(), None, "a click on no lit row ends the pick");

    ask_for_a_file(b, &mut app);
    // the minimise button of the title row
    assert_eq!(common::click(&mut app, b, 1, (1359.0, 19.0)), Changed::Shell);
    (stub, app, rt)
}
fn the_root_is_listed_with_a_watch_and_a_change_lists_it_again(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let mut stub = Wire::start(&rt);
    let root = dir.path().join("proj");
    eitri::fs::create_dir_all(b, &root).unwrap();
    let root = eitri::fs::canonicalize(b, root).unwrap();
    stub.answer("explorer/list", listing(&["a.rs"]));
    let mut app = app_at(b, &rt, dir.path(), stub.socket());
    assert!(app.open_path(b, &root).unwrap().redraws());
    // the root's listing is asked for with a watch, and the repository the marks are read in
    // and the bus store `explorer` is followed
    let (asked, _follow) = rt.block_on(list_and_follow(&mut stub));
    assert_eq!(asked["params"]["dir"], root.to_string_lossy().as_ref());
    assert_eq!(asked["params"]["repo"], root.to_string_lossy().as_ref());
    assert_eq!(asked["params"]["watch"], true);
    rt.block_on(told(b, &mut app, is_listed));
    assert_eq!(lines(&mut app), ["  a.rs"]);
    // the hub says the root changed: one listing again, and the rows are the new ones
    stub.answer("explorer/list", listing(&["a.rs", "b.rs"]));
    stub.push(&json!({"event": "bus/change", "data": {
        "store": "explorer", "instance_id": "i1", "version": 1,
        "delta": {"kind": "folders", "dirs": [root.to_string_lossy()]}}}));
    rt.block_on(told(b, &mut app, is_listed));
    let again = rt.block_on(until(&mut stub, "explorer/list"));
    assert_eq!(again["params"]["dir"], root.to_string_lossy().as_ref());
    assert_eq!(lines(&mut app), ["  a.rs", "  b.rs"]);
    (stub, app, rt)
}

fn a_listing_that_fails_leaves_the_rows_of_the_last_one(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let mut stub = Wire::start(&rt);
    let root = dir.path().join("proj");
    eitri::fs::create_dir_all(b, &root).unwrap();
    let root = eitri::fs::canonicalize(b, root).unwrap();
    stub.answer("explorer/list", listing(&["a.rs"]));
    let mut app = app_at(b, &rt, dir.path(), stub.socket());
    assert!(app.open_path(b, &root).unwrap().redraws());
    rt.block_on(list_and_follow(&mut stub));
    rt.block_on(told(b, &mut app, is_listed));
    stub.answer("explorer/list", json!({"nonsense": true}));
    stub.push(&json!({"event": "bus/change", "data": {
        "store": "explorer", "instance_id": "i1", "version": 1,
        "delta": {"kind": "folders", "dirs": [root.to_string_lossy()]}}}));
    rt.block_on(told(b, &mut app, is_listed));
    assert_eq!(lines(&mut app), ["  a.rs"]);
    (stub, app, rt)
}
fn the_head_says_when_the_hub_is_away_and_when_it_is_back(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("proj");
    eitri::fs::create_dir_all(b, &root).unwrap();
    let root = eitri::fs::canonicalize(b, root).unwrap();
    // no hub listens at the socket: the link fails to dial, and the head says why
    let mut app = app_at(b, &rt, dir.path(), dir.path().join("none.sock"));
    app.open_path(b, &root).unwrap();
    rt.block_on(async {
        stund::timeout(std::time::Duration::from_secs(10), async {
            while app.explorer_head().unwrap().away.is_empty() {
                woken(&app).await;
                app.poll_hub_told(b).unwrap();
            }
        })
        .await
        .expect("the head never said that the hub is away");
    });
    let head = app.explorer_head().unwrap();
    // the typed reason of the failed dial, in the one sentence
    assert_eq!(head.away, "Hub not connected: the hub refused the connection.");
    assert_eq!(head.title, "proj");
    (app, rt)
}

fn typing_filters_the_rows_the_hub_listed(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let stub = Wire::start(&rt);
    let root = dir.path().join("proj");
    eitri::fs::create_dir_all(b, &root).unwrap();
    let root = eitri::fs::canonicalize(b, root).unwrap();
    // a folder that passes the filter stands before the file: Enter has to show the file, not open the folder
    let entries = json!([{"name": "fresh", "folder": true}, {"name": "gateway.rs", "folder": false},
        {"name": "frame.rs", "folder": false}]);
    stub.answer("explorer/list", json!({"entries": entries, "total": 3}));
    let mut app = app_at(b, &rt, dir.path(), stub.socket());
    app.open_path(b, &root).unwrap();
    common::configure(&mut app, 1, (1440, 900));
    common::draw(&mut app, b, 1);
    rt.block_on(told(b, &mut app, is_listed));
    common::draw(&mut app, b, 1);
    assert_eq!(lines(&mut app), ["> fresh", "  gateway.rs", "  frame.rs"]);
    // the filter command, then the user types in the field it opens
    app.run_id(b, 1, "explorer.filter", serde_json::Value::Null);
    common::turn(&mut app, b, 1);
    common::type_keys(&mut app, b, 1, "fr");
    assert_eq!(lines(&mut app), ["> fresh", "  frame.rs"]);
    let head = app.explorer_head().unwrap();
    assert_eq!((head.found, head.of, head.filtering), (1, 2, true));
    let press = |n| lykill::KeyEvent::plain(lykill::KeyCode::Named(n));
    // Enter shows the first match
    common::key(&mut app, b, 1, press(lykill::Named::Enter));
    assert!(app.window_text(1).contains("The text view is not built yet."));
    // Esc ends the filter: every row is back and the field goes
    common::key(&mut app, b, 1, press(lykill::Named::Escape));
    assert_eq!(lines(&mut app), ["> fresh", "  gateway.rs", "  frame.rs"]);
    assert!(!app.explorer_head().unwrap().filtering);
    // a filter with no match says so
    app.run_id(b, 1, "explorer.filter", serde_json::Value::Null);
    common::turn(&mut app, b, 1);
    common::type_keys(&mut app, b, 1, "zz");
    assert_eq!(lines(&mut app), ["  No file matches."]);
    (stub, app, rt)
}

fn the_head_buttons_and_the_rows_run_their_commands_through_the_app(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let mut stub = Wire::start(&rt);
    let root = dir.path().join("proj");
    eitri::fs::create_dir_all(b, &root).unwrap();
    let root = eitri::fs::canonicalize(b, root).unwrap();
    // two of four entries come: the row that says so has the way to see them all
    stub.answer(
        "explorer/list",
        json!({"entries": [{"name": "a.rs", "folder": false}, {"name": "b.rs", "folder": false}], "total": 4}),
    );
    let mut app = app_at(b, &rt, dir.path(), stub.socket());
    app.open_path(b, &root).unwrap();
    rt.block_on(told(b, &mut app, is_listed));
    // the head's buttons
    app.press(1, "explorer.toggle-changed", None);
    assert!(app.explorer_head().unwrap().changed_on);
    app.press(1, "explorer.toggle-changed", None);
    assert!(!app.explorer_head().unwrap().changed_on);
    app.press(1, "explorer.filter", None);
    assert!(app.explorer_head().unwrap().filtering);
    app.press(1, "file.new", None);
    let new = app.take_chooser().expect("New file asks the chooser");
    assert!(
        matches!(&new.ask, skel::dialog::Ask::NewFile { folder: Some(f), .. } if f == &root),
        "{:?}",
        new.ask
    );
    // one dialog at a time: the next one is asked after this one is answered
    new.answer(skel::dialog::Answer::Cancelled);
    app.poll_hub(b).unwrap();
    app.press(1, "file.open-folder", None);
    assert_eq!(app.take_chooser().map(|r| r.ask), Some(skel::dialog::Ask::Folder));
    // a click on a file row previews the file
    let rows = app.explorer_objects();
    let a = rows.iter().find(|(_, f)| f.name == "a.rs").unwrap().0;
    common::configure(&mut app, 1, (1440, 900));
    common::draw(&mut app, b, 1);
    app.press(1, "file.preview", Some(a.erase()));
    common::draw(&mut app, b, 1);
    assert!(app.window_text(1).contains("The text view is not built yet."));
    // "Show all" on the row that says how many are left asks for the folder whole
    let more = rows.iter().find(|(_, f)| f.kind == "more").unwrap().0;
    app.press(1, "file.show-all", Some(more.erase()));
    let again = rt.block_on(async {
        let _first = until(&mut stub, "explorer/list").await;
        until(&mut stub, "explorer/list").await
    });
    assert_eq!(again["params"]["limit"], 20_000);
    (stub, app, rt)
}

fn a_folder_the_hub_cannot_read_shows_why_in_the_rows(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let stub = Wire::start(&rt);
    let root = dir.path().join("proj");
    eitri::fs::create_dir_all(b, &root).unwrap();
    let root = eitri::fs::canonicalize(b, root).unwrap();
    // the stub answers a method it has no answer for with a body that is no listing: the call fails, and the rows say so
    let mut app = app_at(b, &rt, dir.path(), stub.socket());
    app.open_path(b, &root).unwrap();
    rt.block_on(told(b, &mut app, is_listed));
    let rows = lines(&mut app);
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert!(rows[0].contains(&*root.to_string_lossy()), "{rows:?}");
    (stub, app, rt)
}
}
