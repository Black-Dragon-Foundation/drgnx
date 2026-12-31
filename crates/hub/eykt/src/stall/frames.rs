//! The top frames of one running thread, for a stall's line.
//!
//! The hub is non-dumpable (`server::harden`: no `ptrace`, no `/proc/PID/mem`), and the kernel's own stack of a thread
//! (`/proc/self/task/TID/stack`) needs a privilege. So the watchdog asks the thread itself: a signal sent to that thread
//! alone (`tgkill`) runs a handler on it, and the handler writes the raw return addresses of its stack into a static
//! array. The watchdog thread waits for the handler at most [`WAIT`], then turns the addresses into names. The stall
//! verdict never waits longer: a thread that does not answer gives the text [`SILENT`].
//!
//! **What the handler does, and why it is safe.** It makes no allocation, takes no lock and formats nothing: it walks the
//! stack with the unwinder (`_Unwind_Backtrace`) and stores each address in an atomic of a static array made before any
//! signal. The unwinder finds the unwind table of an address through `_dl_find_object` on glibc 2.35 and later (gcc 12 and
//! later use it): the glibc documents it as async-signal-safe and it takes no loader lock, so a thread that holds the
//! loader's lock (inside `dlopen`) cannot hold the handler's walk. The registered-frames lock of libgcc is not taken
//! either, since this binary registers none (its tables come from `PT_GNU_EH_FRAME`). The one-time set-up of the unwinder
//! runs in [`install`], on the watchdog's thread, not in a handler. On a libc older than 2.35 the walk is not made and
//! the text says so ([`UNSAFE_LIBC`]).
//!
//! This runs only when `DRGNX_RATATOSKR_STALL_FILE` is set (a test, a conformance row, a perf run), never in the user's
//! hub: a thread in a syscall that a signal ends early (a `poll`) is woken by it once. A thread in uninterruptible disk
//! sleep takes the signal when its call returns, and shows the frames that called it. Linux only.

#[cfg(target_os = "linux")]
use std::time::Duration;

/// How many frames a stall's line names, from the innermost.
#[cfg(target_os = "linux")]
pub const TOP: usize = 8;

/// How long the watchdog waits for the thread to run the handler (on the real clock). Short, because [`prepare`] made the
/// unwinder's set-up and first walk when the watchdog started; a thread that answers ends the wait at once.
#[cfg(target_os = "linux")]
const WAIT: Duration = Duration::from_millis(200);

/// The most raw addresses the handler keeps: the handler's own frames come first and are dropped.
#[cfg(target_os = "linux")]
const RAW: usize = 32;

/// What the line says when the thread did not run the handler within [`WAIT`] (it blocks the signal, or is not scheduled).
#[cfg(target_os = "linux")]
pub const SILENT: &str = "no frames (the thread did not answer the signal)";

/// What the line says on a libc whose unwinder may take a lock.
#[cfg(target_os = "linux")]
const UNSAFE_LIBC: &str = "no frames (this libc's unwinder is not async-signal-safe)";

