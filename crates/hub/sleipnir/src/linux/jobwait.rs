//! What job-exec waits on while its command runs, in place of a look every 100 ms. The command's end is a pidfd (readable
//! when the process ends), and two changes are inotify's: a file made or moved into the attempt's folder (the scheduler's
//! `kill_reason`) and a write of the job slice's `memory.events` (a limit counted: an OOM kill). Each wake the loop reads
//! the same things it always read, so a word that is missed costs one bound, never a verdict.
//!
//! Three times have no event, and each is a bound on the wait, never a tick of its own:
//! - the job's time box: a deadline the spec sets;
//! - the progress guard's reading (`period_s`): a job that stalls writes and uses nothing, so no event says it;
//! - the peak of the job's memory ([`PEAK_EVERY`]): the kernel gives no word that `memory.current` grew (a `memory.high`
//!   set ahead of the peak would give one, and would throttle the job: the livelock of proof run 10j2).

use std::io;
use std::path::Path;
use std::time::Duration;

/// How long the wait goes without a word at most, so the job's memory is looked at: the peak that [`MEM_PEAK`]'s
/// 64 MiB step follows (no event can say that memory grew; see the module's words).
///
/// [`MEM_PEAK`]: super::jobexec::MEM_PEAK
pub const PEAK_EVERY: Duration = Duration::from_secs(1);

/// How long the wait goes without a word where the OS gives no pidfd (a kernel before 5.3), said once in the log: the
/// command's end is then looked for at this pace.
pub const NO_PIDFD_EVERY: Duration = Duration::from_millis(100);

/// What a wait ended for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Woke {
    /// The command ended (its pidfd is readable).
    pub exit: bool,
    /// A watched path changed.
    pub changed: bool,
}

#[cfg(target_os = "linux")]
pub use linux::Wait;

#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use std::ffi::CString;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::ffi::OsStrExt;

    /// The command's pidfd and the inotify descriptor of the paths watched.
    pub struct Wait {
        exit: OwnedFd,
        notes: OwnedFd,
    }

    impl Wait {
        /// The wait for process PID (a child of ours, not reaped yet: its pidfd is readable when it ends).
        pub fn new(pid: u32) -> io::Result<Wait> {
            // SAFETY: pidfd_open(2) with a pid and no flag: a new descriptor of ours, or -1.
            let raw = unsafe { libc::syscall(libc::SYS_pidfd_open, pid as libc::pid_t, 0) };
            if raw < 0 {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: a fresh descriptor from `pidfd_open`, owned by nothing else.
            let exit = unsafe { OwnedFd::from_raw_fd(raw as i32) };
            // SAFETY: a plain syscall with constant flags.
            let raw = unsafe { libc::inotify_init1(libc::IN_CLOEXEC | libc::IN_NONBLOCK) };
            if raw < 0 {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: a fresh descriptor from `inotify_init1`, owned by nothing else.
            let notes = unsafe { OwnedFd::from_raw_fd(raw) };
            Ok(Wait { exit, notes })
        }

        /// Watches folder DIR for a file made or moved into it.
        pub fn watch_made(&self, dir: &Path) -> io::Result<()> {
            self.watch(dir, libc::IN_CREATE | libc::IN_MOVED_TO)
        }

        /// Watches file PATH for a write.
        pub fn watch_written(&self, path: &Path) -> io::Result<()> {
            self.watch(path, libc::IN_MODIFY)
        }

        /// Watches PATH for the changes MASK names (`libc::IN_*`).
        fn watch(&self, path: &Path, mask: u32) -> io::Result<()> {
            let c = CString::new(path.as_os_str().as_bytes())
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "a path with a NUL"))?;
            // SAFETY: NOTES is a live inotify descriptor and C a NUL-ended path that outlives the call.
            let wd = unsafe { libc::inotify_add_watch(self.notes.as_raw_fd(), c.as_ptr(), mask) };
            if wd < 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        }

        /// Waits for the command's end or a change of a watched path, at most WITHIN (a bound: a time with no event). The
        /// changes are read off (their kind is no matter: the caller looks at everything it looks at); a signal that
        /// cuts the wait is a change.
        pub fn until(&self, _b: &saman::Blocking, within: Duration) -> Woke {
            let mut fds = [
                libc::pollfd {
                    fd: self.exit.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                },
                libc::pollfd {
                    fd: self.notes.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                },
            ];
            // up to the next whole millisecond, so a bound never ends a little early and comes back at once
            let ms = within
                .as_millis()
                .saturating_add(u128::from(!within.subsec_nanos().is_multiple_of(1_000_000)))
                .min(libc::c_int::MAX as u128) as libc::c_int;
            // SAFETY: poll(2) on a live array of two pollfd, its length as given; both descriptors are open (this value owns them).
            let n = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, ms) };
            if n < 0 {
                return Woke {
                    exit: false,
                    changed: true,
                };
            }
            let changed = fds[1].revents & libc::POLLIN != 0;
            if changed {
                self.drain();
            }
            Woke {
                exit: fds[0].revents & (libc::POLLIN | libc::POLLHUP) != 0,
                changed,
            }
        }

        /// Reads off what the inotify descriptor holds (it is non-blocking: the end is `EAGAIN`).
        fn drain(&self) {
            let mut buf = [0u8; 4096];
            loop {
                // SAFETY: read(2) into a live buffer of the length given, from an open descriptor.
                let n = unsafe {
                    libc::read(
                        self.notes.as_raw_fd(),
                        buf.as_mut_ptr().cast::<libc::c_void>(),
                        buf.len(),
                    )
                };
                if n <= 0 {
                    return;
                }
            }
        }
    }
}

