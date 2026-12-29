//! The unix-socket end of a debug job's stream: `serve` listens on a socket in the attempt's folder (mode 0600, no port
//! on any network) and the job-exec, which joins the adapter's stdio to it, connects. The socket's file goes once the
//! job-exec has connected.
//!
//! test-pattern: [D] a real socket in a temp folder, the adapter's side a thread of the test.

use std::io::{self, Read, Write};
use std::net::Shutdown;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use super::stream::{Link, Listener};

/// The socket's file name in the attempt's folder.
pub const SOCKET: &str = "dap.sock";

/// Listens for the adapter in DIR.
pub fn listen(b: &saman::Blocking, dir: &Path) -> villa::Result<Arc<dyn Listener>> {
    let path = dir.join(SOCKET);
    let at = |e: io::Error| villa::Error::io(format!("{}: {e}", path.display()));
    // a socket left by an attempt that died before its job-exec came
    match eitri::fs::remove_file(b, &path) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(at(e)),
    }
    let listener = eitri::socket::listen_unix(b, &path).map_err(at)?;
    eitri::fs::set_permissions(b, &path, std::fs::Permissions::from_mode(0o600)).map_err(at)?;
    Ok(Arc::new(UnixListen {
        listener,
        path,
        cancelled: AtomicBool::new(false),
    }))
}

struct UnixListen {
    listener: UnixListener,
    path: PathBuf,
    cancelled: AtomicBool,
}

impl Listener for UnixListen {
    fn accept(&self, b: &saman::Blocking) -> io::Result<Arc<dyn Link>> {
        let got = self.listener.accept();
        // the file has done its work, or the wait was cancelled: either way it goes
        let gone = eitri::fs::remove_file(b, &self.path);
        if self.cancelled.load(Ordering::SeqCst) {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "the wait for the adapter was cancelled",
            ));
        }
        let (stream, _) = got?;
        if let Err(e) = gone
            && e.kind() != io::ErrorKind::NotFound
        {
            return Err(e);
        }
        Ok(Arc::new(UnixLink(stream)))
    }

    fn cancel(&self, b: &saman::Blocking) {
        self.cancelled.store(true, Ordering::SeqCst);
        // a connect wakes the accept that waits; its result says nothing more (the socket may be gone already)
        drop(eitri::socket::connect_unix(b, &self.path));
    }
}

struct UnixLink(UnixStream);

impl Link for UnixLink {
    fn read(&self, buf: &mut [u8]) -> io::Result<usize> {
        (&self.0).read(buf)
    }
    fn write_all(&self, bytes: &[u8]) -> io::Result<()> {
        (&self.0).write_all(bytes)
    }
    fn shutdown(&self) {
        // an end that is closed already has nothing to shut
        drop(self.0.shutdown(Shutdown::Both));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // [D] The job-exec's side connects to the socket in the attempt's folder: bytes go both ways, the socket's file is
    // gone after the accept, and a shutdown ends the connection.
    #[test]
    fn a_socket_in_the_attempts_folder_joins_the_adapter() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let listener = listen(b, d.path()).unwrap();
            let path = d.path().join(SOCKET);
            assert!(
                eitri::fs::metadata(b, &path).is_ok(),
                "the socket is there for the job-exec"
            );
            let mode = eitri::fs::metadata(b, &path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "only the user's own programs connect");
            let waiting = listener.clone();
            let accepted =
                saman::spawn_thread("test-accept", move |b| waiting.accept(b).ok()).unwrap();
            let mut adapter = eitri::socket::connect_unix(b, &path).unwrap();
            let link = saman::join(b, accepted)
                .unwrap()
                .expect("the adapter connected");
            assert!(
                eitri::fs::metadata(b, &path).is_err(),
                "the socket's file went with the accept"
            );
            adapter.write_all(b"up").unwrap();
            let mut buf = [0u8; 8];
            let n = link.read(&mut buf).unwrap();
            assert_eq!(&buf[..n], b"up");
            link.write_all(b"down").unwrap();
            let n = adapter.read(&mut buf).unwrap();
            assert_eq!(&buf[..n], b"down");
            link.shutdown();
            assert_eq!(
                adapter.read(&mut buf).unwrap(),
                0,
                "the adapter sees the end"
            );
        })
        .unwrap();
    }

    // [D] A wait for a job-exec that never comes ends with a cancel, and the accept says so.
    #[test]
    fn a_cancel_ends_the_wait_for_an_adapter() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let listener = listen(b, d.path()).unwrap();
            let waiting = listener.clone();
            let accepted =
                saman::spawn_thread("test-accept", move |b| waiting.accept(b).is_err()).unwrap();
            listener.cancel(b);
            assert!(
                saman::join(b, accepted).unwrap(),
                "the accept ends with an error"
            );
        })
        .unwrap();
    }
}
