//! The supervisor's tests that need the events of Linux.

use super::*;

/// What a detached child inherits stops at stderr: a descriptor the caller left inheritable (here a high one, so
/// the child's own numbers cannot be mistaken for it) is not in the child's table.
#[cfg(target_os = "linux")]
#[test]
fn a_detached_child_inherits_nothing_above_stderr() {
    saman::entry(|b| {
        let mut p = [0; 2];
        // SAFETY: pipe(2) fills the two integers; fcntl(2) and close(2) take descriptors this test owns.
        let leaked = unsafe {
            assert_eq!(libc::pipe(p.as_mut_ptr()), 0);
            let high = libc::fcntl(p[0], libc::F_DUPFD, 200);
            libc::close(p[0]);
            libc::close(p[1]);
            high
        };
        assert!(leaked >= 200);
        let spec = detached(Path::new("/bin/sh"), ["-c", "ls /proc/self/fd"]);
        let opts = draugr::Opts {
            stdout: draugr::Redirect::Pipe,
            ..quiet()
        };
        let out = draugr::spawn_direct(b, &spec, &opts)
            .unwrap()
            .wait_with_output()
            .unwrap();
        // SAFETY: closing the descriptor made above.
        unsafe { libc::close(leaked) };
        let seen: Vec<i32> = String::from_utf8_lossy(&out.stdout)
            .split_whitespace()
            .filter_map(|w| w.parse().ok())
            .collect();
        assert!(!seen.is_empty(), "the child listed nothing");
        assert!(
            !seen.contains(&leaked),
            "the child holds {leaked}: {seen:?}"
        );
    })
    .unwrap();
}

// [D] pure: the wait for a program that holds the lock for an ended hub is one for the files, where its close of the
// lock's file is a word: no look after look. The lock is free a moment after that word, so one short wait follows it
#[cfg(target_os = "linux")]
#[test]
fn the_lock_of_an_ended_hubs_child_is_waited_for_without_a_spin() {
    let mut waits = Waits::default();
    let r = ending(
        &mut looks(vec![hub(false), hub(false), hub(false), Ok(Holder::Nobody)]),
        &mut || false,
        &not_here(),
        later(),
        &mut waits,
    );
    assert_eq!(r, Ok(Clear::Free));
    assert_eq!(waits.0, [(true, false), (true, true), (true, false)]);
}

/// A `/bin/sh -c SCRIPT ARG` of ours, its output on `/dev/null`: the process a wake watches.
#[cfg(target_os = "linux")]
fn sh(b: &saman::Blocking, script: &str, arg: &str) -> draugr::StdChild {
    draugr::spawn_direct(
        b,
        &detached(Path::new("/bin/sh"), ["-c", script, arg]),
        &quiet(),
    )
    .unwrap()
}

// [D] (the 50 ms poll): the OS wake returns for the end of the process it watches, whatever the bound, and for nothing
// else before the bound
#[cfg(target_os = "linux")]
#[test]
fn the_os_wake_returns_at_the_end_of_the_process_and_at_the_bound_otherwise() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let mut wake = OsWake::new(b, dir.path());
        wake.arm(For::Files, Duration::ZERO).unwrap();
        let mut child = sh(b, "exit 0", "x");
        assert!(
            wake.wake(For::End(child.id()), Duration::from_secs(10)),
            "the process ended: that is the word"
        );
        child.wait().unwrap();
        let mut long = sh(b, "sleep 600", "x");
        assert!(
            !wake.wake(For::End(long.id()), Duration::from_millis(30)),
            "nothing happened: the bound"
        );
        long.kill().unwrap();
        long.wait().unwrap();
    })
    .unwrap();
}

// [D] (the 50 ms poll): a file made in the socket's folder wakes the wait (a hub's socket appearing)
#[cfg(target_os = "linux")]
#[test]
fn the_os_wake_returns_when_a_file_is_made_in_the_sockets_folder() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let mut wake = OsWake::new(b, dir.path());
        wake.arm(For::Files, Duration::ZERO).unwrap();
        // a child that goes on making files, so one is made after the watch is set, whenever that is
        let mut maker = sh(
            b,
            "i=0; while :; do i=$((i+1)); : > \"$0/f$i\"; done",
            dir.path().to_str().unwrap(),
        );
        let woke = wake.wake(For::Files, Duration::from_secs(10));
        maker.kill().unwrap();
        maker.wait().unwrap();
        assert!(woke, "a file was made in the folder");
    })
    .unwrap();
}

