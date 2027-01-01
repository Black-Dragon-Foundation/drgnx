//! A runner's link session (docs/develop/hub.md, "Runners: attempts"): the protocol over a runner's [`Channels`].
//!
//! [`Session`] reads frames from the control channel and writes the hub's, pings every 10 s (each `pong` reads the
//! runner's clock NTP-style: [`super::health::skew_of`]), and calls the link lost
//! after 45 s without a byte (a big frame that still comes is a sign of life) or at an EOF without `bye`. A `log` frame is
//! appended to the attempt's log at the hub's
//! offset ([`append_at`]), and only for an attempt [`Route`] accepts (placed on that runner, with its nonce); every
//! other frame goes to the hub as a [`LinkEvent`].

use super::transport::{Channels, Reader, Writer};
use hofr::{Frame, FrameReader, FrameWriter, JobRef, MAX_CHUNK, MAX_LINE};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::sync::{mpsc, oneshot};
use zeroize::{Zeroize, Zeroizing};

/// Where a runner's log frames go: the log file of an attempt the hub placed on that runner with that nonce, or
/// `None` (the frame is ignored with a notice).
pub trait Route: Send + Sync {
    fn log_path(&self, b: &saman::Blocking, runner: &str, r: &JobRef) -> Option<PathBuf>;

    /// Writes BYTES, which start at OFFSET of the runner's log of R and which the runner read at AT_MS (its clock; 0:
    /// an older runner, so the hub's clock stands), into the hub's copy: what the copy gained, in the copy's offsets;
    /// `None` when the frame is ignored. The queue's own redacts a keyed job's log first.
    fn write_log(
        &self,
        b: &saman::Blocking,
        runner: &str,
        r: &JobRef,
        offset: u64,
        at_ms: u64,
        bytes: &[u8],
    ) -> Option<std::io::Result<Appended>> {
        let path = self.log_path(b, runner, r)?;
        Some(append_timed(b, &path, offset, at_ms, bytes))
    }
}

/// What an append gave the hub's copy of a log: its new bytes are FROM to TO of the copy (equal: nothing new), and the
/// copy now holds the runner's log up to byte UPTO of the runner's offsets (a keyed job's copy is redacted, so its
/// length may differ from the runner's).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Appended {
    pub from: u64,
    pub to: u64,
    pub upto: u64,
}

/// The reason an append is refused: the chunk starts past the copy's end. The hub answers with an attach at COPY_LEN
/// (the length of its own copy), so the runner sends the log from there; a log that stops at a gap is never silent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LogGap {
    pub copy_len: u64,
}

impl std::fmt::Display for LogGap {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "a log chunk past the copy's end at {}", self.copy_len)
    }
}

impl std::error::Error for LogGap {}

/// What the hub saw of a link when it was lost: the depth of the reader's queue to the pump, how old its oldest frame was,
/// which of the reader and the pump had been slow last, and what the link's transport process was doing.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LinkSeen {
    /// Frames the reader had queued for the pump.
    pub depth: usize,
    /// The age of the oldest of them, ms.
    pub oldest_ms: u64,
    /// The slowest read of a frame since the last line, ms.
    pub read_ms: u64,
    /// The slowest wait for a frame that began with bytes already in the reader's buffer, ms: with the bytes in hand a
    /// read waits on nothing but the reader's own scheduling, so a long one says the hub did not read.
    pub wait_ms: u64,
    /// The slowest append of a log frame since the last line, ms.
    pub append_ms: u64,
    /// The transport process (the ssh client): its kernel state and wait channel, when it is read.
    pub transport: Option<String>,
}

/// The line the hub logs for a lost link: WHY, then what it saw ([`LinkSeen`]), so the loss names its side.
pub fn lost_text(why: &str, seen: &LinkSeen) -> String {
    format!(
        "{why}: {} frames queued, oldest {} ms, slowest read {} ms, slowest wait with bytes in hand {} ms, slowest append {} ms, transport {}",
        seen.depth,
        seen.oldest_ms,
        seen.read_ms,
        seen.wait_ms,
        seen.append_ms,
        seen.transport.as_deref().unwrap_or("unknown")
    )
}

/// What the processes of a link's transport do: each process under PROC_ROOT (`/proc`) whose command line holds NEEDLE (the
/// master's control socket, which every ssh process of the link names) as `pid N state S, wchan W`, joined by `; `. None
/// when there is none, or where PROC_ROOT is not read (not Linux). Blocking: the loss reads it on a blocking class.
pub fn transport_state(b: &saman::Blocking, proc_root: &Path, needle: &str) -> Option<String> {
    let mut pids: Vec<u64> = eitri::fs::read_dir(b, proc_root)
        .ok()?
        .filter_map(|e| e.ok()?.file_name().to_str()?.parse().ok())
        .collect();
    pids.sort_unstable();
    let lines: Vec<String> = pids
        .into_iter()
        .filter_map(|pid| {
            let dir = proc_root.join(pid.to_string());
            let argv = eitri::fs::read(b, dir.join("cmdline")).ok()?;
            if !String::from_utf8_lossy(&argv)
                .replace('\0', " ")
                .contains(needle)
            {
                return None;
            }
            let status = eitri::fs::read_to_string(b, dir.join("status")).unwrap_or_default();
            let state = status
                .lines()
                .find_map(|l| l.strip_prefix("State:"))
                .map_or("unknown", str::trim);
            let wchan = eitri::fs::read_to_string(b, dir.join("wchan")).unwrap_or_default();
            let wchan = wchan.trim();
            Some(if wchan.is_empty() || wchan == "0" {
                format!("pid {pid} state {state}")
            } else {
                format!("pid {pid} state {state}, wchan {wchan}")
            })
        })
        .collect();
    (!lines.is_empty()).then(|| lines.join("; "))
}

/// What the reader and the pump of one link measure for [`lost_text`]: written by them, read once, at the loss.
#[derive(Default)]
struct LinkStats {
    /// The transport's control socket (the master's): what its processes name in their command lines.
    transport: Option<PathBuf>,
    /// Frames queued for the pump and not taken yet.
    depth: std::sync::atomic::AtomicUsize,
    /// When (hub ms) the frame the pump works on was queued; 0 while the pump is idle.
    working_since_queued: std::sync::atomic::AtomicU64,
    /// The slowest handling of one frame by the reader, ms (its time from the frame's receipt to the next read).
    read_ms: std::sync::atomic::AtomicU64,
    /// The slowest read that began with bytes in the reader's buffer, ms ([`LinkSeen::wait_ms`]).
    wait_ms: std::sync::atomic::AtomicU64,
    /// The slowest append of a log frame by the pump, ms.
    append_ms: std::sync::atomic::AtomicU64,
}

impl LinkStats {
    /// What the link looked like at NOW_MS.
    fn seen(&self, now_ms: u64) -> LinkSeen {
        use std::sync::atomic::Ordering::Relaxed;
        let queued = self.working_since_queued.load(Relaxed);
        LinkSeen {
            depth: self.depth.load(Relaxed),
            oldest_ms: if queued == 0 {
                0
            } else {
                now_ms.saturating_sub(queued)
            },
            read_ms: self.read_ms.load(Relaxed),
            wait_ms: self.wait_ms.load(Relaxed),
            append_ms: self.append_ms.load(Relaxed),
            transport: None,
        }
    }
}

