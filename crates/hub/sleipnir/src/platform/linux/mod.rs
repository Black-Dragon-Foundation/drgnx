//! Linux: a systemd user manager, cgroup v2, overlay file systems, abstract sockets. The binary's modes are in
//! [`modes`]; the facts that neutral code asks are below and in [`fs`].

#[cfg(feature = "linux")]
mod modes;
#[cfg(feature = "linux")]
pub use modes::*;
#[cfg(feature = "sync")]
mod fs;
#[cfg(feature = "sync")]
pub use fs::*;

use std::io;
use std::os::unix::net::UnixStream;

/// Whether a runner that runs from a bundle is held to the bundle's list of helpers (Linux's: a Mac bundle is
/// `sleipnir` alone).
pub const CHECKS_BUNDLE: bool = true;

/// Whether this system mounts overlay file systems for a job (a user namespace and the kernel's overlay).
pub const HAS_OVERLAY: bool = true;

/// Whether the host announces a change of its network to a runner (`watch_net` starts a watch).
pub const WATCHES_NET: bool = true;

/// Whether a private copy of a tree is made by cloning each file (`clone_new`), so every file shares its blocks.
pub const CLONES_BY_COPY: bool = false;

/// Connects to the abstract socket NAME (Linux's own kind of socket name, `@NAME`).
pub fn connect_abstract(name: &[u8]) -> io::Result<UnixStream> {
    use std::os::linux::net::SocketAddrExt;
    UnixStream::connect_addr(&std::os::unix::net::SocketAddr::from_abstract_name(name)?)
}

/// A file name that is not UTF-8, as the file system of this system takes it.
#[cfg(test)]
pub const NOT_UTF8_NAME: &[u8] = b"\xff\xfe.bin";

/// This process's own symbols as a library, which has no NVML entry points (the telemetry reader's test).
#[cfg(all(test, feature = "linux", not(target_env = "musl")))]
pub fn own_library() -> libloading::Library {
    libloading::os::unix::Library::this().into()
}
