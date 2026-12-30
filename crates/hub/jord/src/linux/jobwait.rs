//! What job-exec waits on while its command runs, in place of a look every 100 ms. The command's end is a pidfd (readable
//! when the process ends), and two changes are inotify's (a subscriber of the process's one instance, `eitri::watch`): a file made or moved into the attempt's folder (the scheduler's
//! `kill_reason`) and a write of the job slice's `memory.events` (a limit counted: an OOM kill). On a Mac the same words
//! are a kqueue's (`EVFILT_PROC` and `EVFILT_VNODE`). Each wake the loop reads the same things it always read, so a word
//! that is missed costs one bound, never a verdict.
//!
//! Three times have no event, and each is a bound on the wait, never a tick of its own:
//! - the job's time box: a deadline the spec sets;
//! - the progress guard's reading (`period_s`): a job that stalls writes and uses nothing, so no event says it; a frozen
//!   job's guard is not read, so its reading is no bound then (a passed reading was a bound of zero: a spin);
//! - the peak of the job's memory ([`PEAK_EVERY`]): the kernel gives no word that `memory.current` grew (a `memory.high`
//!   set ahead of the peak would give one, and would throttle the job: the livelock of proof run 10j2).

use std::io;
use std::path::Path;
use std::time::Duration;

/// How long the wait goes without a word at most, so the job's memory is looked at: the row's peak follows it (no event
/// can say that memory grew; see the module's words).
pub const PEAK_EVERY: Duration = Duration::from_secs(1);

/// How long the wait goes without a word where the OS gives no pidfd (a kernel before 5.3) or no event source at all (an
/// OS other than Linux and macOS), said once in the log: the command's end is then looked for at this pace.
pub const NO_PIDFD_EVERY: Duration = Duration::from_millis(100);

/// Whether `Wait::watch_lock` hears that a file was closed: Linux says it, a Mac's kqueue does not.
pub const HEARS_CLOSE: bool = cfg!(target_os = "linux");

/// What a wait ended for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Woke {
    /// The command ended (its pidfd is readable).
    pub exit: bool,
    /// A watched path changed.
    pub changed: bool,
}

#[cfg(target_os = "linux")]
pub use linux::{Ringer, Wait};

