//! The control plane (docs/develop/hub.md, "The control plane"): a thread of its own, `hub-control`, with a second
//! socket, `hub-HASH.ctl.sock`, so that `ping`, `status`, `stop`, `restart`, `stacks` and `health` answer while the
//! hub's runtime is blocked (the runtime has two workers, and one blocking call on each stalls the main socket).
//!
//! The thread owns:
//! - the socket and its clients ([`serve`]): non-blocking, at most [`runstav::control::MAX_CLIENTS`], one line each;
//! - the watchdog ([`watch`]): it reads the beats (`saman::beat`: the canaries, the accept loop, the queue's owner thread,
//!   its own) and decides, with pure rules, to dump, to tell the user, and to hold the systemd ping;
//! - the systemd side ([`notify`], [`hangs`]): `READY=1`, `WATCHDOG=1`, `STOPPING=1`, and the count of restarts a hang
//!   caused, so that a hub that hangs at each start is not restarted for ever;
//! - the forced end ([`forced`]): a stop that did not end in [`forced::STOP_WITHIN`] drains the store threads, ends the
//!   process groups the hub started and exits.
//!
//! It never uses the runtime, a tokio lock or the hub's stores: it reads atomics ([`Published`], the beats) and writes
//! its own log through a lossy channel ([`Log`]). A panic in its loop ends the process with 70: a hub without its
//! control plane is not one that systemd should keep.

pub use kvedja::control::client;
pub mod forced;
pub mod hangs;
pub use kvedja::control::mcp;
pub mod notify;
pub mod serve;
pub mod watch;

#[cfg(test)]
mod tests;

use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{Sender, SyncSender, sync_channel};
use std::sync::{Arc, Mutex};
use stofn::exit::Exit;
use tokio::sync::Notify;

pub use forced::Drain;

/// The hub's one stop request: `stop`, `restart`, restart-when-idle and the control socket all ask here, and the accept
/// loop ends on it ([`Stop::stopped`]).
#[derive(Default)]
pub struct Stop {
    notify: Notify,
    /// 0: not asked; 1: a stop; 2: a restart (it stays a restart once asked).
    asked: AtomicU8,
    /// Test hooks (`--test-ignore-shutdown`): the control socket's `stop` is answered and ignored.
    #[cfg(feature = "test-hooks")]
    ignore_control_stop: AtomicBool,
    /// Test hooks (`--test-hold-store`): the stop's clock does not force the end ([`Stop::hold_the_clock`]).
    #[cfg(feature = "test-hooks")]
    clock_held: AtomicBool,
    /// The forced end is asked for now, with its stall record ([`Stop::force`]): the control thread ends the process at
    /// its next turn, not after [`forced::STOP_WITHIN`].
    forced: std::sync::Mutex<Option<String>>,
}

impl Stop {
    pub fn new() -> Stop {
        Stop::default()
    }

    /// [`Stop::ask`] for a `stop` of the control socket.
    pub fn ask_by_control(&self, restart: bool) {
        #[cfg(feature = "test-hooks")]
        if self.ignore_control_stop.load(Ordering::Relaxed) {
            return;
        }
        self.ask(restart);
    }

    /// Test hooks: the control socket's `stop` is answered and ignored, so the CLI's `stop` reaches its signal.
    #[cfg(feature = "test-hooks")]
    pub fn ignore_control_stop(&self) {
        self.ignore_control_stop.store(true, Ordering::Relaxed);
    }

    /// Test hooks (`--test-hold-store`): the hub's end is held on purpose until a signal the test sends, so the stop's
    /// clock ([`forced::STOP_WITHIN`], real time) never forces it: a test that waits on events never races that clock.
    #[cfg(feature = "test-hooks")]
    pub fn hold_the_clock(&self) {
        self.clock_held.store(true, Ordering::Relaxed);
    }

    /// Whether the stop's clock may force the end (always, outside a test that holds the end on purpose).
    pub fn clock_forces(&self) -> bool {
        #[cfg(feature = "test-hooks")]
        {
            !self.clock_held.load(Ordering::Relaxed)
        }
        #[cfg(not(feature = "test-hooks"))]
        {
            true
        }
    }

    /// Ask the hub to end: with exit 75 when RESTART, else 0. A restart asked once stays a restart.
    pub fn ask(&self, restart: bool) {
        if restart {
            self.asked.store(2, Ordering::SeqCst);
        } else {
            // a stop never takes back a restart
            self.asked.fetch_max(1, Ordering::SeqCst);
        }
        self.notify.notify_one();
    }

