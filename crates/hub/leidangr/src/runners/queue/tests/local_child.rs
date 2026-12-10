//! This machine's own runner as a child process (hub supervisor, S5): `sleipnir serve` runs in a process of its own under
//! `saman::supervise`, so the hub holds no runner thread and no NVML. The bundle's `sleipnir` is a shell script that
//! writes its pid and arguments to a file, then waits for its stdin to end, as `serve` does.
//! test-pattern: gated: a real child process (the script) on the real clock; the restart wait is on `stund::Manual`,
//! moved by hand; every wait is a bounded poll of what the child wrote or what the child's beat says.

use super::*;
use crate::runners::here;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// A bundle folder whose `sleipnir` appends `PID ARGS` to a marker and then runs BODY; the marker's path.
fn bundle(dir: &Path, body: &str) -> (PathBuf, PathBuf) {
    let arch = dir.join("bundles").join(std::env::consts::ARCH);
    eitri::fs::create_dir_all(&arch).unwrap();
    let marker = dir.join("marker");
    let sleipnir = arch.join("sleipnir");
    let (at, text) = (
        sleipnir.clone(),
        format!(
            "#!/bin/sh\necho \"$$ $*\" >> '{}'\n{body}\n",
            marker.display()
        ),
    );
    crate::blocking(move |b| eitri::fs::write(b, &at, text)).unwrap();
    eitri::fs::set_permissions(&sleipnir, std::fs::Permissions::from_mode(0o755)).unwrap();
    (dir.join("bundles"), marker)
}

/// The lines of the marker (one per start of the child).
fn starts(marker: &Path) -> Vec<String> {
    let marker = marker.to_path_buf();
    crate::blocking(move |b| eitri::read_string(b, &marker, eitri::SMALL_FILE))
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect()
}

/// Waits (bounded) until the child has started N times.
async fn started(marker: &Path, n: usize) -> Vec<String> {
    skuld::wait_until_async(&format!("the child's start number {n}"), 20, || async {
        let lines = starts(marker);
        (lines.len() >= n).then_some(lines)
    })
    .await
}

fn pid_of(line: &str) -> i32 {
    line.split(' ').next().unwrap().parse().unwrap()
}

/// This process's thread names.
fn threads() -> Vec<String> {
    crate::blocking(|b| {
        eitri::fs::read_dir("/proc/self/task")
            .unwrap()
            .flatten()
            .filter_map(|t| eitri::read_string(b, &t.path().join("comm"), eitri::SMALL_FILE).ok())
            .map(|n| n.trim().to_string())
            .collect()
    })
}

/// The beat the local runner's supervisor owns, found among the beats made since LISTEN.
fn runner_beat(
    rx: &std::sync::mpsc::Receiver<std::sync::Weak<saman::beat::Beat>>,
) -> Option<std::sync::Arc<saman::beat::Beat>> {
    rx.try_iter()
        .filter_map(|w| w.upgrade())
        .find(|b| b.now().name == "local-runner")
}

/// Waits (bounded) until the supervisor is in its backoff: its own state says so (its beat), and its wait is on the clock.
/// A wait on the clock alone is not the supervisor's (another timer of the queue may sleep on it), and an `advance` before
/// the supervisor sleeps is lost: the sleep would wait for a time that never comes.
async fn in_backoff(beat: &saman::beat::Beat, clock: &stund::Manual) {
    skuld::wait_until_async("the supervisor waits its backoff", 20, || async {
        (beat.now().label == "backoff" && clock.sleepers() >= 1).then_some(())
    })
    .await;
}

// the hub's own runner is a process: `sleipnir serve` with the runner's flags, not a pid of the hub, and no thread of
// `serve` (link, telemetry, the runner itself) in the hub
#[test]
fn the_local_runner_is_a_child_process() {
    saman::block_on_current(async move {
        let d = tempfile::tempdir().unwrap();
        let (q, _rx) = test_queue(d.path(), None, true);
        let (bundles, marker) = bundle(d.path(), "exec cat > /dev/null");
        start_here(
            &q,
            here::Spec {
                root: d.path().join("runner"),
                bundles: Some(bundles),
                platform: None,
            },
        )
        .unwrap();
        let lines = started(&marker, 1).await;
        let (pid, args) = lines[0].split_once(' ').unwrap();
        assert_ne!(pid.parse::<i32>().unwrap(), std::process::id() as i32);
        let args: Vec<&str> = args.split(' ').collect();
        assert_eq!(args[0], "serve", "{args:?}");
        for (flag, value) in [
            ("--prefix", "local"),
            ("--name", "local"),
            ("--scheduler", here::SCHEDULER),
            ("--profile", "workstation"),
        ] {
            let at = args.iter().position(|a| *a == flag);
            assert!(
                at.is_some_and(|i| args.get(i + 1) == Some(&value)),
                "{flag} {value} in {args:?}"
            );
        }
        assert!(args.contains(&"--light"), "{args:?}");
        let ours = threads();
        for gone in ["local-runner", "serve-link", "serve-telemetry"] {
            assert!(
                !ours.iter().any(|t| t == gone),
                "no thread {gone} in the hub: {ours:?}"
            );
        }
        assert!(q.runner_on_owner(LOCAL).is_some());
    })
}