// [D] a file made in the folder AFTER the wake is armed and BEFORE the wait looks again (the gap of a look: a hub's
// socket made while the wait pings) is kept: the next wake returns for it at once, not at its bound
#[cfg(target_os = "linux")]
#[test]
fn an_event_in_the_gap_between_a_look_and_the_wait_is_kept() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let log = tempfile::tempdir().unwrap();
        let mut wake = OsWake::new(b, dir.path()).with_log(log.path().to_path_buf());
        wake.arm(For::Files, Duration::ZERO).unwrap();
        // the gap: the look (a failed ping) is over, the hub's socket is made, the wait has not begun
        eitri::fs::write(b, dir.path().join("hub.sock"), "").unwrap();
        let t = stund::real::instant();
        let woke = wake.wake(For::Files, Duration::from_secs(2));
        assert!(
            woke,
            "the event of the gap was lost: the wait ran to its bound"
        );
        assert!(t.elapsed() < Duration::from_secs(1), "{:?}", t.elapsed());
        // a write to the hub's log file in the gap is kept the same way
        let file = log.path().join("hub-2026-12-19.jsonl");
        eitri::fs::write(b, &file, "").unwrap();
        let mut wake = OsWake::new(b, dir.path()).with_log(log.path().to_path_buf());
        wake.arm(For::Files, Duration::ZERO).unwrap();
        eitri::fs::write(b, &file, "start: x\n").unwrap();
        assert!(
            wake.wake(For::Files, Duration::from_secs(2)),
            "a log line in the gap was lost"
        );
    })
    .unwrap();
}

// [D] the lock's file names a live process that is not the holder (the holder before): the write of the new holder's
// pid, or of the mark of a hub that stops, wakes the wait, which else goes to its bound
#[cfg(target_os = "linux")]
#[test]
fn a_write_into_the_locks_file_wakes_a_wait_on_the_process_it_named() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        // a folder of its own: only the watch of the file can hear the write
        let beside = tempfile::tempdir().unwrap();
        let lock = beside.path().join("hub.sock.lock");
        let mut long = sh(b, "sleep 600", "x");
        let named = format!("{} 1\n", long.id());
        eitri::fs::write(b, &lock, &named).unwrap();
        let mut wake = OsWake::new(b, dir.path()).with_lock(lock.clone());
        wake.arm(For::Files, Duration::ZERO).unwrap();
        let _held = lock::acquire(b, &lock).unwrap();
        let woke = wake.wake(For::End(long.id()), Duration::from_secs(2));
        long.kill().unwrap();
        long.wait().unwrap();
        assert!(woke, "the write was not heard: the wait ran to its bound");
    })
    .unwrap();
}

// [D] the hub's socket is made after a look and before the wait on the hub's process begins: the word is kept when the
// wait turns to that process
#[cfg(target_os = "linux")]
#[test]
fn a_word_of_the_files_is_kept_when_the_wait_turns_to_a_process() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let mut wake = OsWake::new(b, dir.path());
        wake.arm(For::Files, Duration::ZERO).unwrap();
        let mut long = sh(b, "sleep 600", "x");
        eitri::fs::write(b, dir.path().join("hub.sock"), "").unwrap();
        let woke = wake.wake(For::End(long.id()), Duration::from_secs(2));
        long.kill().unwrap();
        long.wait().unwrap();
        assert!(woke, "the word was lost: the wait ran to its bound");
    })
    .unwrap();
}

// [D] a wait on something that was not heard yet returns at once, so that the caller looks again: what came before the
// watch was set is seen by that look
#[cfg(target_os = "linux")]
#[test]
fn a_wait_that_was_not_armed_looks_again_first() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let mut wake = OsWake::new(b, dir.path());
        assert!(wake.wake(For::Files, Duration::from_secs(2)));
        assert!(!wake.wake(For::Files, Duration::from_millis(30)));
    })
    .unwrap();
}

// [D] (the fleet's first install, 2026-12-23: the first `ensure` slept its whole 30 s): on a machine where no hub ran
// yet the socket's folder and the log's folder are not there; the wake of an `ensure` makes them, private, so that the
// socket and the log lines of the hub it starts wake it. A folder that is there keeps its mode
#[cfg(target_os = "linux")]
#[test]
fn the_first_ensure_wakes_for_a_hub_whose_folders_were_not_there() {
    use std::os::unix::fs::PermissionsExt;
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let (run, log) = (root.path().join("run"), root.path().join("state/hub/log"));
        let mode = |dir: &Path| {
            eitri::fs::metadata(b, dir)
                .map(|m| m.permissions().mode() & 0o777)
                .ok()
        };
        // what the hub makes itself when it starts, while the `ensure` waits
        let made = |file: PathBuf| {
            eitri::fs::create_dir_all(b, file.parent().unwrap()).unwrap();
            eitri::fs::write(b, file, "").unwrap();
        };
        let mut wake = ensure_wake(b, &run.join("hub.sock"), log.clone());
        wake.arm(For::Files, Duration::ZERO).unwrap();
        made(run.join("hub.sock"));
        assert!(
            wake.wake(For::Files, Duration::from_secs(2)),
            "the socket was not seen: the wait ran to its bound"
        );
        made(log.join("hub-2026-12-23.jsonl"));
        assert!(
            wake.wake(For::Files, Duration::from_secs(2)),
            "the log was not seen: the wait ran to its bound"
        );
        assert_eq!((mode(&run), mode(&log)), (Some(0o700), Some(0o700)));

        let open = root.path().join("open");
        eitri::fs::create_dir_all(b, &open).unwrap();
        let before = mode(&open);
        ensure_wake(b, &open.join("hub.sock"), log.clone());
        assert_eq!(mode(&open), before, "a folder that was there is changed");
    })
    .unwrap();
}
