//! A crate marked `platform`: only the platform modules may read the operating system.

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
pub use plain::picked as chosen;
mod nested;
mod paths;
mod plain;
