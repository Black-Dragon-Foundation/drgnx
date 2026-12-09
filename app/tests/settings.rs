//! The editor's settings (`drgnx::settings`): read-only `skipan`, a change goes to the hub, a bus change of `settings`
//! reloads at once, and with no hub a change is the editor's own and says that it is not saved.
//! test-pattern: real socket (the stub hub of `erindi::stub`), real files in a temp folder.

use drgnx::frame::{App, Changed};
use drgnx::settings::Files;
use erindi::stub::Stub;
use serde_json::json;
use skipan::Level;
use stafr::Role;
use std::os::fd::AsFd;

const W: u64 = 1;

/// Each test is an async body run to its end on a current-thread runtime (`saman::block_on_current`). The body ends with
/// the apps it made: an app owns a pool (a runtime), which must not be dropped inside another one, so they are dropped
/// here, after the runtime.
macro_rules! tests {
    ($(async fn $name:ident() $body:block)*) => {
        $(
            #[test]
            fn $name() {
                let apps = saman::block_on_current(async $body);
                drop(apps);
            }
        )*
    };
}

fn app_at(dir: &std::path::Path, socket: std::path::PathBuf) -> App {
    let pool = saman::Handle::current().unwrap();
    let hub = erindi::Hub::open_at(socket, erindi::Opts::default(), &pool);
    let mut app = App::open(&Files::in_dir(dir), hub, pool).unwrap();
    app.add_window(W, (1024, 768), 120);
    app
}

/// Waits until the hub link has told the UI thread something.
async fn woken(app: &App) {
    let fd = app.inbox_fd().as_fd().try_clone_to_owned().unwrap();
    // the wake is a socket: the same description, as tokio's own
    tokio::net::UnixStream::from_std(std::os::unix::net::UnixStream::from(fd))
        .unwrap()
        .readable()
        .await
        .unwrap();
}

/// Polls the hub link until WHAT holds. Each round waits for the link to say something: a message that is no settings
/// change (the hub's state) wakes the poll first, so one wake is not one change. A link that never says it fails the test
/// in seconds.
async fn polled(app: &mut App, what: impl Fn(&App) -> bool) {
    for _ in 0..8 {
        stund::timeout(std::time::Duration::from_secs(10), woken(app))
            .await
            .expect("the hub link said nothing in 10 s");
        app.poll_hub().unwrap();
        if what(app) {
            return;
        }
    }
    panic!("the hub link never said what the test waits for");
}

fn change(version: u64) -> serde_json::Value {
    json!({"event": "bus/change", "data": {
        "store": "settings", "instance_id": "i1", "version": version,
        "delta": {"kind": "settings", "keys": ["effective"]}}})
}

/// Every file of DIR with its bytes.
fn snapshot(dir: &std::path::Path) -> Vec<(String, Vec<u8>)> {
    let mut out: Vec<(String, Vec<u8>)> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| {
            let p = e.unwrap().path();
            (
                p.file_name().unwrap().to_string_lossy().into_owned(),
                std::fs::read(&p).unwrap(),
            )
        })
        .collect();
    out.sort();
    out
}