/// What a session tells the hub.
#[derive(Debug)]
pub enum LinkEvent {
    /// A frame from the runner (not `log`, `ping` or `pong`, which the session handles), read on link LINK
    /// ([`Session::id`]): a frame of a link the runner's newer one replaced is old news.
    Frame {
        runner: String,
        link: u64,
        frame: Frame,
    },
    /// R's log, as the hub holds it, now ends at UPTO.
    Logged {
        runner: String,
        r: JobRef,
        upto: u64,
    },
    /// A log chunk of R began past the end of the hub's copy (the copy is COPY_LEN long): the hub attaches again at
    /// COPY_LEN, so the log goes on from there.
    LogGap {
        runner: String,
        r: JobRef,
        copy_len: u64,
    },
    /// The runner's clock against the hub's, read from its `pong` to the hub's `ping`: the health check's clock reading.
    /// SLOW: the oldest call its `serve` had in flight as it answered (none: none). WATCH: why its `serve` has no file
    /// watches (none: it has them).
    Clock {
        runner: String,
        skew: super::health::Skew,
        slow: Option<hofr::SlowCall>,
        watch: Option<String>,
    },
    /// The link is lost (no frame for `jobs.sizing.link.lost-s`, an EOF without `bye`, a channel error): never a job's
    /// result.
    Lost { runner: String, why: String },
    /// The runner said `bye`. ACCOUNT: its `serve` did not start, since this runner has its account (`Frame::Bye`).
    Bye {
        runner: String,
        account: Option<String>,
    },
}

impl LinkEvent {
    /// Whether EV ends a link: it is lost, or the runner said `bye`.
    pub fn ends_link(ev: &LinkEvent) -> bool {
        matches!(ev, LinkEvent::Lost { .. } | LinkEvent::Bye { .. })
    }
}

/// One runner's link. Dropping it ends the session (the channels close; the runner's attempts run on).
#[derive(Clone)]
pub struct Session(Arc<Shared>);

/// The number the next link takes ([`Session::id`]): one per link in this hub's life.
static NEXT_LINK: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

struct Shared {
    runner: String,
    /// This link's number: the frames read on it carry it ([`LinkEvent::Frame`]).
    id: u64,
    out: mpsc::UnboundedSender<Frame>,
    tasks: std::sync::Mutex<Vec<crate::clock::Spawned<()>>>,
    /// The queue's ack gate: a frame about a job waits in it for the ack of the batch that decided it.
    gate: std::sync::Mutex<Option<Arc<super::queue::gate::Gate>>>,
    /// Set once the link closes ([`Session::close`]): its writer and its reader then give back what they hold.
    closing: saman::Cancel,
    /// Where they give it back, for the one close; none: a session with no tasks, or one that closes.
    backs: std::sync::Mutex<Option<Backs>>,
    /// How the close ended: a second one at the same time waits for the first.
    closed: tokio::sync::OnceCell<Closed>,
}

impl Shared {
    fn tasks(&self) -> std::sync::MutexGuard<'_, Vec<crate::clock::Spawned<()>>> {
        saman::lock(&self.tasks)
    }
}

/// The writer's part of a link: the control session's input, the bulk sessions, and what keeps the control session open.
type WriterPart = (
    Writer,
    [super::transport::Channel; 2],
    super::transport::Hold,
);

/// What the tasks of a link that closes give back; an error: the task had ended before (a lost link).
struct Backs {
    writer: oneshot::Receiver<WriterPart>,
    reader: oneshot::Receiver<Reader>,
}

/// How a task of a link hears that the link closes, and gives back its part T.
struct OnClose<T> {
    closing: saman::Cancel,
    back: oneshot::Sender<T>,
}

impl<T> OnClose<T> {
    fn new(closing: &saman::Cancel) -> (OnClose<T>, oneshot::Receiver<T>) {
        let (back, given) = oneshot::channel();
        let closing = closing.clone();
        (OnClose { closing, back }, given)
    }

    /// PART given back; a close that was dropped takes none, and the part goes.
    fn give(self, part: T) {
        drop(self.back.send(part));
    }
}

/// The tasks of a link that closes: a close that is dropped midway ends them.
struct Tasks(Vec<crate::clock::Spawned<()>>);

impl Drop for Tasks {
    fn drop(&mut self) {
        for t in &self.0 {
            t.abort();
        }
    }
}

impl Drop for Shared {
    fn drop(&mut self) {
        for t in self.tasks().iter() {
            t.abort();
        }
    }
}

impl Session {
    /// Starts the session on CHANNELS for RUNNER, with the timers LINK (`jobs.sizing.link` of RUNNER's machine, read
    /// at the start: a change applies at the next link): its events go to EVENTS, its log frames through ROUTE. The bulk
    /// channels are held for the session's life (sync uses them).
    pub fn start(
        runner: &str,
        link: forseti::sizing::Link,
        channels: Channels,
        route: Arc<dyn Route>,
        events: mpsc::UnboundedSender<LinkEvent>,
    ) -> Session {
        let Channels {
            control,
            bulk_in,
            bulk_out,
        } = channels;
        let (out, queued) = mpsc::unbounded_channel();
        let id = NEXT_LINK.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let transport = control.transport().map(Path::to_path_buf);
        let (tx, rx, err, hold) = control.split();
        let closing = saman::Cancel::new();
        let (writer_end, writer_back) = OnClose::new(&closing);
        let (reader_end, reader_back) = OnClose::new(&closing);
        // the control session's hold lives with the writer: dropping it would end the session under the link
        let writer = crate::clock::spawn(
            "runners:link-write",
            write_loop(
                (tx, [bulk_in, bulk_out], hold),
                queued,
                link.ping(),
                writer_end,
            ),
        );
        // the reader never waits for a disk: what follows a frame is queued, in order, for the pump
        let (seq, pumped) = mpsc::unbounded_channel();
        let stats = Arc::new(LinkStats {
            transport,
            ..LinkStats::default()
        });
        let reader = crate::clock::spawn(
            "runners:link-read",
            read_loop(
                runner.to_string(),
                id,
                rx,
                seq,
                out.clone(),
                stats.clone(),
                (link.lost(), reader_end),
            ),
        );
        let pump = crate::clock::spawn(
            "runners:link-pump",
            pump_loop(
                runner.to_string(),
                route,
                pumped,
                events,
                stats,
                out.clone(),
            ),
        );
        let mut tasks = vec![writer, reader, pump];
        // the runner's standard error is read for as long as the link lives: a pipe nobody reads is closed when it is
        // dropped, and a runner that then writes to it (its log lines) ends
        if let Some(mut err) = err {
            tasks.push(crate::clock::spawn("runners:link-err", async move {
                annall::done(
                    tokio::io::copy(&mut err, &mut tokio::io::sink()).await,
                    "tokio::io::copy",
                );
            }));
        }
        Session(Arc::new(Shared {
            runner: runner.into(),
            id,
            out,
            tasks: std::sync::Mutex::new(tasks),
            gate: std::sync::Mutex::new(None),
            closing,
            backs: std::sync::Mutex::new(Some(Backs {
                writer: writer_back,
                reader: reader_back,
            })),
            closed: tokio::sync::OnceCell::new(),
        }))
    }

    /// A session for RUNNER with no transport and no tasks (the runner model, prevention D): what it sends goes to OUT,
    /// the model network, which the test reads in its own order; a frame about a job still waits for its batch's ack
    /// (the gate). Frames from the runner go to the queue as from a real link (`Queue::on_link`). It ends when OUT's
    /// reader is dropped (the model's cut).
    #[cfg(any(test, feature = "test-support"))]
    pub fn wired(runner: &str, out: mpsc::UnboundedSender<Frame>) -> Session {
        Session(Arc::new(Shared {
            runner: runner.into(),
            id: NEXT_LINK.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            out,
            tasks: std::sync::Mutex::new(vec![]),
            gate: std::sync::Mutex::new(None),
            closing: saman::Cancel::new(),
            backs: std::sync::Mutex::new(None),
            closed: tokio::sync::OnceCell::new(),
        }))
    }

