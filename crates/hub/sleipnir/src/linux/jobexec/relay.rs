//! A debug job's adapter on its stdio, joined to `serve`'s socket in the attempt's folder ([`crate::serve::stream`]).
//! The adapter's stdin takes the socket's bytes and its stdout goes into the socket. A socket that ends while the
//! adapter runs (the hub ended the session, `serve` or the link is gone) ends the job: its reason says so.
//!
//! test-pattern: [D] the two threads over socket pairs and pipes.

use std::io::{self, Read, Write};
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// The job's reason when its socket ended while the adapter ran.
pub const REASON: &str = "infra: the debug session ended";

/// Connects to `serve`'s socket in the attempt's folder DIR.
pub fn connect(b: &saman::Blocking, dir: &Path) -> io::Result<UnixStream> {
    eitri::socket::connect_unix(b, dir.join(crate::serve::stream_unix::SOCKET))
}

/// The two threads of a relay; [`Relay::finish`] waits for the adapter's last bytes.
pub struct Relay {
    out: std::thread::JoinHandle<()>,
}

impl Relay {
    /// Joins SOCKET to the adapter's STDIN and STDOUT; a socket that ends first writes the kill reason in DIR.
    pub(super) fn start(
        dir: &Path,
        socket: UnixStream,
        stdin: impl Write + Send + 'static,
        stdout: impl Read + Send + 'static,
    ) -> io::Result<Relay> {
        // set before the socket is shut, so that the end `serve` then makes is not taken for the hub's
        let adapter_closed = Arc::new(AtomicBool::new(false));
        let (up, down) = (socket.try_clone()?, socket);
        let closed = adapter_closed.clone();
        let dir: PathBuf = dir.into();
        saman::spawn_thread("dap-in", move |b| {
            pump(down, stdin);
            if !closed.load(Ordering::SeqCst)
                && let Err(e) = super::kill_reason(b, &dir, REASON)
            {
                annall::eline!("sleipnir job-exec: the debug stream's end was not recorded: {e}");
            }
        })
        .map_err(|e| io::Error::other(e.to_string()))?;
        let out = saman::spawn_thread("dap-out", move |_b| {
            let mut up = up;
            pump(stdout, &mut up);
            adapter_closed.store(true, Ordering::SeqCst);
            // a socket that `serve` closed first has nothing to shut
            drop(up.shutdown(Shutdown::Write));
        })
        .map_err(|e| io::Error::other(e.to_string()))?;
        Ok(Relay { out })
    }

    /// The adapter's process ended: waits until its last bytes are in the socket.
    pub(super) fn finish(self, b: &saman::Blocking) {
        if saman::join(b, self.out).is_err() {
            annall::eline!("sleipnir job-exec: the debug stream's output thread panicked");
        }
    }
}

/// Copies FROM to TO until either side ends.
fn pump(mut from: impl Read, mut to: impl Write) {
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        match from.read(&mut buf) {
            Ok(0) | Err(_) => return,
            Ok(n) => {
                if to.write_all(&buf[..n]).and_then(|()| to.flush()).is_err() {
                    return;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// How long, in seconds, a test waits for a thread of the relay.
    const BOUND: u64 = 30;

    // [D] Bytes go both ways; the adapter's end of its output ends the socket's write half and records no reason.
    #[test]
    fn an_adapter_that_ends_records_no_reason() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let (serve, ours) = UnixStream::pair().unwrap();
            let (adapter_in, stdin) = UnixStream::pair().unwrap();
            let (stdout, adapter_out) = UnixStream::pair().unwrap();
            let relay = Relay::start(d.path(), ours, stdin, stdout).unwrap();
            let (mut serve, mut adapter_in, mut adapter_out) = (serve, adapter_in, adapter_out);
            serve.write_all(b"request").unwrap();
            let mut buf = [0u8; 16];
            let n = adapter_in.read(&mut buf).unwrap();
            assert_eq!(&buf[..n], b"request");
            adapter_out.write_all(b"answer").unwrap();
            let n = serve.read(&mut buf).unwrap();
            assert_eq!(&buf[..n], b"answer");
            drop(adapter_out);
            assert_eq!(serve.read(&mut buf).unwrap(), 0, "serve sees the end");
            relay.finish(b);
            drop(serve);
            assert_eq!(super::super::read_kill_reason(b, d.path()), None);
        })
        .unwrap();
    }

    // [D] A socket that ends while the adapter runs records the reason that ends the job, and the adapter sees the end
    // of its input.
    #[test]
    fn a_socket_that_ends_first_ends_the_job() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let (serve, ours) = UnixStream::pair().unwrap();
            let (mut adapter_in, stdin) = UnixStream::pair().unwrap();
            let (stdout, _adapter_out) = UnixStream::pair().unwrap();
            let _relay = Relay::start(d.path(), ours, stdin, stdout).unwrap();
            drop(serve);
            let mut buf = [0u8; 4];
            assert_eq!(adapter_in.read(&mut buf).unwrap(), 0);
            let why = skuld::wait_until("the reason is recorded", BOUND, || {
                super::super::read_kill_reason(b, d.path())
            });
            assert_eq!(why, REASON);
        })
        .unwrap();
    }
}