    /// The forced end at once, for RECORD (the stall record: what is stuck, and since when): a restart. A part of the hub
    /// that cannot end in order asks for it (`jobs.db`'s writer stuck past its close's bound); the control thread writes
    /// the record and ends the process, and the hub's lock goes with the process only.
    pub fn force(&self, record: String) {
        saman::lock(&self.forced).get_or_insert(record);
        self.ask(true);
    }

    /// The stall record of the forced end asked for ([`Stop::force`]), if one is.
    pub fn forced(&self) -> Option<String> {
        saman::lock(&self.forced).clone()
    }

    /// Whether a stop is asked for now, and whether it is a restart.
    pub fn asked(&self) -> Option<bool> {
        match self.asked.load(Ordering::SeqCst) {
            0 => None,
            2 => Some(true),
            _ => Some(false),
        }
    }

    /// Wait until [`Stop::ask`]: how the hub should end.
    pub async fn stopped(&self) -> Exit {
        self.notify.notified().await;
        if self.asked() == Some(true) {
            Exit::Restart
        } else {
            Exit::Stopped
        }
    }
}

/// What the owners write and `status` reads: atomics only, no lock, so it answers when the owners are stuck.
pub struct Published {
    pub pid: u32,
    pub build: &'static str,
    pub started: stund::real::Instant,
    /// The main socket listens (set by [`Control::ready`]).
    pub ready: AtomicBool,
    /// The stop began.
    pub stopping: AtomicBool,
    /// The runners queue's mailbox depth, written by the hub once a second.
    pub queue: AtomicUsize,
    /// The agent sessions the hub holds, written by the hub once a second.
    pub sessions: AtomicUsize,
    /// The job store's batches that wait for `jobs.db`'s writer, and the age of the oldest, written with `queue`.
    pub writer_depth: AtomicU64,
    pub writer_age_ms: AtomicU64,
    /// The open descriptors and the limit, written by the control thread once a second.
    pub fds: AtomicUsize,
    pub fd_limit: AtomicU64,
    /// When `queue` and `sessions` were written, in ms after `started` (0: never).
    pub published_ms: AtomicU64,
}

impl Published {
    pub fn new(build: &'static str) -> Arc<Published> {
        Arc::new(Published {
            pid: std::process::id(),
            build,
            started: stund::real::instant(),
            ready: AtomicBool::new(false),
            stopping: AtomicBool::new(false),
            queue: AtomicUsize::new(0),
            sessions: AtomicUsize::new(0),
            writer_depth: AtomicU64::new(0),
            writer_age_ms: AtomicU64::new(0),
            fds: AtomicUsize::new(0),
            fd_limit: AtomicU64::new(0),
            published_ms: AtomicU64::new(0),
        })
    }

    /// How far `jobs.db`'s writer is behind the queue's owner: DEPTH batches wait, the oldest for AGE_MS.
    pub fn publish_writer(&self, depth: u64, age_ms: u64) {
        self.writer_depth.store(depth, Ordering::Relaxed);
        self.writer_age_ms.store(age_ms, Ordering::Relaxed);
    }

    /// The hub's once-a-second numbers: the queue's depth and the session count.
    pub fn publish(&self, queue: usize, sessions: usize) {
        self.queue.store(queue, Ordering::Relaxed);
        self.sessions.store(sessions, Ordering::Relaxed);
        let ms = u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX);
        self.published_ms.store(ms.max(1), Ordering::Relaxed);
    }
}

/// The control thread's log: a bounded channel with `try_send` (a full channel drops the line and counts it), written to
/// `tracing` by a thread of its own, so the control thread never waits on the log.
#[derive(Clone)]
pub struct Log {
    tx: SyncSender<(u8, String)>,
    dropped: Arc<AtomicU64>,
    /// Lines the channel took, and lines the thread has passed to `tracing`: [`Log::drain`] waits until they are equal.
    sent: Arc<AtomicU64>,
    passed: Arc<AtomicU64>,
    /// The thread tells each line it passed (a place of one: a full channel means a waiter is told already).
    wake: Arc<Mutex<std::sync::mpsc::Receiver<()>>>,
}

