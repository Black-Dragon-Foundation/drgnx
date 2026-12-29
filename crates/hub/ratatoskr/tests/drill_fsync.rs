//! The fault drill of the flush (hub isolation R1): with every sync thread of the hub's stores and of the jobs service's
//! store held before its checkpoint (`__test_hold_fsync`), as a disk that does not finish a flush holds it, the control
//! socket, the main socket's reads and writes, and an outside agent's bridge still answer, and the watchdog says no stall.
//! Each hub is in its own temporary root (`support`). The rows need the test hooks. An answer that is late leaves the
//! evidence of that moment in the row's output ([`Hub::watched`]).
//!
//! test-pattern: handshake (C): the hold is put in place and seen held (every asked sync thread waits in it) before the
//! first request, and it is seen held again after each answer: so no answer waited for a flush. How fast an answer comes
//! is the machine's: a real-time bound only ends a row whose answer never comes.
#![cfg(feature = "test-hooks")]

use crate::control::{Bridge, tool_text};
use crate::support::{Client, FAILED_AFTER, Hub, Root};
use kvedja::control::client::{ask, ctl_of};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// After this the evidence of a late answer is taken. It fails nothing.
const LATE: Duration = Duration::from_secs(2);

/// The two processes whose stores the drill holds, as the hook's params name them: the jobs service, which alone has
/// `jobs.db`, and the hub.
const PROCESSES: [Option<&str>; 2] = [Some("runners"), None];

/// The drill's hook on SOCKET with PARAMS, in the process SERVICE (none: the hub): the answer's `{asked, held}`.
fn hold(b: &saman::Blocking, socket: &Path, service: Option<&str>, mut params: Value) -> Value {
    if let Some(service) = service {
        params["service"] = json!(service);
    }
    let mut c = Client::open(b, socket);
    c.send(json!({"id": 1, "method": "__test_hold_fsync", "params": params}));
    let (a, _) = c.answer(1);
    a["result"].clone()
}

/// The hold ends in both processes, and lets every held checkpoint run.
fn release(b: &saman::Blocking, socket: &Path) {
    for service in PROCESSES {
        let after = hold(b, socket, service, json!({"on": false}));
        assert_eq!(after["asked"], json!(0), "{service:?}: {after}");
    }
}

/// How many sync threads each of [`PROCESSES`] has in the drill's hold.
type Held = [u64; 2];

/// Every sync thread of HELD still waits in the hold, after WHAT was answered: the answer waited for none of their flushes.
fn still_held(b: &saman::Blocking, socket: &Path, held: Held, what: &str) {
    for (service, held) in PROCESSES.into_iter().zip(held) {
        let now = hold(b, socket, service, json!({}));
        // a store that was opened later can have its sync thread in the hold too
        assert!(
            now["held"].as_u64() >= Some(held),
            "{service:?}: of {held} held flushes one went on before the answer of {what}: {now}"
        );
    }
}

/// A started hub whose stores' sync threads all wait in the drill's hold, and its jobs service's too: the hub, its socket,
/// its control socket and the threads held.
fn held_hub(b: &saman::Blocking, root: &Root) -> (Hub, PathBuf, PathBuf, Held) {
    let socket = root.socket(b);
    let mut hub = Hub::start(b, root, 1);
    hub.wait_ready(b, &socket);
    // the service opens its store at the latest for a question
    let a = answered(b, (&hub, root), &socket, "jobs/status", json!({}));
    assert!(a.get("error").is_none(), "{a}");
    let held = PROCESSES.map(|service| {
        // else the hub held its own stores for the service's
        let before = hold(b, &socket, service, json!({}));
        assert_eq!(
            before["held"],
            json!(0),
            "{service:?} is held before its turn: {before}"
        );
        let said = hold(b, &socket, service, json!({"on": true, "ask": true}));
        let asked = said["asked"].as_u64().unwrap_or(0);
        assert!(
            asked >= 1,
            "{service:?}: the hold asked no sync thread of its stores: {said}"
        );
        skuld::wait_until("every asked sync thread waits in the hold", 30, || {
            (hold(b, &socket, service, json!({}))["held"].as_u64() == Some(asked)).then_some(())
        });
        asked
    });
    let ctl = ctl_of(&socket);
    (hub, socket, ctl, held)
}

