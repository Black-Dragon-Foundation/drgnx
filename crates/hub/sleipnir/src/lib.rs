//! `sleipnir`, the runner: a library shared by the hub and the runners, and the `sleipnir` binary.
//!
//! Features (`docs/develop/sleipnir.md`):
//! - `linux`: the machine probe, the reservation files and the executor (`linux`). Blocking, std, rustix and serde
//!   only, never tokio. The pure parts (the podman argv, the parsers, `result.json`) build on every target;
//!   the parts that talk to systemd and the cgroup files build on `target_os = "linux"` only. It needs `sync`: the disk
//!   guard's stop floor (`linux::disk`) reads the runner's register, so `linux` alone must build with it.
//! - `sync`: a job's inputs frozen at submit, the hardened git (the only way sleipnir runs git), and the checkout
//!   slots, whose git dirs live outside anything a job can write; the runner's mirrors, the origin's credential,
//!   resumable bundles and the blob store; caches by trust and the disk guard. Blocking, never tokio.
//! - `proto`: the hub–runner protocol: the frames and their wire. Pure.
//! - the job helper (`helper`, Linux): a job's keys in locked memory behind its key socket, and its disk watch, with
//!   `linux`; its network proxy (Gleipnir's, on tokio) with `runner`.
//! - `keyline`, always: the key socket's request and answers, shared with the hub's key socket for its own machine.
//! - `runner` (default): the binary's modes.
//! - `test-hooks`: test-only entry points, compiled away otherwise.

#[cfg(feature = "sync")]
pub mod artifact;
#[cfg(all(feature = "runner", target_os = "linux"))]
pub mod bench;
#[cfg(feature = "linux")]
pub mod darwin;
#[cfg(any(feature = "linux", feature = "sync"))]
pub mod gitro;
#[cfg(any(feature = "linux", feature = "sync"))]
#[cfg(all(feature = "linux", target_os = "linux"))]
pub mod helper;
#[cfg(feature = "linux")]
pub mod jobs;
pub mod keyline;
#[cfg(feature = "linux")]
pub mod linux;
#[cfg(feature = "runner")]
pub mod net;
#[cfg(feature = "linux")]
pub mod ownvar;
pub mod platform;
#[cfg(feature = "proto")]
pub mod proto;
#[cfg(any(feature = "linux", feature = "sync"))]
#[cfg(all(feature = "runner", any(target_os = "linux", target_os = "macos")))]
pub mod serve;
#[cfg(all(test, any(feature = "linux", feature = "sync")))]
mod shape;
#[cfg(feature = "sync")]
pub mod sync;
#[cfg(any(feature = "linux", feature = "sync"))]
pub mod tool;
#[cfg(all(feature = "linux", target_os = "linux"))]
pub mod view;
#[cfg(all(feature = "proto", feature = "sync"))]
pub mod viewtable;
#[cfg(all(feature = "runner", any(target_os = "linux", target_os = "macos")))]
pub mod watchdog;