/// Where the OS gives no pidfd or inotify (a Mac): the wait is the bound alone, at the pace it always had.
#[cfg(not(target_os = "linux"))]
pub struct Wait;

#[cfg(not(target_os = "linux"))]
impl Wait {
    pub fn new(_pid: u32) -> io::Result<Wait> {
        Ok(Wait)
    }

    pub fn watch_made(&self, _dir: &Path) -> io::Result<()> {
        Ok(())
    }

    pub fn watch_written(&self, _path: &Path) -> io::Result<()> {
        Ok(())
    }

    pub fn until(&self, _b: &saman::Blocking, within: Duration) -> Woke {
        stund::sleep_blocking(within.min(NO_PIDFD_EVERY));
        Woke::default()
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    fn command(b: &saman::Blocking, program: &str, args: &[&str]) -> std::process::Child {
        let job = draugr::Spec {
            program: program.into(),
            args: args.iter().map(Into::into).collect(),
            env: vec![],
            cwd: None,
            stdin_null: true,
            pass_fds: vec![],
            new_session: false,
        };
        draugr::spawn_std(b, &job, &draugr::Opts::default()).expect("the command starts")
    }

    /// [D] (the wait loop of job-exec, hub isolation) The command's end is the wait's word, far inside its bound: a
    /// command that ended is `exit`, and a bound that is zero returns at once with no word, so the loop looks and goes on.
    #[test]
    fn the_end_of_the_command_is_a_word_and_a_bound_with_none_is_not() {
        saman::entry(|b| {
            let mut child = command(b, "true", &[]);
            let wait = Wait::new(child.id()).unwrap();
            // the command ends by itself; the wait takes the pidfd's word, not the bound
            let woke = wait.until(b, Duration::from_secs(60));
            assert_eq!(
                woke,
                Woke {
                    exit: true,
                    changed: false
                }
            );
            assert!(child.wait().unwrap().success());
            // a command that runs: no word inside a zero bound
            let mut long = command(b, "sleep", &["600"]);
            let wait = Wait::new(long.id()).unwrap();
            assert_eq!(wait.until(b, Duration::ZERO), Woke::default());
            drop(long.kill());
            drop(long.wait());
        })
        .unwrap();
    }

    /// [D] A file made in a watched folder, and a write of a watched file, are each a word (`changed`), and the word
    /// is read off: the next wait with a zero bound has none.
    #[test]
    fn a_file_made_or_written_in_a_watched_place_is_a_word_once() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let mut long = command(b, "sleep", &["600"]);
            let wait = Wait::new(long.id()).unwrap();
            let events = d.path().join("memory.events");
            eitri::replace_file(b, std::path::Path::new(&events), b"oom_kill 0\n").unwrap();
            wait.watch_made(d.path()).unwrap();
            wait.watch_written(&events).unwrap();
            // a new file in the folder (the kill reason is moved in, whole)
            eitri::replace_file(b, std::path::Path::new(&d.path().join("kill_reason")), b"x")
                .unwrap();
            let woke = wait.until(b, Duration::from_secs(60));
            assert_eq!(
                woke,
                Woke {
                    exit: false,
                    changed: true
                }
            );
            assert_eq!(wait.until(b, Duration::ZERO), Woke::default(), "read off");
            // a write of the watched file
            let mut f = eitri::open_append(b, &events, None).unwrap();
            io::Write::write_all(&mut f, b"oom_kill 1\n").unwrap();
            drop(f);
            let woke = wait.until(b, Duration::from_secs(60));
            assert!(woke.changed && !woke.exit, "{woke:?}");
            drop(long.kill());
            drop(long.wait());
        })
        .unwrap();
    }
}
