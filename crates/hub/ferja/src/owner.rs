//! The owner's end of the channel: the sidecar's stdout in, its stdin out, and each stream the sidecar opens handed to
//! the job's proxy as a [`Relayed`] stream (the proxy's `Listener::Streams`).
//!
//! [`wait_ready`] reads the sidecar's `READY` and checks the address it names; [`run`] then carries the channel on the
//! shell with `Side::Owner` until it ends, sending a `BEAT` every `beat`. Nothing the reader does waits: a new stream
//! goes to the proxy by `try_send` (a full or closed channel resets it), and so does each foreign-source event (a full
//! channel counts it). [`Sidecar`] starts the sidecar's container through podman (`draugr`, which drains its stderr
//! as it comes) and stops it.
//!
//! A keyed job's channel ([`run_keyed`]) also carries key streams (an `OPEN` with the key mark: a connection to the
//! sidecar's `@drgnx-key`). Each is answered by the [`KeySource`]: one request line of at most [`KEY_REQUEST`] bytes,
//! then the answer, then the stream's end; a longer line, or one that isn't UTF-8, resets the stream unread. The
//! answer is read straight from the source's buffer (locked memory in the job helper), never through a pipe of its
//! own. A key stream on an unkeyed channel is a violation that ends it.

use std::ffi::OsString;
use std::future::Future;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::path::Path;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::task::{Context, Poll, ready};
use std::time::Duration;

use gleipnir::net::proxy::Relayed;
use tokio::io::{
    AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, BufReader, DuplexStream, ReadBuf,
};
use tokio::process::{ChildStdin, ChildStdout};
use tokio::sync::{mpsc, oneshot, watch};

use crate::frame::{Decoder, Frame, HEADER, Kind, MAX_DATA, MAX_STREAMS, Ready};
use crate::mux::{Out, Side};
use crate::shell::{self, Abort, Config, Consumer, Log, Shell};

/// The room [`run`]'s `streams` channel needs: every stream the sidecar may count, twice over.
pub const STREAMS_ROOM: usize = 2 * MAX_STREAMS;
/// How long the sidecar has to send its `READY`.
pub const READY_LIMIT: Duration = Duration::from_secs(10);
/// The owner's `BEAT` interval.
pub const BEAT: Duration = Duration::from_secs(10);
/// How long [`Sidecar::stop`] waits for the sidecar to exit once its stdin is closed.
pub const STOP_LIMIT: Duration = Duration::from_secs(10);
/// The longest key request, its newline included.
pub const KEY_REQUEST: usize = 512;

/// A key request's answer, as the key source holds it (locked memory, zeroed when dropped).
pub trait KeyAnswer: Send + Sync {
    fn bytes(&self) -> &[u8];
}

/// The answer to come.
pub type AnswerFuture = Pin<Box<dyn Future<Output = Box<dyn KeyAnswer>> + Send>>;

/// What answers a key stream's request: the job helper's key store.
pub trait KeySource: Send + Sync + 'static {
    /// The answer to REQUEST, one line without its newline.
    fn answer(&self, request: &str) -> AnswerFuture;
}

/// What the sidecar's exit CODE means (the exit codes of `drgnx-px`).
pub fn exit_meaning(code: i32) -> &'static str {
    match code {
        0 => "its input ended",
        2 => "it could not bind its port",
        3 => "it lost the hub's heartbeat",
        4 => "the channel broke a rule",
        5 => "its writes to the hub stalled",
        6 => "its stream ids ran out",
        137 => "killed, most likely at its memory limit",
        _ => "an unexpected exit",
    }
}

/// The reason a job ends `infra: proxy` when its relay channel ended (END) before it: how the channel ended, the
/// sidecar's exit CODE and its meaning (channel review N3), and the last line of its STDERR.
pub fn end_reason(end: &End, code: Option<i32>, stderr: &str) -> String {
    let how = match end {
        End::Eof => "the sidecar exited".to_string(),
        End::Violation(v) => format!("a channel violation ({v})"),
        End::Ready(r) => format!("the relay never got ready ({r})"),
        End::Stalled => "the job's relay stopped reading".to_string(),
        End::IdsUsedUp => "the job used up its relay's 2³⁰ connections".to_string(),
    };
    let code = match code {
        Some(c) => format!("; the sidecar exited {c}: {}", exit_meaning(c)),
        None => "; the sidecar did not exit when asked".to_string(),
    };
    let last = stderr.lines().rev().find(|l| !l.trim().is_empty());
    match last {
        Some(l) => format!("{how}{code} ({})", l.trim()),
        None => format!("{how}{code}"),
    }
}