tests! {
async fn the_editor_never_writes_a_settings_file() {
    let dir = tempfile::tempdir().unwrap();
    eitri::fs::write(dir.path().join("settings.toml"), "font.code.size = 14.0\n").unwrap();
    eitri::fs::write(dir.path().join("machine.toml"), "# the machine's\n").unwrap();
    let before = snapshot(dir.path());
    // with the hub ready: the change goes to the hub, the editor's files stay as they are
    let mut stub = Stub::start(false);
    stub.answer("settings/set", json!({"key": "ui.zoom", "level": "user", "file": "/x"}));
    let mut app = app_at(dir.path(), stub.socket());
    assert_eq!(stub.next().await["method"], "bus/subscribe");
    assert_eq!(app.command(W, "zoom.app-in").unwrap(), Changed::Nothing);
    assert_eq!(stub.next().await["method"], "settings/set");
    // with no hub: the change is the editor's own, in memory
    let none = dir.path().join("none.sock");
    let mut alone = app_at(dir.path(), none);
    assert_eq!(alone.command(W, "zoom.app-in").unwrap(), Changed::Redraw);
    alone
        .settings()
        .set_override("font.code.size", json!(16.0), None, "test")
        .unwrap();
    alone.poll_settings().unwrap();
    assert_eq!(snapshot(dir.path()), before, "no file was written or made");
    (app, alone)
}

async fn a_settings_bus_change_reloads_at_once() {
    let dir = tempfile::tempdir().unwrap();
    let mut stub = Stub::start(false);
    let mut app = app_at(dir.path(), stub.socket());
    assert_eq!(stub.next().await["method"], "bus/subscribe");
    assert_eq!(app.fonts().settings().get(Role::Code).size.0, 13.5);
    // the hub wrote the user's file, and says so on the bus: one change, one layout
    eitri::fs::write(dir.path().join("settings.toml"), "font.code.size = 15.0\n").unwrap();
    stub.push(&change(1));
    polled(&mut app, |a| a.fonts().generation() > 0).await;
    assert_eq!(app.fonts().generation(), 1, "one announcement, one new generation");
    assert_eq!(app.fonts().settings().get(Role::Code).size.0, 15.0);
    // nothing more is waiting
    assert_eq!(app.poll_hub().unwrap(), Changed::Nothing);
    app
}

async fn a_zoom_change_goes_through_settings_set() {
    let dir = tempfile::tempdir().unwrap();
    let mut stub = Stub::start(false);
    stub.answer("settings/set", json!({"key": "ui.zoom", "level": "user", "file": "/x"}));
    let mut app = app_at(dir.path(), stub.socket());
    assert_eq!(stub.next().await["method"], "bus/subscribe");
    // the command asks the hub to write the user's file, and changes nothing here yet
    assert_eq!(app.command(W, "zoom.app-in").unwrap(), Changed::Nothing);
    let set = stub.next().await;
    assert_eq!(set["method"], "settings/set");
    assert_eq!(set["params"]["key"], "ui.zoom");
    assert_eq!(set["params"]["level"], "user");
    let asked = set["params"]["value"].as_f64().unwrap();
    assert!(asked > 1.0 && asked <= 2.0, "{asked}");
    assert_eq!(app.settings().provenance("ui.zoom").unwrap().level, Level::BuiltIn);
    assert_eq!(app.displays().scale(W).unwrap().app, 1.0);
    // the hub wrote it and announced it: the zoom shows
    eitri::fs::write(dir.path().join("settings.toml"), format!("ui.zoom = {asked}\n")).unwrap();
    stub.push(&change(1));
    polled(&mut app, |a| a.displays().scale(W).unwrap().app > 1.0).await;
    assert_eq!(f64::from(app.displays().scale(W).unwrap().app), asked);
    app
}

async fn with_no_hub_a_change_applies_in_memory_and_says_it_is_not_saved() {
    let mut app = App::new().unwrap();
    app.add_window(W, (1024, 768), 120);
    assert_eq!(app.notices().len(), 0);
    assert_eq!(app.command(W, "zoom.app-in").unwrap(), Changed::Redraw);
    assert!(app.displays().scale(W).unwrap().app > 1.0);
    assert_eq!(app.settings().provenance("ui.zoom").unwrap().level, Level::Override);
    assert_eq!(app.notices().len(), 1);
    let said = app.notices().get(tidindi::NoticeId(1)).unwrap();
    assert!(said.text.contains("not saved"), "{}", said.text);
    // the same change again is the same notice
    app.command(W, "zoom.app-in").unwrap();
    assert_eq!(app.notices().len(), 1);
    app
}

async fn the_shipped_keys_hold_the_zoom_range_of_the_look() {
    let app = App::new().unwrap();
    let s = app.settings();
    let (lo, hi) = kvardi::Level::App.range();
    assert_eq!(s.get::<f64>("ui.zoom").unwrap(), 1.0);
    for ok in [lo, hi] {
        s.set_override("ui.zoom", json!(f64::from(ok)), None, "t").unwrap();
    }
    for bad in [lo - 0.1, hi + 0.1] {
        assert!(s.set_override("ui.zoom", json!(f64::from(bad)), None, "t").is_err(), "{bad}");
    }
    app
}
}