    /// The frames about a job that [`Session::send`] gets go through GATE from now on.
    pub(crate) fn set_gate(&self, gate: Arc<super::queue::gate::Gate>) {
        *saman::lock(&self.0.gate) = Some(gate);
    }

    pub fn runner(&self) -> &str {
        &self.0.runner
    }

    /// This link's number, one per link in the hub's life: a frame read on it carries it, so the queue tells a frame
    /// of a replaced link from one of the runner's current link.
    pub fn id(&self) -> u64 {
        self.0.id
    }

    /// Whether the link has ended (lost, or closed) or closes now: nothing more will arrive on it.
    pub fn ended(&self) -> bool {
        if self.0.closing.is_cancelled() {
            return true;
        }
        match self.0.tasks().get(1) {
            Some(reader) => reader.is_finished(),
            // closed, or wired (no task): ended once nothing reads what it sends
            None => self.0.out.is_closed(),
        }
    }

    /// Whether what the session sends goes nowhere now: its writer has ended (or, with no task, nothing reads its
    /// frames).
    fn writer_ended(&self) -> bool {
        if self.0.closing.is_cancelled() {
            return true;
        }
        match self.0.tasks().first() {
            Some(writer) => writer.is_finished(),
            None => self.0.out.is_closed(),
        }
    }

    /// Queues F for the runner; false once the link has ended. A frame about a job waits for the ack of the batch that
    /// decided it (the queue's gate, [`Session::set_gate`]); a frame that says nothing of a job goes at once.
    pub fn send(&self, f: Frame) -> bool {
        let gate = saman::lock(&self.0.gate).clone();
        match gate {
            Some(gate) if f.job().is_some() => {
                let ended = self.writer_ended();
                let this = self.clone();
                gate.push(Box::new(move |_, _, _| {
                    this.send_now(f);
                }));
                !ended
            }
            _ => self.send_now(f),
        }
    }

    /// Queues F for the runner at once, whatever the job store's writer has acknowledged: what answers nothing the store
    /// holds (and the tests' marker frames).
    pub fn send_now(&self, f: Frame) -> bool {
        !self.writer_ended() && self.0.out.send(f).is_ok()
    }

    /// Closes the link and returns once its sessions have ended on the runner, so a new link may take their places there and
    /// its `serve` the runner's folder; at most [`SERVE_END`]. From its begin the link takes and tells nothing more: the
    /// runner says again at its next `hello` what it still says now. Every copy of the session is closed, and a close at the
    /// same time waits for this one. After a loss it waits for nothing, as the runner may be gone.
    pub async fn close(&self) -> Closed {
        self.0.closed.get_or_init(|| self.end()).await.clone()
    }

    async fn end(&self) -> Closed {
        let backs = saman::lock(&self.0.backs).take();
        let tasks = Tasks(std::mem::take(&mut *self.0.tasks()));
        let mut closed = Closed::Ended;
        if let Some(backs) = backs {
            // the pump goes first: no event of this link comes after its close began
            if let Some(pump) = tasks.0.get(2) {
                annall::done(pump.stop().await, "link");
            }
            self.0.closing.cancel();
            if let (Ok((tx, bulk, _hold)), Ok(rx)) = tokio::join!(backs.writer, backs.reader) {
                closed = sessions_ended((tx, rx), bulk).await;
            }
        }
        // `stop`, not `abort`: an aborted task's future is dropped later, and the next dial was refused meanwhile
        for t in &tasks.0 {
            annall::done(t.stop().await, "link");
        }
        closed
    }

    /// Ends the session now and returns once its tasks are gone, so the channels they held (and a transport's
    /// sessions with them) are free here; what still runs on the runner ends later. Every copy of the session is ended;
    /// one that is ended is left as it is. The hub's own stop: its next start waits for what is left there.
    pub async fn cut(&self) {
        let tasks = std::mem::take(&mut *self.0.tasks());
        // `stop`, not `abort`: an aborted task's future is dropped later, and the next dial was refused meanwhile
        for t in &tasks {
            annall::done(t.stop().await, "link");
        }
    }
}

/// How long a runner's sessions may take to end once their input has ended. `serve` takes nothing more then and ends at its
/// next event; a call that hangs stays on its own thread and does not hold it. The fleet's took 110 ms (2026-12-23); the
/// rest is for a machine under load.
pub(super) const SERVE_END: Duration = Duration::from_secs(10);

/// How the close of a link ended ([`Session::close`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Closed {
    /// Each session has ended on the runner, or the runner had gone before.
    Ended,
    /// These did not end within [`SERVE_END`] and may still hold their places there.
    StillOpen(Vec<&'static str>),
}

/// A runner's three sessions brought to their end: the input of CONTROL and of each of BULK (to the runner, from it) ends,
/// and each command is waited for, within [`SERVE_END`]. sshd counts a session until its command has ended, whoever has let
/// it go, so three more sessions are refused ("no more sessions") where `MaxSessions` has no room for both.
pub(super) async fn sessions_ended(
    control: (Writer, Reader),
    bulk: [super::transport::Channel; 2],
) -> Closed {
    const NAMES: [&str; 3] = [
        "its control session (`serve`)",
        "its bulk session to the runner",
        "its bulk session from the runner",
    ];
    let [a, b] = bulk;
    // what keeps the bulk sessions open stays here until they have ended
    let ((a_tx, a_rx, _a_err, _a), (b_tx, b_rx, _b_err, _b)) = (a.split(), b.split());
    let (tx, rx) = control;
    let open = std::sync::Mutex::new(NAMES.to_vec());
    let read_out = async |name: &'static str, mut rx: Reader| {
        // what the runner still says is for a link, and this is none
        let said = tokio::io::copy(&mut rx, &mut tokio::io::sink()).await;
        annall::done(said, "a session's end");
        saman::lock(&open).retain(|n| *n != name);
    };
    let end = async {
        // the drop, not `shutdown`: the input over ssh is a pipe, whose `shutdown` closes nothing
        drop((tx, a_tx, b_tx));
        tokio::join!(
            read_out(NAMES[0], rx),
            read_out(NAMES[1], a_rx),
            read_out(NAMES[2], b_rx)
        );
    };
    // timer: deadline — SERVE_END: a command that hangs on the runner sends no event
    match crate::clock::timeout(SERVE_END, end).await {
        Ok(()) => Closed::Ended,
        Err(stund::Elapsed) => Closed::StillOpen(saman::lock(&open).clone()),
    }
}

