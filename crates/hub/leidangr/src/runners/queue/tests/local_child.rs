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
fn bundle(b2: &saman::Blocking, dir: &Path, body: &str) -> (PathBuf, PathBuf) {
    let arch = dir.join("bundles").join(std::env::consts::ARCH);
    eitri::fs::create_dir_all(b2, &arch).unwrap();
    let marker = dir.join("marker");
    let sleipnir = arch.join("sleipnir");
    let (at, text) = (
        sleipnir.clone(),
        format!(
            "#!/bin/sh\necho \"$$ $*\" >> '{}'\n{body}\n",
            marker.display()
        ),
    );
    crate::blocking(b2, move |b| eitri::fs::write(b, &at, text)).unwrap();
    eitri::fs::set_permissions(b2, &sleipnir, std::fs::Permissions::from_mode(0o755)).unwrap();
    // the other files of the bundle's list: an install refuses a bundle that lacks one
    for name in crate::runners::bundle::files(std::env::consts::ARCH, false)
        .iter()
        .skip(1)
    {
        eitri::replace_file(b2, &arch.join(name), b"x").unwrap();
    }
    (dir.join("bundles"), marker)
}

/// The lines of the marker (one per start of the child).
fn starts(b2: &saman::Blocking, marker: &Path) -> Vec<String> {
    let marker = marker.to_path_buf();
    crate::blocking(b2, move |b| {
        eitri::read_string(b, &marker, eitri::SMALL_FILE)
    })
    .unwrap_or_default()
    .lines()
    .map(str::to_string)
    .collect()
}

/// Waits (bounded) until the child has started N times.
async fn started(b: &saman::Blocking, marker: &Path, n: usize) -> Vec<String> {
    skuld::wait_until_async(&format!("the child's start number {n}"), 20, || async {
        let lines = starts(b, marker);
        (lines.len() >= n).then_some(lines)
    })
    .await
}

fn pid_of(line: &str) -> i32 {
    line.split(' ').next().unwrap().parse().unwrap()
}

/// This process's thread names.
fn threads(b2: &saman::Blocking) -> Vec<String> {
    crate::blocking(b2, |b| {
        eitri::fs::read_dir(b, Path::new(crate::platform::PROC).join("self/task"))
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
    saman::entry(|b| {
        saman::block_on_current(async move {
            let d = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, d.path(), None, true);
            let (bundles, marker) = bundle(b, d.path(), "exec cat > /dev/null");
            start_here(
                b,
                &q,
                here::Spec {
                    root: d.path().join("runner"),
                    bundles: Some(bundles),
                    platform: None,
                    probe: Default::default(),
                },
            )
            .unwrap();
            let lines = started(b, &marker, 1).await;
            let (pid, args) = lines[0].split_once(' ').unwrap();
            assert_ne!(pid.parse::<i32>().unwrap(), std::process::id() as i32);
            let args: Vec<&str> = args.split(' ').collect();
            assert_eq!(args[0], "serve", "{args:?}");
            for (flag, value) in [("--prefix", "local"), ("--name", "local")] {
                let at = args.iter().position(|a| *a == flag);
                assert!(
                    at.is_some_and(|i| args.get(i + 1) == Some(&value)),
                    "{flag} {value} in {args:?}"
                );
            }
            assert!(args.contains(&"--light"), "{args:?}");
            // no reservation files: no scheduler name
            assert!(!args.contains(&"--scheduler"), "{args:?}");
            // the role is the hub's `machine` frame, no flag
            assert!(!args.contains(&"--profile"), "{args:?}");
            let ours = threads(b);
            for gone in [
                "local-runner",
                "serve-link",
                "serve-telemetry",
                "serve-history",
            ] {
                assert!(
                    !ours.iter().any(|t| t == gone),
                    "no thread {gone} in the hub: {ours:?}"
                );
            }
            assert!(q.runner_on_owner(LOCAL).is_some());
        })
    })
    .unwrap();
}

// a runner that is killed (SIGKILL) comes back after its backoff: a new process, the same arguments
#[test]
fn a_killed_local_runner_comes_back() {
    saman::entry(|b| {
        let clock = stund::Manual::default();
        let _guard = clock.on_this_thread();
        let beats = saman::beat::listen();
        saman::block_on_current(async move {
            let d = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, d.path(), None, true);
            let (bundles, marker) = bundle(b, d.path(), "exec cat > /dev/null");
            start_here(
                b,
                &q,
                here::Spec {
                    root: d.path().join("runner"),
                    bundles: Some(bundles),
                    platform: None,
                    probe: Default::default(),
                },
            )
            .unwrap();
            let beat = runner_beat(&beats).expect("the supervisor's beat");
            let first = started(b, &marker, 1).await;
            let pid = pid_of(&first[0]);
            // SAFETY: kill(2) on the child the hub started (its own process group leader)
            assert_eq!(unsafe { libc::kill(pid, libc::SIGKILL) }, 0);
            in_backoff(&beat, &clock).await;
            clock.advance(Duration::from_secs(8));
            let both = started(b, &marker, 2).await;
            assert_ne!(pid_of(&both[1]), pid, "a new process: {both:?}");
            assert_eq!(
                both[0].split_once(' ').unwrap().1,
                both[1].split_once(' ').unwrap().1,
                "the same arguments"
            );
        })
    })
    .unwrap();
}

