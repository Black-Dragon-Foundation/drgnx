//! `hub_status` with the runners' queue in the hub, in a jobs service, and in one that is down. The two control sockets
//! are the test's, in a folder of its own.

use super::*;
use std::io::{BufRead, BufReader, Write};

/// A private folder, and the path of a hub's main socket in it.
fn place(b: &saman::Blocking) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::Builder::new().prefix("c").tempdir().unwrap();
    let private = std::os::unix::fs::PermissionsExt::from_mode(0o700);
    eitri::fs::set_permissions(b, dir.path(), private).unwrap();
    let socket = dir.path().join("hub-x.sock");
    (dir, socket)
}

/// A control socket at CTL that answers each question with RESULT.
fn answers(b: &saman::Blocking, ctl: &Path, result: Value) {
    let listener = eitri::socket::listen_unix(b, ctl).unwrap();
    saman::spawn_thread("test:control", move |_b| {
        for mut client in listener.incoming().flatten() {
            let mut line = String::new();
            BufReader::new(client.try_clone().unwrap())
                .read_line(&mut line)
                .unwrap();
            let asked: Value = serde_json::from_str(&line).unwrap();
            writeln!(client, "{}", json!({"id": asked["id"], "result": result})).unwrap();
        }
    })
    .unwrap();
}

/// The status that the tool answers for the hub at SOCKET.
fn status_of(socket: &Path) -> Value {
    let tools = HubTools::new(socket);
    let answered = saman::block_on_current(async {
        let asked = tools.call("hub", &json!({"op": "status"}));
        asked.expect("a tool of the bridge").await
    });
    assert_eq!(answered["isError"], false, "{answered}");
    let text = answered["content"][0]["text"].as_str().expect("a text");
    serde_json::from_str(text).expect("the status")
}

#[test]
fn the_status_has_the_queue_of_the_jobs_service() {
    saman::entry(|b| {
        let (dir, socket) = place(b);
        let ctl = dir.path().join("hub-x.ctl.sock");
        answers(b, &ctl, json!({"pid": 1, "runners_queue": null}));
        let jobs = dir.path().join("hub-x.runners.ctl.sock");
        answers(b, &jobs, json!({"pid": 2, "runners_queue": 7}));
        let status = status_of(&socket);
        assert_eq!(status["pid"], 1, "{status}");
        assert_eq!(status["jobs_service"]["runners_queue"], 7, "{status}");
    })
    .unwrap();
}

// the hub's own status is whole when its service is down, and says that the service did not answer
#[test]
fn a_jobs_service_that_is_down_takes_nothing_from_the_status() {
    saman::entry(|b| {
        let (dir, socket) = place(b);
        let ctl = dir.path().join("hub-x.ctl.sock");
        answers(b, &ctl, json!({"pid": 1, "runners_queue": null}));
        let status = status_of(&socket);
        assert_eq!(status["pid"], 1, "{status}");
        assert!(status["jobs_service"]["no_answer"].is_string(), "{status}");
    })
    .unwrap();
}

#[test]
fn a_hub_that_has_the_queue_itself_asks_no_service() {
    saman::entry(|b| {
        let (dir, socket) = place(b);
        let ctl = dir.path().join("hub-x.ctl.sock");
        answers(b, &ctl, json!({"pid": 1, "runners_queue": 3}));
        let status = status_of(&socket);
        assert_eq!(status["runners_queue"], 3, "{status}");
        assert!(status.get("jobs_service").is_none(), "{status}");
    })
    .unwrap();
}