/// Why the owner's end of the channel ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum End {
    /// The sidecar's output ended (mid-frame too, logged as "the relay ended mid-frame"), or its input closed.
    Eof,
    /// The sidecar broke a channel rule.
    Violation(String),
    /// No good `READY` (none in time, the relay gone before it, another frame first, another address): the reason.
    Ready(String),
    /// A write to the sidecar made no progress for the stall limit.
    Stalled,
    /// The sidecar's stream ids are used up.
    IdsUsedUp,
}

/// What the owner hears from the sidecar besides streams.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OwnerEvent {
    /// A connection from an address that isn't the job's (the sidecar closed it).
    ForeignSource(IpAddr),
    /// Foreign-source events dropped since the last one went out, because the events channel was full.
    EventsDropped(u64),
}

/// The address the sidecar bound, from its first frame (a `READY`) within `limit`, when it was told to listen on `host`
/// with port 0: no port is picked before the sidecar's own bind, so no other socket can take it in between. The
/// address must be on `host`.
pub async fn ready_address(
    out: &mut (impl AsyncRead + Unpin),
    host: IpAddr,
    limit: Duration,
) -> Result<SocketAddr, End> {
    match stund::real::timeout(limit, read_ready(out)).await {
        Err(_) => Err(End::Ready(format!("no READY within {limit:?}"))),
        Ok(Err(e)) => Err(e),
        Ok(Ok(got)) if got.ip() == host => Ok(got),
        Ok(Ok(got)) => Err(End::Ready(format!("READY names {got}, not on {host}"))),
    }
}

/// Reads the sidecar's first frame, which must be a `READY` naming `want`, within `limit`. Reads nothing past it.
pub async fn wait_ready(
    out: &mut (impl AsyncRead + Unpin),
    want: SocketAddr,
    limit: Duration,
) -> Result<(), End> {
    match stund::real::timeout(limit, read_ready(out)).await {
        Err(_) => Err(End::Ready(format!("no READY within {limit:?}"))),
        Ok(Err(e)) => Err(e),
        Ok(Ok(got)) if got == want => Ok(()),
        Ok(Ok(got)) => Err(End::Ready(format!("READY names {got}, not {want}"))),
    }
}

/// The first frame's address, read exactly: its header, then its payload.
async fn read_ready(out: &mut (impl AsyncRead + Unpin)) -> Result<SocketAddr, End> {
    let gone = |_| End::Ready("the relay ended before its READY".into());
    let bad = |v: crate::frame::Violation| End::Violation(v.to_string());
    let mut head = [0u8; HEADER];
    out.read_exact(&mut head).await.map_err(gone)?;
    let mut dec = Decoder::new();
    let mut frames = dec.push(&head).map_err(bad)?;
    if frames.is_empty() {
        let len = u32::from_be_bytes([head[5], head[6], head[7], head[8]]) as usize;
        let mut payload = vec![0u8; len];
        out.read_exact(&mut payload).await.map_err(gone)?;
        frames = dec.push(&payload).map_err(bad)?;
    }
    let Some(f) = frames.pop() else {
        return Err(End::Violation("the first frame didn't decode".into()));
    };
    if f.kind != Kind::Ready {
        return Err(End::Ready(format!(
            "the first frame is {:?}, not READY",
            f.kind
        )));
    }
    Ready::parse(&f.payload)
        .map(|r| r.listen)
        .ok_or_else(|| End::Violation("READY's payload isn't an address".into()))
}

/// A stream's owner side: for the proxy, its end of the `duplex` whose other end the proxy holds, and the sender of
/// the proxy's `gone`; for a key stream, the key source.
enum Stream {
    Proxy { io: DuplexStream, alive: Alive },
    Key(Arc<dyn KeySource>),
}

