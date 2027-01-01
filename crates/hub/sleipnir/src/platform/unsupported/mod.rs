//! A system that is neither Linux nor macOS (Android): every mode refuses in words ([`modes`]) and every fact is told as
//! "not there".

#[cfg(feature = "linux")]
mod modes;
#[cfg(feature = "linux")]
pub use modes::*;
#[cfg(feature = "sync")]
mod fs;
#[cfg(feature = "sync")]
pub use fs::*;

/// Nothing is promised under them here: a read says "not there".
#[cfg(feature = "sync")]
pub const PROC_ROOT: &str = "/proc";
#[cfg(feature = "sync")]
pub const SYS_ROOT: &str = "/sys";

use std::io;
use std::os::unix::net::UnixStream;

/// No bundle is checked here.
pub const CHECKS_BUNDLE: bool = false;

/// Whether this system mounts overlay file systems for a job (a user namespace and the kernel's overlay).
pub const HAS_OVERLAY: bool = false;

/// Whether the host announces a change of its network to a runner (`watch_net` starts a watch).
pub const WATCHES_NET: bool = false;

/// Whether a private copy of a tree is made by cloning each file (`clone_new`), so every file shares its blocks.
pub const CLONES_BY_COPY: bool = false;

/// No abstract sockets are promised here.
pub fn connect_abstract(_name: &[u8]) -> io::Result<UnixStream> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "abstract sockets are Linux's",
    ))
}

#[cfg(test)]
pub const NOT_UTF8_NAME: &[u8] = b"\xff\xfe.bin";

/// This process's own symbols as a library, which has no NVML entry points (the telemetry reader's test).
#[cfg(all(test, feature = "linux", not(target_env = "musl")))]
pub fn own_library() -> libloading::Library {
    libloading::os::unix::Library::this().into()
}
