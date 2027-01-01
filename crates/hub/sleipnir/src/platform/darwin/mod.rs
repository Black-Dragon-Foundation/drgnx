//! A Mac: Seatbelt, APFS, a session of its own per attempt. The binary's modes are in [`modes`]; the facts that neutral
//! code asks are below and in [`fs`]. What a Mac does not have answers "not there" (a `false`, or the typed error of the
//! call), never a guess.

#[cfg(feature = "linux")]
mod modes;
#[cfg(feature = "linux")]
pub use modes::*;
#[cfg(feature = "sync")]
mod fs;
#[cfg(feature = "sync")]
pub use fs::*;

/// A Mac has no such trees: a read under them says "not there".
#[cfg(feature = "sync")]
pub const PROC_ROOT: &str = "/proc";
#[cfg(feature = "sync")]
pub const SYS_ROOT: &str = "/sys";

use std::io;
use std::os::unix::net::UnixStream;

/// A Mac bundle is `sleipnir` alone: its list of helpers is not checked.
pub const CHECKS_BUNDLE: bool = false;

/// Whether this system mounts overlay file systems for a job (a user namespace and the kernel's overlay).
pub const HAS_OVERLAY: bool = false;

/// Whether the host announces a change of its network to a runner (`watch_net` starts a watch).
pub const WATCHES_NET: bool = false;

/// Whether a private copy of a tree is made by cloning each file (`clone_new`), so every file shares its blocks.
pub const CLONES_BY_COPY: bool = true;

/// A Mac's podman runs in a virtual machine: it has no mount namespace that the runner can ask.
#[cfg(feature = "runner")]
pub const PODMAN_MOUNTINFO: Option<&[&str]> = None;

/// Not answered on a Mac.
#[cfg(feature = "runner")]
pub fn running_exes(_b: &saman::Blocking) -> io::Result<Vec<std::path::PathBuf>> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "the programs of the running processes are not read on a Mac",
    ))
}

/// Not answered on a Mac.
#[cfg(feature = "runner")]
pub fn hostname(_b: &saman::Blocking) -> Option<String> {
    None
}

/// Not answered on a Mac.
#[cfg(feature = "runner")]
pub fn uptime_secs(_b: &saman::Blocking) -> Option<u64> {
    None
}

/// A Mac has no abstract sockets.
pub fn connect_abstract(_name: &[u8]) -> io::Result<UnixStream> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "abstract sockets are Linux's",
    ))
}

/// A file name that is not UTF-8 is refused by APFS (EILSEQ), so a Mac's is a multi-byte one in its place.
#[cfg(test)]
pub const NOT_UTF8_NAME: &[u8] = b"\xc3\xbf\xc3\xbe.bin";

/// This process's own symbols as a library, which has no NVML entry points (the telemetry reader's test).
#[cfg(all(test, feature = "linux", not(target_env = "musl")))]
pub fn own_library() -> libloading::Library {
    libloading::os::unix::Library::this().into()
}