/// The sender of a stream's `gone`, which lives in the shell's abort. An abort (a reset either way, the channel's end)
/// drops it at once, and the proxy drops the connection wherever it is. A stream closed by both `FIN`s drops its abort
/// unused; the sender then waits until the proxy lets go of the stream or the channel ends, since the proxy may still
/// be copying what the stream left in its `duplex`, and a `gone` then would cut those bytes off.
struct Alive {
    tx: Option<oneshot::Sender<()>>,
    ended: watch::Receiver<()>,
}

impl Drop for Alive {
    fn drop(&mut self) {
        let (Some(mut tx), Ok(rt)) = (self.tx.take(), tokio::runtime::Handle::try_current()) else {
            return;
        };
        let mut ended = self.ended.clone();
        rt.spawn(async move {
            tokio::select! {
                () = tx.closed() => {}
                _ = ended.changed() => {}
            }
        });
    }
}

impl Consumer for Stream {
    type R = Box<dyn AsyncRead + Unpin + Send>;
    type W = Box<dyn AsyncWrite + Unpin + Send>;
    fn split(self) -> (Self::R, Self::W, Abort) {
        match self {
            Stream::Proxy { io, alive } => {
                let (r, w) = tokio::io::split(io);
                let mut alive = alive;
                (
                    Box::new(r),
                    Box::new(w),
                    Box::new(move || drop(alive.tx.take())),
                )
            }
            Stream::Key(keys) => {
                // the request goes through a pipe just long enough for one line; the answer never does
                let (w, r) = tokio::io::duplex(KEY_REQUEST);
                let pending: AnswerFuture2 = Box::pin(async move {
                    let mut line = Vec::with_capacity(KEY_REQUEST);
                    BufReader::new(r)
                        .take(KEY_REQUEST as u64)
                        .read_until(b'\n', &mut line)
                        .await?;
                    if line.pop() != Some(b'\n') {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "no key request line within its limit",
                        ));
                    }
                    let req = String::from_utf8(line)
                        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "not UTF-8"))?;
                    Ok(keys.answer(&req).await)
                });
                let reply = KeyReply {
                    pending: Some(pending),
                    answer: None,
                    off: 0,
                };
                (Box::new(reply), Box::new(w), Box::new(|| {}))
            }
        }
    }
}

type AnswerFuture2 = Pin<Box<dyn Future<Output = io::Result<Box<dyn KeyAnswer>>> + Send>>;

/// A key stream's read side: the request read and answered first, then the answer's bytes straight from the source's
/// buffer, then the end. A request that can't be read is an error, which resets the stream.
struct KeyReply {
    pending: Option<AnswerFuture2>,
    answer: Option<Box<dyn KeyAnswer>>,
    off: usize,
}

impl AsyncRead for KeyReply {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        if let Some(p) = self.pending.as_mut() {
            let a = ready!(p.as_mut().poll(cx));
            self.pending = None;
            self.answer = Some(a?);
        }
        let off = self.off;
        let Some(a) = self.answer.as_ref() else {
            return Poll::Ready(Ok(()));
        };
        let bytes = a.bytes();
        let n = (bytes.len() - off).min(buf.remaining());
        buf.put_slice(&bytes[off..off + n]);
        if off + n == bytes.len() {
            // dropped (and zeroed by its source) once it is all handed over
            self.answer = None;
        } else {
            self.off = off + n;
        }
        Poll::Ready(Ok(()))
    }
}

/// Carries the channel after [`wait_ready`]: `out` is the sidecar's stdout, `inp` its stdin. Each stream the sidecar
/// opens goes on `streams` (which needs room for [`STREAMS_ROOM`]); foreign sources go on `events`; a `BEAT` goes out
/// every `beat` ([`BEAT`] in production), and a write that makes no progress for `stall` ([`shell::STALL`]) ends the
/// channel. Returns how it ended, with `out` and `inp` dropped and every stream gone.
pub async fn run(
    out: impl AsyncRead + Unpin,
    inp: impl AsyncWrite + Unpin,
    streams: mpsc::Sender<Relayed>,
    events: mpsc::Sender<OwnerEvent>,
    beat: Duration,
    stall: Duration,
    log: Log,
) -> End {
    carry(out, inp, streams, None, events, beat, stall, log).await
}