#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use eitri::watch::{Kinds, Spec, Watch, watch_with};
    use std::io::{Read, Write};
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::sync::{Arc, Mutex};

    /// The command's pidfd, and the wake that the watched paths write to (an eventfd: the paths are subscribers of the
    /// process's one inotify instance, `eitri::watch`, and their function writes the wake).
    pub struct Wait {
        exit: OwnedFd,
        /// The pidfd of a second process whose end is a word ([`Wait::watch_also_end`]).
        also: Option<OwnedFd>,
        /// The wake: readable when a watched path changed. The watches' functions hold the other ends.
        wake: Arc<std::fs::File>,
        watches: Mutex<Vec<Watch>>,
    }

    /// The pidfd of process PID.
    fn pidfd(pid: u32) -> io::Result<OwnedFd> {
        // SAFETY: pidfd_open(2) with a pid and no flag: a new descriptor of ours, or -1.
        let raw = unsafe { libc::syscall(libc::SYS_pidfd_open, pid as libc::pid_t, 0) };
        if raw < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: a fresh descriptor from `pidfd_open`, owned by nothing else.
        Ok(unsafe { OwnedFd::from_raw_fd(raw as i32) })
    }

    /// Wakes a [`Wait`] from another thread, for an event that is not a file's nor a process's (a signal of the user's
    /// bus). A ring before the wait begins is kept.
    #[derive(Clone)]
    pub struct Ringer(Arc<std::fs::File>);

    impl Ringer {
        /// Wakes the wait: it returns with `changed`.
        pub fn ring(&self) {
            // the counter of an eventfd takes any number of writes; a full one (never) is a wake already
            if (&*self.0).write_all(&1u64.to_ne_bytes()).is_err() {
                tracing::debug!("the wait's wake was full");
            }
        }
    }

    impl Wait {
        /// The wait for process PID (a child of ours, not reaped yet: its pidfd is readable when it ends).
        pub fn new(pid: u32) -> io::Result<Wait> {
            let exit = pidfd(pid)?;
            // SAFETY: a plain syscall with constant flags.
            let raw = unsafe { libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK) };
            if raw < 0 {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: a fresh descriptor from `eventfd`, owned by nothing else.
            let wake = std::fs::File::from(unsafe { OwnedFd::from_raw_fd(raw) });
            Ok(Wait {
                exit,
                also: None,
                wake: Arc::new(wake),
                watches: Mutex::new(Vec::new()),
            })
        }

        /// Watches the end of process PID from now on, in place of the one before. The watched paths and their words stay.
        /// `ESRCH`: no such process, so it has ended. A process that ends before this call is a word too.
        pub fn watch_end(&mut self, pid: u32) -> io::Result<()> {
            self.exit = pidfd(pid)?;
            Ok(())
        }

        /// Watches the end of process PID too: its end is a change ([`Woke::changed`]), from then on at every wait.
        /// `ESRCH`: no such process.
        pub fn watch_also_end(&mut self, pid: u32) -> io::Result<()> {
            self.also = Some(pidfd(pid)?);
            Ok(())
        }

        /// What wakes this wait from another thread.
        pub fn ringer(&self) -> Ringer {
            Ringer(self.wake.clone())
        }

        /// Watches folder DIR for a file made or moved into it.
        pub fn watch_made(&self, dir: &Path) -> io::Result<()> {
            self.watch(dir, Kinds::CREATE | Kinds::MOVED_IN)
        }

        /// Watches file PATH for a write.
        pub fn watch_written(&self, path: &Path) -> io::Result<()> {
            self.watch(path, Kinds::MODIFY)
        }

        /// Watches the lock file PATH for a write, and for the close of a descriptor that could write it: the last one
        /// closes when the last program that holds the lock lets it go ([`HEARS_CLOSE`]).
        pub fn watch_lock(&self, path: &Path) -> io::Result<()> {
            self.watch(path, Kinds::MODIFY | Kinds::CLOSE_WRITE)
        }

        /// Watches PATH for the changes KINDS names: a change writes the wake.
        fn watch(&self, path: &Path, kinds: Kinds) -> io::Result<()> {
            let ringer = self.ringer();
            let spec = Spec {
                path: path.to_path_buf(),
                kinds,
                recursive: false,
            };
            let w = watch_with(spec, move |_| ringer.ring()).map_err(io::Error::other)?;
            saman::lock(&self.watches).push(w);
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
                    fd: self.wake.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                },
                // poll ignores a negative descriptor
                libc::pollfd {
                    fd: self.also.as_ref().map_or(-1, |f| f.as_raw_fd()),
                    events: libc::POLLIN,
                    revents: 0,
                },
            ];
            // up to the next whole millisecond, so a bound never ends a little early and comes back at once
            let ms = within
                .as_millis()
                .saturating_add(u128::from(!within.subsec_nanos().is_multiple_of(1_000_000)))
                .min(libc::c_int::MAX as u128) as libc::c_int;
            // SAFETY: poll(2) on a live array of pollfd, its length as given; the descriptors are open (this value owns them)
            // or -1.
            let n = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, ms) };
            if n < 0 {
                return Woke {
                    exit: false,
                    changed: true,
                };
            }
            let changed = fds[1].revents & libc::POLLIN != 0;
            if changed {
                // the words of every event taken so far are written first, so one drain reads them all off
                if let Some(w) = saman::lock(&self.watches).first() {
                    w.flush();
                }
                self.drain();
            }
            Woke {
                exit: fds[0].revents & (libc::POLLIN | libc::POLLHUP) != 0,
                changed: changed || fds[2].revents != 0,
            }
        }

        /// How many words came since the last look, each event made before this call among them. They are read off.
        #[cfg(test)]
        pub(super) fn words(&self) -> u64 {
            if let Some(w) = saman::lock(&self.watches).first() {
                w.flush();
            }
            let mut count = [0u8; 8];
            // an empty counter gives nothing to read
            match (&*self.wake).read_exact(&mut count) {
                Ok(()) => u64::from_ne_bytes(count),
                Err(_) => 0,
            }
        }

        /// Reads off the wake (it is non-blocking: one read takes the whole counter, and an empty one is `EAGAIN`).
        fn drain(&self) {
            let mut buf = [0u8; 8];
            // an empty counter is the end: nothing to take
            if (&*self.wake).read(&mut buf).is_err() {
                tracing::trace!("the job wait's wake was empty");
            }
        }
    }
}

