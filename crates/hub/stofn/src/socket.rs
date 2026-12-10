//! The sockets of the hub (the sockets standard, docs/develop/standards/sockets.md): a session socket bound for one
//! owner (the session, proxy, CDP and trace sockets), and the plain std connects and binds. Each blocks its thread (a
//! connect waits for the peer's accept queue, a bind and a chmod for the disk), so the call takes saman's `&Blocking`
//! token; an async caller awaits the call's `_async` form, which runs it on saman's `FS` class. The std methods
//! (`UnixListener::bind`, `UnixStream::connect`, `TcpStream::connect`) are banned in every crate but this one.

use std::io;
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::time::Duration;

use saman::Blocking;

/// PATH bound as a session socket: a stale one removed first, then mode 0600 (its directory is 0700 already). The
/// listener does not block: a runtime takes it as it is (`tokio::net::UnixListener::from_std`).
pub fn bind_socket(b: &Blocking, path: &Path) -> io::Result<std::os::unix::net::UnixListener> {
    match eitri::fs::remove_file(b, path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    let listener = std::os::unix::net::UnixListener::bind(path)?;
    eitri::fs::set_permissions(b, path, std::fs::Permissions::from_mode(0o600))?;
    listener.set_nonblocking(true)?;
    Ok(listener)
}

/// A listener on the unix socket PATH (the name must be free). Its accepts are the caller's.
pub fn listen_unix(_b: &Blocking, path: impl AsRef<Path>) -> io::Result<UnixListener> {
    UnixListener::bind(path)
}

/// [`listen_unix`] for an async caller.
pub async fn listen_unix_async(path: impl AsRef<Path>) -> io::Result<UnixListener> {
    let path = path.as_ref().to_path_buf();
    on_fs("stofn-listen-unix", move |b| listen_unix(b, path)).await
}

/// A stream to the unix socket PATH.
pub fn connect_unix(_b: &Blocking, path: impl AsRef<Path>) -> io::Result<UnixStream> {
    UnixStream::connect(path)
}

/// [`connect_unix`] for an async caller.
pub async fn connect_unix_async(path: impl AsRef<Path>) -> io::Result<UnixStream> {
    let path = path.as_ref().to_path_buf();
    on_fs("stofn-connect-unix", move |b| connect_unix(b, path)).await
}

/// A stream to ADDR over TCP: the first address that answers.
pub fn connect_tcp(_b: &Blocking, addr: impl ToSocketAddrs) -> io::Result<TcpStream> {
    TcpStream::connect(addr)
}

/// [`connect_tcp`] for an async caller.
pub async fn connect_tcp_async(addr: impl ToSocketAddrs + Send + 'static) -> io::Result<TcpStream> {
    on_fs("stofn-connect-tcp", move |b| connect_tcp(b, addr)).await
}

/// A stream to ADDR over TCP, given up after WITHIN.
pub fn connect_tcp_timeout(
    _b: &Blocking,
    addr: &SocketAddr,
    within: Duration,
) -> io::Result<TcpStream> {
    TcpStream::connect_timeout(addr, within)
}

/// [`connect_tcp_timeout`] for an async caller.
pub async fn connect_tcp_timeout_async(
    addr: SocketAddr,
    within: Duration,
) -> io::Result<TcpStream> {
    on_fs("stofn-connect-tcp-timeout", move |b| {
        connect_tcp_timeout(b, &addr, within)
    })
    .await
}

/// F on saman's `FS` class as the task TASK: a class that refuses (its queue is full) is an error.
async fn on_fs<T: Send + 'static>(
    task: &'static str,
    f: impl FnOnce(&Blocking) -> io::Result<T> + Send + 'static,
) -> io::Result<T> {
    saman::blocking::FS
        .run(task, f)
        .await
        .map_err(io::Error::other)?
}

/// [`bind_socket`] for an async caller: the bind runs on saman's `FS` class, and the listener joins the caller's
/// runtime.
pub async fn bind_socket_async(path: &Path) -> io::Result<tokio::net::UnixListener> {
    let path = path.to_path_buf();
    let bound = saman::blocking::FS
        .run("stofn-bind-socket", move |b| bind_socket(b, &path))
        .await
        .map_err(io::Error::other)??;
    tokio::net::UnixListener::from_std(bound)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// From a runtime: a stale socket at the path is replaced, the new one is the owner's only (0600), and a client
    /// reaches it. The remove, the bind and the chmod run on saman's `FS` class: a runtime's thread gets no token.
    #[test]
    fn an_async_bind_replaces_a_stale_socket_and_is_the_owners_only() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("s.sock");
        drop(std::os::unix::net::UnixListener::bind(&path).unwrap());
        assert!(path.exists(), "the stale socket stays after its listener");
        let exec = saman::Executor::new(1).unwrap();
        exec.block_on(async {
            let listener = bind_socket_async(&path).await.unwrap();
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
            let client = tokio::net::UnixStream::connect(&path).await.unwrap();
            listener.accept().await.unwrap();
            drop(client);
        });
    }
}
