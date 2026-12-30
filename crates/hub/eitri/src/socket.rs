//! The plain socket calls (the sockets standard, docs/develop/standards/sockets.md): a bind and the connects. Each
//! blocks its thread (a connect waits for the peer's accept queue), so the call takes saman's `&Blocking` token; an
//! async caller awaits the call's `_async` form, which runs it on saman's `FS` class. The std methods
//! (`UnixListener::bind`, `UnixStream::connect`, `TcpStream::connect`) are banned in every crate but this one. The
//! session socket (a stale one removed, mode 0600) is `stofn::socket::bind_socket`, built on these.

use std::io;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, TcpStream, ToSocketAddrs};
use std::os::fd::OwnedFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::time::Duration;

use saman::Blocking;

use crate::token::on_fs;

/// A listener on the unix socket PATH (the name must be free). Its accepts are the caller's.
pub fn listen_unix(_b: &Blocking, path: impl AsRef<Path>) -> io::Result<UnixListener> {
    UnixListener::bind(path)
}

/// [`listen_unix`] for an async caller.
pub async fn listen_unix_async(path: impl AsRef<Path>) -> io::Result<UnixListener> {
    let path = path.as_ref().to_path_buf();
    on_fs("eitri-listen-unix", move |b| listen_unix(b, path)).await
}

/// A stream to the unix socket PATH.
pub fn connect_unix(_b: &Blocking, path: impl AsRef<Path>) -> io::Result<UnixStream> {
    UnixStream::connect(path)
}

/// [`connect_unix`], given up after WITHIN: a listener whose accept queue is full holds a connect for as long as it does
/// not accept. The error of a wait that ran out is [`io::ErrorKind::TimedOut`].
pub fn connect_unix_timeout(
    _b: &Blocking,
    path: impl AsRef<Path>,
    within: Duration,
) -> io::Result<UnixStream> {
    use rustix::net::sockopt::{Timeout, set_socket_timeout};
    use rustix::net::{AddressFamily, SocketAddrUnix, SocketType};
    if within.is_zero() {
        return Err(io::ErrorKind::TimedOut.into());
    }
    #[cfg(any(target_os = "linux", target_os = "android"))]
    let s = rustix::net::socket_with(
        AddressFamily::UNIX,
        SocketType::STREAM,
        rustix::net::SocketFlags::CLOEXEC,
        None,
    )?;
    // macOS has no such socket flag
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    let s = {
        let s = rustix::net::socket(AddressFamily::UNIX, SocketType::STREAM, None)?;
        rustix::io::fcntl_setfd(&s, rustix::io::FdFlags::CLOEXEC)?;
        s
    };
    // the limit of a send is that of a connect too
    set_socket_timeout(&s, Timeout::Send, Some(within))?;
    match rustix::net::connect(&s, &SocketAddrUnix::new(path.as_ref())?) {
        Err(rustix::io::Errno::AGAIN) => Err(io::ErrorKind::TimedOut.into()),
        other => {
            other?;
            Ok(UnixStream::from(s))
        }
    }
}

/// [`connect_unix`] for an async caller.
pub async fn connect_unix_async(path: impl AsRef<Path>) -> io::Result<UnixStream> {
    let path = path.as_ref().to_path_buf();
    on_fs("eitri-connect-unix", move |b| connect_unix(b, path)).await
}

/// A stream to ADDR over TCP: the first address that answers.
pub fn connect_tcp(_b: &Blocking, addr: impl ToSocketAddrs) -> io::Result<TcpStream> {
    TcpStream::connect(addr)
}

/// [`connect_tcp`] for an async caller.
pub async fn connect_tcp_async(addr: impl ToSocketAddrs + Send + 'static) -> io::Result<TcpStream> {
    on_fs("eitri-connect-tcp", move |b| connect_tcp(b, addr)).await
}

/// A loopback TCP port that is down for as long as this value lives: bound and never listening, so a connect to it is
/// refused and no other socket of the machine can take the port. A port made by binding a listener and dropping it is
/// not down: another test's socket can be given it before the connect.
pub struct RefusedPort {
    _held: OwnedFd,
    port: u16,
}

impl RefusedPort {
    /// The port number.
    pub fn port(&self) -> u16 {
        self.port
    }
}

/// A [`RefusedPort`]: a free loopback port, held.
pub fn refused_port() -> io::Result<RefusedPort> {
    use rustix::net::{AddressFamily, SocketType};
    let held = rustix::net::socket(AddressFamily::INET, SocketType::STREAM, None)?;
    // a second call, not `SOCK_CLOEXEC`: macOS has no such socket flag
    rustix::io::fcntl_setfd(&held, rustix::io::FdFlags::CLOEXEC)?;
    rustix::net::bind(&held, &SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0))?;
    let at = SocketAddrV4::try_from(rustix::net::getsockname(&held)?)?;
    Ok(RefusedPort {
        _held: held,
        port: at.port(),
    })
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
    on_fs("eitri-connect-tcp-timeout", move |b| {
        connect_tcp_timeout(b, &addr, within)
    })
    .await
}
