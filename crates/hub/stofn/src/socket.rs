//! A session socket bound for one owner (the hub's session, proxy, CDP and trace sockets). The remove, the bind and the
//! chmod block their thread, so the call takes saman's `&Blocking` token; an async caller awaits
//! [`bind_socket_async`], which runs them on saman's `FS` class.

use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use saman::Blocking;

/// PATH bound as a session socket: a stale one removed first, then mode 0600 (its directory is 0700 already). The
/// listener does not block: a runtime takes it as it is (`tokio::net::UnixListener::from_std`).
pub fn bind_socket(_b: &Blocking, path: &Path) -> io::Result<std::os::unix::net::UnixListener> {
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    let listener = std::os::unix::net::UnixListener::bind(path)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    listener.set_nonblocking(true)?;
    Ok(listener)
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