/// The hub's time of day in milliseconds since the epoch.
pub(crate) fn wall_ms() -> u64 {
    crate::clock::wall()
        .duration_since(std::time::SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

/// Writes the queued frames ([`write_frames`]) to PART's input until the queue or the channel ends; at the link's close
/// PART goes back through END, at once, also in the middle of a write that the runner does not read.
async fn write_loop(
    mut part: WriterPart,
    mut queued: mpsc::UnboundedReceiver<Frame>,
    ping: Duration,
    end: OnClose<WriterPart>,
) {
    tokio::select! {
        biased;
        () = end.closing.cancelled() => return end.give(part),
        () = write_frames(&mut part.0, &mut queued, ping) => {}
    }
    annall::done(part.0.shutdown().await, "link");
}

/// Writes the queued frames, and a `ping` every PING, until the queue or the channel ends.
async fn write_frames(
    tx: &mut Writer,
    queued: &mut mpsc::UnboundedReceiver<Frame>,
    ping: Duration,
) {
    let mut ping = crate::clock::interval(ping);
    loop {
        let f = tokio::select! {
            f = queued.recv() => match f {
                Some(f) => f,
                None => break,
            },
            // timer: peer-may-vanish — a runner whose machine is off or whose cable is pulled sends no notice; the missing
            // `pong` is how the hub (and the runner, by its `lost-s` without a frame) learns that the link is gone
            _ = ping.tick() => Frame::Ping { at: crate::clock::wall_secs() as u64, ms: wall_ms() },
        };
        let mut w = FrameWriter::new(Vec::new());
        if let Err(e) = w.write(&f) {
            tracing::warn!("runners: a frame not written: {e}");
            continue;
        }
        // wiped when it goes, also when the link closes in the middle of the write: a `key` frame holds a key
        let bytes = Zeroizing::new(w.into_inner());
        let sent = async {
            tx.write_all(&bytes).await?;
            tx.flush().await
        }
        .await;
        if sent.is_err() || matches!(f, Frame::Bye { .. }) {
            break;
        }
    }
}

/// What the reader hands to the pump, in the order it read it: the order of a log's `Logged` and of the frame that
/// follows it (a job's end) holds.
#[derive(Debug)]
enum Seq {
    // boxed: an event carries a whole state frame, far larger than a log append
    Event(Box<LinkEvent>),
    Log {
        r: JobRef,
        offset: u64,
        at_ms: u64,
        bytes: Vec<u8>,
    },
}

/// Does what the reader queued, one by one: a log frame's append (a file thread's work, so the reader never waits for
/// it: pings stay answered under a slow disk), and the events, which follow the appends before them.
async fn pump_loop(
    runner: String,
    route: Arc<dyn Route>,
    mut queued: mpsc::UnboundedReceiver<(u64, Seq)>,
    events: mpsc::UnboundedSender<LinkEvent>,
    stats: Arc<LinkStats>,
    out: mpsc::UnboundedSender<Frame>,
) {
    use std::sync::atomic::Ordering::Relaxed;
    while let Some((queued_at, s)) = queued.recv().await {
        stats.depth.fetch_sub(1, Relaxed);
        stats.working_since_queued.store(queued_at.max(1), Relaxed);
        match s {
            Seq::Event(e) => {
                annall::done(events.send(*e), "events send");
            }
            Seq::Log {
                r,
                offset,
                at_ms,
                bytes,
            } => {
                let (route, who, at) = (route.clone(), runner.clone(), r.clone());
                let began = wall_ms();
                let written = saman::blocking::FS
                    .run("link-log", move |b| {
                        route.write_log(b, &who, &at, offset, at_ms, &bytes)
                    })
                    .await
                    .unwrap_or_else(|e| Some(Err(std::io::Error::other(e.to_string()))));
                stats
                    .append_ms
                    .fetch_max(wall_ms().saturating_sub(began), Relaxed);
                match written {
                    None => tracing::info!(
                        "runners: {runner}: a log frame about {} attempt {} ({:?}), which the hub never gave it: ignored",
                        r.job,
                        r.attempt,
                        r.nonce
                    ),
                    Some(Ok(Appended { upto, .. })) => {
                        // the ack of the log's flow control: the runner may send up to a window past it
                        annall::done(out.send(Frame::Logged { r: r.clone(), upto }), "out send");
                        annall::done(
                            events.send(LinkEvent::Logged {
                                runner: runner.clone(),
                                r,
                                upto,
                            }),
                            "events send",
                        );
                    }
                    Some(Err(e)) => {
                        tracing::warn!("runners: {runner}: {} log: {e}", r.job);
                        // a gap is answered, never left: the runner is asked for the log from the copy's end
                        if let Some(gap) = e.get_ref().and_then(|g| g.downcast_ref::<LogGap>()) {
                            annall::done(
                                events.send(LinkEvent::LogGap {
                                    runner: runner.clone(),
                                    r,
                                    copy_len: gap.copy_len,
                                }),
                                "events send",
                            );
                        }
                    }
                }
            }
        }
        stats.working_since_queued.store(0, Relaxed);
    }
}

/// A link's reader that keeps when its last bytes came: a runner that sends one big frame is there, also before its end.
struct Heard {
    rx: Reader,
    at: Arc<Mutex<crate::clock::Instant>>,
}

impl tokio::io::AsyncRead for Heard {
    fn poll_read(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        let before = buf.filled().len();
        let read = std::pin::Pin::new(&mut self.rx).poll_read(cx, buf);
        if buf.filled().len() > before {
            *saman::lock(&self.at) = crate::clock::now();
        }
        read
    }
}

/// Reads frames until the channel ends: pings answered, logs and the rest queued for [`pump_loop`]; the link lost after
/// LOST without a byte or at an end without `bye`. At the link's close RX goes back through END, and no loss is told.
async fn read_loop(
    runner: String,
    link: u64,
    rx: Reader,
    seq: mpsc::UnboundedSender<(u64, Seq)>,
    out: mpsc::UnboundedSender<Frame>,
    stats: Arc<LinkStats>,
    (lost, end): (Duration, OnClose<Reader>),
) {
    use std::sync::atomic::Ordering::Relaxed;
    // each frame queued for the pump is counted and stamped, so a loss can say how deep and how old the queue was
    let queue = |s: Seq| {
        stats.depth.fetch_add(1, Relaxed);
        annall::done(seq.send((wall_ms(), s)), "events send");
    };
    let tell = |e: LinkEvent| queue(Seq::Event(Box::new(e)));
    let heard = Arc::new(Mutex::new(crate::clock::now()));
    let mut rx: BufReader<Reader> = BufReader::new(Box::new(Heard {
        rx,
        at: heard.clone(),
    }));
    let why = loop {
        // a read that begins with bytes in the buffer waits on no I/O for a frame that fits them: what it takes is the
        // reader's own scheduling, and the loss line says the slowest (proof run 10j2: the runner said "the hub does not
        // read", and nothing on the hub could say it did)
        let in_hand = !rx.buffer().is_empty();
        let began = wall_ms();
        let read = {
            // one read, taken up again after each wait: what came of the frame stays in it
            let mut frame = std::pin::pin!(read_frame(&mut rx));
            let mut from = crate::clock::now();
            loop {
                let left = lost.saturating_sub(from.elapsed());
                tokio::select! {
                    biased;
                    () = end.closing.cancelled() => break None,
                    // timer: peer-may-vanish — a runner that is gone or stuck sends no notice; a link with no byte is lost
                    read = crate::clock::timeout(left, frame.as_mut()) => match read {
                        Ok(read) => break Some(Ok(read)),
                        // bytes came since: the bound begins at the last one
                        Err(_) if *saman::lock(&heard) > from => from = *saman::lock(&heard),
                        Err(late) => break Some(Err(late)),
                    },
                }
            }
        };
        let f = match read {
            None => return end.give(Box::new(rx)),
            Some(Err(_)) => break format!("no frame for {} s", lost.as_secs()),
            Some(Ok(Ok(None))) => break "the channel ended without bye".to_string(),
            Some(Ok(Err(e))) => break format!("the channel: {e}"),
            Some(Ok(Ok(Some(f)))) => f,
        };
        if in_hand {
            stats
                .wait_ms
                .fetch_max(wall_ms().saturating_sub(began), Relaxed);
        }
        // the frame's receipt: a pong's t1, stamped before anything else is done with it
        let got_ms = wall_ms();
        match f {
            // the runner's ping only keeps the link alive; its clock is read from its pong to the hub's
            Frame::Ping { at, ms } => {
                annall::done(
                    out.send(Frame::Pong {
                        at,
                        ms,
                        now_ms: got_ms,
                        slow: None,
                        watch: None,
                    }),
                    "out send",
                );
            }
            Frame::Pong {
                ms,
                now_ms,
                slow,
                watch,
                ..
            } => {
                if ms > 0 && now_ms > 0 {
                    tell(LinkEvent::Clock {
                        runner: runner.clone(),
                        skew: super::health::skew_of(ms, now_ms, got_ms),
                        slow,
                        watch,
                    });
                }
            }
            Frame::Unknown => {}
            Frame::Bye { account, .. } => {
                tell(LinkEvent::Bye { runner, account });
                return;
            }
            Frame::Log {
                r,
                offset,
                at_ms,
                bytes,
            } => {
                // the append is the pump's: the reader goes on to the next frame (a ping) at once
                queue(Seq::Log {
                    r,
                    offset,
                    at_ms,
                    bytes,
                });
            }
            frame => tell(LinkEvent::Frame {
                runner: runner.clone(),
                link,
                frame,
            }),
        }
        stats
            .read_ms
            .fetch_max(wall_ms().saturating_sub(got_ms), Relaxed);
    };
    // what the link's ssh processes do now, read on a blocking class (a process in the disk wait is told by its state)
    let mut seen = stats.seen(wall_ms());
    if let Some(socket) = stats.transport.clone() {
        seen.transport = crate::clock::blocking(move |b| {
            transport_state(
                b,
                Path::new(crate::platform::PROC),
                &socket.to_string_lossy(),
            )
        })
        .await
        .ok()
        .flatten();
    }
    let why = lost_text(&why, &seen);
    tell(LinkEvent::Lost { runner, why });
}

/// One frame from RX, through the protocol's codec: its line, then the chunk its `len` announces.
pub(crate) async fn read_frame(rx: &mut BufReader<Reader>) -> std::io::Result<Option<Frame>> {
    use std::io::{Error, ErrorKind};
    loop {
        let mut line = Vec::new();
        let n = (&mut *rx)
            .take(MAX_LINE as u64 + 1)
            .read_until(b'\n', &mut line)
            .await?;
        if n == 0 {
            return Ok(None);
        }
        if line.len() > MAX_LINE {
            return Err(Error::new(
                ErrorKind::InvalidData,
                "a frame line over its limit",
            ));
        }
        if !line.ends_with(b"\n") {
            return Err(Error::new(
                ErrorKind::UnexpectedEof,
                "the channel ended inside a frame",
            ));
        }
        if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        #[derive(serde::Deserialize)]
        struct Header {
            #[serde(default)]
            len: Option<u64>,
        }
        let header: Header = serde_json::from_slice(&line)
            .map_err(|e| Error::new(ErrorKind::InvalidData, format!("not a frame: {e}")))?;
        if header.len.is_some() {
            let mut len = [0u8; 4];
            rx.read_exact(&mut len).await?;
            let n = u32::from_be_bytes(len) as usize;
            if n > MAX_CHUNK {
                return Err(Error::new(ErrorKind::InvalidData, "a chunk over 1 MiB"));
            }
            line.extend_from_slice(&len);
            let at = line.len();
            line.resize(at + n, 0);
            rx.read_exact(&mut line[at..]).await?;
        }
        let parsed = FrameReader::new(&line[..])
            .read()
            .map_err(|e| Error::new(ErrorKind::InvalidData, e.to_string()));
        line.zeroize();
        return parsed;
    }
}

/// Appends BYTES, which start at OFFSET of the runner's log and which the runner read at AT_MS, to the hub's copy at
/// PATH: only what the copy lacks, so a chunk sent again after a reconnect is never doubled. A chunk past the copy's end
/// (a gap) is refused. What the copy gained; when it gained bytes, the time of the chunk is noted beside the copy
/// ([`note_time`]).
pub fn append_timed(
    b: &saman::Blocking,
    path: &Path,
    offset: u64,
    at_ms: u64,
    bytes: &[u8],
) -> std::io::Result<Appended> {
    use std::io::Write;
    let mut f = eitri::fs::append(b, path, true)?;
    let len = f.metadata()?.len();
    if offset > len {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            LogGap { copy_len: len },
        ));
    }
    let skip = (len - offset) as usize;
    let to = len.max(offset + bytes.len() as u64);
    if skip < bytes.len() {
        f.write_all(&bytes[skip..])?;
        note_time(b, path, to, at_ms)?;
    }
    Ok(Appended {
        from: len,
        to,
        upto: to,
    })
}