/// [`run`] for a keyed job: its key streams are answered by KEYS.
#[allow(clippy::too_many_arguments, reason = "run's arguments and the keys")]
pub async fn run_keyed(
    out: impl AsyncRead + Unpin,
    inp: impl AsyncWrite + Unpin,
    streams: mpsc::Sender<Relayed>,
    keys: Arc<dyn KeySource>,
    events: mpsc::Sender<OwnerEvent>,
    beat: Duration,
    stall: Duration,
    log: Log,
) -> End {
    carry(out, inp, streams, Some(keys), events, beat, stall, log).await
}

#[allow(clippy::too_many_arguments, reason = "run's arguments and the keys")]
async fn carry(
    out: impl AsyncRead + Unpin,
    inp: impl AsyncWrite + Unpin,
    streams: mpsc::Sender<Relayed>,
    keys: Option<Arc<dyn KeySource>>,
    events: mpsc::Sender<OwnerEvent>,
    beat: Duration,
    stall: Duration,
    log: Log,
) -> End {
    let mut cfg = Config::new(Side::Owner);
    cfg.stall = stall;
    cfg.keys = keys.is_some();
    let shell: Shell<Stream> = Shell::new(cfg, log.clone());
    shell.ready_read();
    // dropped when `run` returns: every `gone` still held after a graceful close fires then
    let (ended_tx, ended) = watch::channel(());
    shell.on_new_stream(move |_| {
        let (ours, theirs) = tokio::io::duplex(MAX_DATA);
        let (tx, gone) = oneshot::channel();
        // never awaited: the receiver is the proxy's accept loop
        streams.try_send(Relayed { io: theirs, gone }).ok()?;
        let alive = Alive {
            tx: Some(tx),
            ended: ended.clone(),
        };
        Some(Stream::Proxy { io: ours, alive })
    });
    if let Some(keys) = keys {
        shell.on_new_key_stream(move |_| Some(Stream::Key(keys.clone())));
    }
    let dropped = Arc::new(AtomicU64::new(0));
    let held = dropped.clone();
    let hook_log = log.clone();
    shell.on_event(move |o| match o {
        Out::Event(src) => {
            let n = held.load(Ordering::Relaxed);
            if n > 0 && events.try_send(OwnerEvent::EventsDropped(n)).is_ok() {
                held.store(0, Ordering::Relaxed);
            }
            if events.try_send(OwnerEvent::ForeignSource(src.0)).is_err() {
                held.fetch_add(1, Ordering::Relaxed);
            }
        }
        Out::EventsCounted(n) => {
            hook_log.line(&format!("{n} foreign sources not reported (past the cap)"));
        }
        _ => {}
    });
    let end = tokio::select! {
        e = shell.run(out, inp) => e,
        () = beats(&shell, beat) => unreachable!("the beats never end"),
    };
    drop(ended_tx);
    let n = dropped.load(Ordering::Relaxed);
    if n > 0 {
        log.line(&format!(
            "{n} foreign-source events dropped: the events channel was full"
        ));
    }
    match end {
        shell::End::Eof => End::Eof,
        shell::End::Io(e) => {
            log.line(&e);
            End::Eof
        }
        shell::End::Violation(v) => End::Violation(v),
        shell::End::Stalled => End::Stalled,
        shell::End::IdsUsedUp => End::IdsUsedUp,
        // the owner sends the beats and checks none
        shell::End::BeatLost => End::Violation("a heartbeat limit on the owner".into()),
    }
}

async fn beats(shell: &Shell<Stream>, every: Duration) {
    let mut tick = stund::real::interval(every);
    loop {
        // timer: peer-may-vanish — the beat is how the peer sees that the owner is alive: a gone owner sends no notice
        tick.tick().await;
        shell.send(Frame::empty(0, Kind::Beat));
    }
}