/// Whether process PID runs (a zombie does not: it is dead and waits for its parent's wait).
fn runs(b2: &saman::Blocking, pid: i32) -> bool {
    crate::blocking(b2, move |b| {
        eitri::read_string(
            b,
            &Path::new(crate::platform::PROC)
                .join(pid.to_string())
                .join("stat"),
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
    saman::entry(|b| {
        saman::block_on_current(async move {
            let d = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, d.path(), None, true);
            let (bundles, marker) = bundle(b, d.path(), "exec cat > /dev/null");
            start_here(
                b,
                &q,
                here::Spec {
                    root: d.path().join("runner"),
                    bundles: Some(bundles),
                    platform: None,
                    probe: Default::default(),
                },
            )
            .unwrap();
            let pid = pid_of(&started(b, &marker, 1).await[0]);
            assert!(runs(b, pid), "the runner process runs");
            assert!(q.end(b).is_some(), "the queue ended");
            assert!(q.is_stopped());
            skuld::wait_until_async("the runner process ended with the queue", 20, || async {
                (!runs(b, pid)).then_some(())
            })
            .await;
            assert_eq!(starts(b, &marker).len(), 1, "no second process started");
        })
    })
    .unwrap();
}

// a runner that dies at each start is started three times again, then it stays down: no fifth process, and its beat
// says so
#[test]
fn a_local_runner_that_keeps_crashing_stays_down() {
    saman::entry(|b| {
        let clock = stund::Manual::default();
        let _guard = clock.on_this_thread();
        let beats = saman::beat::listen();
        saman::block_on_current(async move {
            let d = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, d.path(), None, true);
            let (bundles, marker) = bundle(b, d.path(), "exit 1");
            start_here(
                b,
                &q,
                here::Spec {
                    root: d.path().join("runner"),
                    bundles: Some(bundles),
                    platform: None,
                    probe: Default::default(),
                },
            )
            .unwrap();
            // the beat is made when the supervisor is: taken once (the listener hands each beat out once)
            let beat = runner_beat(&beats).expect("the supervisor's beat");
            for n in 1..=3 {
                started(b, &marker, n).await;
                in_backoff(&beat, &clock).await;
                clock.advance(Duration::from_secs(8));
            }
            started(b, &marker, 4).await;
            skuld::wait_until_async("the runner is down", 20, || async {
                (beat.now().label == "down").then_some(())
            })
            .await;
            assert_eq!(clock.sleepers(), 0, "no wait is left: it stays down");
            assert_eq!(
                starts(b, &marker).len(),
                4,
                "the first start and three restarts"
            );
        })
    })
    .unwrap();
}

// another hub's runner has the account: this hub's own `serve` is refused once and is not started again and again, also
// hours later. The hub's status and this machine's line of `jobs` say who has the account and what to do, and the user's
// `runner resume local` tries again
#[test]
fn a_local_runner_that_is_refused_is_started_again_only_when_the_user_asks() {
    saman::entry(|b| {
        let clock = stund::Manual::default();
        let _guard = clock.on_this_thread();
        let beats = saman::beat::listen();
        saman::block_on_current(async move {
            let d = tempfile::tempdir().unwrap();
            let (q, links) = test_queue(b, d.path(), None, true);
            let _pump = q.feed_links(links, 100);
            let (free, bye) = (d.path().join("free"), d.path().join("bye"));
            let mut w = hofr::FrameWriter::new(Vec::new());
            w.write(&Frame::Bye {
                why: "refused".into(),
                account: Some("the runner in /other/runner of hub hub, process 7, serving".into()),
            })
            .unwrap();
            let (at, frame) = (bye.clone(), w.into_inner());
            crate::blocking(b, move |b| eitri::fs::write(b, &at, frame)).unwrap();
            let body = format!(
                "[ -e '{}' ] && exec cat > /dev/null\ncat '{}'\nexit {}",
                free.display(),
                bye.display(),
                sleipnir::serve::account::TAKEN_RC
            );
            let (bundles, marker) = bundle(b, d.path(), &body);
            start_here(
                b,
                &q,
                here::Spec {
                    root: d.path().join("runner"),
                    bundles: Some(bundles),
                    platform: None,
                    probe: Default::default(),
                },
            )
            .unwrap();
            let beat = runner_beat(&beats).expect("the supervisor's beat");
            // refused, or (the fault) in the backoff of its next start: the first of the two
            let said = skuld::wait_until_async("the refused runner's next state", 20, || async {
                let said = q.local_degraded();
                (!said.is_empty() || beat.now().label == "backoff").then_some(said)
            })
            .await;
            assert_eq!(said.len(), 1, "it starts again and again, and says nothing");
            assert_eq!(
                (said[0].part.as_str(), said[0].kind.as_str()),
                ("runners/local", "account-taken")
            );
            for word in [
                "/other/runner",
                "process 7",
                "another account",
                "drgnx runner resume local",
            ] {
                assert!(said[0].why.contains(word), "no {word:?}: {}", said[0].why);
            }
            let block = q.machine_block_on_owner(100);
            let local = block.iter().find(|l| l.name == LOCAL).unwrap();
            assert!(local.notes.contains(&said[0].why), "{:?}", local.notes);
            // the account is free, and hours pass: no event and no timer starts it
            crate::blocking(b, move |b| eitri::fs::write(b, &free, "")).unwrap();
            clock.advance(Duration::from_secs(4 * 3600));
            for _ in 0..100 {
                tokio::task::yield_now().await;
            }
            assert_eq!(starts(b, &marker).len(), 1, "it started by itself");
            assert_ne!(beat.now().label, "backoff", "it starts by itself");
            q.set_paused_on_owner(LOCAL, false);
            started(b, &marker, 2).await;
            skuld::wait_until_async("the word is gone", 20, || async {
                q.local_degraded().is_empty().then_some(())
            })
            .await;
        })
    })
    .unwrap();
}
