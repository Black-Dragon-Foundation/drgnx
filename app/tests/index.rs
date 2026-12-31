//! The open project's index (`drgnx::index`): its typed state read from the hub and followed on the bus, and its controls
//! as commands. test-pattern: real socket (the stub hub of `erindi::stub`); the UI's modal is a presenter that answers at once.

use drgnx::frame::{App, Changed};
use drgnx::index::{Held, Missing, View};
use drgnx::link::Msg;
use drgnx::settings::Files;
use erindi::stub::Stub;
use runstav::methods::search::{IndexState, PauseWhy};
use serde_json::{Value, json};
use std::os::fd::AsFd;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use straumr::{Cursor, StoreId};

const W: u64 = 1;
const STORE: &str = "hrafn-state/abc";

/// Each test is a sync body on the test's own thread, which holds the blocking token B (`saman::entry`), as the editor's
/// UI thread does. The app's pool is a runtime of the test's own (`pool`), and the body waits on it only for what it
/// awaits. The body ends with what it made, the apps before their pool, dropped in that order.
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

/// The pool an app's hub link runs on.
fn pool() -> saman::Executor {
    saman::Executor::new(1).unwrap()
}

fn app_at(b: &saman::Blocking, rt: &saman::Executor, dir: &Path, socket: PathBuf) -> App {
    let pool = rt.handle();
    let hub = erindi::Hub::open_at(socket, erindi::Opts::default(), &pool);
    let mut app = App::open(b, &Files::in_dir(dir), hub, pool).unwrap();
    app.add_window(W, (1024, 768), 120);
    app
}

/// Waits until the hub link has told the UI thread something.
async fn woken(app: &App) {
    let fd = app.inbox_fd().as_fd().try_clone_to_owned().unwrap();
    tokio::net::UnixStream::from_std(std::os::unix::net::UnixStream::from(fd))
        .unwrap()
        .readable()
        .await
        .unwrap();
}

/// Waits for the hub link to tell the UI thread the message WANT accepts (the index's read, not the hub's state that may
/// come first). Every message on the way is handled as the run loop handles it. One bound for the whole wait: a link that
/// never says it fails the test in seconds.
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

/// The index's read.
fn is_read(m: &Msg) -> bool {
    matches!(m, Msg::Index(_))
}

