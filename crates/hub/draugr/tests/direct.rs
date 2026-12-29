//! `spawn_direct`: a child for a caller that blocks, started with no fork of the parent, with the session and the
//! controlling terminal of a shell on a pty (the hub's terminal worker).

use draugr::{Opts, Redirect, Spec, env, spawn_direct};
use std::os::fd::{FromRawFd, OwnedFd};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

static FORKS: AtomicU64 = AtomicU64::new(0);

extern "C" fn after_fork_in_parent() {
    FORKS.fetch_add(1, Ordering::Relaxed);
}

fn sh(script: &str) -> Spec {
    Spec {
        program: "/bin/sh".into(),
        args: vec!["-c".into(), script.into()],
        env: env::build(&["PATH"], &[], &[]),
        cwd: None,
        stdin_null: true,
        pass_fds: vec![],
        new_session: false,
    }
}

#[test]
fn a_blocking_start_forks_nothing_and_gives_the_childs_streams() {
    // SAFETY: the handler is an `extern "C"` function that lives for the process.
    assert_eq!(
        unsafe { libc::pthread_atfork(None, Some(after_fork_in_parent), None) },
        0
    );
    saman::entry(|b| {
        let mut child =
            spawn_direct(b, &sh("echo out; echo err >&2; exit 3"), &Opts::default()).unwrap();
        let mut out = String::new();
        std::io::Read::read_to_string(&mut child.stdout.take().unwrap(), &mut out).unwrap();
        let mut err = String::new();
        std::io::Read::read_to_string(&mut child.stderr.take().unwrap(), &mut err).unwrap();
        assert_eq!((out.trim(), err.trim()), ("out", "err"));
        assert_eq!(child.wait().unwrap().code(), Some(3));
        assert!(child.try_wait().unwrap().is_some(), "the status stays");

        // on a terminal: a session of its own, the terminal is the controlling one
        // SAFETY: posix_openpt and friends on descriptors this test owns.
        let (master, slave) = unsafe {
            let m = libc::posix_openpt(libc::O_RDWR | libc::O_NOCTTY);
            assert!(m >= 0 && libc::grantpt(m) == 0 && libc::unlockpt(m) == 0);
            let name = libc::ptsname(m);
            let s = libc::open(name, libc::O_RDWR | libc::O_NOCTTY);
            assert!(s >= 0);
            (OwnedFd::from_raw_fd(m), OwnedFd::from_raw_fd(s))
        };
        let slave = Arc::new(slave);
        let mut spec = sh("read x");
        spec.new_session = true;
        spec.stdin_null = false;
        let opts = Opts {
            controlling_tty: Some(slave.clone()),
            stdin: Some(slave.clone()),
            stdout: Redirect::To(slave.clone()),
            stderr: Redirect::To(slave),
            ..Opts::default()
        };
        let mut shell = spawn_direct(b, &spec, &opts).unwrap();
        let pid = i32::try_from(shell.id()).unwrap();
        // SAFETY: plain queries about our own child.
        let sid = unsafe { libc::getsid(pid) };
        assert_eq!(sid, pid, "the shell leads a session of its own");
        let stat = eitri::fs::read_to_string(b, format!("/proc/{pid}/stat")).unwrap();
        let tty: &str = stat
            .rsplit_once(')')
            .unwrap()
            .1
            .split_whitespace()
            .nth(4)
            .unwrap();
        assert_ne!(
            tty, "0",
            "the terminal is not the shell's controlling terminal"
        );
        shell.kill().unwrap();
        assert!(!shell.wait().unwrap().success());
        drop(master);
    })
    .unwrap();
    assert_eq!(FORKS.load(Ordering::Relaxed), 0, "a blocking start forked");
}
