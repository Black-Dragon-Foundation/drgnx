//! The editor's settings (`drgnx::settings`): read-only `skipan`, a change goes to the hub, a bus change of `settings`
//! reloads at once, and with no hub a change is the editor's own and says that it is not saved.
//! test-pattern: real socket (the stub hub of `erindi::stub`), real files in a temp folder.

use drgnx::frame::{App, Changed};
use drgnx::link::Msg;
use erindi::stub::Stub;
use serde_json::json;
use skipan::Level;
use stafr::Role;
use std::os::fd::AsFd;

const W: u64 = 1;

/// The app with the page open in window `W`, its rows read from the stub. A macro: a function with the token starts no
/// runtime.
macro_rules! open_page {
    ($b:ident, $rt:ident, $stub:ident, $dir:ident) => {{
        let mut app = app_at($b, &$rt, $dir.path(), $stub.socket());
        assert_eq!($rt.block_on($stub.next())["method"], "bus/subscribe");
        app.settings_row_press(W, "settings.open", "");
        crate::common::turn(&mut app, $b, W);
        $rt.block_on(until($b, &mut app, |a| {
            a.settings_rows(W)
                .is_some_and(|(_, _, rows)| !rows.is_empty())
        }));
        app
    }};
}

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

#[test]
fn every_shipped_key_has_its_facts() {
    let s = skipan::Settings::new();
    let keys = skipan::define_shipped(&s, include_str!("../../settings/defaults.toml")).unwrap();
    assert!(keys.len() >= 146, "{}", keys.len());
    for key in keys {
        let f = s.facts(&key).unwrap_or_else(|| panic!("{key}"));
        assert!(!f.title.is_empty() && !f.doc.is_empty(), "{key}");
        assert!(skipan::GROUPS.contains(&f.group.as_str()), "{key}");
        // a number that is a size, a time or a count says its unit
        let counted = [
            "size",
            "line-height",
            "-days",
            "days",
            "limit-mib",
            "-lines",
            "-above",
            "group-after",
        ];
        let number = matches!(f.kind, skipan::FactKind::Int | skipan::FactKind::Float);
        if number && counted.iter().any(|end| key.ends_with(end)) {
            assert!(!f.unit.is_empty(), "{key} has no unit");
        }
    }
}

/// The pool an app's hub link runs on.
fn pool() -> saman::Executor {
    saman::Executor::new(1).unwrap()
}

fn app_at(
    b: &saman::Blocking,
    rt: &saman::Executor,
    dir: &std::path::Path,
    socket: std::path::PathBuf,
) -> App {
    // as the program starts it: the chrome has the panes that the page of a tab shows in
    let mut app = crate::explorer::app_without_window(b, rt, dir, socket);
    app.add_window(W, (1024, 768), 120);
    // with no size from the compositor no frame is drawn, and the page is never made
    crate::common::configure(&mut app, W, (1024, 768));
    app
}

