//! Adopting the workers a hub before this one left running (docs/develop/terminal.md, "Lifetime"): each record in
//! `<state>/term/` names a worker by its scope, or its pid and start time; a live one is connected to again, and its
//! hello says whether this hub speaks its protocol. A dead one's record and socket go.

use glugg::proto::{Out, PROTO};
use glugg::registry::Record;
use std::io;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::net::UnixStream;
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};

/// What a worker said when connected.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hello {
    pub proto: (u32, u32),
    pub pid: u32,
    pub shell_pid: u32,
}

impl Hello {
    /// A worker of another major protocol is "from before the update": its program keeps running, nothing is sent to
    /// it but `close`.
    pub fn old(&self) -> bool {
        self.proto.0 != PROTO.0
    }
}

/// Whether the worker REC names still runs: its scope is active (with a user systemd), else its pid is the process
/// that started at its start time (a reused pid is not).
pub fn alive(b: &saman::Blocking, rec: &Record) -> bool {
    if let Some(unit) = &rec.unit
        && crate::exec::unit::systemd_user(b)
        && let Ok(s) = crate::proc::Command::new("systemctl")
            .args(["--user", "is-active", "--quiet", &scope_unit(unit)])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status(b)
        && !s.success()
    {
        return false;
    }
    crate::exec::unit::same_process(b, rec.pid, rec.start_time)
}

/// The scope's full unit name (`systemctl` reads a bare name as a `.service`).
fn scope_unit(unit: &str) -> String {
    if unit.ends_with(".scope") {
        unit.to_owned()
    } else {
        format!("{unit}.scope")
    }
}

/// A connection to the worker on SOCKET and its hello (read within WITHIN).
pub async fn connect(
    socket: &std::path::Path,
    within: Duration,
) -> io::Result<(BufReader<OwnedReadHalf>, OwnedWriteHalf, Hello)> {
    hello(UnixStream::connect(socket).await?, within).await
}

/// A connection to the worker just started on SOCKET: tried when its folder says a file of that name came (the OS's
/// word, opened before the first try so a bind in between is never missed), for at most BIND_WITHIN of real time, and its
/// hello (read within WITHIN).  The worker is a process outside the hub, and `term/open` waits for it inside its serving
/// step, under which the test clock stands still: the one bound cannot wait on the hub's clock.
pub async fn connect_started(
    socket: &std::path::Path,
    bind_within: Duration,
    within: Duration,
) -> io::Result<(BufReader<OwnedReadHalf>, OwnedWriteHalf, Hello)> {
    let (Some(dir), Some(name)) = (socket.parent(), socket.file_name().map(|n| n.to_owned()))
    else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "the worker's socket has no folder or name",
        ));
    };
    let mut watch =
        crate::dirwatch::DirWatch::of(&[dir.to_path_buf()], move |n| n == name.as_os_str())
            .map_err(|e| io::Error::other(e.to_string()))?;
    let begun = crate::clock::real_now();
    let s = loop {
        let path = socket.to_owned();
        let tried = crate::clock::blocking(move |b| eitri::socket::connect_unix(b, &path))
            .await
            .map_err(io::Error::other)?;
        match tried {
            Ok(s) => break s,
            Err(e) => {
                let left = bind_within.saturating_sub(begun.elapsed());
                // timer: deadline — the one real bound on the worker's bind; the folder's word ends the wait sooner
                let word = crate::clock::real_timeout(left, watch.changed()).await;
                if !matches!(word, Ok(true)) {
                    return Err(e);
                }
            }
        }
    };
    s.set_nonblocking(true)?;
    hello(UnixStream::from_std(s)?, within).await
}

/// The hello the worker on S says first, read within WITHIN.
async fn hello(
    s: UnixStream,
    within: Duration,
) -> io::Result<(BufReader<OwnedReadHalf>, OwnedWriteHalf, Hello)> {
    let (r, w) = s.into_split();
    let mut r = BufReader::new(r);
    let mut line = String::new();
    crate::clock::timeout(within, r.read_line(&mut line))
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "no hello from the worker"))??;
    match serde_json::from_str::<Out>(&line) {
        Ok(Out::Hello {
            proto,
            pid,
            shell_pid,
        }) => Ok((
            r,
            w,
            Hello {
                proto,
                pid,
                shell_pid,
            },
        )),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "the worker's first line is not a hello",
        )),
    }
}
