//! The services the hub runs as processes, against the real binary: the test probe stands in the index's place
//! (`DRGNX_TEST_PROBE`), is killed, and is started again. The row needs the test hooks.
#![cfg(feature = "test-hooks")]

use crate::support::{Client, Hub, Root};
use runstav::paths::{self, Env};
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

/// The hub with the probe in the index's place, a client that said hello, and the running probe.
fn with_probe(
    b: &saman::Blocking,
    settings: Option<&str>,
    check: impl FnOnce(&Root, &std::path::Path, &mut Client, &mut u64, Value),
) {
    let mut root = Root::new(b);
    root.extra.push(("DRGNX_TEST_PROBE".into(), "index".into()));
    if let Some(settings) = settings {
        use std::os::unix::fs::PermissionsExt;
        let config = root.dir.path().join("h/c");
        eitri::fs::create_dir_all(b, &config).unwrap();
        let file = config.join("settings.toml");
        eitri::fs::write(b, &file, settings).unwrap();
        eitri::fs::set_permissions(b, &file, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    let socket = root.socket(b);
    let mut hub = Hub::start(b, &root, 2);
    hub.wait_ready(b, &socket);
    let mut c = Client::open(b, &socket);
    c.hello(b, &socket);
    let mut ids = 100;
    let first = running(&mut c, &mut ids, 0);
    check(&root, &socket, &mut c, &mut ids, first);
    hub.end(b);
}

#[test]
fn a_call_that_only_reads_ends_in_its_service_when_its_client_goes() {
    saman::entry(|b| {
        with_probe(b, None, |_, socket, c, ids, _| {
            let mut gone = Client::open(b, socket);
            gone.hello(b, socket);
            probe(&mut gone, 2, "runners/list");
            // the call before this one is in the process when this one is answered
            probe(&mut gone, 3, "probe/echo");
            let (answer, _) = gone.answer(3);
            assert!(answer["result"].is_object(), "{answer}");
            drop(gone);
            skuld::wait_until("the held call is given up", 30, || {
                *ids += 1;
                probe(c, *ids, "probe/dropped");
                let (answer, _) = c.answer(*ids);
                (answer["result"] == 1).then_some(())
            });
        });
    })
    .unwrap();
}

#[test]
fn a_service_has_a_control_socket_and_logs_its_stop() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    saman::entry(|b| {
        with_probe(b, None, |root, socket, c, ids, first| {
            // its own watchdog and forced end answer beside the hub's
            let ctl = paths::ctl_path(&socket.with_extension("index.sock"));
            let line = saman::block_on_current(async {
                let mut stream = tokio::net::UnixStream::connect(&ctl)
                    .await
                    .unwrap_or_else(|e| panic!("{}: {e}", ctl.display()));
                stream
                    .write_all(b"{\"id\":1,\"method\":\"status\"}\n")
                    .await
                    .expect("asked");
                let mut line = String::new();
                stund::real::timeout(
                    std::time::Duration::from_secs(10),
                    BufReader::new(stream).read_line(&mut line),
                )
                .await
                .expect("in time")
                .expect("answered");
                line
            });
            let answer: Value = serde_json::from_str(&line).expect("json");
            assert!(answer["result"].is_object(), "{answer}");

            let pid = i32::try_from(first["pid"].as_u64().expect("a pid")).expect("a pid");
            // SAFETY: a signal to the process the hub named as its service; no memory is touched
            assert_eq!(unsafe { libc::kill(pid, libc::SIGTERM) }, 0);
            let second = running(c, ids, u64::from(pid.unsigned_abs()));
            assert!(second["pid"] != first["pid"], "{second}");
            let vars = root.vars();
            let pairs: Vec<(&str, &str)> =
                vars.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
            let env = Env::new(&pairs, unsafe { libc::geteuid() });
            let log = paths::state_dir(&env).join("hub/service/index");
            skuld::wait_until("the stop is in the service's log", 30, || {
                let entries = eitri::fs::read_dir(b, &log).ok()?;
                entries
                    .filter_map(Result::ok)
                    .filter_map(|e| eitri::fs::read_to_string(b, e.path()).ok())
                    .any(|text| text.contains("SIGTERM"))
                    .then_some(())
            });
        });
    })
    .unwrap();
}

// the bytes the hub sends a service hold the settings it declares, and nothing of the others
#[test]
fn a_service_is_sent_only_the_settings_it_declares() {
    let settings = "search.base = \"base-of-the-probe\"\n\
        [ai.providers.mine]\nname = \"Mine\"\nkind = \"openai\"\n\
        url = \"https://someone:hunter2@example.invalid/v1\"\nkey_env = \"sk-pasted-0123456789\"\n";
    saman::entry(|b| {
        with_probe(b, Some(settings), |_, _, c, ids, _| {
            skuld::wait_until("the settings file reaches the probe", 30, || {
                *ids += 1;
                probe(c, *ids, "probe/settings");
                let (answer, _) = c.answer(*ids);
                let sent = answer["result"].as_str()?.to_string();
                sent.contains("base-of-the-probe").then(|| {
                    assert!(
                        !sent.contains("hunter2") && !sent.contains("sk-pasted"),
                        "{sent}"
                    );
                })
            });
        });
    })
    .unwrap();
}

#[test]
fn the_user_restarts_a_service_from_the_command_line() {
    saman::entry(|b| {
        with_probe(b, None, |root, _, c, ids, first| {
            let out = ratatoskr::proc::Command::new(crate::support::BIN)
                .args(["services", "restart", "index"])
                .env_clear()
                .envs(root.vars())
                .output(b)
                .unwrap();
            assert!(out.status.success(), "{out:?}");
            let old = first["pid"].as_u64().expect("a pid");
            running(c, ids, old);
        });
    })
    .unwrap();
}
