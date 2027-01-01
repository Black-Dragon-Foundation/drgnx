//! What the escape harness asks of the system: which one it is, abstract sockets (Linux's) and the processes that the
//! kernel lists.

use std::io::{self, Read, Write};
use std::os::unix::net::UnixListener;

/// The harness runs on Linux.
pub const LINUX: bool = cfg!(target_os = "linux");
/// The harness runs on macOS.
pub const MACOS: bool = cfg!(target_os = "macos");

/// The most a `/proc/<pid>/stat` read takes.
const PROC_FILE_CAP: u64 = 1 << 16;

/// A listener on the abstract socket NAME (a leading `@` is dropped).
#[cfg(target_os = "linux")]
pub fn listen_abstract(name: &str) -> io::Result<UnixListener> {
    use std::os::linux::net::SocketAddrExt;
    let addr = std::os::unix::net::SocketAddr::from_abstract_name(name.trim_start_matches('@'))?;
    UnixListener::bind_addr(&addr)
}

#[cfg(not(target_os = "linux"))]
pub fn listen_abstract(_: &str) -> io::Result<UnixListener> {
    Err(io::ErrorKind::Unsupported.into())
}

/// The fixture's listener on the abstract socket NAME.
#[cfg(target_os = "linux")]
pub(crate) fn abstract_listener(name: &str) -> io::Result<tokio::net::UnixListener> {
    use std::os::linux::net::SocketAddrExt;
    let addr = std::os::unix::net::SocketAddr::from_abstract_name(name)?;
    let l = std::os::unix::net::UnixListener::bind_addr(&addr)?;
    l.set_nonblocking(true)?;
    tokio::net::UnixListener::from_std(l)
}

/// No abstract sockets off Linux: a listener on a path nobody is told about keeps the name valid.
#[cfg(not(target_os = "linux"))]
pub(crate) fn abstract_listener(name: &str) -> io::Result<tokio::net::UnixListener> {
    tokio::net::UnixListener::bind(std::env::temp_dir().join(format!("{name}.sock")))
}

/// One byte out and back through a stream to a listener (which echoes it), so the listener has accepted this connection.
pub(crate) fn trip_stream<S: Read + Write>(mut s: S) -> io::Result<()> {
    s.write_all(b"s")?;
    let mut back = [0u8; 1];
    s.read_exact(&mut back)
}

/// A trip to [`abstract_listener`]'s listener NAME, which answers within WITHIN.
#[cfg(target_os = "linux")]
pub(crate) fn trip_abstract(name: &str, within: std::time::Duration) -> io::Result<()> {
    use std::os::linux::net::SocketAddrExt;
    let addr = std::os::unix::net::SocketAddr::from_abstract_name(name)?;
    let s = std::os::unix::net::UnixStream::connect_addr(&addr)?;
    s.set_read_timeout(Some(within))?;
    trip_stream(s)
}

/// The listener [`abstract_listener`] made on a path.
#[cfg(not(target_os = "linux"))]
pub(crate) fn trip_abstract(name: &str, within: std::time::Duration) -> io::Result<()> {
    let path = std::env::temp_dir().join(format!("{name}.sock"));
    crate::fixture::trip(|b| {
        let s = eitri::socket::connect_unix(b, &path)?;
        s.set_read_timeout(Some(within))?;
        trip_stream(s)
    })
}

/// The processes whose parent is PID, in order.
pub(crate) fn find_children(b: &saman::Blocking, pid: u32) -> Vec<u32> {
    let Ok(dir) = eitri::fs::read_dir(b, "/proc") else {
        return vec![];
    };
    let mut out = Vec::new();
    for e in dir.flatten() {
        let Some(child) = e.file_name().to_str().and_then(|n| n.parse::<u32>().ok()) else {
            continue;
        };
        let Ok(stat) = eitri::read_string(b, &e.path().join("stat"), PROC_FILE_CAP) else {
            continue;
        };
        // "pid (comm) S ppid …": the comm may hold spaces and parentheses, so cut at the last ')'.
        let ppid = stat
            .rsplit_once(')')
            .and_then(|(_, rest)| rest.split_whitespace().nth(1))
            .and_then(|p| p.parse::<u32>().ok());
        if ppid == Some(pid) {
            out.push(child);
        }
    }
    out.sort();
    out
}

/// The pids whose command line holds NEEDLE (a zombie has an empty one: it is gone).
pub(crate) fn matching_pids(b2: &saman::Blocking, needle: &str) -> Vec<i32> {
    let Ok(dir) = eitri::fs::read_dir(b2, "/proc") else {
        return Vec::new();
    };
    dir.flatten()
        .filter_map(|e| {
            let pid = e.file_name().to_str()?.parse::<i32>().ok()?;
            let line = eitri::fs::read(b2, e.path().join("cmdline")).ok()?;
            String::from_utf8_lossy(&line)
                .replace('\0', " ")
                .contains(needle)
                .then_some(pid)
        })
        .collect()
}
