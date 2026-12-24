//! The run of a job on a Mac: job-exec ([`jobexec`]: the command under `sandbox-exec`, its timeout on `CLOCK_MONOTONIC`,
//! its memory cap by `jord::darwin::memwatch`), its sandbox and a networked job's proxy (`proxy`). job-exec is plain and
//! builds on Linux too, so Linux tests run it. The machine probe, an attempt's process and the toolchains are the host
//! layer's, `jord::darwin`. `docs/develop/sleipnir.md`, "A Mac runner".

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub mod jobexec;
#[cfg(feature = "runner")]
pub mod proxy;
#[cfg(feature = "runner")]
pub mod sandbox;
#[cfg(feature = "runner")]
pub mod stage;
