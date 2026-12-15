//! `ratatoskr debug stacks`: asks the running hub for a dump of its own state (`ratatoskr::stacks`) and says where the file
//! is. It never uses the hub's socket: a hub that stopped answering has a full accept queue, and that is the case this
//! command is for. It finds the hub by the lock (`hub-HASH.sock.lock` names the pid and its start time), checks that the
//! process still has that start time, and sends `SIGUSR2`; the hub's dump thread writes `stacks-<unix ms>.txt` into the hub's
//! log folder, and this command waits for the file to appear.

use crate::folder::{Folder, Heard};
use crate::lock::{self, Holder};
use runstav::paths::{self, Env};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// The signal that asks for a dump.
pub const SIGNAL: libc::c_int = libc::SIGUSR2;

/// The prefix and suffix of a dump's file name.
pub const PREFIX: &str = "stacks-";
pub const SUFFIX: &str = ".txt";

/// How long the command waits for the dump's file.
pub const WAIT: Duration = Duration::from_secs(15);

/// The dumps in DIR now, by name.
fn dumps_in(b: &saman::Blocking, dir: &Path) -> BTreeSet<PathBuf> {
    eitri::fs::read_dir(b, dir)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| {
            p.file_name().is_some_and(|n| {
                let n = n.to_string_lossy();
                n.starts_with(PREFIX) && n.ends_with(SUFFIX)
            })
        })
        .collect()
}

/// Signal SIGNAL to the process PID, which must still have started at START (the lock's word is never enough to signal
/// what it names): through a pidfd on Linux, so the signal reaches that process or none.
fn send(b: &saman::Blocking, pid: u32, start: u64) -> villa::Result<()> {
    let p = libc::pid_t::try_from(pid)
        .map_err(|_| villa::Error::invalid(format!("pid {pid} is not a process id")))?;
    #[cfg(target_os = "linux")]
    {
        use std::os::fd::{FromRawFd, OwnedFd};
        // SAFETY: pidfd_open(2) takes a pid and flags and returns a descriptor or -1.
        let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, p, 0) };
        if fd < 0 {
            return Err(villa::Error::unavailable(format!(
                "pid {pid}: {}",
                std::io::Error::last_os_error()
            )));
        }
        // SAFETY: the descriptor was just made here and is owned by no one else.
        let fd = unsafe { OwnedFd::from_raw_fd(i32::try_from(fd).unwrap_or(-1)) };
        check_start(b, p, pid, start)?;
        // SAFETY: pidfd_send_signal(2) with a live pidfd, a signal number, no siginfo and no flags.
        let sent = unsafe {
            libc::syscall(
                libc::SYS_pidfd_send_signal,
                std::os::fd::AsRawFd::as_raw_fd(&fd),
                SIGNAL,
                std::ptr::null::<libc::siginfo_t>(),
                0,
            )
        };
        if sent != 0 {
            return Err(villa::Error::unavailable(format!(
                "signal to pid {pid}: {}",
                std::io::Error::last_os_error()
            )));
        }
        Ok(())
    }
    #[cfg(not(target_os = "linux"))]
    {
        check_start(p, pid, start)?;
        // SAFETY: kill(2) of a process whose start time was just compared (the residual window `stop` states too).
        if unsafe { libc::kill(p, SIGNAL) } != 0 {
            return Err(villa::Error::unavailable(format!(
                "signal to pid {pid}: {}",
                std::io::Error::last_os_error()
            )));
        }
        Ok(())
    }
}

fn check_start(b: &saman::Blocking, p: libc::pid_t, pid: u32, start: u64) -> villa::Result<()> {
    match draugr::start_time(b, p) {
        Ok(now) if now == start => Ok(()),
        Ok(now) => Err(villa::Error::invalid(format!(
            "the lock names pid {pid} started at {start}, but that pid started at {now} (another process): not signalling it"
        ))),
        Err(e) => Err(villa::Error::invalid(format!(
            "the lock names pid {pid}, which cannot be read ({e}): not signalling it"
        ))),
    }
}