/// The answer of HUB, of ROOT, to METHOD with PARAMS on a user connection of SOCKET.
fn answered(
    b: &saman::Blocking,
    (hub, root): (&Hub, &Root),
    socket: &Path,
    method: &str,
    params: Value,
) -> Value {
    let mut c = Client::open(b, socket);
    c.hello(b, socket);
    c.send(json!({"id": 1, "method": method, "params": params}));
    hub.watched(b, root, LATE, || c.answer(1)).0
}

#[test]
fn ping_status_and_hub_status_answer_with_fsync_held() {
    saman::entry(|b| {
        let root = Root::new(b);
        let (hub, socket, ctl, held) = held_hub(b, &root);
        for method in ["ping", "status"] {
            hub.watched(b, &root, LATE, || ask(b, &ctl, method, FAILED_AFTER))
                .unwrap();
            still_held(b, &socket, held, &format!("the control socket's {method}"));
            let a = answered(b, (&hub, &root), &socket, method, json!({}));
            assert!(a.get("error").is_none(), "{a}");
            still_held(b, &socket, held, method);
        }
        let mut bridge = Bridge::start(b, &root);
        bridge.handshake(b);
        bridge.send(json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call",
            "params": {"name": "hub", "arguments": {"op": "status"}}}));
        let answer = hub
            .watched(b, &root, LATE, || bridge.answer(b, 3, FAILED_AFTER))
            .unwrap();
        assert!(!tool_text(&answer).is_empty(), "{answer}");
        still_held(b, &socket, held, "the bridge's hub status");
        release(b, &socket);
        hub.end(b);
    })
    .unwrap();
}

#[test]
fn an_interactive_read_and_write_answer_with_fsync_held() {
    saman::entry(|b| {
        let root = Root::new(b);
        let (hub, socket, _ctl, held) = held_hub(b, &root);
        let asked = [
            // a read of the runners' queue
            ("jobs/status", json!({})),
            // a write of a store of the hub whose sync thread is held: a settings row of decisions.db
            (
                "config/settings",
                json!({"overrides": [{"name": "agents.browser-program", "source": "row", "value": "/bin/true"}]}),
            ),
            // a write of jobs.db, in the jobs service: a job is recorded before its start is answered
            (
                "exec/start",
                json!({"argv": ["true"], "cwd": root.dir.path().join("h"), "name": "held"}),
            ),
            // and a read behind that write
            ("exec/list", json!({})),
        ];
        for (method, params) in asked {
            let a = answered(b, (&hub, &root), &socket, method, params);
            assert!(a.get("error").is_none(), "{method}: {a}");
            still_held(b, &socket, held, method);
        }
        release(b, &socket);
        hub.end(b);
    })
    .unwrap();
}

#[test]
fn no_ping_is_held_with_fsync_held() {
    saman::entry(|b| {
        let root = Root::new(b);
        let (hub, socket, ctl, held) = held_hub(b, &root);
        let a = answered(b, (&hub, &root), &socket, "status", json!({}));
        assert!(a.get("error").is_none(), "{a}");
        let status = ask(b, &ctl, "status", FAILED_AFTER).unwrap();
        still_held(b, &socket, held, "the control socket's status");
        assert_eq!(status["stalled"], json!(false), "{status}");
        assert_eq!(status["degraded"], json!([]), "{status}");
        release(b, &socket);
        for service in PROCESSES {
            skuld::wait_until("no sync thread waits in the hold", 30, || {
                (hold(b, &socket, service, json!({}))["held"] == json!(0)).then_some(())
            });
        }
        // the hub ends with no stall line (`Hub::end` fails the row on one)
        hub.end(b);
    })
    .unwrap();
}

/// A row that fails for time says what each thread did at that moment, in the jobs service too, and how long the machine's
/// work waited for the disk: without them nobody can say if the machine or the product was late.
#[cfg(target_os = "linux")]
#[test]
fn the_evidence_of_a_late_answer_has_the_threads_of_the_jobs_service_and_the_pressure() {
    saman::entry(|b| {
        let root = Root::new(b);
        let (hub, socket, _ctl, _held) = held_hub(b, &root);
        let said = hub.machine_evidence(b);
        let has = |start: &str, part: &str| {
            assert!(
                said.iter()
                    .any(|l| l.starts_with(start) && l.contains(part)),
                "no line `{start}` with `{part}`: {said:#?}"
            );
        };
        for of in ["cpu", "io", "memory"] {
            has(&format!("pressure {of}: "), "avg10=");
        }
        has("hub (pid ", " state=");
        has("service runners (pid ", " state=");
        release(b, &socket);
        hub.end(b);
    })
    .unwrap();
}