/// The sidecar's container, run by podman with its stdio piped. Dropped before [`Sidecar::stop`] has ended it, its
/// whole process group is killed.
pub struct Sidecar {
    child: draugr::Child,
    io: Option<(ChildStdin, ChildStdout)>,
    /// Whether the child was waited for to its end: its pid is no longer ours to signal.
    reaped: bool,
}

impl Drop for Sidecar {
    fn drop(&mut self) {
        if !self.reaped {
            // SAFETY: kill(2) on the group the child leads (`draugr::spawn` made it): its pid is the group's id, and
            // `reaped` says the pid has not been waited for, so it names no other process.
            unsafe { libc::kill(-self.child.id(), libc::SIGKILL) };
        }
    }
}

impl Sidecar {
    /// Runs `podman` with `argv` (the caller's, `--detach-keys=` among them) and exactly `env`. `draugr` reads its
    /// stderr as it comes, keeping its tail ([`Sidecar::stderr`]), so the sidecar never blocks on it.
    pub async fn start(
        podman: &Path,
        argv: Vec<OsString>,
        env: &[(OsString, OsString)],
    ) -> villa::Result<Sidecar> {
        let mut child = draugr::spawn(draugr::Spec {
            program: podman.to_path_buf(),
            args: argv,
            env: env.to_vec(),
            cwd: None,
            stdin_null: false,
            pass_fds: Vec::new(),
            new_session: false,
        })
        .await
        .map_err(|e| {
            villa::Error::unavailable(format!("starting {}: {e}", podman.display())).with_source(e)
        })?;
        let (Some(inp), Some(out)) = (child.take_stdin(), child.take_stdout()) else {
            return Err(villa::Error::internal("the sidecar's stdio isn't piped"));
        };
        Ok(Sidecar {
            child,
            io: Some((inp, out)),
            reaped: false,
        })
    }

    /// The sidecar's stdin and stdout, for [`wait_ready`] and [`run`]; `None` once taken.
    pub fn take_io(&mut self) -> Option<(ChildStdin, ChildStdout)> {
        self.io.take()
    }

    /// The tail of what the sidecar (or podman) wrote to stderr: a refusal's text, the sidecar's log.
    pub fn stderr(&self) -> String {
        self.child.stderr_tail()
    }

    /// Closes the sidecar's stdin (and stdout, if never taken), waits up to [`STOP_LIMIT`] for it to exit, then runs
    /// `podman rm -f name` and kills what is still running. Answers the sidecar's exit code (a signal `n` as `128 + n`),
    /// or `None` when none is known: it had none, or we stopped waiting for it within the limit (it is killed below).
    pub async fn stop(
        mut self,
        podman: &Path,
        name: &str,
        env: &[(OsString, OsString)],
    ) -> Option<i32> {
        use std::os::unix::process::ExitStatusExt;
        self.io = None;
        let mut status = None;
        match stund::timeout(STOP_LIMIT, self.child.wait()).await {
            // we stopped waiting, nothing more: the child may still run, and is killed and reaped below
            Err(stund::Elapsed) => {}
            Ok(waited) => status = waited.ok().flatten(),
        }
        let code = status.and_then(|s| s.code().or_else(|| s.signal().map(|n| 128 + n)));
        self.reaped = status.is_some();
        let remove = draugr::spawn(draugr::Spec {
            program: podman.to_path_buf(),
            args: ["rm", "-f", name].map(OsString::from).into(),
            env: env.to_vec(),
            cwd: None,
            stdin_null: true,
            pass_fds: Vec::new(),
            new_session: false,
        })
        .await;
        match remove {
            Ok(mut rm) => {
                if let Err(e) = rm.wait_deadline(STOP_LIMIT).await {
                    tracing::warn!(error = %e, container = name, "podman rm did not finish");
                }
            }
            Err(e) => tracing::warn!(error = %e, container = name, "podman rm did not start"),
        }
        if !self.reaped {
            // a deadline already passed: the group is killed and the child reaped
            if let Err(e) = self.child.wait_deadline(Duration::ZERO).await {
                tracing::warn!(error = %e, container = name, "the sidecar was not reaped");
            }
            self.reaped = true;
        }
        code
    }
}

#[cfg(test)]
mod tests;
