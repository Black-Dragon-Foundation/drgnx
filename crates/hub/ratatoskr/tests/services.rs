//! The services the hub runs as processes, against the real binary: the test probe stands in the index's place
//! (`DRGNX_TEST_PROBE`), is killed, and is started again. The row needs the test hooks.
#![cfg(feature = "test-hooks")]

use crate::support::{Client, Hub, Root};
use serde_json::{Value, json};

/// The one service of `services/list`.
fn service(c: &mut Client, id: u64) -> Value {
    c.send(json!({"id": id, "method": "services/list"}));
    let (answer, _) = c.answer(id);
    answer["result"]["services"][0].clone()
}

/// The service once it is running as another process than NOT.
fn running(c: &mut Client, ids: &mut u64, not: u64) -> Value {
    skuld::wait_until("the probe runs", 30, || {
        *ids += 1;
        let s = service(c, *ids);
        (s["state"] == "running" && s["pid"] != not).then_some(s)
    })
}

fn probe(c: &mut Client, id: u64, method: &str) {
    c.send(json!({"id": id, "method": "__test_probe",
        "params": {"service": "index", "method": method, "params": {"n": id}}}));
}

#[test]
fn a_killed_service_fails_its_call_and_is_started_again() {
    saman::entry(|b| {
        let mut root = Root::new(b);
        root.extra.push(("DRGNX_TEST_PROBE".into(), "index".into()));
        let socket = root.socket(b);
        let mut hub = Hub::start(b, &root, 2);
        hub.wait_ready(b, &socket);
        let mut c = Client::open(b, &socket);
        c.hello(b, &socket);
        let mut ids = 100;
        let first = running(&mut c, &mut ids, 0);
        assert_eq!(first["service"], "index", "{first}");
        probe(&mut c, 1, "probe/echo");
        let (answer, _) = c.answer(1);
        assert_eq!(answer["result"]["echo"], json!({"n": 1}), "{answer}");
        assert_eq!(answer["result"]["pid"], first["pid"], "{answer}");

        probe(&mut c, 2, "probe/hold");
        // the call is in the process before it is killed: one that was not sent would say `sent: false`
        probe(&mut c, 3, "probe/echo");
        let (answer, _) = c.answer(3);
        assert!(answer["result"].is_object(), "{answer}");
        let pid = i32::try_from(first["pid"].as_u64().expect("a pid")).expect("a pid");
        // SAFETY: a signal to the process the hub named as its service; no memory is touched
        assert_eq!(unsafe { libc::kill(pid, libc::SIGKILL) }, 0);
        let (answer, _) = c.answer(2);
        assert_eq!(answer["error"]["code"], "unavailable", "{answer}");
        assert_eq!(answer["error"]["data"]["sent"], true, "{answer}");

        let second = running(&mut c, &mut ids, u64::from(pid.unsigned_abs()));
        probe(&mut c, 4, "probe/echo");
        let (answer, _) = c.answer(4);
        assert_eq!(answer["result"]["pid"], second["pid"], "{answer}");
        hub.end(b);
    })
    .unwrap();
}