/// The file that holds the time of each chunk of the log at PATH: `log.at` beside `log` (`log.3.at` beside `log.3`).
pub fn times_file(path: &Path) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(".at");
    path.with_file_name(name)
}

/// Notes that the copy of the log at PATH grew to TO at AT_MS: one 16-byte record, `(to, at_ms)` little endian, in
/// `log.at` ([`times_file`]). AT_MS 0 stands for the hub's clock now. This is the one writer of that file.
pub fn note_time(b: &saman::Blocking, path: &Path, to: u64, at_ms: u64) -> std::io::Result<()> {
    use std::io::Write;
    let at_ms = if at_ms == 0 { wall_ms() } else { at_ms };
    let mut record = [0u8; 16];
    record[..8].copy_from_slice(&to.to_le_bytes());
    record[8..].copy_from_slice(&at_ms.to_le_bytes());
    eitri::fs::append(b, times_file(path), true)?.write_all(&record)
}

#[cfg(test)]
pub(super) mod tests {
    use super::super::transport::Channel;
    use super::*;

    /// [D] pure (proof run 9: "the channel ended without bye" named no side): the line of a lost link carries the depth
    /// and age of what the reader had queued, the slowest read and append, and the transport's state.
    #[test]
    fn a_lost_link_names_what_the_hub_saw() {
        let seen = LinkSeen {
            depth: 7,
            oldest_ms: 1500,
            read_ms: 12,
            wait_ms: 340,
            append_ms: 800,
            transport: Some("S (sleeping), wchan poll_schedule_timeout".into()),
        };
        let text = lost_text("the channel ended without bye", &seen);
        assert!(text.starts_with("the channel ended without bye"), "{text}");
        for part in [
            "7 frames queued",
            "oldest 1500 ms",
            "slowest read 12 ms",
            "slowest wait with bytes in hand 340 ms",
            "slowest append 800 ms",
            "transport S (sleeping), wchan poll_schedule_timeout",
        ] {
            assert!(text.contains(part), "{part} not in {text}");
        }
        let none = lost_text("x", &LinkSeen::default());
        assert!(none.contains("transport unknown"), "{none}");
    }

