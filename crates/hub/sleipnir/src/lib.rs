//! `sleipnir`, the runner: a library shared by the hub and the runners, and the `sleipnir` binary.
//!
//! Features (`docs/develop/sleipnir.md`):
//! - `linux`: the executor (`linux`, `darwin`) and what a run leaves (`jobs`). Blocking, std, rustix and serde only, never
//!   tokio. The machine probe, the slices and units and the podman argv are the host layer's (`jord`). It needs `sync`:
//!   the disk guard's stop floor (`linux::disk`) reads the runner's register, so `linux` alone must build with it.
//! - `sync`: a job's inputs frozen at submit, the hardened git (the only way sleipnir runs git), and the checkout
//!   slots, whose git dirs live outside anything a job can write; the runner's mirrors, the origin's credential,
//!   resumable bundles and the blob store; caches by trust and the disk guard. Blocking, never tokio.
//! - the job helper (`helper`, Linux): a job's keys in locked memory behind its key socket, and its disk watch, with
//!   `linux`; its network proxy (Gleipnir's, on tokio) with `runner`.
//! - `keyline`, always: the key socket's request and answers, shared with the hub's key socket for its own machine.
//! - `runner` (default): the binary's modes.
//! - `test-hooks`: test-only entry points, compiled away otherwise.

#[cfg(feature = "sync")]
pub mod artifact;
#[cfg(all(feature = "runner", target_os = "linux"))]
pub use linux::bench;
#[cfg(feature = "linux")]
pub mod darwin;
#[cfg(any(feature = "linux", feature = "sync"))]
#[cfg(all(feature = "linux", target_os = "linux"))]
pub use linux::helper;
#[cfg(feature = "linux")]
pub mod jobs;
pub mod keyline;
#[cfg(feature = "linux")]
pub mod linux;
#[cfg(feature = "runner")]
pub mod net;
pub mod platform;
#[cfg(any(feature = "linux", feature = "sync"))]
#[cfg(all(feature = "runner", any(target_os = "linux", target_os = "macos")))]
pub mod serve;
#[cfg(all(test, any(feature = "linux", feature = "sync")))]
mod shape;
#[cfg(feature = "sync")]
pub mod sync;
#[cfg(all(feature = "linux", target_os = "linux"))]
pub use linux::view;
#[cfg(all(feature = "runner", any(target_os = "linux", target_os = "macos")))]
pub mod watchdog;
