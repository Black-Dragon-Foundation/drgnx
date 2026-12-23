//! The macOS side of a runner (a Mac with Apple silicon, in a standard account of its own): the machine probe and its
//! contract ([`probe`]), an attempt's process ([`attempt`]: its own session, a pid file) and job-exec ([`jobexec`]:
//! the command under `sandbox-exec`, its timeout on `CLOCK_MONOTONIC`, its memory cap by [`memwatch`], a networked
//! job's proxy by `proxy`), and the
//! project's toolchains installed into the runner root by `mise` ([`tools`]). The parsers, the contract, the attempt's
//! process and job-exec are plain and build on Linux too, so Linux tests run them; reading the machine (`sysctl`,
//! `sw_vers`, `brew`) is `target_os = "macos"` only. `docs/develop/sleipnir.md`, "A Mac runner".

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub mod attempt;
#[cfg(feature = "runner")]
pub mod brew;
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub mod jobexec;
pub mod memwatch;
#[cfg(target_os = "macos")]
pub mod pressure;
pub mod probe;
#[cfg(feature = "runner")]
pub mod proxy;
#[cfg(feature = "runner")]
pub mod sandbox;
#[cfg(feature = "runner")]
pub mod stage;
pub mod tools;
