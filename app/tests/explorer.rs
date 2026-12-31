//! The Explorer on the real hub link (`drgnx::explorer`): the project's root listed with a watch, and a change of the bus
//! store `explorer` listing the folder again. test-pattern: real socket (the stub hub of `erindi::stub`); the hub's
//! answers are fixed by the test and its bus changes pushed as the hub would.

use drgnx::frame::{App, Changed, WindowAct};
use drgnx::link::Msg;
use drgnx::settings::Files;
use erindi::stub::Stub;
use serde_json::{Value, json};
use skel::event::{PointerEv, Record, ShellEvent};

use crate::common;
use crate::pane::read_done;
use std::os::fd::AsFd;
use std::path::{Path, PathBuf};

/// A project in DIR over a stub hub, its root answered with ROOT_IS, listed and drawn. The test answers every later
/// request itself.
pub(crate) fn opened(
    b: &saman::Blocking,
    rt: &saman::Executor,
    dir: &Path,
    root_is: Value,
) -> (Wire, App, PathBuf) {
    let mut stub = Wire::start(rt);
    stub.hold("explorer/list");
    let root = dir.join("proj");
    eitri::fs::create_dir_all(b, &root).unwrap();
    let root = eitri::fs::canonicalize(b, root).unwrap();
    let mut app = app_at(b, rt, dir, stub.socket());
    common::configure(&mut app, 1, (1440, 900));
    assert!(common::draw(&mut app, b, 1), "the first frame");
    app.open_now(b, &root).unwrap();
    common::draw(&mut app, b, 1);
    answered(b, rt, &mut stub, &mut app, &root, Some(root_is));
    (stub, app, root)
}

/// A listing with the folders DIRS and then the files FILES.
pub(crate) fn tree(dirs: &[&str], files: &[&str]) -> Value {
    let entry = |n: &&str, folder| json!({"name": n, "folder": folder});
    let entries: Vec<Value> = dirs
        .iter()
        .map(|n| entry(n, true))
        .chain(files.iter().map(|n| entry(n, false)))
        .collect();
    json!({"total": entries.len(), "entries": entries})
}

/// The middle of the row that says NAME; a click on it.
pub(crate) fn click_row(b: &saman::Blocking, app: &mut App, name: &str) {
    let at = common::middle(app, 1, name);
    common::click(app, b, 1, at);
}

/// Click the last block that says NAME (a field above the rows may say it too).
fn click_last(b: &saman::Blocking, app: &mut App, name: &str) {
    let r = app
        .window_boxes(1)
        .iter()
        .rfind(|x| x.text == name)
        .unwrap_or_else(|| panic!("no {name}"))
        .rect;
    let at = (r.x.0 + r.w.0 / 2.0, r.y.0 + r.h.0 / 2.0);
    common::click(app, b, 1, at);
}

/// The top and bottom of the Explorer's list in window 1.
fn list_view(app: &mut App) -> (f32, f32) {
    let r = app
        .window_boxes(1)
        .into_iter()
        .find(|x| x.kind == "list" && x.rect.x.0 < 254.0)
        .expect("the Explorer's list")
        .rect;
    (r.y.0, r.y.0 + r.h.0)
}

/// The top and bottom of the tree row that says NAME: rows are 26 px, their text is in the middle.
fn row_edges(app: &mut App, name: &str) -> Option<(f32, f32)> {
    app.window_boxes(1)
        .into_iter()
        .find(|x| x.text == name && x.rect.x.0 < 254.0)
        .map(|x| {
            let middle = x.rect.y.0 + x.rect.h.0 / 2.0;
            (middle - 13.0, middle + 13.0)
        })
}

/// The left edge of the icon of the tree row that says NAME: the last icon before the name (a chevron stands before it).
fn icon_x(app: &mut App, name: &str) -> f32 {
    let (top, bottom) =
        row_edges(app, name).unwrap_or_else(|| panic!("no row {name}: {}", app.window_text(1)));
    let boxes = app.window_boxes(1);
    let text = boxes.iter().find(|x| x.text == name && x.rect.x.0 < 254.0);
    let left_of = text.expect("the name").rect.x.0;
    boxes
        .iter()
        .filter(|x| {
            let middle = x.rect.y.0 + x.rect.h.0 / 2.0;
            x.kind == "icon" && x.rect.x.0 < left_of && middle > top && middle < bottom
        })
        .map(|x| x.rect.x.0)
        .fold(0.0, f32::max)
}

fn key_named(b: &saman::Blocking, app: &mut App, n: lykill::Named) {
    common::key(
        app,
        b,
        1,
        lykill::KeyEvent::plain(lykill::KeyCode::Named(n)),
    );
}

/// The centre shows the tab of the file NAME, a file of the project's root. NAME is path text, as a listing gives it.
fn tab_shows(app: &mut App, name: &str) -> bool {
    let shown = runstav::path_text::shown(name);
    holds(app, name) && app.window_text(1).matches(&*shown).count() > 1
}

/// A tab shows the file NAME of the project's root.
pub(crate) fn holds(app: &App, name: &str) -> bool {
    let name = runstav::path_text::decode(name);
    app.project()
        .is_some_and(|p| app.pane_state(&p.root().join(name)).is_some())
}

/// Answer the next `explorer/list` of DIR with ANSWER (none: an error), and let the editor take it.
fn answered(
    b: &saman::Blocking,
    rt: &saman::Executor,
    stub: &mut Wire,
    app: &mut App,
    dir: &Path,
    answer: Option<Value>,
) {
    let want = dir.to_string_lossy().into_owned();
    let request = rt.drive(take(stub, &format!("a listing of {want}"), |r| {
        r["method"] == "explorer/list" && r["params"]["dir"] == want.as_str()
    }));
    match answer {
        Some(a) => stub.push(&json!({"id": request["id"], "result": a})),
        None => stub.push(&json!({"id": request["id"], "error": {"code": "internal", "message": "no such folder"}})),
    }
    rt.drive(told_listed(b, app));
    common::turn(app, b, 1);
}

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

pub(crate) fn pool() -> saman::Executor {
    saman::Executor::new(1).unwrap()
}

pub(crate) fn app_at(
    b: &saman::Blocking,
    rt: &saman::Executor,
    dir: &Path,
    socket: PathBuf,
) -> App {
    let mut app = app_without_window(b, rt, dir, socket);
    app.add_window(1, (1024, 768), 120);
    app
}

/// An app over the hub at SOCKET with its settings in DIR, started as the program starts it (`drgnx::run`): the test adds
/// its window.
pub(crate) fn app_without_window(
    b: &saman::Blocking,
    rt: &saman::Executor,
    dir: &Path,
    socket: PathBuf,
) -> App {
    let pool = rt.handle();
    let hub = erindi::Hub::open_at(socket, erindi::Opts::default(), &pool);
    let mut app = App::open(b, &Files::in_dir(dir), hub, pool).unwrap();
    app.start_chrome(b, drgnx::chrome::Mode::Overrides(dir.join("chrome")))
        .unwrap();
    app
}

