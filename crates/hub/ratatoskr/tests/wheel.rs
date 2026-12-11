//! Take the wheel across a hub restart (docs/develop/coordination.md, "Take the wheel"), against the real binary.
//! The row starts `ratatoskr-mock` as its agent, which only a `test-hooks` hub launches (unsandboxed): a shipped build's
//! sandbox does not show a program in the checkout's `target/`, and refuses the start.
#![cfg(feature = "test-hooks")]

use crate::support;

use serde_json::{Value, json};
use std::os::unix::fs::PermissionsExt;
use support::{Client, Hub, Root, mock_binary};

/// The lines on C up to the one DONE matches, that one included.
fn until(c: &mut Client, done: impl Fn(&Value) -> bool) -> Value {
    loop {
        let v = c.line().expect("the connection closed early");
        if done(&v) {
            return v;
        }
    }
}

/// An editor connection: `hello`, then `subscribe`.
fn editor(b: &saman::Blocking, socket: &std::path::Path) -> Client {
    let mut e = Client::open(b, socket);
    e.hello(b, socket);
    e.send(json!({"id": 1, "method": "subscribe"}));
    assert_eq!(e.answer(1).0["result"], json!(true));
    e
}

/// [C] Handshake: a real hub announces the hold (`agent-wheel held`) and parks; it ends (TERM) and a second hub
/// process starts on the same root.  The session comes back still held by the user, paused, with the message queued
/// while held still waiting, and a give then lifts the hold.
#[test]
fn restart_while_held_stays_held() {
    saman::entry(|b| {
    let root = Root::new(b);
    let socket = root.socket(b);
    let config = root.dir.path().join("h/c");
    eitri::fs::create_dir_all(b, &config).unwrap();
    let settings = config.join("settings.toml");
    // `--state`: the mock keeps its sessions on disk, so the second hub's mock can resume the first one's (a Claude-kind
    // mock without it answers a resume of an unknown conversation with -32002, as Claude Code does)
    let state = root.dir.path().join("h/mock-state");
    eitri::fs::write(b,
        &settings,
        format!(
            "agents.profiles.mock.command = [{:?}, \"acp\", \"--as\", \"claude\", \"--state\", {:?}]\n",
            mock_binary(b).display().to_string(),
            state.display().to_string()
        ),
    )
    .unwrap();
    eitri::fs::set_permissions(b, &settings, std::fs::Permissions::from_mode(0o600)).unwrap();
    let work = root.dir.path().join("h/work");
    eitri::fs::create_dir_all(b, &work).unwrap();

    let mut hub = Hub::start(b, &root, 1);
    hub.wait_ready(b, &socket);
    let mut e = editor(b, &socket);
    let mut c = Client::open(b, &socket);
    c.hello(b, &socket);
    c.send(json!({"id": 1, "method": "agents/start",
        "params": {"profile": "mock", "cwd": work, "role": "worker"}}));
    let (started, _) = c.answer(1);
    let sid = started["result"]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("{started}: {}", hub.stderr_text(b)))
        .to_string();
    c.send(json!({"id": 2, "method": "agents/wheel/take", "params": {"id": sid}}));
    let (took, _) = c.answer(2);
    assert_eq!(took["result"], json!(true), "{took}");
    // the handshake: the hold is announced
    until(&mut e, |v| {
        v["event"] == "agent-wheel"
            && v["data"]["id"] == sid.as_str()
            && v["data"]["state"] == "held"
    });
    c.send(
        json!({"id": 3, "method": "agents/send", "params": {"id": sid, "text": "kept while held"}}),
    );
    assert_eq!(c.answer(3).0["result"], json!(true));
    drop((c, e));
    hub.term();
    assert!(hub.wait_exit(b).success(), "{}", hub.stderr_text(b));

    let mut hub2 = Hub::start(b, &root, 2);
    hub2.wait_ready(b, &socket);
    let mut c = Client::open(b, &socket);
    c.hello(b, &socket);
    // the session is resumed by the second hub: still held, paused, its queue kept
    let got = skuld::wait_until(
        "the session is resumed",
        support::FAILED_AFTER.as_secs(),
        || {
            c.send(json!({"id": 4, "method": "agents/get", "params": {"id": sid}}));
            let (a, _) = c.answer(4);
            a.get("result").cloned()
        },
    );
    let s = &got["session"];
    assert_eq!(
        (
            s["held_by"].clone(),
            s["paused"].clone(),
            s["queue"].clone()
        ),
        (json!("user"), json!(true), json!(["kept while held"])),
        "{got}: {}",
        hub2.stderr_text(b)
    );
    // no editor is connected: nothing can be unsaved, so the give goes on without asking
    c.send(json!({"id": 5, "method": "agents/wheel/give", "params": {"id": sid}}));
    assert_eq!(c.answer(5).0["result"], json!(true));
    c.send(json!({"id": 6, "method": "agents/get", "params": {"id": sid}}));
    let (a, _) = c.answer(6);
    assert!(a["result"]["session"].get("held_by").is_none(), "{a}");
    hub.end(b);
    hub2.end(b);
}).unwrap();
}
