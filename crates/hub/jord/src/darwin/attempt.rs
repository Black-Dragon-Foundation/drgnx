//! A Mac attempt's process. launchd can't take a job from an ssh login (its Background session refuses
//! `bootstrap user/<uid>`: spike S1), so job-exec is started in a session of its own (`setsid`), which outlives the
//! link; a pid file with its start time names it after `serve` is gone. It is alive while that pid still has that
//! start time (a reused pid is not), and it is stopped by SIGKILL to its process group: job-exec and every process
//! that stayed in its group. Processes that left the group are the watchdog's to find (by session and marker).
//! Plain Unix: the rows run on Linux too.

use crate::linux::procstart;
use std::ffi::OsStr;
use std::io;
use std::os::fd::{AsRawFd, BorrowedFd};
use std::path::Path;

/// The attempt's pid file: `<pid> <start time>`.
pub const PID: &str = "job-exec.pid";
/// What job-exec itself prints before its log is open (its own errors).
pub const EXEC_LOG: &str = "job-exec.log";

/// Starts PROGRAM ARGS in a new session at NICE (a shared machine's jobs yield to its user: every process of the job
/// inherits it), with DIR's [`EXEC_LOG`] as its output, and records it in DIR's [`PID`]: its pid. While this process
/// lives it reaps the child (a thread waits on it); after, launchd does. KEEP (a networked job's proxy listeners) is
/// inherited under its own numbers; every other descriptor of this process is close-on-exec, as Rust opens them.
pub fn launch(
    b2: &saman::Blocking,
    dir: &Path,
    program: &Path,
    args: &[&OsStr],
    nice: i32,
    keep: &[BorrowedFd<'_>],
) -> io::Result<u32> {
    let log = eitri::open_append(b2, std::path::Path::new(&dir.join(EXEC_LOG)), Some(0o644))?;
    let log = std::sync::Arc::new(std::os::fd::OwnedFd::from(log));
    // each kept descriptor goes to the child under its own number
    let pass_fds = keep
        .iter()
        .map(|fd| {
            Ok(draugr::PassFd {
                fd: std::sync::Arc::new(fd.try_clone_to_owned()?),
                target: fd.as_raw_fd(),
            })
        })
        .collect::<io::Result<Vec<_>>>()?;
    let spec = draugr::Spec {
        program: program.to_path_buf(),
        args: args.iter().map(|a| (*a).to_os_string()).collect(),
        env: crate::tool::tool_env(b2, &[]),
        cwd: None,
        stdin_null: true,
        pass_fds,
        new_session: true,
    };
    let opts = draugr::Opts {
        nice: (nice != 0).then_some(nice),
        stdout: draugr::Redirect::To(log.clone()),
        stderr: draugr::Redirect::To(log),
        pass_listeners: true,
        ..draugr::Opts::default()
    };
    let mut child = draugr::spawn_direct(b2, &spec, &opts)?;
    let pid = child.id();
    // read before the reaper runs: an exited child stays a zombie (and readable) until it is waited for
    let start = procstart::start_time(b2, pid).unwrap_or(0);
    saman::spawn_thread("attempt-reaper", move |_b| {
        // the exit status is job-exec's own record's to tell; this only reaps the zombie
        if let Err(e) = child.wait() {
            tracing::debug!(error = %e, "reaping job-exec");
        }
    })
    .map_err(io::Error::other)?;
    eitri::replace_file(
        b2,
        std::path::Path::new(&dir.join(PID)),
        format!("{pid} {start}\n").as_bytes(),
    )?;
    Ok(pid)
}

/// DIR's job-exec: its pid and start time, from [`PID`].
pub fn read_pid(b: &saman::Blocking, dir: &Path) -> Option<(u32, u64)> {
    let text =
        eitri::read_string(b, std::path::Path::new(&dir.join(PID)), eitri::SMALL_FILE).ok()?;
    let mut w = text.split_whitespace();
    Some((w.next()?.parse().ok()?, w.next()?.parse().ok()?))
}

/// Whether DIR's job-exec still runs.
pub fn active(b: &saman::Blocking, dir: &Path) -> bool {
    read_pid(b, dir).is_some_and(|(pid, start)| start != 0 && procstart::alive(b, pid, start))
}

/// SIGKILL to DIR's job-exec's process group, while it is still the process the pid file names; one that is gone is
/// no error.
pub fn kill(b: &saman::Blocking, dir: &Path) -> io::Result<()> {
    let Some((pid, start)) = read_pid(b, dir) else {
        return Ok(());
    };
    if start == 0 || !procstart::alive(b, pid, start) {
        return Ok(());
    }
    // SAFETY: a plain killpg of a process group we started and checked above
    if unsafe { libc::killpg(pid as libc::pid_t, libc::SIGKILL) } != 0 {
        let e = io::Error::last_os_error();
        if e.raw_os_error() != Some(libc::ESRCH) {
            return Err(e);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn sh(b: &saman::Blocking, dir: &Path, script: &str) -> u32 {
        launch(
            b,
            dir,
            Path::new("/bin/sh"),
            &[OsStr::new("-c"), OsStr::new(script)],
            0,
            &[],
        )
        .unwrap()
    }

    /// Whether PID is gone (or only a zombie its parent hasn't waited for yet).
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn gone(b: &saman::Blocking, pid: u32) -> bool {
        if cfg!(target_os = "macos") {
            // an orphan is launchd's, which reaps it at once
            // SAFETY: signal 0 only checks that the process exists
            return unsafe { libc::kill(pid as libc::pid_t, 0) } != 0;
        }
        match eitri::read_string(
            b,
            std::path::Path::new(&format!("/proc/{pid}/stat")),
            eitri::SMALL_FILE,
        ) {
            Err(_) => true,
            Ok(s) => s
                .rsplit(')')
                .next()
                .is_some_and(|rest| rest.trim_start().starts_with('Z')),
        }
    }

    /// [D] An attempt starts in a session of its own (it outlives the link: the session leader is job-exec, not
    /// sshd's), its pid file names it, and it is active while it runs; after it ends it isn't.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn an_attempt_runs_in_its_own_session() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let done = d.path().join("done");
            let pid = sh(
                b,
                d.path(),
                &format!("while [ ! -e '{}' ]; do sleep 0.05; done", done.display()),
            );
            assert_eq!(read_pid(b, d.path()).map(|p| p.0), Some(pid));
            let sid = rustix::process::getsid(rustix::process::Pid::from_raw(pid as i32)).unwrap();
            assert_eq!(sid.as_raw_nonzero().get() as u32, pid);
            assert_ne!(
                Some(sid),
                rustix::process::getsid(None).ok(),
                "not this test's session"
            );
            assert!(active(b, d.path()));
            eitri::replace_file(b, std::path::Path::new(&done), "".as_bytes()).unwrap();
            skuld::wait_until("the attempt ends", 30, || {
                (!active(b, d.path())).then_some(())
            });
        })
        .unwrap();
    }

    /// [D] An attempt whose job-exec ended runs no more, also while nobody has waited for it yet (a zombie): a stop of it is
    /// no error and signals nothing.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn an_attempt_that_is_a_zombie_is_not_active() {
        use rustix::process::{Pid, WaitId, WaitIdOptions, waitid};
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let spec = draugr::Spec {
                program: "/bin/sleep".into(),
                args: vec!["1000".into()],
                env: vec![],
                cwd: None,
                stdin_null: true,
                pass_fds: vec![],
                new_session: true,
            };
            let mut child = draugr::spawn_direct(b, &spec, &draugr::Opts::default()).unwrap();
            let pid = child.id();
            let start = procstart::start_time(b, pid).unwrap();
            let text = format!("{pid} {start}\n");
            eitri::replace_file(b, &d.path().join(PID), text.as_bytes()).unwrap();
            assert!(active(b, d.path()));
            child.kill().unwrap();
            // ended, and left as it is: a zombie
            waitid(
                WaitId::Pid(Pid::from_raw(pid as i32).unwrap()),
                WaitIdOptions::EXITED | WaitIdOptions::NOWAIT,
            )
            .unwrap();
            assert!(!active(b, d.path()), "ended, not reaped");
            kill(b, d.path()).unwrap();
            child.wait().unwrap();
            assert!(!active(b, d.path()));
        })
        .unwrap();
    }

    /// [D] Stop kills the attempt's whole group: job-exec and a child it left running in the background; after, it is
    /// not active, and a second stop is no error.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn stop_leaves_no_process_of_the_group() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let bg = d.path().join("bg");
            sh(
                b,
                d.path(),
                &format!("sleep 300 & echo $! > '{}'; wait", bg.display()),
            );
            let child: u32 = skuld::wait_until("the background child", 30, || {
                eitri::read_string(b, std::path::Path::new(&bg), eitri::SMALL_FILE)
                    .ok()?
                    .trim()
                    .parse()
                    .ok()
            });
            assert!(active(b, d.path()));
            kill(b, d.path()).unwrap();
            skuld::wait_until("the group is gone", 30, || {
                (!active(b, d.path()) && gone(b, child)).then_some(())
            });
            kill(b, d.path()).unwrap();
        })
        .unwrap();
    }

    /// [D] A shared machine's attempt runs niced: job-exec and what it starts yield to the user's own work.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn a_workstation_attempt_runs_niced() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let done = d.path().join("done");
            let script = format!("while [ ! -e '{}' ]; do sleep 0.05; done", done.display());
            let pid = launch(
                b,
                d.path(),
                Path::new("/bin/sh"),
                &[OsStr::new("-c"), OsStr::new(&script)],
                10,
                &[],
            )
            .unwrap();
            let prio =
                rustix::process::getpriority_process(rustix::process::Pid::from_raw(pid as i32));
            eitri::replace_file(b, std::path::Path::new(&done), "".as_bytes()).unwrap();
            assert_eq!(prio.unwrap(), 10);
            skuld::wait_until("the attempt ends", 30, || {
                (!active(b, d.path())).then_some(())
            });
        })
        .unwrap();
    }

    /// [D] A kept socket (a networked job's proxy listener) reaches job-exec under its own number; another socket of
    /// the starter's doesn't.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn a_kept_socket_reaches_job_exec_and_no_other() {
        saman::entry(|b| {
            use std::os::fd::{AsFd, AsRawFd};
            let d = tempfile::tempdir().unwrap();
            let kept = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let other = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let (k, o) = (kept.as_raw_fd(), other.as_raw_fd());
            // the shell opens nothing while it looks (no redirection: a redirected loop's file, or the shell's saved copy
            // of its stdout, could take the other socket's free number in the child); it prints to its log, read once it
            // has ended
            let script =
                format!("for n in {k} {o}; do if [ -e /dev/fd/$n ]; then echo $n; fi; done");
            launch(
                b,
                d.path(),
                Path::new("/bin/sh"),
                &[OsStr::new("-c"), OsStr::new(&script)],
                0,
                &[kept.as_fd()],
            )
            .unwrap();
            skuld::wait_until("job-exec ends", 30, || (!active(b, d.path())).then_some(()));
            let seen = eitri::read_string(
                b,
                std::path::Path::new(&d.path().join(EXEC_LOG)),
                eitri::SMALL_FILE,
            )
            .unwrap();
            assert_eq!(seen, format!("{k}\n"));
        })
        .unwrap();
    }

    /// [D] A pid file whose process is gone, or another process under that pid (another start time), is not active,
    /// and stopping it signals nothing.
    #[test]
    fn a_stale_pid_file_is_not_active() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let me = std::process::id();
            let t = procstart::start_time(b, me).unwrap();
            eitri::replace_file(
                b,
                std::path::Path::new(&d.path().join(PID)),
                format!("{me} {}\n", t + 1).as_bytes(),
            )
            .unwrap();
            assert!(!active(b, d.path()));
            kill(b, d.path()).unwrap();
            eitri::replace_file(
                b,
                std::path::Path::new(&d.path().join(PID)),
                "garbage".as_bytes(),
            )
            .unwrap();
            assert!(!active(b, d.path()));
            assert!(read_pid(b, d.path()).is_none());
        })
        .unwrap();
    }
}
