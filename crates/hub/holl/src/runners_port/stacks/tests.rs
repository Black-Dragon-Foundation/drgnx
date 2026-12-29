//! What the hub's dump says of a jobs service that is down, that hangs, and that answers. The service is a socket of the
//! test, in a folder of its own.

use super::*;
use serde_json::json;
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;

/// A private folder, and the path of a control socket in it.
fn place(b: &saman::Blocking) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::Builder::new().prefix("c").tempdir().unwrap();
    let private = std::os::unix::fs::PermissionsExt::from_mode(0o700);
    eitri::fs::set_permissions(b, dir.path(), private).unwrap();
    let ctl = dir.path().join("hub.runners.ctl.sock");
    (dir, ctl)
}

/// A control socket at CTL that answers each question of its METHOD with `answer(METHOD)`.
fn answers(b: &saman::Blocking, ctl: &Path, answer: fn(&str) -> Value) {
    let listener = eitri::socket::listen_unix(b, ctl).unwrap();
    saman::spawn_thread("test:control", move |_b| {
        for mut client in listener.incoming().flatten() {
            let mut line = String::new();
            BufReader::new(client.try_clone().unwrap())
                .read_line(&mut line)
                .unwrap();
            let asked: Value = serde_json::from_str(&line).unwrap();
            let result = answer(asked["method"].as_str().unwrap());
            writeln!(client, "{}", json!({"id": asked["id"], "result": result})).unwrap();
        }
    })
    .unwrap();
}

fn a_busy_service(method: &str) -> Value {
    match method {
        "status" => json!({
            "pid": 42, "build": "b1", "runners_queue": 7, "degraded": ["runners-queue"],
            "jobs_writer": {"depth": 3, "age_ms": 250},
        }),
        "stacks" => json!({"path": "/logs/stacks-1.txt"}),
        other => panic!("asked {other}"),
    }
}

// the queue is in the service's process: the hub's dump says how it is, and the user's dump makes the service's own
#[test]
fn the_dump_has_the_queue_of_the_jobs_service() {
    saman::entry(|b| {
        let (_dir, ctl) = place(b);
        answers(b, &ctl, a_busy_service);
        let text = said(b, &ctl, true);
        for part in [
            "pid 42",
            "messages waiting for its runners queue: 7",
            r#""depth":3"#,
            r#"stand still: ["runners-queue"]"#,
            "its own dump: /logs/stacks-1.txt",
        ] {
            assert!(text.contains(part), "{part}: {text}");
        }
        // a dump that a stall made asks for no second one
        let text = said(b, &ctl, false);
        assert!(!text.contains("its own dump"), "{text}");
    })
    .unwrap();
}

#[test]
fn a_service_with_no_open_queue_says_so() {
    saman::entry(|b| {
        let (_dir, ctl) = place(b);
        answers(b, &ctl, |_| json!({"pid": 42, "runners_queue": null}));
        let text = said(b, &ctl, false);
        assert!(text.contains("its runners queue is not open"), "{text}");
    })
    .unwrap();
}

#[test]
fn a_service_that_is_down_is_one_line_of_the_dump() {
    saman::entry(|b| {
        let (_dir, ctl) = place(b);
        let text = said(b, &ctl, true);
        assert!(
            text.starts_with("the jobs service does not answer"),
            "{text}"
        );
        assert_eq!(text.lines().count(), 1, "{text}");
    })
    .unwrap();
}

// its control thread takes the connection and never answers: the part ends inside the dump's own bound for it
#[test]
fn a_service_that_hangs_ends_at_the_bound() {
    saman::entry(|b| {
        let (_dir, ctl) = place(b);
        let _never_accepts = eitri::socket::listen_unix(b, &ctl).unwrap();
        let text = said(b, &ctl, true);
        assert!(
            text.starts_with("the jobs service does not answer"),
            "{text}"
        );
        // a service with no answer is not asked for its dump: that would be a second wait
        assert_eq!(text.lines().count(), 1, "{text}");
    })
    .unwrap();
}