#[cfg(target_os = "macos")]
pub use macos::Wait;

/// A Mac's events are a kqueue's: `EVFILT_PROC` with `NOTE_EXIT` for the command's end, and `EVFILT_VNODE` for a folder
/// that gets a file made or moved into it (`NOTE_WRITE`) and a file that is written (`NOTE_WRITE | NOTE_EXTEND`). The
/// words are the same as the Linux ones ([`Woke`]); the memory events file of a job slice is a Linux thing, so a Mac
/// watches no file for it. Checked by `cargo check --target aarch64-apple-darwin` only where a Mac toolchain is (the
/// macOS CI), as no desktop of ours has one: no gate of ours compiles this module.
#[cfg(target_os = "macos")]
mod macos {
    use super::*;
    use std::ffi::CString;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::ffi::OsStrExt;
    use std::sync::Mutex;

    /// The queue of the events, and the descriptors that keep the watched paths open (a vnode event needs one).
    pub struct Wait {
        queue: OwnedFd,
        /// The process whose end is heard.
        pid: u32,
        held: Mutex<Vec<OwnedFd>>,
    }

    /// A change record for the queue: ADD the event of IDENT under FILTER, with FFLAGS the changes it asks for, and
    /// CLEAR it once read (so it fires again for the next change).
    fn change(ident: usize, filter: i16, fflags: u32) -> libc::kevent {
        libc::kevent {
            ident,
            filter,
            flags: libc::EV_ADD | libc::EV_CLEAR,
            fflags,
            data: 0,
            udata: std::ptr::null_mut(),
        }
    }

    impl Wait {
        /// The wait for process PID, a child of ours or any process we may watch: `NOTE_EXIT`. A process that is gone
        /// already is `ESRCH`, as with a pidfd.
        pub fn new(pid: u32) -> io::Result<Wait> {
            // SAFETY: a plain syscall with no argument.
            let raw = unsafe { libc::kqueue() };
            if raw < 0 {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: a fresh descriptor from `kqueue`, owned by nothing else.
            let queue = unsafe { OwnedFd::from_raw_fd(raw) };
            // SAFETY: fcntl(2) on the descriptor just made, with constant arguments.
            unsafe { libc::fcntl(queue.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) };
            let wait = Wait {
                queue,
                pid,
                held: Mutex::new(Vec::new()),
            };
            wait.add(&change(pid as usize, libc::EVFILT_PROC, libc::NOTE_EXIT))?;
            Ok(wait)
        }

        /// Watches the end of process PID from now on, in place of the one before. The watched paths and their words stay.
        /// `ESRCH`: no such process, so it has ended.
        pub fn watch_end(&mut self, pid: u32) -> io::Result<()> {
            // asked also for the same process: one that has ended is `ESRCH`
            self.add(&change(pid as usize, libc::EVFILT_PROC, libc::NOTE_EXIT))?;
            if pid == self.pid {
                return Ok(());
            }
            let mut old = change(self.pid as usize, libc::EVFILT_PROC, libc::NOTE_EXIT);
            old.flags = libc::EV_DELETE;
            // an ended process has left the queue by itself
            if let Err(e) = self.add(&old) {
                tracing::trace!("the process before was not watched any more: {e}");
            }
            self.pid = pid;
            Ok(())
        }

        /// Watches folder DIR for a file made or moved into it.
        pub fn watch_made(&self, dir: &Path) -> io::Result<()> {
            self.watch(dir, libc::NOTE_WRITE)
        }

        /// Watches file PATH for a write.
        pub fn watch_written(&self, path: &Path) -> io::Result<()> {
            self.watch(path, libc::NOTE_WRITE | libc::NOTE_EXTEND)
        }

        /// Watches the lock file PATH for a write (a close is no event here: [`HEARS_CLOSE`]).
        pub fn watch_lock(&self, path: &Path) -> io::Result<()> {
            self.watch_written(path)
        }

        /// Watches PATH for the changes FFLAGS names (`libc::NOTE_*`): the path is opened for events only (it is not read).
        fn watch(&self, path: &Path, fflags: u32) -> io::Result<()> {
            let c = CString::new(path.as_os_str().as_bytes())
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "a path with a NUL"))?;
            // SAFETY: open(2) with a NUL-ended path that outlives the call and constant flags.
            let raw = unsafe { libc::open(c.as_ptr(), libc::O_EVTONLY | libc::O_CLOEXEC) };
            if raw < 0 {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: a fresh descriptor from `open`, owned by nothing else.
            let fd = unsafe { OwnedFd::from_raw_fd(raw) };
            self.add(&change(fd.as_raw_fd() as usize, libc::EVFILT_VNODE, fflags))?;
            saman::lock(&self.held).push(fd);
            Ok(())
        }

