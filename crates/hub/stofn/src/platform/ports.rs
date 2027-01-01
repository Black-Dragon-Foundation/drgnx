//! The debug ports' facts of one system: where their locks are, and who listens on a port.

#[cfg(target_os = "macos")]
use crate::ports::{LSOF_WITHIN, output_within};

/// Where blocks are locked, for every hub on the machine.
#[cfg(target_os = "macos")]
pub const LOCK_DIR: &str = "/private/tmp/drgnx-debug-ports";
/// Where blocks are locked, for every hub on the machine.
#[cfg(not(target_os = "macos"))]
pub const LOCK_DIR: &str = "/tmp/drgnx-debug-ports";

/// Whether a socket with SO_REUSEPORT can bind 127.0.0.1:PORT now, i.e. nothing holds it, or every listener on it set
/// SO_REUSEPORT as well. Any other refusal (it is held without the option) is `false`; an error is an unexpected one.
pub(crate) fn joinable(port: u16) -> villa::Result<bool> {
    // SAFETY: socket(2), setsockopt(2), bind(2), fcntl(2) and close(2) on a descriptor made and closed here; the sockaddr
    // is zeroed, then set.
    unsafe {
        // close-on-exec at creation where the system has it (a bound socket another thread's fork/exec would inherit
        // could outlive this check)
        #[cfg(target_os = "linux")]
        let fd = libc::socket(libc::AF_INET, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0);
        #[cfg(not(target_os = "linux"))]
        let fd = libc::socket(libc::AF_INET, libc::SOCK_STREAM, 0);
        if fd < 0 {
            return Err(villa::Error::invalid(format!(
                "port check: socket: {}",
                std::io::Error::last_os_error()
            )));
        }
        libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
        let on: libc::c_int = 1;
        let mut a: libc::sockaddr_in = std::mem::zeroed();
        a.sin_family = libc::AF_INET as libc::sa_family_t;
        a.sin_port = port.to_be();
        a.sin_addr.s_addr = u32::from_be_bytes([127, 0, 0, 1]).to_be();
        let bound = libc::setsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_REUSEPORT,
            std::ptr::from_ref(&on).cast(),
            std::mem::size_of::<libc::c_int>() as libc::socklen_t,
        ) == 0
            && libc::bind(
                fd,
                std::ptr::from_ref(&a).cast(),
                std::mem::size_of::<libc::sockaddr_in>() as libc::socklen_t,
            ) == 0;
        let err = std::io::Error::last_os_error();
        libc::close(fd);
        if bound {
            Ok(true)
        } else if err.raw_os_error() == Some(libc::EADDRINUSE) {
            Ok(false)
        } else {
            Err(villa::Error::invalid(format!(
                "port check: bind 127.0.0.1:{port}: {err}"
            )))
        }
    }
}

/// The process of each listener on PORT; `None` where it cannot be seen.
#[cfg(target_os = "macos")]
pub(crate) fn listener_pids(b: &saman::Blocking, port: u16) -> villa::Result<Vec<Option<i32>>> {
    let mut cmd = crate::proc::Command::new("/usr/sbin/lsof");
    // -b -w: no kernel call that can block (a stat of a hung mount); the deadline covers the rest
    cmd.args([
        "-b",
        "-w",
        "-nP",
        "-a",
        &format!("-iTCP:{port}"),
        "-sTCP:LISTEN",
        "-Fp",
    ]);
    let out = output_within(b, cmd, LSOF_WITHIN)?;
    // exit 1 with no output: nothing listens
    Ok(String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| l.strip_prefix('p'))
        .map(|p| p.parse().ok())
        .collect())
}

/// The process of each listener on PORT; `None` where it cannot be seen.
#[cfg(not(target_os = "macos"))]
pub(crate) fn listener_pids(b: &saman::Blocking, port: u16) -> villa::Result<Vec<Option<i32>>> {
    let mut inodes = vec![];
    for f in ["/proc/net/tcp", "/proc/net/tcp6"] {
        let Ok(t) = eitri::fs::read_to_string(b, f) else {
            continue;
        };
        for line in t.lines().skip(1) {
            let c: Vec<&str> = line.split_whitespace().collect();
            // columns: sl local remote st … inode (the tenth); st 0A is LISTEN
            let local = c
                .get(1)
                .and_then(|a| a.rsplit(':').next())
                .and_then(|p| u16::from_str_radix(p, 16).ok());
            if c.get(3) == Some(&"0A")
                && local == Some(port)
                && let Some(i) = c.get(9)
            {
                inodes.push(format!("socket:[{i}]"));
            }
        }
    }
    if inodes.is_empty() {
        return Ok(vec![]);
    }
    let mut found: Vec<Option<i32>> = vec![None; inodes.len()];
    let procs =
        eitri::fs::read_dir(b, "/proc").map_err(|e| villa::Error::io(format!("/proc: {e}")))?;
    for p in procs.flatten() {
        let Some(pid) = p.file_name().to_str().and_then(|n| n.parse::<i32>().ok()) else {
            continue;
        };
        let Ok(fds) = eitri::fs::read_dir(b, p.path().join("fd")) else {
            continue;
        };
        for fd in fds.flatten() {
            if let Ok(l) = eitri::fs::read_link(b, fd.path())
                && let Some(i) = inodes.iter().position(|s| l.as_os_str() == s.as_str())
            {
                found[i] = Some(pid);
            }
        }
    }
    Ok(found)
}