impl Log {
    fn start() -> Log {
        let (tx, rx) = sync_channel::<(u8, String)>(256);
        let (told, wake) = sync_channel::<()>(1);
        let dropped = Arc::new(AtomicU64::new(0));
        let (sent, passed) = (Arc::new(AtomicU64::new(0)), Arc::new(AtomicU64::new(0)));
        let thread_passed = passed.clone();
        let spawned = saman::spawn_thread("hub-control-log", move |b| {
            while let Ok((level, line)) = saman::recv(b, &rx) {
                match level {
                    0 => tracing::debug!("control: {line}"),
                    1 => tracing::info!("control: {line}"),
                    2 => tracing::warn!("control: {line}"),
                    _ => tracing::error!("control: {line}"),
                }
                thread_passed.fetch_add(1, Ordering::SeqCst);
                match told.try_send(()) {
                    Ok(()) | Err(_) => {}
                }
            }
        });
        if let Err(e) = spawned {
            tracing::warn!("the control log thread did not start: {e}");
        }
        Log {
            tx,
            dropped,
            sent,
            passed,
            wake: Arc::new(Mutex::new(wake)),
        }
    }

    fn send(&self, level: u8, line: String) {
        if self.tx.try_send((level, line)).is_ok() {
            self.sent.fetch_add(1, Ordering::SeqCst);
        } else {
            self.dropped.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Waits until the log thread has passed every line sent so far to `tracing` (the wait is for its tell of each line;
    /// its bound only holds a thread that does not answer). The forced end calls this before the process ends.
    pub fn drain(&self, b: &saman::Blocking) {
        let end = crate::clock::real_now() + annall::daily::FLUSH_WITHIN;
        while self.passed.load(Ordering::SeqCst) < self.sent.load(Ordering::SeqCst) {
            let left = end.saturating_duration_since(crate::clock::real_now());
            if left.is_zero() {
                break;
            }
            match saman::recv_timeout(b, &saman::lock(&self.wake), left) {
                Ok(()) | Err(_) => {}
            }
        }
    }

    pub fn debug(&self, line: String) {
        self.send(0, line);
    }
    pub fn info(&self, line: String) {
        self.send(1, line);
    }
    pub fn warn(&self, line: String) {
        self.send(2, line);
    }
    pub fn error(&self, line: String) {
        self.send(3, line);
    }

    /// How many lines were dropped because the log thread was behind.
    pub fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }
}

/// The running control plane: held by the server's run.
pub struct Control {
    path: PathBuf,
    published: Arc<Published>,
    notifier: Arc<notify::Notifier>,
    drains: Sender<Drain>,
    notices: Mutex<Option<tokio::sync::mpsc::Receiver<Value>>>,
    test_panic: Arc<AtomicBool>,
}

/// Start the control thread: the socket bound beside SOCKET (`runstav::paths::ctl_path`), HANGS counted in STATE_DIR.
/// Call it right after the lock, before anything slow, so a hub that stalls at its start is watched too. LAUNCHD: launchd
/// supervises the hub, which has no watchdog ping: a stall that lasts is ended by the hub itself ([`watch::Watch::launchd`]).
pub fn start(
    b: &saman::Blocking,
    socket: &Path,
    state_dir: &Path,
    stop: Arc<Stop>,
    published: Arc<Published>,
    launchd: bool,
) -> villa::Result<Control> {
    serve::start(
        b,
        socket,
        state_dir,
        stop,
        published,
        launchd,
        notify::Notifier::from_env(),
    )
}

impl Control {
    /// The control socket's path.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The main socket listens: `READY=1` to the service manager, and `status` says so.
    pub fn ready(&self) {
        self.published.ready.store(true, Ordering::Relaxed);
        self.notifier.send("READY=1");
    }

    /// A store thread the forced end drains: added once the store is open (the stores open after the lock).
    pub fn add_drain(&self, drain: Drain) {
        if self.drains.send(drain).is_err() {
            tracing::warn!(
                "the control thread ended: a store thread is not drained by the forced end"
            );
        }
    }

    /// The notices the watchdog raises, once: the runtime task `control:notices` reads them.
    pub fn take_notices(&self) -> Option<tokio::sync::mpsc::Receiver<Value>> {
        saman::lock(&self.notices).take()
    }

    /// `--test-control-panic` (test-hooks): the control loop panics at its next turn.
    pub fn test_panic(&self) {
        self.test_panic.store(true, Ordering::SeqCst);
    }

    /// The control socket removed, at the hub's end.
    pub fn remove_socket(&self, b: &saman::Blocking) {
        match eitri::fs::remove_file(b, &self.path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                tracing::warn!("cannot remove {}: {e}", self.path.display());
            }
            _ => {}
        }
    }
}