/// The command: the exit code (0 a dump was written, 1 none).
pub fn run(b: &saman::Blocking, env: &Env) -> i32 {
    let socket = paths::socket_path(b, env);
    // the control socket first: it answers while the hub's runtime is blocked, and names the file the dump will be
    if let Some(a) = crate::control::client::try_ask(b, &socket, "stacks", Duration::from_secs(2))
        && let Some(file) = a["path"].as_str()
    {
        let file = PathBuf::from(file);
        // the OS says when the file comes (the watch is made before the first look); WAIT is the one bound
        let waited = eykt::clock::real_now();
        let watch = match file.parent().map(|d| Folder::of(d, None)) {
            Some(Ok(w)) => Some(w),
            _ => None,
        };
        while !eitri::fs::present(b, &file) {
            let left = WAIT.saturating_sub(waited.elapsed());
            let Some(watch) = watch.as_ref().filter(|_| !left.is_zero()) else {
                annall::err_line(&format!(
                    "ratatoskr debug stacks: the hub took the request, but {} did not appear within {} s",
                    file.display(),
                    WAIT.as_secs()
                ));
                return 1;
            };
            watch.word(b, left);
        }
        annall::out_line(&format!("the hub's state is in {}", file.display()));
        return 0;
    }
    let lock_path = paths::lock_path(&socket);
    let log_dir = paths::state_dir(env).join("hub").join("log");
    let (pid, start) = match lock::holder(b, &lock_path, &lock::System) {
        Err(e) => {
            annall::err_line(&format!(
                "ratatoskr debug stacks: cannot look at {}: {e}",
                lock_path.display()
            ));
            return 1;
        }
        Ok(Holder::Nobody) => {
            annall::err_line("ratatoskr debug stacks: no hub runs here");
            return 1;
        }
        Ok(Holder::Lisp { .. }) => {
            annall::err_line("ratatoskr debug stacks: a Lisp hub serves here; it has no dump");
            return 1;
        }
        Ok(Holder::Ratatoskr {
            pid: Some(pid),
            start: Some(start),
            ..
        }) => (pid, start),
        Ok(Holder::Ratatoskr { .. }) => {
            annall::err_line(
                "ratatoskr debug stacks: the lock is held but does not name a process: signal the hub yourself",
            );
            return 1;
        }
    };
    // the OS says when a file comes into the log folder, and when the hub ends; both watches are made before the signal
    let watch = Folder::of(&log_dir, i32::try_from(pid).ok().map(|p| (p, WAIT)));
    let before = dumps_in(b, &log_dir);
    if let Err(e) = send(b, pid, start) {
        annall::err_line(&format!("ratatoskr debug stacks: {e}"));
        return 1;
    }
    let waited = eykt::clock::real_now();
    let mut ended = false;
    loop {
        let now = dumps_in(b, &log_dir);
        if let Some(new) = now.difference(&before).max() {
            annall::out_line(&format!("hub pid {pid}: its state is in {}", new.display()));
            return 0;
        }
        let left = WAIT.saturating_sub(waited.elapsed());
        let Ok(watch) = watch.as_ref() else {
            break;
        };
        // a hub that ended on the signal writes nothing more: after its end, one last look, then the wait stops
        if ended || left.is_zero() {
            break;
        }
        match watch.word(b, left) {
            Heard::Word => {}
            Heard::Exited => ended = true,
            Heard::Bound => break,
        }
    }
    annall::err_line(&format!(
        "ratatoskr debug stacks: signalled pid {pid}, but no dump appeared in {} within {} s: the hub's dump thread did not answer (a hub older than this command has no handler: it may have ended on the signal)",
        log_dir.display(),
        WAIT.as_secs()
    ));
    1
}

#[cfg(test)]
mod tests {
    use super::*;

    // [D] the dumps this command waits for are the new `stacks-*.txt` files of the log folder, and nothing else
    #[test]
    fn only_new_stacks_files_count() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            eitri::fs::write(b, dir.path().join("hub.log"), b"x").unwrap();
            eitri::fs::write(b, dir.path().join("stacks-1.txt"), b"old").unwrap();
            let before = dumps_in(b, dir.path());
            assert_eq!(before.len(), 1);
            eitri::fs::write(b, dir.path().join("stacks-2.txt"), b"new").unwrap();
            let after = dumps_in(b, dir.path());
            let new: Vec<_> = after.difference(&before).collect();
            assert_eq!(new.len(), 1);
            assert!(new[0].ends_with("stacks-2.txt"));
        })
        .unwrap();
    }

    // [D] a lock that names another process than the one with that pid now signals nothing
    #[test]
    fn a_pid_that_started_at_another_time_is_not_signalled() {
        saman::entry(|b| {
            let me = std::process::id();
            let real = draugr::start_time(b, i32::try_from(me).unwrap()).unwrap();
            let e = send(b, me, real + 1).unwrap_err();
            assert!(e.message().contains("not signalling"), "{}", e.message());
        })
        .unwrap();
    }
}
