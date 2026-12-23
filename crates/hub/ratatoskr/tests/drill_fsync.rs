//! The fault drill of the flush (hub isolation R1): with every sync thread of the hub's stores held before its checkpoint
//! (`__test_hold_fsync`), as a disk that does not finish a flush holds it, the control socket, the main socket's reads and
//! writes, and an outside agent's bridge still answer, and the watchdog says no stall. Each hub is in its own temporary
//! root (`support`). The rows need the test hooks.
//!
//! test-pattern: handshake (C): the hold is put in place and seen held (every asked sync thread waits in it) before the
//! first request; each answer has a real-time bound that fails the row in seconds.
#![cfg(feature = "test-hooks")]

use crate::control::{Bridge, tool_text};
use crate::support::{Client, Hub, Root};
use kvedja::control::client::{ask, ctl_of};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// How long a control answer may take: the control thread waits for no store.
const CONTROL_WITHIN: Duration = Duration::from_millis(100);

/// How long a request of the main socket may take with the flush held: it waits for no flush, so this bound is far
/// above its time on any machine and far below a held flush (which never ends while the row looks).
const ANSWER_WITHIN: Duration = Duration::from_secs(2);

/// The drill's hook on SOCKET with PARAMS: the answer's `{asked, held}`.
fn hold(b: &saman::Blocking, socket: &Path, params: Value) -> Value {
    let mut c = Client::open(b, socket);
    c.send(json!({"id": 1, "method": "__test_hold_fsync", "params": params}));
    let (a, _) = c.answer(1);
    a["result"].clone()
}

/// A started hub whose stores' sync threads all wait in the drill's hold: the hub, its socket and its control socket.
fn held_hub(b: &saman::Blocking, root: &Root) -> (Hub, PathBuf, PathBuf) {
    let socket = root.socket(b);
    let mut hub = Hub::start(b, root, 1);
    hub.wait_ready(b, &socket);
    let asked = hold(b, &socket, json!({"on": true, "ask": true}))["asked"]
        .as_u64()
        .unwrap_or(0);
    assert!(
        asked >= 1,
        "the hold asked no sync thread of the hub's stores"
    );
    skuld::wait_until("every asked sync thread waits in the hold", 30, || {
        (hold(b, &socket, json!({}))["held"].as_u64() == Some(asked)).then_some(())
    });
    let ctl = ctl_of(&socket);
    (hub, socket, ctl)
}

/// The answer to METHOD with PARAMS on a user connection of SOCKET, and how long it took.
fn timed(b: &saman::Blocking, socket: &Path, method: &str, params: Value) -> (Value, Duration) {
    let mut c = Client::open(b, socket);
    c.hello(b, socket);
    let began = stund::real::instant();
    c.send(json!({"id": 1, "method": method, "params": params}));
    let (a, _) = c.answer(1);
    (a, began.elapsed())
}

#[test]
fn ping_status_and_hub_status_answer_with_fsync_held() {
    saman::entry(|b| {
        let root = Root::new(b);
        let (hub, socket, ctl) = held_hub(b, &root);
        for method in ["ping", "status"] {
            let began = stund::real::instant();
            ask(b, &ctl, method, Duration::from_secs(5)).unwrap();
            let took = began.elapsed();
            assert!(took < CONTROL_WITHIN, "control {method} took {took:?}");
            let (a, took) = timed(b, &socket, method, json!({}));
            assert!(a.get("error").is_none(), "{a}");
            assert!(took < ANSWER_WITHIN, "{method} took {took:?}");
        }
        let mut bridge = Bridge::start(b, &root);
        bridge.handshake(b);
        bridge.send(json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call",
            "params": {"name": "hub", "arguments": {"op": "status"}}}));
        let answer = bridge
            .answer(b, 3, ANSWER_WITHIN)
            .expect("hub op=status answers with the flush held");
        assert!(!tool_text(&answer).is_empty(), "{answer}");
        hold(b, &socket, json!({"on": false}));
        hub.end(b);
    })
    .unwrap();
}

#[test]
fn an_interactive_read_and_write_answer_with_fsync_held() {
    saman::entry(|b| {
        let root = Root::new(b);
        let (hub, socket, _ctl) = held_hub(b, &root);
        // a read of the runners' queue
        let (a, took) = timed(b, &socket, "jobs/status", json!({}));
        assert!(a.get("error").is_none(), "{a}");
        assert!(took < ANSWER_WITHIN, "jobs/status took {took:?}");
        // a write of a store whose sync thread is held: a settings row of decisions.db
        let (a, took) = timed(
            b,
            &socket,
            "config/settings",
            json!({"overrides": [{"name": "agents.browser-program", "source": "row", "value": "/bin/true"}]}),
        );
        assert!(a.get("error").is_none(), "{a}");
        assert!(took < ANSWER_WITHIN, "config/settings took {took:?}");
        hold(b, &socket, json!({"on": false}));
        hub.end(b);
    })
    .unwrap();
}

#[test]
fn no_ping_is_held_with_fsync_held() {
    saman::entry(|b| {
        let root = Root::new(b);
        let (hub, socket, ctl) = held_hub(b, &root);
        let (a, _) = timed(b, &socket, "status", json!({}));
        assert!(a.get("error").is_none(), "{a}");
        let status = ask(b, &ctl, "status", Duration::from_secs(5)).unwrap();
        assert_eq!(status["stalled"], json!(false), "{status}");
        assert_eq!(status["degraded"], json!([]), "{status}");
        // the end of the hold lets every held checkpoint run
        let after = hold(b, &socket, json!({"on": false}));
        assert_eq!(after["asked"], json!(0), "{after}");
        skuld::wait_until("no sync thread waits in the hold", 30, || {
            (hold(b, &socket, json!({}))["held"] == json!(0)).then_some(())
        });
        // the hub ends with no stall line (`Hub::end` fails the row on one)
        hub.end(b);
    })
    .unwrap();
}
