//! What the machine decides for the `sleipnir` binary's modes, and the small facts of the operating system that neutral
//! code asks (`docs/develop/standards/platform.md`). A mode that one system runs and another refuses is one function
//! here, with one answer per system: [`linux`] (a systemd user manager and cgroup v2), [`darwin`] (Seatbelt, a session
//! of its own per attempt) or [`unsupported`] (every other system: each mode refuses in words, and a fact is told as
//! "not there"). The binary and the neutral modules never test the system themselves: this file only picks the module.

#[cfg(target_os = "macos")]
mod darwin;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
mod unsupported;

#[cfg(target_os = "macos")]
use darwin as native;
#[cfg(target_os = "linux")]
use linux as native;
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
use unsupported as native;

#[cfg(all(feature = "linux", not(feature = "runner")))]
mod no_runner;

pub use native::*;
#[cfg(all(feature = "linux", not(feature = "runner")))]
pub use no_runner::*;
