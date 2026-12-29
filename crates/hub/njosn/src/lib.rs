//! njosn (Old Norse *njósn*, "watching"): the one seccomp reader. It takes the listener out of `gleipnir::trace`, fixes its
//! three findings, and adds the whole call table, the task table, live path resolution, mount classes, a write log and
//! nesting by forwarding. docs/develop/njosn.md describes the design; docs/develop/standards/seccomp-listener.md is the
//! standard that keeps every other crate away from a listener.
//!
//! - [`program`] and [`install`]: the filter, per [`CallSet`], and its installation (the fd is the listener, or, under
//!   an outer njosn listener, a socket that forwards the subscription's events).
//! - [`Listener`]: the answering threads. They record and never decide: every notified call is continued.
//! - [`Event`]: what a listener says: calls with their resolved paths, tasks born, programs run, tasks gone, losses.
//! - [`resolve`], [`MountTable`], [`WriteLog`]: what the events mean for the files of a job (the reducer in `sleipnir`).
//!
//! Linux only: the listener, the shim and the probe. The types are plain data and build everywhere.

#[cfg(target_os = "linux")]
mod forward;
#[cfg(target_os = "linux")]
mod install;
#[cfg(target_os = "linux")]
mod listen;
mod mounts;
#[cfg(target_os = "linux")]
mod nest;
pub mod probe;
#[cfg(target_os = "linux")]
mod procnet;
mod program;
#[cfg(target_os = "linux")]
mod read;
#[cfg(target_os = "linux")]
pub mod record;
#[cfg(target_os = "linux")]
mod resolve;
mod table;
#[cfg(target_os = "linux")]
mod tasks;
mod writes;

mod event;

pub use event::{Call, CallKind, EndError, Ended, Event, Histogram, Resolved, SockAddr, TaskId};
pub use mounts::{MountClass, MountTable};
pub use program::{
    Arch, CallSet, InstallOptions, MARKER, MARKER_VERSION, SockFilter, marker_version, native,
    program,
};
pub use writes::{WriteLog, WriteSite, Writer};

#[cfg(target_os = "linux")]
pub use install::install;
#[cfg(target_os = "linux")]
pub use listen::{Listener, Options, Sink};
#[cfg(target_os = "linux")]
pub use procnet::loopback_owner;
#[cfg(target_os = "linux")]
pub use resolve::{open_root, resolve, resolve_in};

/// `SECCOMP_FILTER_FLAG_RESTART_BEFORE_RECV` (Linux 7.4). It is used only when the kernel probe finds it; a kernel
/// that does not know the flag refuses the install with `EINVAL`.
pub const RESTART_BEFORE_RECV_FLAG: libc::c_ulong = 1 << 6;

/// The sources that decide what a recording says (the call table, the filter, the reader, the path resolution, the task
/// table, the write log and the mounts). `sleipnir` hashes them into the recorder's version: a change here is a new
/// version, so the manifests that the old recorder made are misses (recorded keys, audit F4).
pub const SOURCES: [&str; 12] = [
    include_str!("event.rs"),
    include_str!("forward.rs"),
    include_str!("listen.rs"),
    include_str!("mounts.rs"),
    include_str!("nest.rs"),
    include_str!("program.rs"),
    include_str!("read.rs"),
    include_str!("record.rs"),
    include_str!("resolve.rs"),
    include_str!("table.rs"),
    include_str!("tasks.rs"),
    include_str!("writes.rs"),
];

/// The name of call `nr` on this architecture, as the table names it (`"rename"`, `"symlinkat"`): the reducer's way to
/// ask what a [`Call`] was, with no table of its own.
pub fn call_name(nr: u32) -> Option<&'static str> {
    let arch = native()?;
    table::row_of(arch, nr).map(|r| r.name)
}