        /// Watches the end of process PID too: its end is a change ([`Woke::changed`]). `ESRCH`: no such process.
        pub fn watch_also_end(&mut self, pid: u32) -> io::Result<()> {
            self.add(&change(pid as usize, libc::EVFILT_PROC, libc::NOTE_EXIT))
        }

        /// CHANGE registered with the queue.
        fn add(&self, change: &libc::kevent) -> io::Result<()> {
            // SAFETY: kevent(2) with one change record that outlives the call, no event list and no timeout.
            let n = unsafe {
                libc::kevent(
                    self.queue.as_raw_fd(),
                    change,
                    1,
                    std::ptr::null_mut(),
                    0,
                    std::ptr::null(),
                )
            };
            if n < 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        }

        /// Waits for the command's end or a change of a watched path, at most WITHIN (a bound: a time with no event). The
        /// words are read off as they are returned (`EV_CLEAR`); a signal that cuts the wait is a change.
        pub fn until(&self, _b: &saman::Blocking, within: Duration) -> Woke {
            let limit = libc::timespec {
                tv_sec: within.as_secs().min(i64::MAX as u64) as libc::time_t,
                tv_nsec: libc::c_long::from(within.subsec_nanos() as i32),
            };
            // SAFETY: an all-zero `kevent` is a valid value (integers and a null pointer).
            let mut out: [libc::kevent; 8] = unsafe { std::mem::zeroed() };
            // SAFETY: kevent(2) with no change, an event list of the length given and a timeout that outlive the call; the
            // queue is open (this value owns it).
            let n = unsafe {
                libc::kevent(
                    self.queue.as_raw_fd(),
                    std::ptr::null(),
                    0,
                    out.as_mut_ptr(),
                    out.len() as libc::c_int,
                    &limit,
                )
            };
            if n < 0 {
                return Woke {
                    exit: false,
                    changed: true,
                };
            }
            let heard = &out[..n as usize];
            Woke {
                exit: heard
                    .iter()
                    .any(|e| e.filter == libc::EVFILT_PROC && e.ident == self.pid as usize),
                changed: heard
                    .iter()
                    .any(|e| e.filter == libc::EVFILT_VNODE || e.ident != self.pid as usize),
            }
        }
    }
}

/// Where the OS gives no pidfd, inotify or kqueue: the wait is the bound alone, at the pace it always had.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub struct Wait;

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
impl Wait {
    pub fn new(_pid: u32) -> io::Result<Wait> {
        Ok(Wait)
    }

    pub fn watch_end(&mut self, _pid: u32) -> io::Result<()> {
        Ok(())
    }

    pub fn watch_made(&self, _dir: &Path) -> io::Result<()> {
        Ok(())
    }

