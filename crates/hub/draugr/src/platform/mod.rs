//! What draugr asks of the operating system (`docs/develop/standards/platform.md`): how a process starts, how its end
//! is an event, what the system tells of it, and what the allocator and the disk take. Where a system has no such thing
//! the answer is "unavailable" or "none".

pub(crate) mod cloexec;
pub mod exit;
pub(crate) mod filter;
pub(crate) mod git;
pub mod heap;
pub mod ioclass;
pub(crate) mod native;
pub mod oom;
pub mod progress;
pub(crate) mod reap;
pub(crate) mod start;
pub mod starttime;
