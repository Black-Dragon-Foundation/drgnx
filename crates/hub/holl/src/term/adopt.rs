//! Adopting the workers a hub before this one left running (docs/develop/terminal.md, "Lifetime"): each record in
//! `<state>/term/` names a worker by its scope, or its pid and start time; a live one is connected to again, and its
//! hello says whether this hub speaks its protocol. A dead one's record and socket go.

use glugg::proto::{Out, PROTO};
use glugg::registry::Record;
use std::io;
use std::process::ExitStatus;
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
/// that started at its start time (a reused pid is not, and neither is a worker that ended and is only not waited for).
pub fn alive(b: &saman::Blocking, rec: &Record) -> bool {
    if let Some(unit) = scope_of(rec)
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
    draugr::running_start_time(b, rec.pid) == Some(rec.start_time)
}

/// The scope that says whether the worker REC names runs, if one does. Before a hub finished its start, the scope can be
/// not registered yet, so only the process says it.
pub(super) fn scope_of(rec: &Record) -> Option<&str> {
    rec.shell_pid.and(rec.unit.as_deref())
}

/// The end of the worker REC names, which another hub started, so its status is not known. When its process cannot be
/// watched, there is no end to tell.
pub async fn ended(rec: &Record) -> Option<ExitStatus> {
    if let Err(e) = draugr::exit::ended(rec.pid, Some(rec.start_time)).await {
        tracing::warn!(id = %rec.id, error = %e, "a terminal's worker cannot be watched");
        std::future::pending::<()>().await;
    }
    None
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
    let s = UnixStream::connect(socket).await?;
    crate::clock::timeout(within, hello(s))
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "no hello from the worker"))?
}

/// Why the start of a worker gave no connection.
#[derive(Debug)]
pub enum Failed {
    /// The worker's process ended first, with this status (none: it could not be read).
    Ended(Option<ExitStatus>),
    /// The wait ran out: the worker neither said its hello nor ended, and what it does is not known.
    TooLong(crate::clock::Elapsed),
    Io(io::Error),
}

/// A connection to the worker that starts on SOCKET, and its hello; or the end of its process, which ENDED tells; or
/// WITHIN of real time.  The worker is a process outside the hub, and `term/open` waits for it inside its serving step,
/// under which the test clock stands still: the one bound cannot wait on the hub's clock.
pub async fn connect_started(
    socket: &std::path::Path,
    ended: impl Future<Output = Option<ExitStatus>>,
    within: Duration,
) -> Result<(BufReader<OwnedReadHalf>, OwnedWriteHalf, Hello), Failed> {
    let first = async {
        tokio::select! {
            biased;
            c = connected(socket) => c.map_err(Failed::Io),
            status = ended => Err(Failed::Ended(status)),
        }
    };
    // timer: deadline — a worker that hangs sends no event; its hello or its end comes sooner
    crate::clock::real_timeout(within, first)
        .await
        .map_err(Failed::TooLong)?
}

/// A connection to the worker that will serve on SOCKET: tried when its folder says a file of that name came or
/// changed (the OS's word, opened before the first try so a bind in between is never missed).  It waits for as long as
/// the worker takes: [`connect_started`] has the bound.
async fn connected(
    socket: &std::path::Path,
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
    let s = loop {
        let path = socket.to_owned();
        let tried = crate::clock::blocking(move |b| eitri::socket::connect_unix(b, &path))
            .await
            .map_err(io::Error::other)?;
        match tried {
            Ok(s) => break s,
            // no socket yet, or one that is bound and does not listen yet
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
                ) =>
            {
                if !watch.changed().await {
                    return Err(io::Error::other("the watch on the terminals' folder ended"));
                }
            }
            Err(e) => return Err(e),
        }
    };
    s.set_nonblocking(true)?;
    match hello(UnixStream::from_std(s)?).await {
        // a worker that dies here closes the connection with no hello: the end of its process says why
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::UnexpectedEof | io::ErrorKind::ConnectionReset
            ) =>
        {
            std::future::pending().await
        }
        said => said,
    }
}

/// The hello the worker on S says first.
async fn hello(s: UnixStream) -> io::Result<(BufReader<OwnedReadHalf>, OwnedWriteHalf, Hello)> {
    let (r, w) = s.into_split();
    let mut r = BufReader::new(r);
    let mut line = String::new();
    if r.read_line(&mut line).await? == 0 {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "the worker closed the connection before its hello",
        ));
    }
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