    pub fn watch_written(&self, _path: &Path) -> io::Result<()> {
        Ok(())
    }

    pub fn watch_lock(&self, _path: &Path) -> io::Result<()> {
        Ok(())
    }

    pub fn until(&self, _b: &saman::Blocking, within: Duration) -> Woke {
        stund::sleep_blocking(within.min(NO_PIDFD_EVERY));
        Woke::default()
    }
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod tests {
    use super::*;

    fn command(b: &saman::Blocking, program: &str, args: &[&str]) -> draugr::StdChild {
        let job = draugr::Spec {
            program: program.into(),
            args: args.iter().map(Into::into).collect(),
            env: vec![],
            cwd: None,
            stdin_null: true,
            pass_fds: vec![],
            new_session: false,
        };
        draugr::spawn_direct(b, &job, &draugr::Opts::default()).expect("the command starts")
    }

    /// [D] (the wait loop of job-exec, hub isolation) The command's end is the wait's word, far inside its bound: a
    /// command that ended is `exit`, and a bound that is zero returns at once with no word, so the loop looks and goes on.
    #[test]
    fn the_end_of_the_command_is_a_word_and_a_bound_with_none_is_not() {
        saman::entry(|b| {
            let mut child = command(b, "true", &[]);
            let wait = Wait::new(child.id()).unwrap();
            // the command ends by itself; the wait takes the pidfd's word, not the bound
            let woke = wait.until(b, Duration::from_secs(5));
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

    /// [D] The process that is watched can change while the wait stands: a word of a watched folder that came before the
    /// change is kept, the new process's end is a word, and one that is gone is `ESRCH`.
    #[test]
    fn a_change_of_the_watched_process_keeps_the_words_of_the_paths() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let mut long = command(b, "sleep", &["600"]);
            let mut wait = Wait::new(std::process::id()).unwrap();
            wait.watch_made(d.path()).unwrap();
            eitri::replace_file(b, std::path::Path::new(&d.path().join("a")), b"x").unwrap();
            wait.watch_end(long.id()).unwrap();
            let woke = wait.until(b, Duration::from_secs(5));
            assert!(woke.changed && !woke.exit, "{woke:?}");
            drop(long.kill());
            assert!(wait.until(b, Duration::from_secs(5)).exit);
            drop(long.wait());
            let gone = wait.watch_end(long.id()).unwrap_err();
            assert_eq!(gone.raw_os_error(), Some(libc::ESRCH));
        })
        .unwrap();
    }

    /// [D] The close of a lock file that was open for writing is a word, the close of one that was open for reading is not
    /// (each look at a lock opens it so).
    #[cfg(target_os = "linux")]
    #[test]
    fn the_close_of_a_held_lock_file_is_a_word() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let path = d.path().join("l");
            let held = eitri::open_lock(b, &path, 0o600).unwrap();
            let wait = Wait::new(std::process::id()).unwrap();
            wait.watch_lock(&path).unwrap();
            drop(eitri::fs::open(b, &path).unwrap());
            drop(held);
            // the events come in their order, so a word of the first close would be here with that of the second
            assert_eq!(wait.words(), 1, "the close of the held file, and no other");
        })
        .unwrap();
    }

    /// [D] A ring from another thread is a word, also one that came before the wait began.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_ring_is_a_word_and_an_early_one_is_kept() {
        saman::entry(|b| {
            let wait = Wait::new(std::process::id()).unwrap();
            let ringer = wait.ringer();
            let other = saman::spawn_thread("ringer", move |_| ringer.ring()).unwrap();
            saman::join(b, other).unwrap();
            assert!(wait.until(b, Duration::from_secs(5)).changed);
            assert_eq!(wait.until(b, Duration::ZERO), Woke::default(), "read off");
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
            let woke = wait.until(b, Duration::from_secs(5));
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
            let woke = wait.until(b, Duration::from_secs(5));
            assert!(woke.changed && !woke.exit, "{woke:?}");
            drop(long.kill());
            drop(long.wait());
        })
        .unwrap();
    }
}
