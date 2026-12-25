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

// J7 proof 2 at the record window itself: the launch is held just before and just after the job's process is kept in the
// store, and the service is killed there. The command waits for that record. With no record the job still waits, and the
// next service runs it, one time; with the record and no word to go, nothing ran and the next service runs it too. In
// both the job ends as one that was never touched
#[cfg(feature = "test-hooks")]
#[test]
fn a_jobs_service_killed_at_the_record_of_a_launch_loses_no_job_and_runs_it_once() {
    saman::entry(|b| {
        let mut root = Root::new(b);
        let held = root.dir.path().join("held");
        eitri::fs::create_dir_all(b, &held).unwrap();
        let named = held.to_string_lossy().into_owned();
        root.extra
            .push(("DRGNX_TEST_LAUNCH_HELD".to_string(), named));
        let socket = root.socket(b);
        let mut hub = Hub::start(b, &root, 2);
        hub.wait_ready(b, &socket);
        let at = root.dir.path().join("h");
        for point in ["before-record", "after-record"] {
            let mark = at.join(format!("ran-{point}"));
            let pid = service(b, &socket, 0).expect("the jobs service runs");
            let window = held.join(point);
            eitri::fs::write(b, &window, "").unwrap();
            let script = format!("echo ran >> '{}'", mark.display());
            let start = json!({"argv": ["sh", "-c", script], "cwd": at, "name": point});
            let asked = send(b, &socket, "exec/start", start);
            wait_with_hub(&hub, b, "the launch is at the window", 30, |_| {
                (!eitri::fs::present(b, &window)).then_some(())
            });
            assert_eq!(lines(b, &mark), 0, "{point}: it ran before its record");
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
            assert_eq!(lines(b, &mark), 1, "{point}: the command's own count");
            // how it ends is what a person sees: passed, no word of the restart, and no second job
            let all = jobs(b, &socket).expect("the jobs");
            let mine: Vec<&Value> = all.iter().filter(|j| j["name"] == point).collect();
            assert_eq!(mine.len(), 1, "{point}: {all:?}");
            assert_eq!(mine[0]["status"], "done", "{point}: {mine:?}");
            assert_eq!(mine[0]["end_reason"]["kind"], "passed", "{point}: {mine:?}");
        }
        hub.end(b);
    })
    .unwrap();
}

// J7 item 8: the job that a service adopts keeps its guard, so one that goes quiet is still ended by it
#[test]
fn an_adopted_job_that_goes_quiet_is_ended_by_its_guard() {
    saman::entry(|b| {
        let root = Root::new(b);
        let socket = root.socket(b);
        let mut hub = Hub::start(b, &root, 2);
        hub.wait_ready(b, &socket);
        let start = json!({"argv": ["sleep", "600"], "cwd": root.dir.path().join("h"), "name": "quiet",
            "timebox_s": 300, "silent_s": 8});
        let started = ask(b, &socket, "exec/start", start).expect("answered");
        let id = started["result"]["id"].as_str().expect("an id").to_owned();
        let pid = service(b, &socket, 0).expect("the jobs service runs");
        kill(pid);
        let row = || ask(b, &socket, "exec/get", json!({"id": id}));
        wait_with_hub(&hub, b, "the next service has the job", 60, |last| {
            let said = service(b, &socket, pid).and_then(|_| row());
            *last = format!("{said:?}");
            said.filter(|r| r["result"]["status"] == "running")
                .map(drop)
        });
        let ended = wait_with_hub(&hub, b, "its guard ends it", 60, |last| {
            let said = row()?;
            *last = said.to_string();
            (said["result"]["status"] != "running").then_some(said)
        });
        assert_eq!(ended["result"]["status"], "infra", "{ended}");
        let why = ended["result"]["end_reason"].to_string();
        assert!(why.contains("silent"), "{ended}");
        hub.end(b);
    })
    .unwrap();
}