#[cfg(target_os = "linux")]
mod linux {
    use super::{RAW, SILENT, TOP, UNSAFE_LIBC, WAIT};
    use std::ffi::c_void;
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicI32, AtomicUsize, Ordering};

    /// Nothing asked, a capture asked, the handler done.
    const IDLE: usize = 0;
    const ASKED: usize = 1;
    const DONE: usize = 2;

    /// The signal: no other part of the Linux hub uses it.
    const SIGNAL: libc::c_int = libc::SIGPROF;

    // written by the handler (on the asked thread) and read by the asking one after `STATE` says DONE
    static STATE: AtomicUsize = AtomicUsize::new(IDLE);
    static LEN: AtomicUsize = AtomicUsize::new(0);
    static IPS: [AtomicUsize; RAW] = [const { AtomicUsize::new(0) }; RAW];
    // the handler writes one byte to the write end when it is done: the asking thread polls the read end, so the end of
    // the capture is an event (made in `install`, before any signal; -1 until then)
    static DONE_READ: AtomicI32 = AtomicI32::new(-1);
    static DONE_WRITE: AtomicI32 = AtomicI32::new(-1);

    extern "C" fn on_signal(_sig: libc::c_int) {
        if STATE.load(Ordering::Acquire) != ASKED {
            return;
        }
        // the unwinder may set errno
        // SAFETY: __errno_location is this thread's errno, always valid.
        let errno = unsafe { *libc::__errno_location() };
        let mut n = 0;
        // SAFETY: the walk is the unwinder's own (see the module: no lock, no allocation); the closure stores into static
        // atomics.
        unsafe {
            backtrace::trace_unsynchronized(|frame| {
                if n < RAW {
                    IPS[n].store(frame.ip() as usize, Ordering::Relaxed);
                    n += 1;
                }
                n < RAW
            });
        }
        LEN.store(n, Ordering::Relaxed);
        // SAFETY: as above.
        unsafe { *libc::__errno_location() = errno };
        STATE.store(DONE, Ordering::Release);
        // write(2) is async-signal-safe; a full pipe means the asker was told already
        // SAFETY: one byte from a valid buffer to a descriptor that `install` made and never closes.
        unsafe { libc::write(DONE_WRITE.load(Ordering::Relaxed), [1u8].as_ptr().cast(), 1) };
        // SAFETY: as above.
        unsafe { *libc::__errno_location() = errno };
    }

    /// The pipe the handler tells its end on: both ends non-blocking and close-on-exec, kept for the life of the process.
    fn make_pipe() -> std::io::Result<()> {
        let mut fds = [0 as libc::c_int; 2];
        // SAFETY: FDS holds room for the two descriptors pipe2(2) writes.
        if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC | libc::O_NONBLOCK) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
        DONE_READ.store(fds[0], Ordering::Release);
        DONE_WRITE.store(fds[1], Ordering::Release);
        Ok(())
    }

    /// Take the bytes that an earlier capture left in the pipe.
    fn drain_pipe() {
        let mut buf = [0u8; 16];
        // SAFETY: BUF is a valid buffer of its length; the descriptor is non-blocking.
        while unsafe {
            libc::read(
                DONE_READ.load(Ordering::Acquire),
                buf.as_mut_ptr().cast(),
                buf.len(),
            )
        } > 0
        {}
    }

    /// Wait for the handler's byte, at most WAIT.
    fn wait_for_handler() {
        let mut p = libc::pollfd {
            fd: DONE_READ.load(Ordering::Acquire),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: one valid pollfd, the count is 1.
        // timer: peer-may-vanish — the thread may block the signal or never be scheduled, and says nothing then
        unsafe { libc::poll(&mut p, 1, WAIT.as_millis() as libc::c_int) };
    }

    /// The handler installed and the unwinder warmed, once: `Err` with the reason a capture cannot be made.
    fn install() -> Result<(), String> {
        static INSTALLED: OnceLock<Option<String>> = OnceLock::new();
        let failed = INSTALLED.get_or_init(|| {
            if !saman::stall::dump::walks_without_a_lock() {
                Some(UNSAFE_LIBC.to_owned())
            } else if let Err(e) = make_pipe() {
                Some(format!("no frames (the end-of-capture pipe: {e})"))
            } else {
                // SAFETY: a zeroed sigaction is a valid starting value; the handler is as safe as the module says.
                let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
                action.sa_sigaction = on_signal as extern "C" fn(libc::c_int) as usize;
                action.sa_flags = libc::SA_RESTART;
                // SAFETY: the mask is the action's own; the call installs the handler for one signal.
                let rc = unsafe {
                    libc::sigemptyset(&mut action.sa_mask);
                    libc::sigaction(SIGNAL, &action, std::ptr::null_mut())
                };
                // one whole walk outside any handler, when the watchdog starts: the unwinder's one-time set-up runs and
                // the pages of its tables that a walk reads are in memory before there is a stall to look at
                backtrace::trace(|_| true);
                (rc != 0).then(|| {
                    format!(
                        "no frames (the signal handler was not installed: {})",
                        std::io::Error::last_os_error()
                    )
                })
            }
        });
        match failed {
            Some(why) => Err(why.clone()),
            None => Ok(()),
        }
    }

    /// The function that holds the thread's user-space instruction pointer, from the kernel's own line
    /// (`saman::stall::user_pc`: kept for a thread that sleeps in a call or on a page fault): the one frame that a thread in
    /// uninterruptible disk sleep gives while it cannot run a handler.
    fn innermost(tid: i64) -> Option<String> {
        let pc = usize::try_from(saman::stall::user_pc(tid)?).ok()?;
        let mut name = None;
        backtrace::resolve(pc as *mut c_void, |sym| {
            if name.is_none() {
                name = sym.name().map(|n| format!("{n:#}"));
            }
        });
        Some(name.unwrap_or_else(|| "a function with no name".to_owned()))
    }

    /// The names of the addresses the handler kept, the handler's own frames dropped.
    fn names(len: usize) -> Vec<String> {
        let all: Vec<String> = (0..len)
            .map(|i| {
                let ip = IPS[i].load(Ordering::Relaxed);
                let mut name = None;
                // the return address points after the call: one byte back is inside it
                backtrace::resolve((ip.saturating_sub(1)) as *mut c_void, |sym| {
                    if name.is_none() {
                        name = sym.name().map(|n| format!("{n:#}"));
                    }
                });
                name.unwrap_or_else(|| format!("{ip:#x}"))
            })
            .collect();
        let own = |n: &str| {
            n.contains("on_signal")
                || n.contains("restore_rt")
                || n.contains("trace_unsynchronized")
        };
        let skip = all.iter().take_while(|n| own(n)).count();
        all.into_iter().skip(skip).take(TOP).collect()
    }

    /// Install the handler and walk once, ahead of the first stall.
    pub fn prepare() {
        if let Err(why) = install() {
            tracing::debug!("stall frames: {why}");
        }
    }

    pub fn top(_b: &saman::Blocking, tid: i64) -> String {
        if let Err(why) = install() {
            return why;
        }
        if STATE
            .compare_exchange(IDLE, ASKED, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return "no frames (another capture runs)".into();
        }
        drain_pipe();
        // SAFETY: tgkill(2) of this process's own thread with a signal this module handles.
        let sent = unsafe {
            libc::syscall(
                libc::SYS_tgkill,
                libc::c_long::from(std::process::id()),
                libc::c_long::try_from(tid).unwrap_or(-1),
                libc::c_long::from(SIGNAL),
            )
        };
        if sent != 0 {
            STATE.store(IDLE, Ordering::Release);
            return format!("no frames (tgkill: {})", std::io::Error::last_os_error());
        }
        // a signal that ends the poll early with no byte is looked at once more: the state says whether it is done
        if STATE.load(Ordering::Acquire) != DONE {
            wait_for_handler();
        }
        if STATE.load(Ordering::Acquire) != DONE {
            // a late handler finds the state idle and does nothing
            STATE.store(IDLE, Ordering::Release);
            return match innermost(tid) {
                Some(at) => format!("{SILENT}; its instruction pointer is in {at}"),
                None => SILENT.into(),
            };
        }
        let names = names(LEN.load(Ordering::Relaxed));
        STATE.store(IDLE, Ordering::Release);
        names.join(" <- ")
    }
}

/// Make ready for a capture: the watchdog calls it as it starts (nothing off Linux).
pub fn prepare() {
    #[cfg(target_os = "linux")]
    linux::prepare();
}

/// The text of the top frames of thread TID (a kernel thread id of this process), innermost first, joined with ` <- `;
/// or the reason there are none.
pub fn top(b: &saman::Blocking, tid: i64) -> String {
    #[cfg(target_os = "linux")]
    {
        linux::top(b, tid)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _unused = (b, tid);
        "no frames (off Linux)".into()
    }
}