    /// [D] pure (a process table in a temp folder; proof run 9 named no state of the ssh side): the transport's state is
    /// each process whose command line names the master's socket, with its kernel state and wait channel; another
    /// process is not named, and a socket none names gives none.
    #[test]
    fn the_transport_is_read_from_the_process_table() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let put = |pid: &str, argv: &str, state: &str, wchan: &str| {
                let dir = d.path().join(pid);
                eitri::fs::create_dir_all(b, &dir).unwrap();
                for (name, text) in [
                    ("cmdline", argv.to_string()),
                    ("status", format!("Name:\tx\nState:\t{state}\n")),
                    ("wchan", wchan.to_string()),
                ] {
                    eitri::replace_file(b, Path::new(&dir.join(name)), text.as_bytes()).unwrap();
                }
            };
            put(
                "4242",
                "ssh\0-S\0/run/drgnx/r1/master\0host\0",
                "D (disk sleep)",
                "folio_wait_bit",
            );
            put("7", "bash\0", "S (sleeping)", "do_wait");
            let socket = "/run/drgnx/r1/master";
            assert_eq!(
                transport_state(b, d.path(), socket).as_deref(),
                Some("pid 4242 state D (disk sleep), wchan folio_wait_bit")
            );
            assert_eq!(transport_state(b, d.path(), "/run/drgnx/r2/master"), None);
        })
        .unwrap();
    }

    /// [D] pure (real files in a temp folder): a chunk that starts past the copy's end is refused with the copy's length,
    /// typed, so the hub can attach there; a resent chunk keeps its own time in `log.at`, and the bytes are never doubled.
    #[test]
    fn a_gap_is_refused_with_the_copys_length_and_a_resend_keeps_its_time() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let path = d.path().join("log");
            append_timed(b, &path, 0, 100, b"0123456789").unwrap();
            let e = append_timed(b, &path, 20, 200, b"x").unwrap_err();
            let gap = e
                .get_ref()
                .and_then(|g| g.downcast_ref::<LogGap>())
                .expect("the refusal is a LogGap");
            assert_eq!(gap.copy_len, 10);
            // a chunk that overlaps the copy and goes past it adds only the new bytes, with the time it was first read
            let got = append_timed(b, &path, 5, 100, b"56789ABCDE").unwrap();
            assert_eq!((got.from, got.to), (10, 15));
            let text = eitri::fs::read_to_string(b, &path).unwrap();
            assert_eq!(text, "0123456789ABCDE");
            let times = eitri::fs::read(b, times_file(&path)).unwrap();
            assert_eq!(times.len(), 32, "two records");
            assert_eq!(&times[16..24], &15u64.to_le_bytes());
            assert_eq!(&times[24..32], &100u64.to_le_bytes());
        })
        .unwrap();
    }

    /// A reader that holds a place in a runner's session budget until it is dropped, as a transport's session holds
    /// its process and permit.
    pub(in super::super) struct Held<R> {
        inner: R,
        _place: tokio::sync::OwnedSemaphorePermit,
    }

    impl<R> Held<R> {
        pub(in super::super) fn new(inner: R, place: tokio::sync::OwnedSemaphorePermit) -> Held<R> {
            Held {
                inner,
                _place: place,
            }
        }
    }

    impl<R: tokio::io::AsyncRead + Unpin> tokio::io::AsyncRead for Held<R> {
        fn poll_read(
            mut self: std::pin::Pin<&mut Self>,
            cx: &mut std::task::Context<'_>,
            buf: &mut tokio::io::ReadBuf<'_>,
        ) -> std::task::Poll<std::io::Result<()>> {
            std::pin::Pin::new(&mut self.inner).poll_read(cx, buf)
        }
    }

    struct NoRoute;

    impl Route for NoRoute {
        fn log_path(&self, _b: &saman::Blocking, _: &str, _: &JobRef) -> Option<PathBuf> {
            None
        }
    }

    // [D] the cause of a reconnect refused with "sessions are open already" (the org hub, 2026-11-28): a session's
    // channels, and the places in the runner's session budget they hold, are gone once `close` returns, so the dial
    // after it may take them
    #[test]
    fn a_closed_sessions_channels_are_gone_when_close_returns() {
        saman::block_on_current(async move {
            let budget = Arc::new(tokio::sync::Semaphore::new(3));
            let held = || {
                let p = budget.clone().try_acquire_owned().unwrap();
                Box::new(Held::new(tokio::io::empty(), p)) as Reader
            };
            // the control channel stays open until its command, played here, sees the end of its input
            let (rx, far) = tokio::io::duplex(64);
            let (tx, mut input) = tokio::io::duplex(1 << 16);
            let p = budget.clone().try_acquire_owned().unwrap();
            let channels = Channels {
                control: Channel::new(Box::new(tx), Box::new(Held::new(rx, p))),
                bulk_in: Channel::new(Box::new(tokio::io::sink()), held()),
                bulk_out: Channel::new(Box::new(tokio::io::sink()), held()),
            };
            let (events, _heard) = mpsc::unbounded_channel();
            let s = Session::start(
                "r1",
                Default::default(),
                channels,
                Arc::new(NoRoute),
                events,
            );
            assert_eq!(budget.available_permits(), 0, "the session holds all three");
            let command = async move {
                let read = tokio::io::copy(&mut input, &mut tokio::io::sink()).await;
                annall::done(read, "the test's command");
                drop(far);
            };
            let (closed, ()) = tokio::join!(s.close(), command);
            assert_eq!(closed, Closed::Ended);
            assert_eq!(
                budget.available_permits(),
                3,
                "the channels are gone when close returns"
            );
            assert!(s.ended());
        })
    }

    /// A link whose three commands on the runner are played by the test.
    struct Far {
        s: Session,
        /// The input of the control command, and of each bulk one.
        inputs: Vec<tokio::io::DuplexStream>,
        /// The output of each, in the same order: a command ends when its output is dropped.
        outputs: Vec<Option<tokio::io::DuplexStream>>,
        events: mpsc::UnboundedReceiver<LinkEvent>,
    }

    fn far() -> Far {
        let (mut inputs, mut outputs) = (vec![], vec![]);
        let mut channel = || {
            let (tx, input) = tokio::io::duplex(1 << 16);
            let (output, rx) = tokio::io::duplex(1 << 16);
            inputs.push(input);
            outputs.push(Some(output));
            Channel::new(Box::new(tx), Box::new(rx))
        };
        let channels = Channels {
            control: channel(),
            bulk_in: channel(),
            bulk_out: channel(),
        };
        let (tx, events) = mpsc::unbounded_channel();
        let s = Session::start("r1", Default::default(), channels, Arc::new(NoRoute), tx);
        Far {
            s,
            inputs,
            outputs,
            events,
        }
    }

    /// CLOSE does not return while every task of this runtime takes many turns.
    async fn waits<F: Future<Output = Closed>>(close: std::pin::Pin<&mut F>, what: &str) {
        let mut close = close;
        for _ in 0..1000 {
            let early = tokio::select! {
                biased;
                c = close.as_mut() => Some(c),
                () = tokio::task::yield_now() => None,
            };
            assert_eq!(early, None, "{what}");
        }
    }

    // [D] (the desktop and the fleet, December 2026: a step after a close met "no more sessions", and the next `serve` the
    // lock of the old one) sshd counts a session until its command has ended: a close ends the input of all three commands
    // and returns only when each one has ended, whichever is the last. What the runner still says reaches nobody, and a second
    // close at the same time waits as the first does.
    #[test]
    fn a_close_returns_only_when_each_command_has_ended() {
        saman::block_on_current(async move {
            for last in 0..3 {
                let Far {
                    s,
                    inputs,
                    mut outputs,
                    mut events,
                } = far();
                let other = s.clone();
                let (mut one, mut two) = (std::pin::pin!(s.close()), std::pin::pin!(other.close()));
                waits(one.as_mut(), "a close returned with three commands at work").await;
                waits(two.as_mut(), "a second close did not wait").await;
                for mut input in inputs {
                    let mut rest = vec![];
                    let read = input.read_to_end(&mut rest);
                    // real time, only for a failure
                    let read = stund::real::timeout(Duration::from_secs(20), read).await;
                    assert!(read.is_ok(), "a command got no end of its input");
                }
                assert!(s.ended(), "a link that closes takes nothing more");
                let mut w = FrameWriter::new(Vec::new());
                w.write(&Frame::ItemFree { item: "x".into() }).unwrap();
                let said = w.into_inner();
                let out = outputs[0].as_mut().unwrap();
                out.write_all(&said).await.unwrap();
                for i in (0..3).filter(|i| *i != last) {
                    outputs[i] = None;
                }
                waits(one.as_mut(), "a close returned with one command at work").await;
                outputs[last] = None;
                assert_eq!((one.await, two.await), (Closed::Ended, Closed::Ended));
                assert!(events.recv().await.is_none(), "a closed link spoke");
            }
        })
    }

    // [D] virtual clock: a command that hangs holds a close for a bound, and the close names it
    #[cfg(feature = "test-hooks")]
    #[test]
    fn a_close_names_the_command_that_did_not_end_at_its_bound() {
        crate::clock::on_virtual(async {
            for (hangs, name) in [
                (0, "its control session (`serve`)"),
                (1, "its bulk session to the runner"),
                (2, "its bulk session from the runner"),
            ] {
                // the inputs stay open: a link whose writer met a closed one is lost, and its close waits for nothing
                let Far {
                    s,
                    inputs: _inputs,
                    mut outputs,
                    events: _events,
                } = far();
                let close = crate::clock::spawn("test:close", async move { s.close().await });
                crate::clock::barrier().await;
                assert!(
                    !close.is_finished(),
                    "a close returned with three commands at work"
                );
                for i in (0..3).filter(|i| *i != hangs) {
                    outputs[i] = None;
                }
                let last = Duration::from_millis(1);
                crate::clock::advance(SERVE_END - last).await;
                assert!(!close.is_finished(), "a close returned before its bound");
                crate::clock::advance(last).await;
                assert_eq!(close.await.unwrap(), Closed::StillOpen(vec![name]));
            }
        })
    }

    // [D] virtual clock: a runner that went silent may be gone, so no end of its commands comes: after such a loss a close
    // waits for none
    #[cfg(feature = "test-hooks")]
    #[test]
    fn a_close_after_a_silent_loss_waits_for_nothing() {
        crate::clock::on_virtual(async {
            let mut f = far();
            crate::clock::barrier().await;
            crate::clock::advance(forseti::sizing::Link::default().sane().lost()).await;
            let ev = f.events.recv().await;
            assert!(matches!(ev, Some(LinkEvent::Lost { .. })), "{ev:?}");
            let s = f.s.clone();
            let close = crate::clock::spawn("test:close", async move { s.close().await });
            crate::clock::barrier().await;
            assert!(
                close.is_finished(),
                "the close waits for a runner that is gone"
            );
            assert_eq!(close.await.unwrap(), Closed::Ended);
        })
    }

    // [D] virtual clock (the desktop, 2026-12-29: one big frame took 17 s to arrive): a frame whose bytes still come does not
    // lose the link, however long it takes; one that stops in the middle does, at the bound
    #[cfg(feature = "test-hooks")]
    #[test]
    fn a_link_is_lost_by_its_last_byte_and_not_by_its_last_whole_frame() {
        crate::clock::on_virtual(async {
            let mut f = far();
            crate::clock::barrier().await;
            let lost = forseti::sizing::Link::default().sane().lost();
            let most = lost - Duration::from_secs(1);
            let mut w = FrameWriter::new(Vec::new());
            w.write(&Frame::ItemFree { item: "x".into() }).unwrap();
            let bytes = w.into_inner();
            let out = f.outputs[0].as_mut().unwrap();
            for part in bytes.chunks(bytes.len().div_ceil(4)) {
                crate::clock::advance(most).await;
                out.write_all(part).await.unwrap();
                crate::clock::barrier().await;
            }
            let ev = f.events.recv().await;
            assert!(matches!(ev, Some(LinkEvent::Frame { .. })), "{ev:?}");
            // half a frame, and nothing more
            crate::clock::advance(most).await;
            out.write_all(&bytes[..4]).await.unwrap();
            crate::clock::barrier().await;
            crate::clock::advance(most).await;
            assert!(f.events.try_recv().is_err(), "lost before its bound");
            crate::clock::advance(lost - most).await;
            let ev = f.events.recv().await;
            assert!(matches!(ev, Some(LinkEvent::Lost { .. })), "{ev:?}");
        })
    }

    // [D] the org hub's "-6 s off" bench (2026-11-28): the clock is read from the runner's `pong` to the hub's own
    // `ping`, stamped at the pong's receipt. A runner with the hub's clock that answers at once reads as off by at most
    // half the round trip, and exactly that sure; a `ping` from the runner reads no clock
    #[test]
    fn the_clock_is_read_from_the_pong_to_the_hubs_ping() {
        saman::block_on_current(async move {
            let (hub_tx, heard) = tokio::io::duplex(1 << 16);
            let (hub_rx, mut answer) = tokio::io::duplex(1 << 16);
            let c = || Channel::new(Box::new(tokio::io::sink()), Box::new(tokio::io::empty()));
            let channels = Channels {
                control: Channel::new(Box::new(hub_tx), Box::new(hub_rx)),
                bulk_in: c(),
                bulk_out: c(),
            };
            let (events, mut heard_events) = mpsc::unbounded_channel();
            let _s = Session::start(
                "r1",
                Default::default(),
                channels,
                Arc::new(NoRoute),
                events,
            );
            // the hub's first ping, answered with its own time: this runner's clock is the hub's
            let mut lines = BufReader::new(Box::new(heard) as Reader);
            let (at, ms) = loop {
                match read_frame(&mut lines).await.unwrap().expect("a frame") {
                    Frame::Ping { at, ms } => break (at, ms),
                    _ => continue,
                }
            };
            assert!(ms > 0, "the hub's ping carries its clock in ms");
            let mut w = FrameWriter::new(Vec::new());
            w.write(&Frame::Ping {
                at: at + 3600,
                ms: 0,
            })
            .unwrap();
            w.write(&Frame::Pong {
                at,
                ms,
                now_ms: ms,
                slow: None,
                watch: None,
            })
            .unwrap();
            w.write(&Frame::bye("done")).unwrap();
            tokio::io::AsyncWriteExt::write_all(&mut answer, &w.into_inner())
                .await
                .unwrap();
            let mut clocks = vec![];
            while let Some(ev) = heard_events.recv().await {
                match ev {
                    LinkEvent::Clock { skew, .. } => clocks.push(skew),
                    LinkEvent::Bye { .. } => break,
                    _ => {}
                }
            }
            assert_eq!(clocks.len(), 1, "one reading, from the pong: {clocks:?}");
            let s = clocks[0];
            assert_eq!(s.ms, -(s.within_ms as i64), "{s:?}");
            assert!(s.within_ms < 60_000, "{s:?}");
        })
    }

    struct AtPath(PathBuf);

    impl Route for AtPath {
        fn log_path(&self, _b: &saman::Blocking, _: &str, _: &JobRef) -> Option<PathBuf> {
            Some(self.0.clone())
        }
    }

    // [C] handshake (a temp log, the file class held): a log frame is written in the file class. The write waits for a
    // thread as a task, so the link's reader gives its worker back; the frame is logged once the class is free
    #[test]
    fn log_frames_are_written_in_the_fs_class() {
        saman::entry(|b| {
            use saman::blocking::FS;
            let dir = tempfile::tempdir().unwrap();
            let log = dir.path().join("log");
            let rt = saman::Executor::new(1).unwrap();
            let held = raun::hold(&rt.handle(), &FS);
            let (hub_rx, mut answer) = tokio::io::duplex(1 << 16);
            let (events, mut heard) = mpsc::unbounded_channel();
            let _s = rt.block_on(async {
                let c = || Channel::new(Box::new(tokio::io::sink()), Box::new(tokio::io::empty()));
                let channels = Channels {
                    control: Channel::new(Box::new(tokio::io::sink()), Box::new(hub_rx)),
                    bulk_in: c(),
                    bulk_out: c(),
                };
                Session::start(
                    "r1",
                    Default::default(),
                    channels,
                    Arc::new(AtPath(log.clone())),
                    events,
                )
            });
            let r = JobRef {
                job: "j1".into(),
                attempt: 1,
                nonce: hofr::Nonce([7; 16]),
            };
            let mut w = FrameWriter::new(Vec::new());
            w.write(&Frame::Log {
                r,
                offset: 0,
                at_ms: 0,
                bytes: b"hello".to_vec(),
            })
            .unwrap();
            rt.block_on(async {
                AsyncWriteExt::write_all(&mut answer, &w.into_inner())
                    .await
                    .unwrap();
            });
            assert!(
                raun::wait_for(Duration::from_secs(10), || FS.now().waiting >= 1).is_ok(),
                "the write waits for a file thread: {:?}",
                FS.now()
            );
            assert!(
                !eitri::fs::present(b, &log) && heard.try_recv().is_err(),
                "the write went on without the class"
            );
            held.release();
            let mut upto = None;
            assert!(
                raun::wait_for(Duration::from_secs(10), || {
                    if let Ok(LinkEvent::Logged { upto: u, .. }) = heard.try_recv() {
                        upto = Some(u);
                    }
                    upto.is_some()
                })
                .is_ok(),
                "the frame was logged once the class was free"
            );
            assert_eq!(upto, Some(5));
            assert_eq!(eitri::fs::read(b, &log).unwrap(), b"hello");
        })
        .unwrap();
    }

    // [C] handshake (the file class held): a log frame waits for its append, and the reader does not wait with it: a ping
    // that follows it is answered at once, and the events that follow the log keep their order behind it
    #[test]
    fn a_held_log_append_does_not_hold_the_reader() {
        use saman::blocking::FS;
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("log");
        let rt = saman::Executor::new(1).unwrap();
        let held = raun::hold(&rt.handle(), &FS);
        let (hub_rx, mut answer) = tokio::io::duplex(1 << 16);
        let (hub_tx, heard_out) = tokio::io::duplex(1 << 16);
        let (events, mut heard) = mpsc::unbounded_channel();
        let (pongs_tx, mut pongs) = mpsc::unbounded_channel();
        let _s = rt.block_on(async {
            let c = || Channel::new(Box::new(tokio::io::sink()), Box::new(tokio::io::empty()));
            let channels = Channels {
                control: Channel::new(Box::new(hub_tx), Box::new(hub_rx)),
                bulk_in: c(),
                bulk_out: c(),
            };
            let s = Session::start(
                "r1",
                Default::default(),
                channels,
                Arc::new(AtPath(log.clone())),
                events,
            );
            // what the hub writes, read for its pongs
            let mut lines = BufReader::new(Box::new(heard_out) as Reader);
            let _reader = crate::clock::spawn("test:hub-out", async move {
                while let Ok(Some(f)) = read_frame(&mut lines).await {
                    if matches!(f, Frame::Pong { .. }) {
                        annall::done(pongs_tx.send(f), "pongs");
                    }
                }
            });
            s
        });
        let r = JobRef {
            job: "j1".into(),
            attempt: 1,
            nonce: hofr::Nonce([7; 16]),
        };
        let mut w = FrameWriter::new(Vec::new());
        w.write(&Frame::Log {
            r,
            offset: 0,
            at_ms: 0,
            bytes: b"hello".to_vec(),
        })
        .unwrap();
        w.write(&Frame::Ping { at: 1, ms: 0 }).unwrap();
        w.write(&Frame::bye("done")).unwrap();
        rt.block_on(async {
            AsyncWriteExt::write_all(&mut answer, &w.into_inner())
                .await
                .unwrap();
        });
        assert!(
            raun::wait_for(Duration::from_secs(10), || FS.now().waiting >= 1).is_ok(),
            "the append waits for a file thread: {:?}",
            FS.now()
        );
        assert!(
            raun::wait_for(Duration::from_secs(10), || pongs.try_recv().is_ok()).is_ok(),
            "the ping behind the held append was answered"
        );
        assert!(
            heard.try_recv().is_err(),
            "the bye waits behind the append: events keep their order"
        );
        held.release();
        let mut order = vec![];
        assert!(
            raun::wait_for(Duration::from_secs(10), || {
                while let Ok(ev) = heard.try_recv() {
                    order.push(match ev {
                        LinkEvent::Logged { .. } => "logged",
                        LinkEvent::Bye { .. } => "bye",
                        _ => "other",
                    });
                }
                order.len() >= 2
            })
            .is_ok(),
            "both events came: {order:?}"
        );
        assert_eq!(order, ["logged", "bye"]);
    }

    // [D] pure (a file): a chunk sent again is not doubled, a gap is refused, the rest is appended
    #[test]
    fn append_at_writes_only_what_the_copy_lacks() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let log = dir.path().join("log");
            let end = |a: Appended| a.to;
            assert_eq!(end(append_timed(b, &log, 0, 5, b"hello ").unwrap()), 6);
            assert_eq!(end(append_timed(b, &log, 0, 5, b"hello ").unwrap()), 6);
            assert_eq!(end(append_timed(b, &log, 3, 5, b"lo world").unwrap()), 11);
            assert!(append_timed(b, &log, 20, 5, b"gap").is_err());
            assert_eq!(eitri::fs::read(b, &log).unwrap(), b"hello world");
        })
        .unwrap();
    }

    /// The `log.at` records of the log at LOG, as `(to, at_ms)`.
    fn times_of(b: &saman::Blocking, log: &Path) -> Vec<(u64, u64)> {
        eitri::fs::read(b, times_file(log))
            .unwrap_or_default()
            .chunks(16)
            .map(|c| {
                (
                    u64::from_le_bytes(c[..8].try_into().unwrap()),
                    u64::from_le_bytes(c[8..].try_into().unwrap()),
                )
            })
            .collect()
    }

    // [D] pure (a file): each append that gains bytes notes `(to, at_ms)` in `log.at`, in the same call; a chunk sent
    // again gains nothing and notes nothing; an `at_ms` of 0 is the hub's clock
    #[test]
    fn the_hubs_copy_keeps_a_time_for_each_chunk() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let log = dir.path().join("log");
            let before = wall_ms();
            assert_eq!(
                append_timed(b, &log, 0, 1_000, b"one\n").unwrap(),
                Appended {
                    from: 0,
                    to: 4,
                    upto: 4
                }
            );
            assert_eq!(
                append_timed(b, &log, 4, 2_000, b"two\n").unwrap(),
                Appended {
                    from: 4,
                    to: 8,
                    upto: 8
                }
            );
            assert_eq!(
                append_timed(b, &log, 4, 2_500, b"two\n").unwrap(),
                Appended {
                    from: 8,
                    to: 8,
                    upto: 8
                }
            );
            append_timed(b, &log, 8, 0, b"three\n").unwrap();
            let t = times_of(b, &log);
            assert_eq!(t.len(), 3, "{t:?}");
            assert_eq!(&t[..2], &[(4, 1_000), (8, 2_000)]);
            assert_eq!(t[2].0, 14);
            assert!(t[2].1 >= before && t[2].1 <= wall_ms(), "{t:?}");
            assert_eq!(eitri::fs::read(b, &log).unwrap(), b"one\ntwo\nthree\n");
        })
        .unwrap();
    }
}