// a runner that is killed (SIGKILL) comes back after its backoff: a new process, the same arguments
#[test]
fn a_killed_local_runner_comes_back() {
    let clock = stund::Manual::default();
    let _guard = clock.on_this_thread();
    let beats = saman::beat::listen();
    saman::block_on_current(async move {
        let d = tempfile::tempdir().unwrap();
        let (q, _rx) = test_queue(d.path(), None, true);
        let (bundles, marker) = bundle(d.path(), "exec cat > /dev/null");
        start_here(
            &q,
            here::Spec {
                root: d.path().join("runner"),
                bundles: Some(bundles),
                platform: None,
            },
        )
        .unwrap();
        let beat = runner_beat(&beats).expect("the supervisor's beat");
        let first = started(&marker, 1).await;
        let pid = pid_of(&first[0]);
        // SAFETY: kill(2) on the child the hub started (its own process group leader)
        assert_eq!(unsafe { libc::kill(pid, libc::SIGKILL) }, 0);
        in_backoff(&beat, &clock).await;
        clock.advance(Duration::from_secs(8));
        let both = started(&marker, 2).await;
        assert_ne!(pid_of(&both[1]), pid, "a new process: {both:?}");
        assert_eq!(
            both[0].split_once(' ').unwrap().1,
            both[1].split_once(' ').unwrap().1,
            "the same arguments"
        );
    })
}

/// Whether process PID runs (a zombie does not: it is dead and waits for its parent's wait).
fn runs(pid: i32) -> bool {
    crate::blocking(move |b| {
        eitri::read_string(
            b,
            Path::new(&format!("/proc/{pid}/stat")),
            eitri::SMALL_FILE,
        )
    })
    .is_ok_and(|s| {
        s.rsplit_once(')')
            .and_then(|(_, rest)| rest.split_whitespace().next().map(|st| st != "Z"))
            .unwrap_or(false)
    })
}

// the queue's stop ends this machine's runner: its supervisor's task ends, no new process starts, and the process the
// hub started ends (its control channel closes with the queue's state). Red before the stop owned the task.
#[test]
fn the_queue_stop_ends_the_local_runner() {
    saman::block_on_current(async move {
        let d = tempfile::tempdir().unwrap();
        let (q, _rx) = test_queue(d.path(), None, true);
        let (bundles, marker) = bundle(d.path(), "exec cat > /dev/null");
        start_here(
            &q,
            here::Spec {
                root: d.path().join("runner"),
                bundles: Some(bundles),
                platform: None,
            },
        )
        .unwrap();
        let pid = pid_of(&started(&marker, 1).await[0]);
        assert!(runs(pid), "the runner process runs");
        assert!(q.end().is_some(), "the queue ended");
        assert!(q.is_stopped());
        skuld::wait_until_async("the runner process ended with the queue", 20, || async {
            (!runs(pid)).then_some(())
        })
        .await;
        assert_eq!(starts(&marker).len(), 1, "no second process started");
    })
}

// a runner that dies at each start is started three times again, then it stays down: no fifth process, and its beat
// says so
#[test]
fn a_local_runner_that_keeps_crashing_stays_down() {
    let clock = stund::Manual::default();
    let _guard = clock.on_this_thread();
    let beats = saman::beat::listen();
    saman::block_on_current(async move {
        let d = tempfile::tempdir().unwrap();
        let (q, _rx) = test_queue(d.path(), None, true);
        let (bundles, marker) = bundle(d.path(), "exit 1");
        start_here(
            &q,
            here::Spec {
                root: d.path().join("runner"),
                bundles: Some(bundles),
                platform: None,
            },
        )
        .unwrap();
        // the beat is made when the supervisor is: taken once (the listener hands each beat out once)
        let beat = runner_beat(&beats).expect("the supervisor's beat");
        for n in 1..=3 {
            started(&marker, n).await;
            in_backoff(&beat, &clock).await;
            clock.advance(Duration::from_secs(8));
        }
        started(&marker, 4).await;
        skuld::wait_until_async("the runner is down", 20, || async {
            (beat.now().label == "down").then_some(())
        })
        .await;
        assert_eq!(clock.sleepers(), 0, "no wait is left: it stays down");
        assert_eq!(
            starts(&marker).len(),
            4,
            "the first start and three restarts"
        );
    })
}
