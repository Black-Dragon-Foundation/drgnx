//! The jobs service of a hub as its own process, killed: a job's command never runs two times, and a job whose command
//! ran goes on in the service that starts next.

use crate::support::{Hub, Root, ask, send, wait_with_hub};
use serde_json::{Value, json};
use std::path::Path;

/// The pid of the running jobs service, other than NOT.
fn service(b: &saman::Blocking, socket: &Path, not: u64) -> Option<u64> {
    let listed = ask(b, socket, "services/list", json!({}))?;
    let all = listed["result"]["services"].as_array()?;
    let runners = all.iter().find(|s| s["service"] == "runners")?;
    runners["pid"]
        .as_u64()
        .filter(|pid| runners["state"] == "running" && *pid != not)
}

fn kill(pid: u64) {
    let pid = i32::try_from(pid).expect("a pid");
    // SAFETY: a signal to the process that the hub names as its jobs service; no memory is touched
    assert_eq!(unsafe { libc::kill(pid, libc::SIGKILL) }, 0);
}

/// The jobs of the service; none while it does not answer.
fn jobs(b: &saman::Blocking, socket: &Path) -> Option<Vec<Value>> {
    let listed = ask(b, socket, "exec/list", json!({}))?;
    listed["result"]["jobs"].as_array().cloned()
}

fn lines(b: &saman::Blocking, file: &Path) -> usize {
    eitri::fs::read_to_string(b, file).map_or(0, |text| text.lines().count())
}

// J7 proof 2: the service dies while it starts a job. The command counts its own runs
#[test]
fn a_jobs_service_killed_at_a_start_never_runs_the_command_two_times() {
    saman::entry(|b| {
        let root = Root::new(b);
        let socket = root.socket(b);
        let mut hub = Hub::start(b, &root, 2);
        hub.wait_ready(b, &socket);
        let at = root.dir.path().join("h");
        // the service is killed at once after the start is sent, when the job is listed, and when its command has run
        for point in 0..3 {
            let mark = at.join(format!("ran-{point}"));
            let pid = service(b, &socket, 0).expect("the jobs service runs");
            let script = format!("echo ran >> '{}'; sleep 2", mark.display());
            let start =
                json!({"argv": ["sh", "-c", script], "cwd": at, "name": format!("p{point}")});
            let asked = send(b, &socket, "exec/start", start);
            match point {
                0 => {}
                1 => wait_with_hub(&hub, b, "the job is listed", 30, |last| {
                    let all = jobs(b, &socket);
                    *last = format!("{all:?}");
                    let name = format!("ran-{point}");
                    all.iter()
                        .flatten()
                        .any(|j| j.to_string().contains(&name))
                        .then_some(())
                }),
                _ => wait_with_hub(&hub, b, "the command runs", 30, |_| {
                    (lines(b, &mark) > 0).then_some(())
                }),
            }
            kill(pid);
            drop(asked);
            let what = "the service runs again and no job waits or runs";
            wait_with_hub(&hub, b, what, 60, |last| {
                let all = service(b, &socket, pid).and_then(|_| jobs(b, &socket));
                *last = format!("{all:?}");
                all.is_some_and(|all| {
                    all.iter()
                        .all(|j| j["status"] != "queued" && j["status"] != "running")
                })
                .then_some(())
            });
            let ran = lines(b, &mark);
            assert!(ran <= 1, "point {point}: the command ran {ran} times");
            if point == 2 {
                assert_eq!(ran, 1, "point {point}");
            }
        }
        hub.end(b);
    })
    .unwrap();
}