/// The next request of METHOD (the ones before it are dropped).
async fn until(stub: &mut Stub, method: &str) -> Value {
    // one bound: a request that never comes fails the test with its name, never a wait with no end
    stund::timeout(std::time::Duration::from_secs(10), async {
        loop {
            let r = stub.next().await;
            if r["method"] == method {
                return r;
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("the hub stub never got a `{method}` request"))
}

/// The next request that is the index's: the Explorer's (`explorer/list`, the follow of its bus store) is the Explorer's own
/// test's (`tests/explorer.rs`), and the start page's (`status`) is the start page's. They arrive in no fixed order beside
/// the index's.
async fn next_index(stub: &mut Stub) -> Value {
    stund::timeout(std::time::Duration::from_secs(10), async {
        loop {
            let r = stub.next().await;
            if !is_other(&r) {
                return r;
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("the hub stub never got a request of the index's"))
}

/// A request that is not the index's: the Explorer's listing, the rows of the Agents panel, the start page's read of the
/// hub's status, the reads of the language packs, or a subscription (the link sends every followed store's cursor again
/// each time a store joins, so the store the index follows may be any of its cursors).
fn is_other(r: &Value) -> bool {
    let others = [
        "explorer/list",
        "agents/rows",
        "status",
        "bus/subscribe",
        "packs/list",
        "settings/get",
        // Source Control's count in the status bar, and the terminals that wait
        "git/changes",
        "git/log",
        "term/list",
        // the breakpoints and sessions of the project, and the extensions that it misses. `debug/configs` is not here:
        // a change of the root must not ask for it while Run and Debug is closed
        "debug/state",
        "extensions/missing",
    ];
    others.iter().any(|m| r["method"] == *m)
}

/// Whether the request R subscribes to STORE (among its cursors).
fn follows(r: &Value, store: &str) -> bool {
    r["method"] == "bus/subscribe"
        && r["params"]["cursors"]
            .as_array()
            .is_some_and(|c| c.iter().any(|c| c["store"] == store))
}

/// No more of the index's requests wait (the others are left out).
fn no_more_index(stub: &mut Stub) -> bool {
    while let Some(r) = stub.try_next() {
        if !is_other(&r) {
            return false;
        }
    }
    true
}

/// `search/status`'s answer with STATE.
fn status(state: Value, files: u64) -> Value {
    json!({
        "id": "abc", "files": files, "chunks": files * 3, "per_class": [], "coverage_errors": [],
        "lag": {"model": null, "chunks_total": 0, "chunks_behind": 0, "files_behind": 0, "dirty_files": 0, "built_from": "x"},
        "models": [], "sources": [],
        "worker": {"device": null, "fallback": null, "spawns": 0, "crashes": 0},
        "tier2": "idle", "state": state, "embedded": 0, "trees": [],
        "watch": {"used": 0, "budget": null, "limit": null, "unwatched": 0}
    })
}

fn folder(b: &saman::Blocking, dir: &Path, name: &str) -> PathBuf {
    let p = dir.join(name);
    eitri::fs::create_dir_all(b, &p).unwrap();
    eitri::fs::canonicalize(b, p).unwrap()
}

fn change(version: u64) -> Value {
    json!({"event": "bus/change", "data": {
        "store": STORE, "instance_id": "i1", "version": version,
        "delta": {"kind": "state", "roots": ["abc"]}}})
}

fn resync(version: u64) -> Value {
    json!({"event": "bus/resync", "data": {
        "store": STORE, "reason": "behind",
        "head": {"store": STORE, "instance_id": "i1", "version": version}}})
}

fn at(instance: &str, version: u64) -> Cursor {
    Cursor {
        store: StoreId::from(STORE),
        instance_id: instance.into(),
        version,
    }
}

fn read(version: Option<Cursor>, files: u64) -> View {
    View {
        root: "/r".into(),
        state: IndexState::Idle,
        files,
        chunks: 0,
        gaps: String::new(),
        version,
    }
}

/// An app on STUB with the project ROOT open and the stub's answer fixed: the first read, which names the store.
fn opened(
    b: &saman::Blocking,
    rt: &saman::Executor,
    stub: &mut Stub,
    dir: &Path,
    state: Value,
) -> (App, PathBuf) {
    let root = folder(b, dir, "proj");
    stub.answer("search/status", status(state, 3));
    let mut app = app_at(b, rt, dir, stub.socket());
    assert!(app.open_now(b, &root).unwrap().redraws());
    // the first read answered: the state shows, and the store is followed after the list
    rt.drive(told(b, &mut app, is_read));
    assert!(app.index_state(W).is_ok());
    rt.drive(async {
        assert_eq!(
            until(stub, "search/status").await["params"]["root"],
            root.to_string_lossy().as_ref()
        );
        // the subscription that names the index's store (`hrafn-state/<id>`), whatever other stores it names too
        loop {
            if follows(&until(stub, "bus/subscribe").await, STORE) {
                break;
            }
        }
    });
    (app, root)
}

tests! {
fn the_state_carries_the_typed_pause_reason(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let mut stub = rt.block_on(Stub::start(false));
    let paused = json!({"kind": "paused", "why": "battery", "text": "On battery"});
    let (app, root) = opened(b, &rt, &mut stub, dir.path(), paused);
    let v = app.index_state(W).unwrap();
    assert_eq!(v.root, root.to_string_lossy());
    assert_eq!(
        v.state,
        IndexState::Paused { why: PauseWhy::Battery, text: "On battery".into() }
    );
    assert_eq!((v.files, v.chunks), (3, 9));
    (stub, app, rt)
}

fn f5_with_no_session_reads_the_configurations_then_starts_the_first(b) {
    // Catches: F5 that answers "No debug session runs", and a start that sends before the configurations are read
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let mut stub = rt.block_on(Stub::start(false));
    let one = json!({"id": "launch:0", "name": "Run", "source": "launch", "type": "mock",
        "request": "launch", "needs_trust": false});
    stub.answer("debug/configs", json!({"configs": [one]}));
    let (mut app, _root) = opened(b, &rt, &mut stub, dir.path(), json!({"kind": "idle"}));
    app.run_id(b, W, "debug.continue", json!({}));
    // the start goes out only after the UI thread took the configurations: both sides run in turn
    let sent = rt.block_on(async {
        let tick = std::time::Duration::from_millis(50);
        stund::timeout(std::time::Duration::from_secs(10), async {
            loop {
                if stund::timeout(tick, woken(&app)).await.is_ok() {
                    let _told = app.poll_hub_told(b).unwrap();
                }
                if let Ok(r) = stund::timeout(tick, stub.next()).await
                    && r["method"] == "debug/start"
                {
                    break r;
                }
            }
        })
        .await
        .expect("the start never reached the hub")
    });
    assert_eq!(sent["params"]["config"], "launch:0");
    (stub, app, rt)
}

fn the_project_id_comes_from_the_hub(b) {
    // a root the hub names by an id of its own (a worktree's index is its main checkout's): the editor follows the
    // store of that id, and asks for no list to find it by the root
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let mut stub = rt.block_on(Stub::start(false));
    let root = folder(b, dir.path(), "wt");
    let mut answer = status(json!({"kind": "idle"}), 2);
    answer["id"] = json!("main7");
    stub.answer("search/status", answer);
    let mut app = app_at(b, &rt, dir.path(), stub.socket());
    assert!(app.open_now(b, &root).unwrap().redraws());
    let methods = rt.block_on(async {
        let mut methods = Vec::new();
        loop {
            let r = stub.next().await;
            methods.push(r["method"].as_str().unwrap_or_default().to_owned());
            // the subscription that names the index's store `hrafn-state/<id>`, of the hub's own id
            if follows(&r, "hrafn-state/main7") {
                break methods;
            }
        }
    });
    assert!(!methods.iter().any(|m| m == "search/list"), "{methods:?}");
    (stub, app, rt)
}

fn pause_calls_search_pause_for_the_project_root(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let mut stub = rt.block_on(Stub::start(false));
    let (mut app, root) = opened(b, &rt, &mut stub, dir.path(), json!({"kind": "idle"}));
    for (cmd, method) in [
        ("index.pause", "search/pause"),
        ("index.resume", "search/resume"),
        ("index.stop", "search/stop"),
    ] {
        assert_eq!(app.index_command(W, cmd).unwrap(), Changed::Nothing);
        let sent = rt.block_on(until(&mut stub, method));
        assert_eq!(sent["params"]["root"], root.to_string_lossy().as_ref(), "{cmd}");
    }
    (stub, app, rt)
}

fn pause_resume_stop_delete_run_their_commands(b) {
    // the document's buttons press the commands of the palette, with the controls as their object
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let mut stub = rt.block_on(Stub::start(false));
    let (mut app, root) = opened(b, &rt, &mut stub, dir.path(), json!({"kind": "idle"}));
    let controls = app.models().index.controls().erase();
    for (id, method) in [
        ("index.pause", "search/pause"),
        ("index.resume", "search/resume"),
        ("index.stop", "search/stop"),
    ] {
        assert_eq!(app.press(W, id, Some(controls)), Changed::Nothing);
        let sent = rt.block_on(until(&mut stub, method));
        assert_eq!(sent["params"]["root"], root.to_string_lossy().as_ref(), "{id}");
    }
    // the delete asks first: with the headless answer it keeps the index, so it sends nothing (`delete_still_asks`)
    assert_eq!(app.press(W, "index.delete", Some(controls)), Changed::Nothing);
    // the controls show the state the hub read: the read at open said idle
    let m = app.models();
    assert_eq!(m.index.shown(m.engine).state, "idle");
    (stub, app, rt)
}

fn a_bus_change_of_the_root_rereads_the_status_once(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let mut stub = rt.block_on(Stub::start(false));
    let (mut app, _root) = opened(b, &rt, &mut stub, dir.path(), json!({"kind": "idle"}));
    // the hub says the root is running now: one change, one read
    stub.answer("search/status", status(json!({"kind": "running"}), 4));
    stub.push(&change(1));
    rt.block_on(told(b, &mut app, is_read));
    assert_eq!(rt.block_on(next_index(&mut stub))["method"], "search/status");
    assert!(no_more_index(&mut stub), "one change is one read");
    let v = app.index_state(W).unwrap();
    assert_eq!(v.state, IndexState::Running);
    assert_eq!(v.files, 4);
    assert!(v.version.is_some(), "the read says which change it answers");
    (stub, app, rt)
}

fn a_resync_rereads_the_status_and_an_older_answer_is_dropped(b) {
    // the model: an older read never replaces a newer one, and another instance of the store replaces
    let sb = raun::Sandbox::new();
    let mut e = tafl::Engine::new(
        Arc::new(saman::Executor::new(1).unwrap()),
        Arc::new(sb.clock().clone()),
    );
    let held = Held::new(&mut e);
    assert!(held.accept(&mut e, read(None, 1)), "the first read");
    assert!(held.accept(&mut e, read(Some(at("i1", 5)), 2)));
    assert!(!held.accept(&mut e, read(Some(at("i1", 4)), 3)), "older");
    assert!(!held.accept(&mut e, read(None, 4)), "the read made at open is older than any change");
    assert_eq!(held.get(&e).unwrap().files, 2);
    assert!(held.accept(&mut e, read(Some(at("i1", 5)), 5)), "the same version is read again");
    assert!(held.accept(&mut e, read(Some(at("i2", 1)), 6)), "another instance starts again");
    assert_eq!(held.get(&e).unwrap().files, 6);
    // on the wire: a resync is one read, and the view says the head it answers
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let mut stub = rt.block_on(Stub::start(false));
    let (mut app, _root) = opened(b, &rt, &mut stub, dir.path(), json!({"kind": "idle"}));
    stub.answer("search/status", status(json!({"kind": "stopped"}), 7));
    stub.push(&resync(9));
    rt.block_on(told(b, &mut app, is_read));
    assert_eq!(rt.block_on(next_index(&mut stub))["method"], "search/status");
    assert!(no_more_index(&mut stub));
    let v = app.index_state(W).unwrap();
    assert_eq!(v.state, IndexState::Stopped);
    assert_eq!(v.version, Some(at("i1", 9)));
    // the engine owns a pool too: it goes before the app's pool, with the app
    (stub, app, e, rt)
}

fn no_hub_says_why(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let mut app = app_at(b, &rt, dir.path(), dir.path().join("none.sock"));
    assert_eq!(app.index_state(W).unwrap_err(), Missing::NoProject);
    let root = folder(b, dir.path(), "proj");
    app.open_now(b, &root).unwrap();
    match app.index_state(W) {
        Err(Missing::Hub(s)) => assert!(!s.is_ready(), "{s:?}"),
        other => panic!("the hub's own state says why: {other:?}"),
    }
    // an app with no hub link at all cannot change an index, and says so
    let mut alone = App::new(b).unwrap();
    alone.open_now(b, &root).unwrap();
    assert!(alone.index_command(W, "index.pause").is_err());
    let mut none = App::new(b).unwrap();
    assert!(none.index_command(W, "index.pause").is_err(), "no project is open");
    (app, alone, none, rt)
}
}

/// A presenter that answers every question with ANSWER at once, and says that it was asked.
struct Answers {
    answer: &'static str,
    asked: tokio::sync::mpsc::UnboundedSender<String>,
}

impl spurn::Presenter for Answers {
    fn present(&self, q: &spurn::Question, reply: tokio::sync::oneshot::Sender<String>) {
        self.asked.send(q.title.clone()).unwrap();
        reply.send(self.answer.to_owned()).unwrap();
    }
}

/// The index commands with a user who answers ANSWER to the question; what the stub saw of `search/delete`.
/// BUTTON: the delete is the document's button (a press with the controls as its object), not the command.
fn delete_with(
    b: &saman::Blocking,
    answer: &'static str,
    button: bool,
) -> (Vec<Value>, Vec<String>) {
    // the question's pool is not the app's
    let ask_pool = Arc::new(saman::Executor::new(1).unwrap());
    let (asked_tx, mut asked) = tokio::sync::mpsc::unbounded_channel();
    let ask = spurn::Ask::interactive(
        ask_pool.clone(),
        Arc::new(Answers {
            answer,
            asked: asked_tx,
        }),
    );
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let mut stub = rt.drive(Stub::start(false));
    let (mut app, root) = opened(b, &rt, &mut stub, dir.path(), json!({"kind": "idle"}));
    app.set_ask(ask);
    if button {
        let controls = app.models().index.controls().erase();
        assert_eq!(
            app.press(W, "index.delete", Some(controls)),
            Changed::Nothing
        );
    } else {
        assert_eq!(
            app.index_command(W, "index.delete").unwrap(),
            Changed::Nothing
        );
    }
    // a later call is the barrier: what the stub saw before it is all that the delete sent
    let mut seen = Vec::new();
    let mut questions = Vec::new();
    if answer == "delete" {
        seen.push(rt.drive(until(&mut stub, "search/delete")));
        while let Ok(q) = asked.try_recv() {
            questions.push(q);
        }
    } else {
        // the question comes first (the pool asks it; the stub is not needed for that)
        questions.push(rt.drive(async { asked.recv().await }).unwrap());
        app.index_command(W, "index.pause").unwrap();
        rt.drive(async {
            loop {
                let r = stub.next().await;
                if r["method"] == "search/pause" {
                    break;
                }
                // the reads that the link makes by itself are not what the delete sent
                if r["method"] == "search/delete" {
                    seen.push(r);
                }
            }
        });
    }
    assert!(seen.iter().all(|r| r["method"] == "search/delete"
        && r["params"]["root"] == root.to_string_lossy().as_ref()));
    // the app before its pool
    drop(stub);
    drop(app);
    drop(rt);
    drop(ask_pool);
    (seen, questions)
}

#[test]
fn delete_asks_and_is_never_agent_exposed() {
    // an agent runs none of the four, and each is in the palette
    let r = bod::Registry::linked().unwrap();
    for id in ["index.pause", "index.resume", "index.stop", "index.delete"] {
        assert_eq!(r.get(id).unwrap().exposure, bod::Exposure::Palette, "{id}");
        let e = r
            .run(id, Value::Null, &mut bod::Cx::agent("a1"))
            .unwrap_err();
        assert_eq!(e.kind(), villa::Kind::Refused, "{id}");
    }
    // the user says yes: the question was asked, and the delete carries `confirm: true`
    let (seen, asked) = saman::entry(|b| delete_with(b, "delete", false)).unwrap();
    assert_eq!(
        asked,
        ["Delete the index?"],
        "asked before anything was sent"
    );
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0]["params"]["confirm"], true);
    // the user says no: nothing is sent
    let (seen, asked) = saman::entry(|b| delete_with(b, "keep", false)).unwrap();
    assert_eq!(asked, ["Delete the index?"]);
    assert!(seen.is_empty(), "{seen:?}");
}

#[test]
fn delete_still_asks() {
    // the index document's button asks as the command does: the question first, then `confirm: true` on a yes, nothing
    // on a no
    let (seen, asked) = saman::entry(|b| delete_with(b, "delete", true)).unwrap();
    assert_eq!(
        asked,
        ["Delete the index?"],
        "asked before anything was sent"
    );
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0]["params"]["confirm"], true);
    let (seen, asked) = saman::entry(|b| delete_with(b, "keep", true)).unwrap();
    assert_eq!(asked, ["Delete the index?"]);
    assert!(seen.is_empty(), "{seen:?}");
}
