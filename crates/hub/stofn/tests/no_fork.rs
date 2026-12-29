//! A start through `stofn::proc::Command` never forks the hub: `spawn` and `spawn_piped` (the git of the hub's views, the
//! helpers of the runner `serve`, the CLIs) start the child as draugr's other starts do. The probe is the one of
//! `draugr/tests/fork_stall.rs`: a `pthread_atfork` handler that counts the calls of libc's `fork()`; `posix_spawn` does
//! not run it.

use std::io::Read;
use std::sync::atomic::{AtomicU64, Ordering};
use stofn::proc::{Command, Io};

/// The forks of this process.
static FORKS: AtomicU64 = AtomicU64::new(0);

extern "C" fn after_fork_in_parent() {
    FORKS.fetch_add(1, Ordering::Relaxed);
}

#[test]
fn a_start_through_the_process_shim_forks_nothing() {
    // SAFETY: the handler is an `extern "C"` function that lives for the process.
    let r = unsafe { libc::pthread_atfork(None, Some(after_fork_in_parent), None) };
    assert_eq!(r, 0, "pthread_atfork");
    saman::entry(|b| {
        let mut child = Command::new("/bin/sh")
            .args(["-c", "echo out; echo err >&2; exit 3"])
            .spawn(b, Io::Null, Io::Pipe, Io::Pipe)
            .unwrap();
        let mut out = String::new();
        child
            .stdout
            .take()
            .unwrap()
            .read_to_string(&mut out)
            .unwrap();
        let mut err = String::new();
        child
            .stderr
            .take()
            .unwrap()
            .read_to_string(&mut err)
            .unwrap();
        assert_eq!((out.trim(), err.trim()), ("out", "err"));
        assert_eq!(child.wait().unwrap().code(), Some(3));
        // the whole of the output, read to its end and waited for, is what `git` reads in the hub
        let blob = Command::new("/bin/sh")
            .args(["-c", "echo text"])
            .spawn(b, Io::Null, Io::Pipe, Io::Pipe)
            .unwrap()
            .wait_with_output()
            .unwrap();
        assert!(blob.status.success());
        assert_eq!(String::from_utf8_lossy(&blob.stdout).trim(), "text");
    })
    .unwrap();
    saman::entry(|b| {
        saman::block_on_current(async {
            let mut piped = Command::new("/bin/cat").spawn_piped(b).unwrap();
            piped.kill().await.unwrap();
        })
    })
    .unwrap();
    assert_eq!(
        FORKS.load(Ordering::Relaxed),
        0,
        "a start through the process shim forked the whole process"
    );
}
