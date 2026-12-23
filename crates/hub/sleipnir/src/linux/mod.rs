//! The Linux side of a runner: what a scheduler reads about the machine ([`probe`]), a process's start time
//! ([`procstart`]), and the executor: the slice tree ([`slices`]), a job's unit ([`unit`]), job-exec
//! ([`jobexec`]) and its `result.json` ([`result`]), a job's disk watch ([`disk`]), live resizing ([`resize`]), the row parsers ([`parse`]), the one
//! podman argv ([`podman`]), a stage's writable layer over its tree ([`overlay`]), whether podman can run a networked job ([`netcheck`]), a confined SELinux login that can't
//! run containers ([`confined`]), the start-up sweep's removals ([`sweep`]) and the progress guard ([`progress`]).
//!
//! systemd and the cgroup files are a desktop-distro fact, so those modules are `target_os = "linux"` only. Android
//! (`target_os = "android"`) has no user manager to run jobs under: it gets none of them, and a runner there refuses
//! every job (the binary says so) instead of running one unconfined. The argv, the parsers and the result
//! are pure and build everywhere: a hub on macOS runs its container jobs with the same argv.

pub mod cachestats;
pub mod confined;
pub mod netcheck;
/// a stage's own writable layer over its read-only tree, and where its report is (pure but the folders it makes)
pub mod overlay;
pub mod ownmount;
pub mod parse;
pub mod phases;
pub mod podman;
/// the one reader of the kernel's pressure files: their names, their format, and nothing that decides
pub mod psi;
pub mod result;
pub mod sweep;
pub mod testrun;

/// also a Mac's job-exec's (no job helper there)
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub mod disk;
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub mod io;
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub mod jobexec;
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub mod jobserver;
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub mod jobwait;
/// logind's sessions as events (the source of presence; `serve`'s, so it is built with the `runner` feature)
#[cfg(all(target_os = "linux", feature = "runner"))]
pub mod logind;
/// the host's interfaces as facts (`getifaddrs`, the kernel's `/sys/class/net`)
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub mod netfacts;
/// the kernel's announcements of a change of the host's network (a netlink route socket)
#[cfg(target_os = "linux")]
pub mod netwatch;
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub mod peaks;
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub mod probe;
/// also a Mac runner's (its start times from `proc_pidinfo`)
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub mod procstart;
/// the progress guard reads cgroups through the probe where there is one; elsewhere (Android) no slice can be read
pub mod progress;
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub mod resize;
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) mod run;
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub mod slices;
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub mod unit;
