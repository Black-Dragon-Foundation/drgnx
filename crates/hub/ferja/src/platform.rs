//! What the sidecar asks of the system: a socket by name with no file, and no core dump.

use std::io;

use tokio::net::UnixListener;

/// Binds the abstract Unix socket `@NAME` (Linux: in this network namespace, no file, no permissions).
pub fn listen_abstract(name: &str) -> io::Result<UnixListener> {
    #[cfg(target_os = "linux")]
    {
        use std::os::linux::net::SocketAddrExt;
        let addr = std::os::unix::net::SocketAddr::from_abstract_name(name.as_bytes())?;
        let l = std::os::unix::net::UnixListener::bind_addr(&addr)?;
        l.set_nonblocking(true)?;
        UnixListener::from_std(l)
    }
    #[cfg(not(target_os = "linux"))]
    {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            format!("abstract sockets (@{name}) are Linux's"),
        ))
    }
}

/// No core dump of this process: `RLIMIT_CORE` 1, which a piped `core_pattern` (systemd-coredump) honours where it
/// ignores 0, and `PR_SET_DUMPABLE` 0.
pub fn no_core_dump() -> io::Result<()> {
    let one = libc::rlimit {
        rlim_cur: 1,
        rlim_max: 1,
    };
    // SAFETY: plain setrlimit/prctl calls with constant arguments
    unsafe {
        if libc::setrlimit(libc::RLIMIT_CORE, &one) != 0 {
            return Err(io::Error::last_os_error());
        }
        #[cfg(target_os = "linux")]
        if libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0) != 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}
