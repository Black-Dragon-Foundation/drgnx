//! The harness's waits, as events (`drgnx/AGENTS.md`, "Events, not timers"): a process that ends (a pidfd, a kqueue), a
//! file or folder that changed (the OS's word, `notify`). Each wait takes a bound: the scenario's own limit, so a hub
//! that never answers still ends the step. The bound is the only timer in here, and it is one wait, typed at its call.
//!
//! The same calls as `draugr::exit` (the hub's own), blocking and with a bound: this harness is std-only, with no
//! async runtime and no `draugr`.

use std::path::PathBuf;
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::time::Duration;

/// A step's result: its failure is the sentence the report shows.
pub type Res<T> = Result<T, String>;

/// What a wait on a folder came to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Heard {
    /// The OS said that something changed.
    Word,
    /// The bound passed first.
    Bound,
    /// The watch is gone.
    Gone,
}

/// A bound in milliseconds for `poll(2)`: none is for ever.
fn poll_ms(within: Option<Duration>) -> i32 {
    within.map_or(-1, |d| i32::try_from(d.as_millis()).unwrap_or(i32::MAX))
}

/// Whether the process PID has ended, waiting up to WITHIN (none: for ever). A pid that is gone already has ended. A
/// process that cannot be watched (a system with no pidfd) stops the run: the harness never guesses by looking again
/// on a clock.
#[cfg(any(target_os = "linux", target_os = "android"))]
pub fn ends(pid: u32, within: Option<Duration>) -> bool {
    // SAFETY: pidfd_open(2) with plain integers; the result is a new descriptor of ours.
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid as libc::pid_t, 0) };
    if fd < 0 {
        let e = std::io::Error::last_os_error();
        if e.raw_os_error() == Some(libc::ESRCH) {
            return true;
        }
        panic!("pidfd_open({pid}): {e}");
    }
    let fd = fd as i32;
    let mut p = libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: one valid pollfd, the count is 1.
    let n = unsafe { libc::poll(&mut p, 1, poll_ms(within)) };
    // SAFETY: FD is ours and open.
    unsafe { libc::close(fd) };
    n > 0
}

/// Whether the process PID has ended, waiting up to WITHIN (none: for ever).
#[cfg(target_os = "macos")]
pub fn ends(pid: u32, within: Option<Duration>) -> bool {
    // SAFETY: kqueue(2) takes no argument.
    let kq = unsafe { libc::kqueue() };
    if kq < 0 {
        panic!("kqueue: {}", std::io::Error::last_os_error());
    }
    let change = libc::kevent {
        ident: pid as libc::uintptr_t,
        filter: libc::EVFILT_PROC,
        flags: libc::EV_ADD | libc::EV_ONESHOT,
        fflags: libc::NOTE_EXIT,
        data: 0,
        udata: std::ptr::null_mut(),
    };
    let mut out: libc::kevent = unsafe { std::mem::zeroed() };
    let ts = within.map(|d| libc::timespec {
        tv_sec: d.as_secs() as libc::time_t,
        tv_nsec: d.subsec_nanos() as libc::c_long,
    });
    let ts_ptr = ts.as_ref().map_or(std::ptr::null(), |t| t as *const _);
    // SAFETY: one valid change in, room for one event out, a timeout or none; KQ is open.
    let n = unsafe { libc::kevent(kq, &change, 1, &mut out, 1, ts_ptr) };
    let gone = std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH);
    // SAFETY: KQ is ours and open.
    unsafe { libc::close(kq) };
    n > 0 || (n < 0 && gone)
}

/// The OS's word that something in some folders changed. It tells only that a change came; the reader looks again.
pub struct Folder {
    _os: notify::RecommendedWatcher,
    rx: Receiver<()>,
}

impl Folder {
    /// Watch DIRS (a folder, not its tree). Made before the first look, so no change in between is missed.
    pub(crate) fn of(dirs: &[PathBuf]) -> Res<Folder> {
        use notify::Watcher;
        let (tx, rx) = channel();
        let mut os = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
            let access = matches!(&res, Ok(e) if matches!(e.kind, notify::EventKind::Access(_)));
            if !access && tx.send(()).is_err() {
                // the harness step ended: nobody reads the word
            }
        })
        .map_err(|e| format!("the OS watch: {e}"))?;
        for d in dirs {
            os.watch(d, notify::RecursiveMode::NonRecursive)
                .map_err(|e| format!("cannot watch {}: {e}", d.display()))?;
        }
        Ok(Folder { _os: os, rx })
    }

    /// Wait for a word, up to WITHIN (none: for ever), and take the ones that came with it.
    pub fn word(&self, b: &saman::Blocking, within: Option<Duration>) -> Heard {
        let got = match within {
            // timer: deadline — the scenario's own bound on this wait; a word from the folder ends it sooner
            Some(d) => match saman::recv_timeout(b, &self.rx, d) {
                Ok(()) => Heard::Word,
                Err(RecvTimeoutError::Timeout) => Heard::Bound,
                Err(RecvTimeoutError::Disconnected) => Heard::Gone,
            },
            None => match saman::recv(b, &self.rx) {
                Ok(()) => Heard::Word,
                Err(_) => Heard::Gone,
            },
        };
        while self.rx.try_recv().is_ok() {}
        got
    }
}