pub(crate) async fn woken(app: &App) {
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
pub(crate) async fn told_listed(b: &saman::Blocking, app: &mut App) {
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
pub(crate) struct Wire {
    stub: Stub,
    queue: Vec<Value>,
}

impl Wire {
    pub(crate) fn start(rt: &saman::Executor) -> Wire {
        Wire {
            stub: rt.block_on(Stub::start(false)),
            queue: Vec::new(),
        }
    }

    /// The next request is here; [`Wire::waiting`] counts it.
    pub(crate) async fn arrives(&mut self) {
        let r = self.stub.next().await;
        self.queue.push(r);
    }

    /// How many requests of METHOD are here that no wait took.
    pub(crate) fn waiting(&mut self, method: &str) -> usize {
        while let Some(r) = self.stub.try_next() {
            self.queue.push(r);
        }
        self.queue.iter().filter(|r| r["method"] == method).count()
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

/// The hub drops the connection, and the link comes back while the app takes no turn: at its next one it has seen
/// neither. It returns when the new connection subscribed, so the link is ready again. Requests of the connection that
/// was dropped are forgotten.
pub(crate) fn lose_unseen(rt: &saman::Executor, wire: &mut Wire) {
    wire.queue.clear();
    while wire.stub.try_next().is_some() {}
    wire.stub.drop_connection();
    rt.drive(until(wire, "bus/subscribe"));
}

/// The next request of METHOD.
pub(crate) async fn until(wire: &mut Wire, method: &str) -> Value {
    take(wire, &format!("a `{method}` request"), |r| {
        r["method"] == method
    })
    .await
}

// A folder of thousands shows in two windows of one project: the rows are built once for both, and one change of the
// folder asks one listing.
#[test]
fn a_large_folder_in_two_windows_is_listed_and_built_once() {
    saman::entry(|b| {
        let rt = pool();
        let dir = tempfile::tempdir().unwrap();
        let names: Vec<String> = (0..2_000).map(|i| format!("file-{i:05}.rs")).collect();
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        let big = tree(&[], &names);
        let (mut stub, mut app, root) = opened(b, &rt, dir.path(), tree(&[], &["a"]));
        app.add_window(2, (1440, 900), 120);
        common::configure(&mut app, 2, (1440, 900));
        common::turn(&mut app, b, 1);
        stub.push(&json!({"event": "bus/change", "data": {
            "store": "explorer", "instance_id": "i1", "version": 1,
            "delta": {"kind": "folders", "dirs": [root.to_string_lossy()]}}}));
        rt.block_on(told(b, &mut app, |m| {
            matches!(m, Msg::Folders(_) | Msg::FoldersResync)
        }));
        common::turn(&mut app, b, 1);
        let work = app.explorer_work();
        answered(b, &rt, &mut stub, &mut app, &root, Some(big));
        for os in [1, 2] {
            common::draw(&mut app, b, os);
            assert!(app.window_text(os).contains("file-00000.rs"), "window {os}");
        }
        assert_eq!(app.explorer_work() - work, 2_000);
        assert_eq!(stub.waiting("explorer/list"), 0, "one change, one listing");
        drop(app);
    })
    .unwrap();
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

pub(crate) fn listing(names: &[&str]) -> Value {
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
    assert!(app.open_now(b, &root).unwrap().redraws());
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
        common::acts(),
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
    assert!(app.open_now(b, dir.path()).unwrap().redraws());
    assert!(app.commit(b).is_none(), "no frame while one waits");
    assert!(app.frame_in_flight(1));
    // once its frame callback came, the window is free and the change is drawn
    common::shown(&mut app, 1);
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
    assert!(app.open_now(b, &root).unwrap().redraws());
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
    // the folder `sub` is the project; the folder above has a `.git`, and `file.open` must not leave `sub` for it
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
    assert!(app.open_now(b, &sub).unwrap().redraws());
    common::draw(&mut app, b, 1);
    rt.block_on(told_listed(b, &mut app));
    assert_eq!(app.project().unwrap().root(), sub);
    // the palette: `file.open` asks for a file, so the palette closes and the files light
    ask_for_a_file(b, &mut app);
    assert_eq!(app.picking().as_deref(), Some("File"));
    // the click on the file's row, found by moving down the dock's column (a click on no lit row ends the pick, so it
    // is asked again)
    let mut y = 40.0;
    while !tab_shows(&mut app, "only.rs") && y < 800.0 {
        if app.picking().is_none() {
            ask_for_a_file(b, &mut app);
        }
        common::click(&mut app, b, 1, (120.0, y));
        y += 6.0;
    }
    assert_eq!(app.picking(), None, "a click on the Explorer's file row gave it");
    assert!(tab_shows(&mut app, "only.rs"), "`file.open` ran with the file clicked: {}", app.window_text(1));
    assert_eq!(app.project().unwrap().root(), sub, "the project stays");
    (stub, app, rt)
}

fn a_click_on_a_file_shows_it_in_the_preview_tab(b) {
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
    app.open_now(b, &root).unwrap();
    common::draw(&mut app, b, 1);
    rt.block_on(told_listed(b, &mut app));

    let mut y = 40.0;
    while !holds(&app, "only.rs") && y < 800.0 {
        common::click(&mut app, b, 1, (120.0, y));
        y += 6.0;
    }
    assert!(tab_shows(&mut app, "only.rs"), "{}", app.window_text(1));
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
    app.open_now(b, &root).unwrap();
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
    assert!(app.open_now(b, &root).unwrap().redraws());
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

// Proves: the status bar shows the branch that the listing of the project's own folder says, and follows it: another
// branch, the commit of a checkout with none, and nothing in a folder of no repository. A listing of another folder and one
// that fails say nothing.
fn the_status_bar_shows_the_branch_that_the_hub_says(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let on = |head: Value| {
        let mut tree = tree(&["src"], &["a.rs"]);
        tree["head"] = head;
        tree
    };
    let main = json!({"branch": "main", "ahead": 2, "behind": 0});
    let (mut stub, mut app, root) = opened(b, &rt, dir.path(), on(main));
    app.add_window(2, (1440, 900), 120);
    common::configure(&mut app, 2, (1440, 900));
    common::turn(&mut app, b, 1);
    for os in [1, 2] {
        assert!(app.place_of(os, "branch").is_some(), "window {os}");
        let text = app.window_text(os);
        assert!(text.contains("main") && text.contains("\u{2191}2"), "{text}");
    }
    // the listing of a folder inside is of the folder, not of the project
    click_row(b, &mut app, "src");
    let inside = on(json!({"branch": "another", "ahead": 0, "behind": 0}));
    answered(b, &rt, &mut stub, &mut app, &root.join("src"), Some(inside));
    assert!(app.window_text(1).contains("main"), "{}", app.window_text(1));
    let mut version = 0;
    let mut becomes = |stub: &mut Wire, app: &mut App, is: Option<Value>| {
        version += 1;
        stub.push(&json!({"event": "bus/change", "data": {
            "store": "explorer", "instance_id": "i1", "version": version,
            "delta": {"kind": "folders", "dirs": [root.to_string_lossy()]}}}));
        rt.block_on(told(b, app, |m| matches!(m, Msg::Folders(_) | Msg::FoldersResync)));
        common::turn(app, b, 1);
        answered(b, &rt, stub, app, &root, is);
        app.place_of(1, "branch").map(|_| app.window_text(1))
    };
    let next = json!({"branch": "fix/the-row", "ahead": 0, "behind": 0});
    let text = becomes(&mut stub, &mut app, Some(on(next))).expect("the branch");
    assert!(text.contains("fix/the-row") && !text.contains("\u{2191}"), "{text}");
    let failed = becomes(&mut stub, &mut app, None);
    assert!(failed.is_some_and(|text| text.contains("fix/the-row")), "the last one stays");
    let none = json!({"commit": "3f2a91c", "ahead": 0, "behind": 0});
    let text = becomes(&mut stub, &mut app, Some(on(none))).expect("a commit is checked out");
    assert!(text.contains("3f2a91c") && !text.contains("fix/the-row"), "{text}");
    let says = app.role_and_name_of(1, "branch").map(|(_, name)| name);
    assert_eq!(says.as_deref(), Some("No branch, commit 3f2a91c"));
    let again = json!({"branch": "main", "ahead": 0, "behind": 0});
    assert!(becomes(&mut stub, &mut app, Some(on(again))).is_some());
    let plain = tree(&[], &["a.rs"]);
    assert_eq!(becomes(&mut stub, &mut app, Some(plain)), None, "no repository");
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
    assert!(app.open_now(b, &root).unwrap().redraws());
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
    app.open_now(b, &root).unwrap();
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
    // the project's name is in the title row, not here
    assert_eq!(head.title, "Explorer");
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
    app.open_now(b, &root).unwrap();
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
    assert!(tab_shows(&mut app, "frame.rs"), "{}", app.window_text(1));
    // Esc ends the filter: every row is back and the field goes
    common::key(&mut app, b, 1, press(lykill::Named::Escape));
    assert_eq!(lines(&mut app), ["> fresh", "  gateway.rs", "  frame.rs"]);
    assert!(!app.explorer_head().unwrap().filtering);
    // a filter with no match says so
    app.run_id(b, 1, "explorer.filter", serde_json::Value::Null);
    common::turn(&mut app, b, 1);
    common::type_keys(&mut app, b, 1, "zz");
    assert!(lines(&mut app).is_empty(), "the words are no row");
    assert_eq!(app.explorer_head().unwrap().none, "No file matches.");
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
    app.open_now(b, &root).unwrap();
    rt.block_on(told(b, &mut app, is_listed));
    common::configure(&mut app, 1, (1440, 900));
    common::draw(&mut app, b, 1);
    // the head's buttons
    common::press(&mut app, b, 1, "explorer.toggle-changed", None);
    assert!(app.explorer_head().unwrap().changed_on);
    common::press(&mut app, b, 1, "explorer.toggle-changed", None);
    assert!(!app.explorer_head().unwrap().changed_on);
    common::press(&mut app, b, 1, "explorer.filter", None);
    assert!(app.explorer_head().unwrap().filtering);
    common::press(&mut app, b, 1, "file.new", None);
    let new = common::chooser().expect("New file asks the chooser");
    assert!(
        matches!(&new.ask, skel::dialog::Ask::NewFile { folder: Some(f), .. } if f == &root),
        "{:?}",
        new.ask
    );
    // one dialog at a time: the next one is asked after this one is answered
    new.answer(skel::dialog::Answer::Cancelled);
    app.poll_hub(b).unwrap();
    common::press(&mut app, b, 1, "file.open-folder", None);
    assert_eq!(common::chooser().map(|r| r.ask), Some(skel::dialog::Ask::Folder));
    // a click on a file row previews the file
    let rows = app.explorer_objects();
    let a = rows.iter().find(|(_, f)| f.name == "a.rs").unwrap().0;
    common::press(&mut app, b, 1, "file.preview", Some(a.erase()));
    assert!(tab_shows(&mut app, "a.rs"), "{}", app.window_text(1));
    // "Show all" on the row that says how many are left asks for the folder whole
    let more = rows.iter().find(|(_, f)| f.kind == "more").unwrap().0;
    common::press(&mut app, b, 1, "file.show-all", Some(more.erase()));
    let again = rt.block_on(async {
        let _first = until(&mut stub, "explorer/list").await;
        until(&mut stub, "explorer/list").await
    });
    assert_eq!(again["params"]["limit"], 20_000);
    (stub, app, rt)
}

// Proves: an input method's committed text comes into the Explorer's filter through `App::step` and the turn, and its
// preedit does not.
fn an_input_methods_text_comes_into_the_explorers_filter(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let (stub, mut app, _root) = opened(b, &rt, dir.path(), tree(&[], &["gateway.rs", "frame.rs"]));
    app.run_id(b, 1, "explorer.filter", serde_json::Value::Null);
    common::turn(&mut app, b, 1);
    // the turn after the field's first frame lets the input method compose
    common::turn(&mut app, b, 1);
    let all = lines(&mut app);
    common::compose(&mut app, b, 1, false, "fr");
    assert_eq!(lines(&mut app), all, "the preedit is not the filter's value");
    common::compose(&mut app, b, 1, true, "fr");
    let kept = lines(&mut app);
    assert!(
        kept.iter().any(|l| l.contains("frame.rs")) && !kept.iter().any(|l| l.contains("gateway.rs")),
        "{kept:?}"
    );
    (stub, app, rt)
}

// Proves: a composition stays with the field it began in. When the focus goes to another field the input method is
// turned off and on again and the old field's preedit goes; a commit of the old composition reaches no other field.
fn an_input_methods_composition_does_not_follow_the_focus_to_another_field(b) {
    use crate::common::Told;
    use lykill::{KeyCode, KeyEvent, Named};
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let (stub, mut app, _root) = opened(b, &rt, dir.path(), tree(&[], &["gateway.rs", "frame.rs"]));
    app.run_id(b, 1, "explorer.filter", serde_json::Value::Null);
    common::turn(&mut app, b, 1);
    common::turn(&mut app, b, 1);
    let all = lines(&mut app);
    common::compose(&mut app, b, 1, false, "x");
    assert_eq!(app.held_preedits(), 1);
    common::told();

    common::key(&mut app, b, 1, KeyEvent::plain(KeyCode::Named(Named::F(1))));
    common::turn(&mut app, b, 1);
    let switched: Vec<bool> = common::told()
        .iter()
        .filter_map(|t| match t {
            Told::On(1, on) => Some(*on),
            _ => None,
        })
        .collect();
    assert_eq!(switched, [false, true]);
    assert_eq!(app.held_preedits(), 0, "the filter's preedit is stale");

    // Esc closes the palette and the filter has the focus again, then the palette's commit arrives
    app.queue_key(1, KeyEvent::plain(KeyCode::Named(Named::Escape)));
    common::compose(&mut app, b, 1, true, "zz");
    assert_eq!(lines(&mut app), all, "the palette's composition ended in the filter");
    (stub, app, rt)
}

// Proves: a commit that the shell posted under the filter's field, and that is read after the focus went to the palette,
// reaches no field. The palette's own commit arrives.
fn a_commit_posted_before_the_focus_moved_reaches_no_other_field(b) {
    use lykill::{KeyCode, KeyEvent, Named};
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let (stub, mut app, _root) = opened(b, &rt, dir.path(), tree(&[], &["gateway.rs", "frame.rs"]));
    app.run_id(b, 1, "explorer.filter", serde_json::Value::Null);
    common::turn(&mut app, b, 1);
    common::turn(&mut app, b, 1);
    let filters = common::field(1);
    common::key(&mut app, b, 1, KeyEvent::plain(KeyCode::Named(Named::F(1))));
    common::turn(&mut app, b, 1);
    assert_ne!(common::field(1), filters, "the palette is another field");
    common::compose_in(&mut app, b, (1, filters), true, "qqzz");
    assert!(!app.palette_text(1).contains("qqzz"), "the filter's commit reached the palette");
    common::compose(&mut app, b, 1, true, "jjxx");
    assert!(app.palette_text(1).contains("jjxx"));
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
    app.open_now(b, &root).unwrap();
    rt.block_on(told(b, &mut app, is_listed));
    let rows = lines(&mut app);
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert!(rows[0].contains(&*root.to_string_lossy()), "{rows:?}");
    (stub, app, rt)
}

fn quick_open_and_open_a_file_open_a_tab_and_leave_the_project(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let (stub, mut app, root) = opened(b, &rt, dir.path(), tree(&[], &["one.rs", "two.rs"]));
    app.palette_set_files(Vec::new());
    ask_for_a_file(b, &mut app);
    click_row(b, &mut app, "two.rs");
    assert_eq!(app.project().map(|p| p.root().to_path_buf()), Some(root));
    assert!(tab_shows(&mut app, "two.rs"), "{}", app.window_text(1));
    assert!(app.explorer_rows().iter().any(|f| f.line().contains("one.rs")), "the tree stays");
    (stub, app, rt)
}

fn a_lit_folder_is_not_a_file_and_does_not_become_the_project(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let (stub, mut app, root) = opened(b, &rt, dir.path(), tree(&["sub"], &["one.rs"]));
    ask_for_a_file(b, &mut app);
    click_row(b, &mut app, "sub");
    assert_eq!(app.project().map(|p| p.root().to_path_buf()), Some(root));
    assert!(
        !holds(&app, "sub"),
        "a tab opened for a folder: {}",
        app.window_text(1)
    );
    (stub, app, rt)
}

fn a_folder_that_was_refused_is_listed_again_when_it_is_opened_again(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let (mut stub, mut app, root) = opened(b, &rt, dir.path(), tree(&["sub"], &[]));
    let sub = root.join("sub");
    click_row(b, &mut app, "sub");
    answered(b, &rt, &mut stub, &mut app, &sub, None);
    click_row(b, &mut app, "sub");
    click_row(b, &mut app, "sub");
    answered(b, &rt, &mut stub, &mut app, &sub, Some(listing(&["in.rs"])));
    assert!(app.window_text(1).contains("in.rs"), "{}", app.window_text(1));
    (stub, app, rt)
}

fn a_folder_that_came_back_is_listed_again(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let (mut stub, mut app, root) = opened(b, &rt, dir.path(), tree(&["sub"], &[]));
    let sub = root.join("sub");
    click_row(b, &mut app, "sub");
    answered(b, &rt, &mut stub, &mut app, &sub, Some(listing(&["before.rs"])));
    let changed = |stub: &Wire, version: u64| {
        stub.push(&json!({"event": "bus/change", "data": {
            "store": "explorer", "instance_id": "i1", "version": version,
            "delta": {"kind": "folders", "dirs": [root.to_string_lossy()]}}}));
    };
    rt.block_on(take(&mut stub, "the follow of the store `explorer`", |r| {
        r["method"] == "bus/subscribe"
            && r["params"]["cursors"]
                .as_array()
                .is_some_and(|c| c.iter().any(|c| c["store"] == "explorer"))
    }));
    changed(&stub, 1);
    rt.drive(told(b, &mut app, |m| matches!(m, Msg::Folders(_))));
    answered(b, &rt, &mut stub, &mut app, &root, Some(tree(&[], &[])));
    changed(&stub, 2);
    rt.drive(told(b, &mut app, |m| matches!(m, Msg::Folders(_))));
    answered(b, &rt, &mut stub, &mut app, &root, Some(tree(&["sub"], &[])));
    answered(b, &rt, &mut stub, &mut app, &sub, Some(listing(&["after.rs"])));
    assert!(app.window_text(1).contains("after.rs"), "{}", app.window_text(1));
    (stub, app, rt)
}

// A name that is not UTF-8 comes from the hub with each such byte as NUL and two hex digits. This proves that the
// editor shows such a name as text, sends the folder's own name back to list and to close it, takes a change of it
// from the bus, and opens such a file in a tab that shows its name as text.
fn a_name_that_is_not_utf8_is_shown_and_opens_and_closes_under_its_own_path(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let (mut stub, mut app, root) = opened(b, &rt, dir.path(), tree(&["d\u{0}E9"], &["f\u{0}E9.txt"]));
    let sub = root.join("d\u{0}E9");
    click_row(b, &mut app, "d\u{FFFD}");
    answered(b, &rt, &mut stub, &mut app, &sub, Some(listing(&["in.rs"])));
    assert!(app.window_text(1).contains("in.rs"), "{}", app.window_text(1));
    rt.block_on(take(&mut stub, "the follow of the store `explorer`", |r| {
        r["method"] == "bus/subscribe"
            && r["params"]["cursors"]
                .as_array()
                .is_some_and(|c| c.iter().any(|c| c["store"] == "explorer"))
    }));
    stub.push(&json!({"event": "bus/change", "data": {
        "store": "explorer", "instance_id": "i1", "version": 1,
        "delta": {"kind": "folders", "dirs": [sub.to_string_lossy()]}}}));
    rt.drive(told(b, &mut app, |m| matches!(m, Msg::Folders(_))));
    answered(b, &rt, &mut stub, &mut app, &sub, Some(listing(&["after.rs"])));
    assert!(app.window_text(1).contains("after.rs"), "{}", app.window_text(1));
    click_row(b, &mut app, "d\u{FFFD}");
    assert!(!app.window_text(1).contains("after.rs"), "the folder closed");
    click_row(b, &mut app, "f\u{FFFD}.txt");
    assert!(tab_shows(&mut app, "f\u{0}E9.txt"), "{}", app.window_text(1));
    assert!(!app.window_text(1).contains('\u{0}'), "{}", app.window_text(1));
    (stub, app, rt)
}

// Proves: git marks belong to the project, not to a window: a second window on it shows them with no second listing or
// watch, and it keeps them and takes their changes when the first window closes.
fn a_second_window_shares_the_git_marks_and_their_watch(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let marked = |git: &str| {
        json!({"total": 1, "entries": [{"name": "one.rs", "folder": false, "git": git}]})
    };
    let (mut stub, mut app, root) = opened(b, &rt, dir.path(), marked("modified"));
    let letter = |app: &mut App, l: &str| app.window_boxes(2).iter().any(|x| x.text == l);
    rt.block_on(take(&mut stub, "the follow of the store `explorer`", |r| {
        r["method"] == "bus/subscribe"
            && r["params"]["cursors"]
                .as_array()
                .is_some_and(|c| c.iter().any(|c| c["store"] == "explorer"))
    }));
    app.add_window(2, (1440, 900), 120);
    common::configure(&mut app, 2, (1440, 900));
    common::draw(&mut app, b, 2);
    assert!(letter(&mut app, "M"), "{}", app.window_text(2));
    app.window_closed(1);
    let asked_root = root.to_string_lossy().into_owned();
    for (version, git, shows) in [(1, "added", "A"), (2, "conflict", "C")] {
        stub.push(&json!({"event": "bus/change", "data": {
            "store": "explorer", "instance_id": "i1", "version": version,
            "delta": {"kind": "folders", "dirs": [asked_root.as_str()]}}}));
        rt.drive(told(b, &mut app, |m| matches!(m, Msg::Folders(_))));
        common::turn(&mut app, b, 2);
        let request = rt.drive(take(&mut stub, "the listing after the change", |r| {
            r["method"] == "explorer/list" && r["params"]["dir"] == asked_root.as_str()
        }));
        assert_eq!(request["params"]["watch"], true);
        stub.push(&json!({"id": request["id"], "result": marked(git)}));
        rt.drive(told(b, &mut app, is_listed));
        common::turn(&mut app, b, 2);
        assert!(letter(&mut app, shows), "{}", app.window_text(2));
    }
    // one listing for each change: the second window asked for none, and no watch was ended
    let mut more = std::mem::take(&mut stub.queue);
    more.extend(std::iter::from_fn(|| stub.try_next()));
    more.retain(|r| r["method"] == "explorer/list");
    assert!(more.is_empty(), "{more:?}");
    (stub, app, rt)
}

// Proves: the filter's command in one window gives the keys to that window's field and takes none of another's.
fn the_explorers_filter_takes_the_keys_of_its_own_window_only(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let (stub, mut app, _root) = opened(b, &rt, dir.path(), tree(&[], &["gateway.rs", "frame.rs"]));
    app.add_window(2, (1440, 900), 120);
    common::configure(&mut app, 2, (1440, 900));
    common::draw(&mut app, b, 2);
    app.run_id(b, 2, "explorer.filter", serde_json::Value::Null);
    common::turn(&mut app, b, 2);
    // each window has its own filter, and its own rows
    let in_window = |app: &mut App, os| -> Vec<String> {
        let rows = app.explorer_rows_in(os);
        rows.iter().map(|f| f.line()).collect()
    };
    let all = in_window(&mut app, 1);
    common::type_keys(&mut app, b, 1, "fr");
    assert_eq!(in_window(&mut app, 1), all, "window 1's keys went into the filter");
    assert_eq!(in_window(&mut app, 2), all, "window 1's keys went into the filter");
    common::type_keys(&mut app, b, 2, "fr");
    assert_eq!(in_window(&mut app, 2).len(), 1, "{:?}", in_window(&mut app, 2));
    assert_eq!(in_window(&mut app, 1), all, "the other window is not filtered");
    (stub, app, rt)
}

// Proves: the answer of an open moves the keys only from where they were at the ask: a user who went to the Explorer in
// the meantime stays there.
fn an_opens_answer_leaves_the_keys_where_the_user_went(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let (stub, mut app, root) = opened(b, &rt, dir.path(), tree(&[], &["a.rs"]));
    let file = root.join("a.rs");
    eitri::fs::write(b, &file, "a\n").unwrap();
    app.pin_file_tab(1, &file).unwrap();
    common::draw(&mut app, b, 1);
    // the user is on the file's tab: a tab that a command opened takes no keys by itself
    crate::pane::click_tab(&mut app, b, 1, "a.rs");
    assert_eq!(app.keys_in(1).map(|(p, _)| p), Some(file.clone()));
    let other = dir.path().join("other");
    eitri::fs::create_dir_all(b, &other).unwrap();
    let path = other.to_str().unwrap();
    app.open_command(1, "project.open", serde_json::json!({ "path": path }))
        .unwrap();
    // to the Explorer by its filter: its field takes the keys, and the answer must leave them there
    app.run_id(b, 1, "explorer.filter", serde_json::Value::Null);
    common::turn(&mut app, b, 1);
    assert_eq!(app.keys_in(1), None, "the user did not get to the Explorer");
    common::settle(&mut app, b);
    common::draw(&mut app, b, 1);
    assert_eq!(app.keys_in(1), None, "the answer took the keys from the Explorer");
    (stub, app, rt)
}

fn the_wheel_scrolls_the_explorer(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let files: Vec<String> = (0..100).map(|i| format!("f{i:02}.rs")).collect();
    let files: Vec<&str> = files.iter().map(String::as_str).collect();
    let (stub, mut app, _root) = opened(b, &rt, dir.path(), tree(&[], &files));
    let y = |app: &mut App| {
        app.window_boxes(1)
            .iter()
            .find(|x| x.text == "f10.rs")
            .map(|x| x.rect.y.0)
    };
    for (dy, v120) in [(100.0, 0), (0.0, 240)] {
        let before = y(&mut app).expect("the row is built");
        common::wheel(&mut app, b, 1, (100.0, before), dy, v120);
        let after = y(&mut app);
        assert!(after.is_none_or(|a| a < before - 20.0), "{dy} {v120}: {before} then {after:?}");
    }
    (stub, app, rt)
}

// Proves: the factor of a touchpad holds for a list, and many records between two frames move it as far as one of their
// sum.
fn the_touchpad_speed_and_all_records_move_a_list(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let files: Vec<String> = (0..100).map(|i| format!("f{i:02}.rs")).collect();
    let files: Vec<&str> = files.iter().map(String::as_str).collect();
    let (stub, mut app, _root) = opened(b, &rt, dir.path(), tree(&[], &files));
    let y = |app: &mut App| common::middle(app, 1, "f20.rs").1;
    let set = |app: &mut App, speed: f64| {
        let value = serde_json::json!(speed);
        let key = "ui.scroll.touchpad-speed";
        app.settings().set_override(b, key, value, None, "test").unwrap();
    };
    let at = (100.0, y(&mut app));
    set(&mut app, 1.0);
    let first = y(&mut app);
    common::wheel(&mut app, b, 1, at, 40.0, 0);
    let one = first - y(&mut app);
    assert!(one > 0.0, "it moved: {one}");
    set(&mut app, 2.0);
    let second = y(&mut app);
    common::wheel(&mut app, b, 1, at, 40.0, 0);
    let two = second - y(&mut app);
    assert!((two - 2.0 * one).abs() < 1.5, "{one} then {two}");
    // eight records with no frame between them
    let third = y(&mut app);
    for _ in 0..8 {
        let ev = skel::event::ScrollEv {
            dy: 5.0,
            ..skel::event::ScrollEv::default()
        };
        app.step(Record::new(ShellEvent::Scroll(ev), 1, 0)).unwrap();
    }
    common::turn(&mut app, b, 1);
    let many = third - y(&mut app);
    assert!((many - two).abs() < 1.5, "{many} for the sum {two}");
    (stub, app, rt)
}

fn a_click_on_a_folder_in_the_filter_closes_it_and_opens_it_again(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let (mut stub, mut app, root) = opened(b, &rt, dir.path(), tree(&["sub"], &[]));
    let sub = root.join("sub");
    click_row(b, &mut app, "sub");
    answered(b, &rt, &mut stub, &mut app, &sub, Some(listing(&["sub-file.rs"])));
    common::press(&mut app, b, 1, "explorer.filter", None);
    common::type_keys(&mut app, b, 1, "sub");
    assert!(app.window_text(1).contains("sub-file.rs"));
    // the field says `sub` too: the row is the last
    click_last(b, &mut app, "sub");
    assert!(!app.window_text(1).contains("sub-file.rs"), "{}", app.window_text(1));
    click_last(b, &mut app, "sub");
    assert!(app.window_text(1).contains("sub-file.rs"), "{}", app.window_text(1));
    (stub, app, rt)
}

fn enter_in_the_filter_opens_a_file_that_is_outside_the_built_rows(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    // more folders than the list builds: the file's row is not built
    let dirs: Vec<String> = (0..200).map(|i| format!("x-{i:02}")).collect();
    let dirs: Vec<&str> = dirs.iter().map(String::as_str).collect();
    let (stub, mut app, _root) = opened(b, &rt, dir.path(), tree(&dirs, &["x-file.rs"]));
    common::press(&mut app, b, 1, "explorer.filter", None);
    common::type_keys(&mut app, b, 1, "x");
    assert!(app.window_text(1).contains("x-file.rs"), "the selected row is shown");
    // the wheel takes the list away from the selected row, which is then not built
    let at = common::middle(&mut app, 1, "x-file.rs");
    common::wheel(&mut app, b, 1, at, -100_000.0, 0);
    assert!(!app.window_text(1).contains("x-file.rs"), "{}", app.window_text(1));
    key_named(b, &mut app, lykill::Named::Enter);
    assert!(holds(&app, "x-file.rs"), "{}", app.window_text(1));
    (stub, app, rt)
}

fn after_esc_the_list_has_the_focus(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let (stub, mut app, _root) = opened(b, &rt, dir.path(), tree(&[], &["a.rs", "b.rs"]));
    common::press(&mut app, b, 1, "explorer.filter", None);
    common::type_keys(&mut app, b, 1, "rs");
    key_named(b, &mut app, lykill::Named::Escape);
    key_named(b, &mut app, lykill::Named::Down);
    key_named(b, &mut app, lykill::Named::Enter);
    assert!(tab_shows(&mut app, "b.rs"), "{}", app.window_text(1));
    (stub, app, rt)
}

// Proves: `explorer.focus` gives the keys to the Explorer's list of its window, from a file's text and with the dock
// hidden, which shows then.
fn explorer_focus_gives_the_keys_to_the_explorer(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    for hidden in [false, true] {
        let at = dir.path().join(if hidden { "hidden" } else { "shown" });
        eitri::fs::create_dir_all(b, &at).unwrap();
        let (_stub, mut app, root) = opened(b, &rt, &at, tree(&[], &["a.rs", "b.rs"]));
        app.pin_file_tab(1, &root.join("a.rs")).unwrap();
        common::draw(&mut app, b, 1);
        crate::pane::click_tab(&mut app, b, 1, "a.rs");
        if hidden {
            app.intent(1, |d, w| {
                d.side(w, smidja::Region::Left, smidja::Vis::Hide, smidja::Origin::User)
                    .map(|_| ())
            })
            .unwrap();
            common::draw(&mut app, b, 1);
        }
        app.run_id(b, 1, "explorer.focus", serde_json::Value::Null);
        common::turn(&mut app, b, 1);
        common::draw(&mut app, b, 1);
        assert_eq!(app.keys_in(1), None, "the text kept the keys, hidden {hidden}");
        key_named(b, &mut app, lykill::Named::Down);
        key_named(b, &mut app, lykill::Named::Enter);
        assert!(tab_shows(&mut app, "b.rs"), "hidden {hidden}: {}", app.window_text(1));
    }
    ((), rt)
}

// Proves: the key of the shown view gives the keys back to the text and the panel stays; `panel.toggle` hides it and
// shows it again with the same view.
fn the_key_of_the_shown_view_again_keeps_the_panel_and_the_toggle_hides_it(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let (stub, mut app, root) = opened(b, &rt, dir.path(), tree(&[], &["a.rs"]));
    app.pin_file_tab(1, &root.join("a.rs")).unwrap();
    common::draw(&mut app, b, 1);
    crate::pane::click_tab(&mut app, b, 1, "a.rs");
    let run = |app: &mut App, id: &str| {
        app.run_id(b, 1, id, Value::Null);
        common::turn(app, b, 1);
        common::draw(app, b, 1);
    };
    run(&mut app, "explorer.focus");
    assert_eq!(app.keys_in(1), None, "the Explorer has the keys");
    run(&mut app, "explorer.focus");
    assert!(app.keys_in(1).is_some(), "the text has them again");
    assert!(app.place_of(1, "panel-title").is_some(), "the panel stays");
    run(&mut app, "panel.toggle");
    assert!(app.place_of(1, "panel-title").is_none(), "the panel is hidden");
    run(&mut app, "panel.toggle");
    assert!(app.place_of(1, "panel-title").is_some(), "it shows again");
    (stub, app, rt)
}

// Proves: the title of the panel opens the list of the views, with the row that hides the panel.
fn the_title_of_the_panel_opens_the_list_of_the_views(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let (stub, mut app, _root) = opened(b, &rt, dir.path(), tree(&[], &["a.rs"]));
    app.run_id(b, 1, "panel.views", Value::Null);
    common::turn(&mut app, b, 1);
    common::draw(&mut app, b, 1);
    let rows = app.menu_rows(1);
    assert!(
        rows.iter().any(|r| r.0 == "Hide this panel"),
        "{rows:?}"
    );
    (stub, app, rt)
}

fn a_preview_tab_that_shows_another_file_shows_its_text_and_lets_the_first_go(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let (stub, mut app, root) = opened(b, &rt, dir.path(), tree(&[], &["one.rs", "two.rs"]));
    let (one, two) = (root.join("one.rs"), root.join("two.rs"));
    eitri::fs::write(b, &one, "one").unwrap();
    eitri::fs::write(b, &two, "two").unwrap();
    click_row(b, &mut app, "one.rs");
    read_done(b, &rt, &mut app, &one);
    assert_eq!(app.window_rows(1), ["one"]);
    click_row(b, &mut app, "two.rs");
    read_done(b, &rt, &mut app, &two);
    assert_eq!(app.window_rows(1), ["two"]);
    assert_eq!(app.pane_state(&one), None, "the first file is still held");
    (stub, app, rt)
}

fn a_kept_tab_is_not_replaced_by_the_next_preview(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let (stub, mut app, root) = opened(b, &rt, dir.path(), tree(&[], &["one.rs", "two.rs"]));
    let (one, two) = (root.join("one.rs"), root.join("two.rs"));
    eitri::fs::write(b, &one, "one").unwrap();
    eitri::fs::write(b, &two, "two").unwrap();
    click_row(b, &mut app, "one.rs");
    read_done(b, &rt, &mut app, &one);
    app.run_id(b, 1, "view.keep", Value::Null);
    common::draw(&mut app, b, 1);
    click_row(b, &mut app, "two.rs");
    read_done(b, &rt, &mut app, &two);
    assert_eq!(app.pane_state(&one), Some("ready"), "the kept tab is gone");
    assert_eq!(app.window_rows(1), ["two"]);
    (stub, app, rt)
}

fn the_row_of_the_file_that_shows_is_the_marked_one(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let (stub, mut app, root) = opened(b, &rt, dir.path(), tree(&[], &["one.rs", "two.rs"]));
    let two = root.join("two.rs");
    eitri::fs::write(b, &two, "two").unwrap();
    app.run_id(b, 1, "file.open", serde_json::json!({ "path": two }));
    read_done(b, &rt, &mut app, &two);
    common::draw(&mut app, b, 1);
    assert_eq!(app.selected_explorer_row(1).as_deref(), Some("two.rs"));
    (stub, app, rt)
}

// Proves: each window marks the row of its own file: an open in window 2 leaves window 1's mark.
fn each_window_marks_the_row_of_its_own_file(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let (stub, mut app, root) = opened(b, &rt, dir.path(), tree(&[], &["one.rs", "two.rs"]));
    let (one, two) = (root.join("one.rs"), root.join("two.rs"));
    eitri::fs::write(b, &one, "one").unwrap();
    eitri::fs::write(b, &two, "two").unwrap();
    app.run_id(b, 1, "file.open", serde_json::json!({ "path": one }));
    read_done(b, &rt, &mut app, &one);
    app.add_window(2, (1440, 900), 120);
    common::configure(&mut app, 2, (1440, 900));
    common::draw(&mut app, b, 2);
    app.run_id(b, 2, "file.open", serde_json::json!({ "path": two }));
    read_done(b, &rt, &mut app, &two);
    common::draw(&mut app, b, 1);
    common::draw(&mut app, b, 2);
    assert_eq!(app.selected_explorer_row(2).as_deref(), Some("two.rs"));
    assert_eq!(app.selected_explorer_row(1).as_deref(), Some("one.rs"));
    (stub, app, rt)
}

// Proves: in a split window the marked row stays with the file of the group worked in last when the focus goes to the
// Explorer's dock.
fn the_marked_row_of_a_split_window_stays_with_the_group_worked_in_last(b) {
    use smidja::{FocusTarget, Origin, Region};
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let (stub, mut app, root) = opened(b, &rt, dir.path(), tree(&[], &["one.rs", "two.rs"]));
    let (one, two) = (root.join("one.rs"), root.join("two.rs"));
    eitri::fs::write(b, &one, "one").unwrap();
    eitri::fs::write(b, &two, "two").unwrap();
    app.run_id(b, 1, "file.open", serde_json::json!({ "path": one }));
    read_done(b, &rt, &mut app, &one);
    app.split_file_tab(1, &one).unwrap();
    app.run_id(b, 1, "file.open", serde_json::json!({ "path": two }));
    read_done(b, &rt, &mut app, &two);
    common::draw(&mut app, b, 1);
    assert_eq!(app.selected_explorer_row(1).as_deref(), Some("two.rs"));
    app.intent(1, |d, w| {
        d.focus(w, FocusTarget::Region(Region::Left), Origin::User)
    })
    .expect("the Explorer's dock takes the focus");
    common::draw(&mut app, b, 1);
    assert_eq!(app.selected_explorer_row(1).as_deref(), Some("two.rs"));
    (stub, app, rt)
}

fn a_file_in_a_closed_folder_marks_the_folder_and_leaves_it_closed(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let (mut stub, mut app, root) = opened(b, &rt, dir.path(), tree(&["docs"], &["one.rs"]));
    let docs = root.join("docs");
    eitri::fs::create_dir_all(b, &docs).unwrap();
    let inside = docs.join("a.rs");
    let top = root.join("one.rs");
    for file in [&inside, &top] {
        eitri::fs::write(b, file, "x").unwrap();
    }
    app.run_id(b, 1, "file.open", serde_json::json!({ "path": top }));
    read_done(b, &rt, &mut app, &top);
    common::draw(&mut app, b, 1);
    assert_eq!(app.selected_explorer_row(1).as_deref(), Some("one.rs"));
    // the file that shows next is in a closed folder: the mark of the one before goes, the folder holds the soft mark
    app.run_id(b, 1, "file.open", serde_json::json!({ "path": inside }));
    read_done(b, &rt, &mut app, &inside);
    common::draw(&mut app, b, 1);
    assert_eq!(app.selected_explorer_row(1), None);
    assert_eq!(app.marked_folder_rows(), ["docs"]);
    // the folder opens: the mark goes to the file
    click_row(b, &mut app, "docs");
    answered(b, &rt, &mut stub, &mut app, &docs, Some(tree(&[], &["a.rs"])));
    assert_eq!(app.selected_explorer_row(1).as_deref(), Some("a.rs"));
    assert!(app.marked_folder_rows().is_empty());
    // another tab is active: the mark goes with it
    app.run_id(b, 1, "file.open", serde_json::json!({ "path": top }));
    common::draw(&mut app, b, 1);
    assert_eq!(app.selected_explorer_row(1).as_deref(), Some("one.rs"));
    // a file outside the project marks nothing
    let outside = dir.path().join("outside.rs");
    eitri::fs::write(b, &outside, "x").unwrap();
    app.run_id(b, 1, "file.open", serde_json::json!({ "path": outside }));
    read_done(b, &rt, &mut app, &outside);
    common::draw(&mut app, b, 1);
    assert_eq!(app.selected_explorer_row(1), None);
    assert!(app.marked_folder_rows().is_empty());
    (stub, app, rt)
}

// Proves: a file that shows before its row exists is marked when the row comes with no word from the hub (a folder
// whose listing was kept opens again), and each window marks its own file.
fn a_row_that_comes_from_a_kept_listing_is_marked_in_each_window(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let (mut stub, mut app, root) = opened(b, &rt, dir.path(), tree(&["docs"], &["one.rs"]));
    let docs = root.join("docs");
    eitri::fs::create_dir_all(b, &docs).unwrap();
    let (first, second) = (docs.join("a.rs"), docs.join("b.rs"));
    for file in [&first, &second] {
        eitri::fs::write(b, file, "x").unwrap();
    }
    click_row(b, &mut app, "docs");
    answered(b, &rt, &mut stub, &mut app, &docs, Some(tree(&[], &["a.rs", "b.rs"])));
    click_row(b, &mut app, "docs");
    app.run_id(b, 1, "file.open", serde_json::json!({ "path": first }));
    read_done(b, &rt, &mut app, &first);
    app.add_window(2, (1440, 900), 120);
    common::configure(&mut app, 2, (1440, 900));
    common::draw(&mut app, b, 2);
    app.run_id(b, 2, "file.open", serde_json::json!({ "path": second }));
    read_done(b, &rt, &mut app, &second);
    assert_eq!(app.marked_folder_rows(), ["docs"]);
    // the folder opens from its kept listing: no message of the hub follows. Each window opens its own
    click_row(b, &mut app, "docs");
    let at = common::middle(&mut app, 2, "docs");
    common::click(&mut app, b, 2, at);
    assert_eq!(app.selected_explorer_row(1).as_deref(), Some("a.rs"));
    assert_eq!(app.selected_explorer_row(2).as_deref(), Some("b.rs"));
    assert!(app.marked_folder_rows().is_empty());
    (stub, app, rt)
}

fn another_project_ends_the_watches_of_the_old_one(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let (mut stub, mut app, root) = opened(b, &rt, dir.path(), tree(&[], &["one.rs"]));
    let other = dir.path().join("other");
    eitri::fs::create_dir_all(b, &other).unwrap();
    app.open_now(b, &other).unwrap();
    let old = root.to_string_lossy().into_owned();
    rt.block_on(take(&mut stub, "the end of the old root's watch", |r| {
        r["method"] == "explorer/list"
            && r["params"]["dir"] == old.as_str()
            && r["params"]["watch"] == false
    }));
    (stub, app, rt)
}

fn a_row_that_a_click_does_nothing_on_has_no_hover_surface(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let (mut stub, mut app, root) = opened(b, &rt, dir.path(), tree(&["docs"], &["one.rs"]));
    click_row(b, &mut app, "docs");
    let docs = root.join("docs");
    answered(b, &rt, &mut stub, &mut app, &docs, Some(tree(&[], &[])));
    let over = |app: &mut App, at: (f32, f32)| {
        let ev = PointerEv {
            x: f64::from(at.0),
            y: f64::from(at.1),
            button: 0,
            state: 0,
        };
        app.step(Record::new(ShellEvent::PointerMotion(ev), 1, 0))
            .unwrap()
    };
    let file = common::middle(&mut app, 1, "one.rs");
    assert_ne!(over(&mut app, file), Changed::Nothing, "a file's row shows the hover");
    over(&mut app, (900.0, 500.0));
    common::draw(&mut app, b, 1);
    let note = common::middle(&mut app, 1, "This folder is empty.");
    assert_eq!(over(&mut app, note), Changed::Nothing, "a note has no hover");
    (stub, app, rt)
}

fn a_click_that_moves_in_its_row_runs_the_row(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let (stub, mut app, _root) = opened(b, &rt, dir.path(), tree(&[], &["one.rs", "two.rs"]));
    let (x, y) = common::middle(&mut app, 1, "one.rs");
    // the icon stands before the name
    common::drag(&mut app, b, 1, (x - 30.0, y), (x, y));
    assert!(tab_shows(&mut app, "one.rs"), "icon to name: {}", app.window_text(1));
    let (x, y) = common::middle(&mut app, 1, "two.rs");
    common::drag(&mut app, b, 1, (x, y), (230.0, y));
    assert!(tab_shows(&mut app, "two.rs"), "name to the row's empty part: {}", app.window_text(1));
    (stub, app, rt)
}

fn a_click_from_a_rows_label_to_its_icon_runs_the_row(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let mut app = app_at(b, &rt, dir.path(), dir.path().join("none.sock"));
    common::configure(&mut app, 1, (1440, 900));
    common::draw(&mut app, b, 1);
    let label = app
        .window_boxes(1)
        .into_iter()
        .find(|x| x.text == "Open folder\u{2026}")
        .unwrap_or_else(|| panic!("{}", app.window_text(1)))
        .rect;
    let y = label.y.0 + label.h.0 / 2.0;
    common::chooser();
    common::drag(&mut app, b, 1, (label.x.0 + 5.0, y), (label.x.0 - 14.0, y));
    assert!(common::chooser().is_some(), "{}", app.window_text(1));
    (app, rt)
}

fn folders_two_levels_below_a_folder_that_came_back_are_listed_again(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let (mut stub, mut app, root) = opened(b, &rt, dir.path(), tree(&["sub"], &[]));
    let (sub, deep) = (root.join("sub"), root.join("sub").join("deep"));
    click_row(b, &mut app, "sub");
    answered(b, &rt, &mut stub, &mut app, &sub, Some(tree(&["deep"], &["mid.rs"])));
    click_row(b, &mut app, "deep");
    answered(b, &rt, &mut stub, &mut app, &deep, Some(listing(&["before.rs"])));
    let changed = |stub: &Wire, version: u64| {
        stub.push(&json!({"event": "bus/change", "data": {
            "store": "explorer", "instance_id": "i1", "version": version,
            "delta": {"kind": "folders", "dirs": [root.to_string_lossy()]}}}));
    };
    rt.block_on(take(&mut stub, "the follow of the store `explorer`", |r| {
        r["method"] == "bus/subscribe"
            && r["params"]["cursors"]
                .as_array()
                .is_some_and(|c| c.iter().any(|c| c["store"] == "explorer"))
    }));
    changed(&stub, 1);
    rt.drive(told(b, &mut app, |m| matches!(m, Msg::Folders(_))));
    answered(b, &rt, &mut stub, &mut app, &root, Some(tree(&[], &[])));
    changed(&stub, 2);
    rt.drive(told(b, &mut app, |m| matches!(m, Msg::Folders(_))));
    answered(b, &rt, &mut stub, &mut app, &root, Some(tree(&["sub"], &[])));
    answered(b, &rt, &mut stub, &mut app, &sub, Some(tree(&["deep"], &["mid.rs"])));
    answered(b, &rt, &mut stub, &mut app, &deep, Some(listing(&["after.rs"])));
    assert!(app.window_text(1).contains("after.rs"), "{}", app.window_text(1));
    (stub, app, rt)
}

fn a_row_below_the_view_comes_to_the_bottom_edge_whole(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let files: Vec<String> = (0..100).map(|i| format!("f{i:02}.rs")).collect();
    let files: Vec<&str> = files.iter().map(String::as_str).collect();
    let (stub, mut app, _root) = opened(b, &rt, dir.path(), tree(&[], &files));
    click_row(b, &mut app, "f00.rs");
    for _ in 0..40 {
        key_named(b, &mut app, lykill::Named::Down);
    }
    let view = list_view(&mut app);
    let (top, bottom) = row_edges(&mut app, "f40.rs").expect("the selected row is built");
    assert!(top >= view.0 && bottom <= view.1 + 1.0, "{top}..{bottom} in {view:?}");
    assert!(view.1 - bottom <= 2.0, "it stands at the bottom edge: {bottom} in {view:?}");
    (stub, app, rt)
}

fn no_key_filter_resize_or_wheel_leaves_room_below_the_last_row(b) {
    use lykill::Named::{Backspace, Down, End, Escape, Home, PageDown, PageUp, Up};
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let files: Vec<String> = (0..100).map(|i| format!("f{i:02}.rs")).collect();
    let files: Vec<&str> = files.iter().map(String::as_str).collect();
    let (stub, mut app, _root) = opened(b, &rt, dir.path(), tree(&[], &files));
    click_row(b, &mut app, "f00.rs");
    // a fixed sequence: a failure names its step, and comes again
    let mut seed: u64 = 0x5eed;
    let mut next = move |n: u64| {
        seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
        (seed >> 33) % n
    };
    for step in 0..250 {
        let op = next(9);
        match op {
            0 => key_named(b, &mut app, [Down, Up, Home][next(3) as usize]),
            1 => key_named(b, &mut app, [PageDown, PageUp, End][next(3) as usize]),
            2 | 3 => {
                let view = list_view(&mut app);
                let by = (next(1200) as f64) - 600.0;
                common::wheel(&mut app, b, 1, (100.0, view.0 + 5.0), by, 0);
            }
            4 => {
                common::configure(&mut app, 1, (1440, 300 + next(700) as i32));
                common::turn(&mut app, b, 1);
            }
            5 => {
                common::press(&mut app, b, 1, "explorer.filter", None);
                let digit = char::from(b'0' + next(10) as u8);
                common::type_keys(&mut app, b, 1, &digit.to_string());
            }
            6 => key_named(b, &mut app, Backspace),
            7 => key_named(b, &mut app, Escape),
            _ => key_named(b, &mut app, End),
        }
        let view = list_view(&mut app);
        let all = app.explorer_rows().len() as f32 * 26.0;
        let edges: Vec<(f32, f32)> = app
            .window_boxes(1)
            .iter()
            .filter(|x| x.kind == "text" && x.rect.x.0 < 254.0 && x.text.ends_with(".rs"))
            .map(|x| {
                let middle = x.rect.y.0 + x.rect.h.0 / 2.0;
                (middle - 13.0, middle + 13.0)
            })
            .collect();
        if edges.is_empty() {
            continue;
        }
        let top = edges.iter().map(|r| r.0).fold(f32::MAX, f32::min);
        let bottom = edges.iter().map(|r| r.1).fold(f32::MIN, f32::max);
        assert!(top <= view.0 + 2.0, "step {step} op {op}: room above, {top} in {view:?}");
        assert!(
            all <= view.1 - view.0 || bottom >= view.1 - 2.0,
            "step {step} op {op}: room below, {bottom} in {view:?}"
        );
    }
    (stub, app, rt)
}

fn a_key_for_the_palette_builds_no_explorer_rows(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let files: Vec<String> = (0..20_000).map(|i| format!("f{i:05}.rs")).collect();
    let files: Vec<&str> = files.iter().map(String::as_str).collect();
    let (stub, mut app, _root) = opened(b, &rt, dir.path(), tree(&[], &files));
    assert!(app.explorer_work() >= 20_000, "the rows were built");
    key_named(b, &mut app, lykill::Named::F(1));
    assert!(app.palette_mode(1).is_some());
    let before = app.explorer_work();
    common::type_keys(&mut app, b, 1, "op");
    key_named(b, &mut app, lykill::Named::Down);
    assert_eq!(app.explorer_work(), before);
    (stub, app, rt)
}

fn the_wheel_works_as_soon_as_the_pointer_enters(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let files: Vec<String> = (0..100).map(|i| format!("f{i:02}.rs")).collect();
    let files: Vec<&str> = files.iter().map(String::as_str).collect();
    let (stub, mut app, _root) = opened(b, &rt, dir.path(), tree(&[], &files));
    let (x, y) = common::middle(&mut app, 1, "f10.rs");
    let at = PointerEv {
        x: f64::from(x),
        y: f64::from(y),
        ..PointerEv::default()
    };
    app.step(Record::new(ShellEvent::PointerEnter(at), 1, 0)).unwrap();
    let turned = skel::event::ScrollEv {
        dy: 100.0,
        ..skel::event::ScrollEv::default()
    };
    app.step(Record::new(ShellEvent::Scroll(turned), 1, 0)).unwrap();
    common::turn(&mut app, b, 1);
    let after = common::middle(&mut app, 1, "f10.rs").1;
    assert!(after < y - 20.0, "{y} then {after}");
    (stub, app, rt)
}

fn closing_the_window_gives_quit(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let (stub, mut app, _root) = opened(b, &rt, dir.path(), tree(&[], &[]));
    let got = common::press(&mut app, b, 1, "window.close", None);
    assert_eq!(got, Changed::Quit);
    (stub, app, rt)
}

fn a_copy_that_fails_is_a_notice(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let (mut stub, mut app, root) = opened(b, &rt, dir.path(), tree(&["sub"], &[]));
    click_row(b, &mut app, "sub");
    answered(b, &rt, &mut stub, &mut app, &root.join("sub"), None);
    common::break_clipboard();
    let before = app.notices().len();
    click_row(b, &mut app, "Copy path");
    assert_eq!(app.notices().len(), before + 1, "one notice says that the copy did not run");
    let newest = app.notices().window(0, 1).entries.into_iter().next();
    assert_eq!(
        newest.map(|e| e.notice.title).as_deref(),
        Some("Copy path did not run")
    );
    (stub, app, rt)
}

fn the_selected_file_stays_in_view_when_the_filter_ends(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let files: Vec<String> = (0..100).map(|i| format!("f{i:02}.rs")).collect();
    let files: Vec<&str> = files.iter().map(String::as_str).collect();
    let (stub, mut app, _root) = opened(b, &rt, dir.path(), tree(&[], &files));
    common::press(&mut app, b, 1, "explorer.filter", None);
    common::type_keys(&mut app, b, 1, "99");
    key_named(b, &mut app, lykill::Named::Escape);
    let view = list_view(&mut app);
    let (top, bottom) = row_edges(&mut app, "f99.rs")
        .unwrap_or_else(|| panic!("the selected row is not built: {}", app.window_text(1)));
    assert!(top >= view.0 && bottom <= view.1 + 1.0, "{top}..{bottom} in {view:?}");
    (stub, app, rt)
}

fn the_icon_of_a_child_row_stands_one_step_right_of_its_folders_icon(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let (mut stub, mut app, root) = opened(b, &rt, dir.path(), tree(&["a"], &["r.rs"]));
    click_row(b, &mut app, "a");
    let a = root.join("a");
    let under_a = tree(&["b", "e", "z"], &["d.rs"]);
    answered(b, &rt, &mut stub, &mut app, &a, Some(under_a));
    click_row(b, &mut app, "b");
    answered(b, &rt, &mut stub, &mut app, &a.join("b"), Some(tree(&[], &["c.rs"])));
    click_row(b, &mut app, "e");
    answered(b, &rt, &mut stub, &mut app, &a.join("e"), Some(tree(&[], &[])));
    click_row(b, &mut app, "z");
    answered(b, &rt, &mut stub, &mut app, &a.join("z"), None);
    let top = icon_x(&mut app, "a");
    assert_eq!(icon_x(&mut app, "r.rs"), top, "a file of the root");
    for name in ["b", "d.rs", "e", "z"] {
        assert_eq!(icon_x(&mut app, name), top + 16.0, "{name}");
    }
    assert_eq!(icon_x(&mut app, "c.rs"), top + 32.0);
    assert_eq!(icon_x(&mut app, "This folder is empty."), top + 32.0);
    let refused = app
        .window_boxes(1)
        .into_iter()
        .find(|x| x.text == "circle-alert")
        .expect("the refused folder's box");
    assert!(refused.rect.x.0 > top + 32.0, "{:?}", refused.rect);
    (stub, app, rt)
}
}
