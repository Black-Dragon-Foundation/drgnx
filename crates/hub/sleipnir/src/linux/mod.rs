//! The run of a job on Linux: job-exec ([`jobexec`]), a job's disk watch ([`disk`]) and its memory peaks ([`peaks`]);
//! and the whole runner contract of a host (`contract`). What asks the machine and decides nothing about a job (the probe, the slices and units, the podman argv, the mounts)
//! is the host layer's, `jord::linux`.
//!
//! What a job and its run leave, and no operating system decides (`result.json`, the row parsers, the phases, the
//! start-up sweep's removals, the cache hits, the test progress), is in [`crate::jobs`].

#[cfg(all(feature = "runner", target_os = "linux"))]
pub mod bench;
#[cfg(target_os = "linux")]
pub mod contract;
/// also a Mac's job-exec's (no job helper there)
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub mod disk;
#[cfg(target_os = "linux")]
pub mod helper;
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub mod jobexec;
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub mod peaks;
#[cfg(target_os = "linux")]
pub mod view;
