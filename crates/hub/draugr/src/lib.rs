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
//! - [`ioclass`]: a thread at the idle I/O class for background disk work, so the jobs' I/O goes first.
//! - [`cores`]: no core dumps from a test process and its children, for tests that crash a worker on purpose.
//! - [`git`]: git from a root-owned path, with overrides no repository can undo, and the trusted-repository check.
//! - [`places`]: the probes of `stig::places` run with a time limit, and the programs of the system's bin folders.

pub mod cores;
pub mod env;
pub mod exit;
pub mod git;
pub mod groups;
pub mod ioclass;
mod native;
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
pub use starttime::{boot_id, start_time};
