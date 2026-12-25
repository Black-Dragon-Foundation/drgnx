//! draugr: how Ratatoskr starts and ends processes (docs/develop/hub.md, "Processes").
//!
//! - [`env`]: a child's environment, built from an allowlist; nothing else of the hub's environment reaches it.
//! - [`exit`]: the end of a process as an event (a pidfd, a kqueue), for whoever must wake when a process ends.
//! - [`spawn`]: every child in its own process group, SIGPIPE at its default, stderr kept as a bounded tail, one exit;
//!   descriptors passed at fixed numbers and nothing else inherited; sandboxes started from one pinned thread. A start
//!   is a `posix_spawn` that draugr calls itself (no fork of the hub, no helper program), the exit is awaited on a
//!   pidfd, and every wait of a start has a deadline.
//! - [`starttime`]: a process's start time and the boot it belongs to, so a recorded pid is never confused with a
//!   reused one.
//! - [`reap`]: the orphan reaper, which kills the process groups a crashed hub left behind, and nothing else.
//! - [`groups`]: the live process groups of the async children, which the hub's forced end kills.
//! - [`heap`]: what this process's allocator keeps of freed memory: a limit of arenas at a start, a trim at an event.
//! - [`ioclass`]: a thread at the idle I/O class for background disk work, so the jobs' I/O goes first.
//! - [`cores`]: no core dumps from a test process and its children, for tests that crash a worker on purpose.
//! - [`git`]: git from a root-owned path, with overrides no repository can undo, and the trusted-repository check.
//! - [`places`]: the probes of `stig::places` run with a time limit, and the programs of the system's bin folders.

pub mod cores;
pub mod env;
pub mod exit;
pub mod git;
pub mod groups;
pub mod heap;
pub mod ioclass;
mod native;
pub mod oom;
pub mod places;
pub mod progress;
pub mod reap;
pub mod run;
pub mod spawn;
pub mod starttime;

pub use cores::limit_cores;
pub use native::StdChild;
pub use reap::{
    RealSignaller, ReapOutcome, Record, Signaller, Skip, alive, kill_group, reap, reap_blocking,
};
pub use run::{Output, run, run_async, run_with_input, run_with_input_async};
pub use spawn::{
    Child, Opts, PassFd, Redirect, START_DEADLINE, Spec, StderrTail, exec, spawn, spawn_direct,
    spawn_now, spawn_pinned, spawn_pinned_with, spawn_with,
};
pub use starttime::{boot_id, running_start_time, start_time};

/// The descriptor TARGET that this process's starter passed to it ([`spawn::Spec::pass_fds`]): owned from here, and
/// closed in every child this process starts. One time for each number; a number that holds nothing is an error.
pub fn passed_fd(target: i32) -> std::io::Result<std::os::fd::OwnedFd> {
    use std::os::fd::FromRawFd;
    // one bit for each number that this process has taken
    static TAKEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let invalid = || std::io::Error::from(std::io::ErrorKind::InvalidInput);
    if !(3..64).contains(&target) {
        return Err(invalid());
    }
    // SAFETY: fcntl reads and sets the flags of a number; it touches no memory
    if unsafe { libc::fcntl(target, libc::F_SETFD, libc::FD_CLOEXEC) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    if TAKEN.fetch_or(1 << target, std::sync::atomic::Ordering::AcqRel) & (1 << target) != 0 {
        return Err(invalid());
    }
    // SAFETY: the number is open (fcntl took it), the starter gave it to this process alone, and TAKEN gives it out once
    Ok(unsafe { std::os::fd::OwnedFd::from_raw_fd(target) })
}
