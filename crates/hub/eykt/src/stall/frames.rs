//! The top frames of one running thread, for a stall's line.
//!
//! The hub is non-dumpable (`server::harden`: no `ptrace`, no `/proc/PID/mem`), and the kernel's own stack of a thread
//! (`/proc/self/task/TID/stack`) needs a privilege. So the watchdog asks the thread itself: a signal sent to that thread
//! alone (`tgkill`) runs a handler on it, and the handler writes the raw return addresses of its stack into a fixed
//! array (no allocation, no lock, no name lookup: all it may do). The watchdog thread waits for the handler, then turns
//! the addresses into names.
//!
//! A thread in a syscall that a signal ends early (a `poll`, a `futex` wait) is woken by it once: this runs only when
//! `DRGNX_RATATOSKR_STALL_FILE` is set (a test, a conformance row, a perf run), never in the user's hub. A thread in
//! uninterruptible disk sleep takes the signal when its call returns, and shows the frames that called it.

/// How many frames a stall's line names, from the innermost.
pub const TOP: usize = 8;

/// The text of the top frames of thread TID (a kernel thread id of this process), innermost first, joined with ` <- `;
/// or the reason there are none.
pub fn top(_tid: i64) -> String {
    "no frames (stub)".into()
}
