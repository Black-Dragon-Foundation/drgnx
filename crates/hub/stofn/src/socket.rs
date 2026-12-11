//! A session socket bound for one owner (the session, proxy, CDP and trace sockets), built on the plain socket calls
//! of `eitri::socket` (the sockets standard, docs/develop/standards/sockets.md). The bind and the chmod block, so the
//! call takes saman's `&Blocking` token; an async caller awaits `bind_socket_async`, which runs it on saman's `FS`
//! class.

use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use saman::Blocking;

/// PATH bound as a session socket: a stale one removed first, then mode 0600 (its directory is 0700 already). The
/// listener does not block: a runtime takes it as it is (`tokio::net::UnixListener::from_std`).
pub fn bind_socket(b: &Blocking, path: &Path) -> io::Result<std::os::unix::net::UnixListener> {
    match eitri::fs::remove_file(b, path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    let listener = eitri::socket::listen_unix(b, path)?;
    eitri::fs::set_permissions(b, path, std::fs::Permissions::from_mode(0o600))?;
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
        saman::entry(|b2| {
            let d = tempfile::tempdir().unwrap();
            let path = d.path().join("s.sock");
            saman::entry(|b| drop(eitri::socket::listen_unix(b, &path).unwrap())).unwrap();
            assert!(
                eitri::fs::present(b2, &path),
                "the stale socket stays after its listener"
            );
            let exec = saman::Executor::new(1).unwrap();
            exec.block_on(async {
                let listener = bind_socket_async(&path).await.unwrap();
                let mode = eitri::fs::metadata_async(&path)
                    .await
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777;
                assert_eq!(mode, 0o600);
                let client = tokio::net::UnixStream::connect(&path).await.unwrap();
                listener.accept().await.unwrap();
                drop(client);
            });
        })
        .unwrap();
    }
}
