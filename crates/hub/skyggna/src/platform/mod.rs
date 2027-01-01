//! What the debugger asks of the system: the desktop's keyring and what differs between Linux and macOS.

#[cfg(target_os = "linux")]
pub mod agyguard;
pub mod runkey;

/// macOS: its own names for the debug adapters' files, and Seatbelt for a fork.
pub(crate) const MACOS: bool = cfg!(target_os = "macos");

/// Whether this system seals a fork: Linux (Gleipnir's full tier) and macOS (Seatbelt, the session's port block).
pub const SEALS_HERE: bool = cfg!(any(target_os = "linux", target_os = "macos"));

/// Where the ports' lock files are: under the system's own `/tmp`.
#[cfg(test)]
pub(crate) const TMP: &str = if MACOS { "/private/tmp" } else { "/tmp" };

/// A TCP socket with close-on-exec: set at creation on Linux; elsewhere (macOS has no `SOCK_CLOEXEC`) by `fcntl` straight
/// after, which leaves a fork in between the two calls the one window. -1 when socket(2) fails.
///
/// # Safety
/// Plain socket(2) and fcntl(2) on a descriptor the caller then owns.
#[cfg(test)]
pub(crate) unsafe fn cloexec_socket() -> libc::c_int {
    unsafe {
        #[cfg(target_os = "linux")]
        let fd = libc::socket(libc::AF_INET, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0);
        #[cfg(not(target_os = "linux"))]
        let fd = {
            let fd = libc::socket(libc::AF_INET, libc::SOCK_STREAM, 0);
            if fd >= 0 {
                assert_eq!(libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC), 0);
            }
            fd
        };
        fd
    }
}

/// Whether PID runs (not gone, a zombie or stopped by a tracer).
#[cfg(test)]
pub(crate) async fn running_on(pid: u32) -> bool {
    let Ok(stat) = eitri::fs::read_to_string_async(format!("/proc/{pid}/stat")).await else {
        return false;
    };
    let state = stat
        .rsplit_once(") ")
        .and_then(|(_, r)| r.chars().next())
        .unwrap_or('?');
    !matches!(state, 'Z' | 'X' | 't' | 'T')
}