/// The next request that is not the start page's read of the hub's status (`drgnx::embedder`), which the app sends
/// once the link is ready, the reads of the language packs, or the subscription of one more store.
async fn next_call(stub: &mut Stub) -> serde_json::Value {
    let others = ["status", "bus/subscribe", "packs/list", "settings/get"];
    loop {
        let request = stub.next().await;
        if !others.iter().any(|m| request["method"] == *m) {
            return request;
        }
    }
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

/// Waits for the hub link to tell the UI thread that the settings changed (the hub's state may come first). Every message
/// on the way is handled as the run loop handles it. One bound for the whole wait: a link that never says it fails the
/// test in seconds.
/// B is the test thread's token: the wait runs under `block_on` on that thread, as the UI thread's loop would.
async fn settings_told(b: &saman::Blocking, app: &mut App) {
    stund::timeout(std::time::Duration::from_secs(10), async {
        loop {
            woken(app).await;
            let (_, msgs) = app.poll_hub_told(b).unwrap();
            if msgs.contains(&Msg::Settings) {
                return;
            }
        }
    })
    .await
    .expect("the hub link never told the UI thread that the settings changed");
}

fn change(version: u64) -> serde_json::Value {
    json!({"event": "bus/change", "data": {
        "store": "settings", "instance_id": "i1", "version": version,
        "delta": {"kind": "settings", "keys": ["effective"]}}})
}

/// One row of `settings/list`, a switch that is on, with no file.
fn listed_switch() -> serde_json::Value {
    json!({"settings": [{
            "key": "editor.line-numbers", "title": "Line numbers", "group": "Editor", "words": "",
            "unit": "", "choices": [], "reach": "app", "kind": "bool", "doc": "Show them.",
            "value": true, "layers": [{"level": "default", "value": true}], "cannot": []}],
        "problems": [], "next": null, "remaining": 0})
}

/// One row of `settings/list`, a free text with the value VALUE and the words DOC.
fn listed_text(value: &str, doc: &str) -> serde_json::Value {
    json!({"settings": [{
            "key": "made.name", "title": "Name", "group": "Editor", "words": "", "unit": "",
            "choices": [], "reach": "app", "kind": "str", "doc": doc, "value": value,
            "layers": [{"level": "default", "value": value}], "cannot": []}],
        "problems": [], "next": null, "remaining": 0})
}

/// Handles what the hub link says until window W shows WORDS, for 10 s at most.
async fn until_says(b: &saman::Blocking, app: &mut App, words: &str) {
    stund::timeout(std::time::Duration::from_secs(10), async {
        while !app.window_text(W).contains(words) {
            woken(app).await;
            app.poll_hub_told(b).unwrap();
            crate::common::turn(app, b, W);
            crate::common::draw(app, b, W);
        }
    })
    .await
    .expect("the page did not come to say it");
}

/// Handles what the hub link says until DONE holds, for 10 s at most.
async fn until(b: &saman::Blocking, app: &mut App, done: impl Fn(&App) -> bool) {
    stund::timeout(std::time::Duration::from_secs(10), async {
        while !done(app) {
            woken(app).await;
            app.poll_hub_told(b).unwrap();
            crate::common::turn(app, b, W);
        }
    })
    .await
    .expect("the page did not come to what the hub said");
}

tests! {
// Proves: a write of the page while the hub is gone says on the row that nothing was changed.
fn a_write_while_the_hub_is_gone_says_that_nothing_was_changed(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let mut stub = rt.block_on(Stub::start(false));
    // a value of the user's own, which Reset takes back
    let mut listed = listed_switch();
    listed["settings"][0]["layers"] =
        json!([{"level": "user", "value": true}, {"level": "default", "value": true}]);
    stub.answer("settings/list", listed);
    let mut app = open_page!(b, rt, stub, dir);
    drop(stub);
    rt.block_on(until(b, &mut app, |a| !a.hub_state().is_some_and(|s| s.is_ready())));
    app.settings_row_press(W, "settings.reset", "editor.line-numbers");
    crate::common::turn(&mut app, b, W);
    crate::common::draw(&mut app, b, W);
    let text = app.window_text(W);
    assert!(text.contains("The hub is away, so nothing was changed."), "{text}");
    (app, rt)
}

fn the_page_shows_the_hubs_row_and_the_new_value_only_when_the_hub_wrote_it(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let mut stub = rt.block_on(Stub::start(false));
    stub.answer("settings/list", listed_switch());
    stub.hold("settings/set");
    let mut app = app_at(b, &rt, dir.path(), stub.socket());
    assert_eq!(rt.block_on(stub.next())["method"], "bus/subscribe");
    app.settings_row_press(W, "settings.open", "");
    crate::common::turn(&mut app, b, W);
    rt.block_on(until(b, &mut app, |a| {
        a.settings_rows(W).is_some_and(|(_, _, rows)| !rows.is_empty())
    }));
    let shows = |a: &App| a.settings_rows(W).unwrap().2[0].1.clone();
    assert_eq!(shows(&app), "on");
    app.settings_row_press(W, "settings.flip", "editor.line-numbers");
    let set = loop {
        let request = rt.block_on(next_call(&mut stub));
        if request["method"] == "settings/set" {
            break request;
        }
    };
    assert_eq!(set["params"]["key"], "editor.line-numbers");
    assert_eq!(set["params"]["value"], false);
    assert_eq!(set["params"]["level"], "user");
    assert_eq!(shows(&app), "on", "not written yet");
    let mut off = listed_switch();
    off["settings"][0]["value"] = json!(false);
    off["settings"][0]["layers"] = json!([{"level": "user", "value": false}]);
    stub.answer("settings/list", off);
    stub.hold("settings/unset");
    stub.push(&json!({"id": set["id"],
        "result": {"key": "editor.line-numbers", "level": "user", "file": "/x"}}));
    rt.block_on(until(b, &mut app, |a| {
        a.settings_rows(W).is_some_and(|(_, _, rows)| rows.iter().any(|r| r.1 == "off"))
    }));
    // Reset asks for the entry of the chosen place only
    app.settings_row_press(W, "settings.reset", "editor.line-numbers");
    let unset = loop {
        let request = rt.block_on(next_call(&mut stub));
        if request["method"] == "settings/unset" {
            break request;
        }
    };
    assert_eq!(unset["params"]["key"], "editor.line-numbers");
    assert_eq!(unset["params"]["level"], "user");
    (stub, app, rt)
}

fn the_model_of_the_ai_text_is_downloaded_only_after_a_yes_with_its_size(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let mut stub = rt.block_on(Stub::start(false));
    let mut list = listed_switch();
    list["settings"][0]["key"] = json!("completion.ai");
    list["settings"][0]["value"] = json!(false);
    list["settings"][0]["layers"] = json!([{"level": "default", "value": false}]);
    stub.answer("settings/list", list);
    stub.answer("search/text-model", json!({
        "model": "m", "name": "Made Coder", "licence": "Apache-2.0", "source": "models.example",
        "bytes": 1_640_000_000u64, "installed": false, "runs": "card"}));
    stub.hold("search/model-download");
    stub.hold("settings/set");
    let mut app = open_page!(b, rt, stub, dir);
    rt.block_on(until_says(b, &mut app, "Download 1.6 GB and turn on"));
    assert!(app.window_text(W).contains("Made Coder"), "{}", app.window_text(W));
    // the switch alone asks for nothing while the model is not here
    app.settings_row_press(W, "settings.flip", "completion.ai");
    let quiet = std::time::Duration::from_millis(200);
    let starts = |r: &serde_json::Value| {
        matches!(r["method"].as_str(), Some("search/model-download" | "settings/set"))
    };
    let asked = rt.block_on(async {
        stund::timeout(quiet, async {
            loop {
                let request = next_call(&mut stub).await;
                if starts(&request) {
                    return request;
                }
            }
        })
        .await
    });
    assert!(asked.is_err(), "with no yes the page asked for {:?}", asked.ok());
    app.settings_row_press(W, "settings.ai-download", "completion.ai");
    let (mut download, mut set) = (None, None);
    while download.is_none() || set.is_none() {
        let request = rt.block_on(next_call(&mut stub));
        match request["method"].as_str() {
            Some("search/model-download") => download = Some(request),
            Some("settings/set") => set = Some(request),
            _ => {}
        }
    }
    let (download, set) = (download.unwrap(), set.unwrap());
    assert_eq!(download["params"]["model"], "m");
    assert_eq!(download["params"]["consent"]["bytes"], 1_640_000_000u64);
    assert_eq!(set["params"]["key"], "completion.ai");
    assert_eq!(set["params"]["value"], true);
    (stub, app, rt)
}

fn a_key_new_in_the_registry_shows_with_no_change_of_the_page(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let mut stub = rt.block_on(Stub::start(false));
    let mut list = listed_switch();
    list["settings"][0]["key"] = json!("made.up");
    stub.answer("settings/list", list);
    let app = open_page!(b, rt, stub, dir);
    assert_eq!(app.settings_rows(W).unwrap().2[0].0, "made.up");
    (stub, app, rt)
}

fn a_file_that_cannot_be_read_has_a_strip(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let mut stub = rt.block_on(Stub::start(false));
    let mut list = listed_switch();
    list["problems"] =
        json!([{"level": "user", "file": "/made/settings.toml", "why": "line 3"}]);
    stub.answer("settings/list", list);
    let app = open_page!(b, rt, stub, dir);
    let strip = app.settings_rows(W).unwrap().1;
    assert!(strip.contains("/made/settings.toml cannot be read: line 3"), "{strip}");
    (stub, app, rt)
}

fn a_window_with_no_project_has_only_user_and_machine(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let mut stub = rt.block_on(Stub::start(false));
    stub.answer("settings/list", listed_switch());
    let mut app = open_page!(b, rt, stub, dir);
    let place = |a: &App| a.settings_rows(W).unwrap().0;
    app.settings_row_press(W, "settings.next-place", "editor.line-numbers");
    assert_eq!(place(&app), 1);
    app.settings_row_press(W, "settings.next-place", "editor.line-numbers");
    assert_eq!(place(&app), 0, "no project: no third place");
    app.settings_row_press(W, "settings.place-project", "editor.line-numbers");
    assert_eq!(place(&app), 0);
    (stub, app, rt)
}

fn reset_removes_the_entry_of_the_chosen_place_only(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let mut stub = rt.block_on(Stub::start(false));
    let mut list = listed_switch();
    list["settings"][0]["layers"] = json!([{"level": "machine", "value": true}]);
    stub.answer("settings/list", list);
    stub.hold("settings/unset");
    let mut app = open_page!(b, rt, stub, dir);
    // the user's place has no entry, so there is nothing to remove
    app.settings_row_press(W, "settings.reset", "editor.line-numbers");
    app.settings_row_press(W, "settings.next-place", "editor.line-numbers");
    app.settings_row_press(W, "settings.reset", "editor.line-numbers");
    let unset = loop {
        let request = rt.block_on(next_call(&mut stub));
        if request["method"] == "settings/unset" {
            break request;
        }
    };
    assert_eq!(unset["params"]["level"], "machine", "the first and only removal");
    (stub, app, rt)
}

fn the_letters_do_nothing_while_a_field_has_the_keys(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let mut stub = rt.block_on(Stub::start(false));
    stub.answer("settings/list", listed_switch());
    let mut app = open_page!(b, rt, stub, dir);
    // the page opens with its keys in the search
    crate::cursor::keys(&mut app, b, &["t"]);
    assert_eq!(app.settings_rows(W).unwrap().0, 0);
    (stub, app, rt)
}

fn typed_text_stays_when_the_file_changes_and_when_the_hub_refuses_it(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let mut stub = rt.block_on(Stub::start(false));
    stub.answer("settings/list", listed_text("one", "A name."));
    let mut app = open_page!(b, rt, stub, dir);
    crate::common::draw(&mut app, b, W);
    // each step, as a failure prints it: where the keys are, what the page holds and what it shows
    let mut steps = Vec::new();
    let mut note = |app: &mut App, step: &str| {
        let said = app.settings_says(W);
        steps.push(format!("{step}: {said}; shows {}", app.window_text(W)));
        steps.join("\n")
    };
    note(&mut app, "open");
    let at = crate::common::middle(&mut app, W, "one");
    crate::common::click(&mut app, b, W, at);
    note(&mut app, "clicked");
    crate::common::type_keys(&mut app, b, W, "xy");
    crate::common::draw(&mut app, b, W);
    let seen = note(&mut app, "typed");
    assert!(app.window_text(W).contains("xy"), "{seen}");
    // the file changes under the field: another value of the same key, and new words
    stub.answer("settings/list", listed_text("two", "A new name."));
    stub.push(&change(2));
    rt.block_on(until_says(b, &mut app, "A new name."));
    crate::common::draw(&mut app, b, W);
    let seen = note(&mut app, "file changed");
    assert!(app.window_text(W).contains("xy"), "{seen}");
    // Enter writes what was typed, and the hub's refusal leaves it in the field
    stub.hold("settings/set");
    let enter = lykill::KeyEvent::plain(lykill::KeyCode::Named(lykill::Named::Enter));
    crate::common::key(&mut app, b, W, enter);
    let set = loop {
        let request = rt.block_on(next_call(&mut stub));
        if request["method"] == "settings/set" {
            break request;
        }
    };
    let seen = note(&mut app, "entered");
    assert!(set["params"]["value"].as_str().unwrap().contains("xy"), "{set}\n{seen}");
    stub.push(&json!({"id": set["id"], "error": {"code": "refused", "message": "the hub says no"}}));
    rt.block_on(until_says(b, &mut app, "the hub says no"));
    crate::common::draw(&mut app, b, W);
    let seen = note(&mut app, "refused");
    assert!(app.window_text(W).contains("xy"), "{seen}");
    (stub, app, rt)
}

fn two_windows_keep_their_own_places(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let mut stub = rt.block_on(Stub::start(false));
    stub.answer("settings/list", listed_switch());
    let mut app = open_page!(b, rt, stub, dir);
    app.add_window(2, (1024, 768), 120);
    app.settings_row_press(2, "settings.open", "");
    crate::common::turn(&mut app, b, 2);
    rt.block_on(until(b, &mut app, |a| {
        a.settings_rows(2).is_some_and(|(_, _, rows)| !rows.is_empty())
    }));
    app.settings_row_press(2, "settings.next-place", "editor.line-numbers");
    assert_eq!(app.settings_rows(2).unwrap().0, 1);
    assert_eq!(app.settings_rows(W).unwrap().0, 0, "the other window keeps its place");
    (stub, app, rt)
}

fn a_change_shows_in_the_other_window(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let mut stub = rt.block_on(Stub::start(false));
    stub.answer("settings/list", listed_switch());
    let mut app = open_page!(b, rt, stub, dir);
    app.add_window(2, (1024, 768), 120);
    app.settings_row_press(2, "settings.open", "");
    crate::common::turn(&mut app, b, 2);
    let shows = |a: &App, os: u64, value: &str| {
        a.settings_rows(os)
            .is_some_and(|(_, _, rows)| rows.iter().any(|r| r.1 == value))
    };
    rt.block_on(until(b, &mut app, |a| shows(a, 2, "on")));
    let mut off = listed_switch();
    off["settings"][0]["value"] = json!(false);
    stub.answer("settings/list", off);
    stub.push(&change(2));
    rt.block_on(until(b, &mut app, |a| shows(a, W, "off") && shows(a, 2, "off")));
    (stub, app, rt)
}
}

mod page {
    //! The settings page (docs/guide/settings.md, "The page"), with no hub: the editor's own settings, from the
    //! registry.

    use serde_json::json;

    use crate::cursor::{in_file, keys};
    use crate::explorer::{app_at, pool};
    use crate::typing::run;

    /// A test on an editor whose hub is not there: nothing listens on its socket.
    macro_rules! with_no_hub {
        ($name:ident, |$b:ident, $app:ident| $body:block) => {
            #[test]
            fn $name() {
                saman::entry(|$b| {
                    let rt = pool();
                    let dir = tempfile::tempdir().unwrap();
                    let mut $app = app_at($b, &rt, dir.path(), dir.path().join("no-hub.sock"));
                    $body
                    drop(($app, rt));
                })
                .unwrap();
            }
        };
    }

    fn value_of(rows: &[(String, String)], id: &str) -> Option<String> {
        rows.iter().find(|(k, _)| k == id).map(|(_, v)| v.clone())
    }

    run!(
        the_command_opens_the_tab_and_a_second_use_shows_it,
        "one",
        |b, rt, app, file| {
            assert!(app.settings_rows(1).is_none());
            keys(&mut app, b, &["ctrl+,"]);
            let first = app.settings_rows(1).expect("the page");
            keys(&mut app, b, &["ctrl+,"]);
            assert_eq!(app.settings_rows(1), Some(first));
        }
    );

    with_no_hub!(
        with_no_hub_the_page_says_that_changes_are_not_kept,
        |b, app| {
            keys(&mut app, b, &["ctrl+,"]);
            let (place, strip, rows) = app.settings_rows(1).expect("the page");
            assert_eq!(place, 0);
            assert!(strip.contains("The hub is not running"), "{strip}");
            assert_eq!(value_of(&rows, "editor.tab-size").as_deref(), Some("4"));
        }
    );

    with_no_hub!(a_change_of_a_value_shows_on_the_open_page, |b, app| {
        keys(&mut app, b, &["ctrl+,"]);
        app.settings()
            .set_override(b, "editor.tab-size", json!(8), None, "test")
            .unwrap();
        app.poll_settings().unwrap();
        app.settings_changed_for_test();
        keys(&mut app, b, &["down"]);
        let (_, _, rows) = app.settings_rows(1).expect("the page");
        assert_eq!(value_of(&rows, "editor.tab-size").as_deref(), Some("8"));
    });
}

/// Every file of DIR with its bytes.
fn snapshot(b: &saman::Blocking, dir: &std::path::Path) -> Vec<(String, Vec<u8>)> {
    let mut out: Vec<(String, Vec<u8>)> = eitri::fs::read_dir(b, dir)
        .unwrap()
        .map(|e| {
            let p = e.unwrap().path();
            (
                p.file_name().unwrap().to_string_lossy().into_owned(),
                eitri::fs::read(b, &p).unwrap(),
            )
        })
        .collect();
    out.sort();
    out
}

tests! {
fn the_editor_never_writes_a_settings_file(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    eitri::fs::write(b, dir.path().join("settings.toml"), "font.code.size = 14.0\n").unwrap();
    eitri::fs::write(b, dir.path().join("machine.toml"), "# the machine's\n").unwrap();
    let before = snapshot(b, dir.path());
    // with the hub ready: the change goes to the hub, the editor's files stay as they are
    let mut stub = rt.block_on(Stub::start(false));
    stub.answer("settings/set", json!({"key": "ui.zoom", "level": "user", "file": "/x"}));
    let mut app = app_at(b, &rt, dir.path(), stub.socket());
    assert_eq!(rt.block_on(stub.next())["method"], "bus/subscribe");
    assert_eq!(app.command(b, W, "zoom.app-in").unwrap(), Changed::Nothing);
    assert_eq!(rt.block_on(next_call(&mut stub))["method"], "settings/set");
    // with no hub: the change is the editor's own, in memory
    let none = dir.path().join("none.sock");
    let mut alone = app_at(b, &rt, dir.path(), none);
    assert!(alone.command(b, W, "zoom.app-in").unwrap().redraws());
    alone
        .settings()
        .set_override(b, "font.code.size", json!(16.0), None, "test")
        .unwrap();
    alone.poll_settings().unwrap();
    assert_eq!(snapshot(b, dir.path()), before, "no file was written or made");
    (stub, app, alone, rt)
}

fn a_settings_bus_change_reloads_at_once(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let mut stub = rt.block_on(Stub::start(false));
    let mut app = app_at(b, &rt, dir.path(), stub.socket());
    assert_eq!(rt.block_on(stub.next())["method"], "bus/subscribe");
    assert_eq!(app.fonts().settings().get(Role::Code).size.0, 13.5);
    // the hub wrote the user's file, and says so on the bus: one change, one layout
    eitri::fs::write(b, dir.path().join("settings.toml"), "font.code.size = 15.0\n").unwrap();
    stub.push(&change(1));
    rt.block_on(settings_told(b, &mut app));
    assert_eq!(app.fonts().generation(), 1, "one announcement, one new generation");
    assert_eq!(app.fonts().settings().get(Role::Code).size.0, 15.0);
    // nothing more is waiting
    assert_eq!(app.poll_hub(b).unwrap(), Changed::Nothing);
    (stub, app, rt)
}

fn a_burst_of_settings_changes_reads_the_settings_once(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let mut stub = rt.block_on(Stub::start(false));
    let mut app = app_at(b, &rt, dir.path(), stub.socket());
    // bounded: a link that never subscribes fails here in seconds
    let first = rt.block_on(async {
        let stub = std::cell::RefCell::new(&mut stub);
        skuld::wait_until_async("the first bus/subscribe", 5, || async {
            stub.borrow_mut().try_next()
        })
        .await
    });
    assert_eq!(first["method"], "bus/subscribe");
    // the first delivery of a new subscriber is a resync to the head; then 50 changes in one write: the link applies them
    // together, and the reader wakes once
    // the hub wrote the user's file before it says so: a read after the burst sees a change
    eitri::fs::write(b, dir.path().join("settings.toml"), "font.code.size = 15.0\n").unwrap();
    let mut burst = vec![json!({"event": "bus/resync", "data": {
        "store": "settings", "reason": "instance_changed",
        "head": {"store": "settings", "instance_id": "i1", "version": 0}}})];
    burst.extend((1..=50).map(change));
    stub.push_all(&burst);
    rt.block_on(settings_told(b, &mut app));
    skuld::window(std::time::Duration::from_millis(300), "the reader has no second wake to make");
    let (_, more) = app.poll_hub_told(b).unwrap();
    assert!(!more.contains(&Msg::Settings), "a burst is one read of the settings: {more:?}");
    assert_eq!(app.fonts().generation(), 1, "one burst, one new generation");
    (stub, app, rt)
}

fn a_zoom_change_goes_through_settings_set(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let mut stub = rt.block_on(Stub::start(false));
    stub.answer("settings/set", json!({"key": "ui.zoom", "level": "user", "file": "/x"}));
    let mut app = app_at(b, &rt, dir.path(), stub.socket());
    assert_eq!(rt.block_on(stub.next())["method"], "bus/subscribe");
    // the command asks the hub to write the user's file, and changes nothing here yet
    assert_eq!(app.command(b, W, "zoom.app-in").unwrap(), Changed::Nothing);
    let set = rt.block_on(next_call(&mut stub));
    assert_eq!(set["method"], "settings/set");
    assert_eq!(set["params"]["key"], "ui.zoom");
    assert_eq!(set["params"]["level"], "user");
    let asked = set["params"]["value"].as_f64().unwrap();
    assert!(asked > 1.0 && asked <= 2.0, "{asked}");
    assert_eq!(app.settings().provenance("ui.zoom").unwrap().level, Level::BuiltIn);
    assert_eq!(app.displays().scale(W).unwrap().app, 1.0);
    // the hub wrote it and announced it: the zoom shows
    eitri::fs::write(b, dir.path().join("settings.toml"), format!("ui.zoom = {asked}\n")).unwrap();
    stub.push(&change(1));
    // the answer of the write tells of the settings too: wait for the zoom itself
    let zoomed = |a: &App| f64::from(a.displays().scale(W).unwrap().app) == asked;
    rt.block_on(until(b, &mut app, zoomed));
    (stub, app, rt)
}

fn with_no_hub_a_change_applies_in_memory_and_says_it_is_not_saved(b) {
    let mut app = App::new(b).unwrap();
    app.add_window(W, (1024, 768), 120);
    assert_eq!(app.notices().len(), 0);
    assert!(app.command(b, W, "zoom.app-in").unwrap().redraws());
    assert!(app.displays().scale(W).unwrap().app > 1.0);
    assert_eq!(app.settings().provenance("ui.zoom").unwrap().level, Level::Override);
    assert_eq!(app.notices().len(), 1);
    let said = app.notices().get(tidindi::NoticeId(1)).unwrap();
    assert!(said.text.contains("not saved"), "{}", said.text);
    // the same change again is the same notice
    app.command(b, W, "zoom.app-in").unwrap();
    assert_eq!(app.notices().len(), 1);
    app
}

fn a_saved_value_wins_over_one_that_a_failed_save_left(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let mut stub = rt.block_on(Stub::start(false));
    stub.hold("settings/set");
    let mut app = app_at(b, &rt, dir.path(), stub.socket());
    assert_eq!(rt.block_on(stub.next())["method"], "bus/subscribe");
    app.command(b, W, "zoom.app-in").unwrap();
    let set = rt.block_on(next_call(&mut stub));
    stub.push(&json!({"id": set["id"], "error": {"code": "unavailable", "message": "away"}}));
    rt.block_on(settings_told(b, &mut app));
    assert_eq!(app.settings().provenance("ui.zoom").unwrap().level, Level::Override);
    app.command(b, W, "zoom.app-in").unwrap();
    let set = rt.block_on(next_call(&mut stub));
    stub.push(&json!({"id": set["id"],
        "result": {"key": "ui.zoom", "level": "user", "file": "/x"}}));
    rt.block_on(settings_told(b, &mut app));
    assert_ne!(app.settings().provenance("ui.zoom").unwrap().level, Level::Override);
    (stub, app, rt)
}

fn the_shipped_keys_hold_the_zoom_range_of_the_look(b) {
    let app = App::new(b).unwrap();
    let s = app.settings();
    let (lo, hi) = kvardi::Level::App.range();
    assert_eq!(s.get::<f64>("ui.zoom").unwrap(), 1.0);
    for ok in [lo, hi] {
        s.set_override(b, "ui.zoom", json!(f64::from(ok)), None, "t").unwrap();
    }
    for bad in [lo - 0.1, hi + 0.1] {
        assert!(s.set_override(b, "ui.zoom", json!(f64::from(bad)), None, "t").is_err(), "{bad}");
    }
    app
}
}
