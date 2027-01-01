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

/// Where the kernel tells about the processes and about the devices.
#[cfg(feature = "sync")]
pub const PROC_ROOT: &str = "/proc";
#[cfg(feature = "sync")]
pub const SYS_ROOT: &str = "/sys";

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

/// The arguments of the `podman` call that prints the mounts of podman's own mount namespace, where the runner's layer
/// mounts are.
#[cfg(feature = "runner")]
pub const PODMAN_MOUNTINFO: Option<&[&str]> = Some(&["unshare", "cat", "/proc/self/mountinfo"]);

/// The executable of each process that runs, for the processes that the caller may see.
#[cfg(feature = "runner")]
pub fn running_exes(b: &saman::Blocking) -> io::Result<Vec<std::path::PathBuf>> {
    Ok(eitri::fs::read_dir(b, "/proc")?
        .flatten()
        .filter_map(|e| eitri::fs::read_link(b, e.path().join("exe")).ok())
        .collect())
}

/// This machine's name.
#[cfg(feature = "runner")]
pub fn hostname(b: &saman::Blocking) -> Option<String> {
    let path = std::path::Path::new("/proc/sys/kernel/hostname");
    let name = eitri::read_string(b, path, eitri::SMALL_FILE).ok()?;
    Some(name.trim().to_string())
}

/// The seconds since this machine booted.
#[cfg(feature = "runner")]
pub fn uptime_secs(b: &saman::Blocking) -> Option<u64> {
    let path = std::path::Path::new("/proc/uptime");
    let text = eitri::read_string(b, path, eitri::SMALL_FILE).ok()?;
    text.split('.').next()?.trim().parse().ok()
}

/// The read calls that this thread has made, as the kernel counts them (the telemetry reader's test).
#[cfg(all(test, feature = "runner"))]
pub fn thread_read_calls(b: &saman::Blocking) -> Option<u64> {
    // by its numbers: `/proc/thread-self` is a link, which eitri does not follow
    let (me, thread) = (std::process::id(), rustix::thread::gettid());
    let at = format!("/proc/{me}/task/{}/io", thread.as_raw_nonzero());
    eitri::read_string(b, std::path::Path::new(&at), 4096)
        .ok()?
        .lines()
        .find_map(|l| l.strip_prefix("syscr: ")?.parse().ok())
}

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
