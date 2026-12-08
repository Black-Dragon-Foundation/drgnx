//! The top frames of one running thread, for a stall's line.
//!
//! The hub is non-dumpable (`server::harden`: no `ptrace`, no `/proc/PID/mem`), and the kernel's own stack of a thread
//! (`/proc/self/task/TID/stack`) needs a privilege. So the watchdog asks the thread itself: a signal sent to that thread
//! alone (`tgkill`) runs a handler on it, and the handler writes the raw return addresses of its stack into a fixed
//! array (no allocation, no lock, no name lookup: all it may do). The watchdog thread waits for the handler, then turns
//! the addresses into names.
//!
//! A thread in a syscall that a signal ends early (a `poll`) is woken by it once: this runs only when
//! `DRGNX_RATATOSKR_STALL_FILE` is set (a test, a conformance row, a perf run), never in the user's hub. A thread in
//! uninterruptible disk sleep takes the signal when its call returns, and shows the frames that called it. Linux only.

use std::time::Duration;

/// How many frames a stall's line names, from the innermost.
pub const TOP: usize = 8;

/// How long the watchdog waits for the thread to run the handler.
const WAIT: Duration = Duration::from_millis(500);

/// The most raw addresses the handler keeps: the handler's own frames come first and are dropped.
const RAW: usize = 32;

#[cfg(target_os = "linux")]
mod linux {
    use super::{RAW, TOP, WAIT};
    use std::ffi::c_void;
    use std::sync::Once;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    /// Nothing asked, a capture asked, the handler done.
    const IDLE: usize = 0;
    const ASKED: usize = 1;
    const DONE: usize = 2;

    /// The signal: no other part of the hub uses it.
    const SIGNAL: libc::c_int = libc::SIGPROF;

    // written by the handler (on the asked thread) and read by the asking one after `STATE` says DONE
    static STATE: AtomicUsize = AtomicUsize::new(IDLE);
    static LEN: AtomicUsize = AtomicUsize::new(0);
    static IPS: [AtomicUsize; RAW] = [const { AtomicUsize::new(0) }; RAW];

    extern "C" fn on_signal(_sig: libc::c_int) {
        if STATE.load(Ordering::Acquire) != ASKED {
            return;
        }
        // the unwinder may set errno
        // SAFETY: __errno_location is this thread's errno, always valid.
        let errno = unsafe { *libc::__errno_location() };
        let mut n = 0;
        // SAFETY: the walk is the unwinder's own; it touches only this thread's stack and the program's unwind tables, and
        // the closure stores into static atomics.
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
    }

    fn install() -> Result<(), String> {
        static ONCE: Once = Once::new();
        let mut result = Ok(());
        ONCE.call_once(|| {
            // SAFETY: a zeroed sigaction is a valid starting value; the handler is as safe as an unwinder walk can be.
            let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
            action.sa_sigaction = on_signal as extern "C" fn(libc::c_int) as usize;
            action.sa_flags = libc::SA_RESTART;
            // SAFETY: the mask is the action's own; the call installs the handler for one signal.
            let rc = unsafe {
                libc::sigemptyset(&mut action.sa_mask);
                libc::sigaction(SIGNAL, &action, std::ptr::null_mut())
            };
            if rc != 0 {
                result = Err(std::io::Error::last_os_error().to_string());
            }
        });
        result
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

    pub fn top(tid: i64) -> String {
        if let Err(e) = install() {
            return format!("no frames: the signal handler was not installed: {e}");
        }
        if STATE
            .compare_exchange(IDLE, ASKED, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return "no frames: another capture runs".into();
        }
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
            return format!("no frames: tgkill: {}", std::io::Error::last_os_error());
        }
        let step = Duration::from_millis(1);
        let mut waited = Duration::ZERO;
        while STATE.load(Ordering::Acquire) != DONE && waited < WAIT {
            stund::real::sleep_blocking(step);
            waited += step;
        }
        if STATE.load(Ordering::Acquire) != DONE {
            // a late handler finds the state idle and does nothing
            STATE.store(IDLE, Ordering::Release);
            return format!(
                "no frames: the thread did not take the signal in {} ms",
                WAIT.as_millis()
            );
        }
        let names = names(LEN.load(Ordering::Relaxed));
        STATE.store(IDLE, Ordering::Release);
        names.join(" <- ")
    }
}

/// The text of the top frames of thread TID (a kernel thread id of this process), innermost first, joined with ` <- `;
/// or the reason there are none.
pub fn top(tid: i64) -> String {
    #[cfg(target_os = "linux")]
    {
        linux::top(tid)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _unused = tid;
        "no frames off Linux".into()
    }
}
