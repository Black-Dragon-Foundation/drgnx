//! The macOS side of the host layer (a Mac with Apple silicon, in a standard account of its own): the machine probe and
//! its contract ([`probe`]), an attempt's process ([`attempt`]: its own session, a pid file), a job's memory by
//! [`memwatch`], and the project's toolchains installed into the runner root by `mise` ([`tools`]). The parsers, the
//! contract and the attempt's process are plain and build on Linux too, so Linux tests run them; reading the machine
//! (`sysctl`, `sw_vers`, `brew`) is `target_os = "macos"` only. `docs/develop/sleipnir.md`, "A Mac runner".

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub mod attempt;
#[cfg(feature = "runner")]
pub mod brew;
pub mod memwatch;
#[cfg(target_os = "macos")]
pub mod pressure;
pub mod probe;
pub mod tools;
