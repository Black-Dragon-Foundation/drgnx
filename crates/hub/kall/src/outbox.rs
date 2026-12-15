//! The lines waiting for one client (design 4.1, 5.3): a queue that drops a client that stopped reading (16 MiB queued,
//! or 10 s without the write making progress), so one stopped client never stalls another.  The queue and the choice
//! between reading and stopping are a pure core ([`crate::pure`], tested in every order); the connection's shell
//! (`ratatoskr`'s `conn`) does the I/O and feeds the core every event through the methods here.

use crate::pure::{ConnCore, ConnEffect, ConnEvent};
use runstav::line;
use runstav::wire::Event;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{Notify, watch};

/// A client is dropped when more than this is queued for it (bytes, the line being written included).
pub const MAX_QUEUED: usize = 16 << 20;

/// A client is dropped when a write to it makes no progress for this long.
pub const STUCK_AFTER: Duration = Duration::from_secs(10);

/// The test-hooks sequencer's seam: a write outside a serving step is held by it (`Ok`: taken), or handed back (`Err`:
/// push it now).
#[cfg(feature = "test-hooks")]
pub type Hold = fn(conn: u64, line: Arc<str>) -> Result<(), Arc<str>>;

#[cfg(feature = "test-hooks")]
static HOLD: std::sync::OnceLock<Hold> = std::sync::OnceLock::new();

/// From now on every [`Outbox::push`] is offered to HOLD first (the sequencer installs itself once, before any
/// connection).  Once.
#[cfg(feature = "test-hooks")]
pub fn set_hold(hold: Hold) {
    HOLD.get_or_init(|| hold);
}

/// The lines waiting for one client.  Pushing never waits: a line that would put more than [`MAX_QUEUED`] in the
/// queue closes the connection instead.
pub struct Outbox {
    conn: u64,
    queue: Mutex<Queue>,
    wake: Notify,
    /// A line was written, or the queue dropped: what [`Outbox::flushed`] waits on.
    drained: Notify,
    closed: watch::Sender<bool>,
}

/// The core, and the lines its queue counts.
struct Queue {
    core: ConnCore,
    lines: VecDeque<Arc<str>>,
    /// Every event fed to the core, in order (tests: the shell's edges).
    #[cfg(any(test, feature = "test-hooks"))]
    events: Vec<ConnEvent>,
}

impl Queue {
    /// EV through the core; LINE, if the core queues it, joins the lines, which follow its effects.
    fn step(&mut self, ev: ConnEvent, line: Option<Arc<str>>) -> Vec<ConnEffect> {
        #[cfg(any(test, feature = "test-hooks"))]
        self.events.push(ev);
        let effects = self.core.step(ev);
        for e in &effects {
            match e {
                ConnEffect::Queue => self.lines.extend(line.clone()),
                ConnEffect::Drop => self.lines.clear(),
                ConnEffect::Pop => {
                    self.lines.pop_front();
                }
                ConnEffect::Refuse | ConnEffect::Log | ConnEffect::Serve | ConnEffect::Skip => {}
            }
        }
        effects
    }
}

impl Outbox {
    pub fn new(conn: u64) -> Outbox {
        Outbox {
            conn,
            queue: Mutex::new(Queue {
                core: ConnCore::new(),
                lines: VecDeque::new(),
                #[cfg(any(test, feature = "test-hooks"))]
                events: Vec::new(),
            }),
            wake: Notify::new(),
            drained: Notify::new(),
            closed: watch::channel(false).0,
        }
    }

    /// Queue LINE (with its newline); false when the connection is closed, or is closed now for being over the limit.
    /// Under the test-hooks sequencer a push outside a serving step is held (and true) until the sequencer releases it.
    pub fn push(&self, line: Arc<str>) -> bool {
        #[cfg(feature = "test-hooks")]
        let line = match HOLD.get() {
            Some(hold) => match hold(self.conn, line) {
                Ok(()) => return true,
                Err(line) => line,
            },
            None => line,
        };
        self.push_now(line)
    }

    /// [`Outbox::push`] at once, whatever step this is.
    pub fn push_now(&self, line: Arc<str>) -> bool {
        let len = line.len();
        self.step_with(
            ConnEvent::Push { len },
            "dropped a client that stopped reading: queued over 16 MiB",
            Some(line),
        )
        .contains(&ConnEffect::Queue)
    }

    /// Bytes queued for this client and not yet written (a producer that can drop an event asks before it pushes).
    pub fn queued_bytes(&self) -> usize {
        self.lock().core.queued_bytes()
    }

    /// Close the connection now (logged once, with WHY): nothing more is written, and its lines are no longer read.
    pub fn close(&self, why: &str) {
        self.step(ConnEvent::Close, why);
    }

    /// The client left (its socket refused a write): nothing more is written, but the lines it sent before it left are
    /// still read and served, to its end of file: a CLI that sends `exec/stop` as it exits, behind calls whose answers
    /// it no longer reads, still has its job stopped.  Logged once, with WHY.
    pub fn gone(&self, why: &str) {
        self.step(ConnEvent::WriteRefused, why);
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Queue> {
        saman::lock(&self.queue)
    }

    /// EV through the core (WHY logged if it is the connection's first close).
    fn step(&self, ev: ConnEvent, why: &str) -> Vec<ConnEffect> {
        self.step_with(ev, why, None)
    }

    fn step_with(&self, ev: ConnEvent, why: &str, line: Option<Arc<str>>) -> Vec<ConnEffect> {
        let mut q = self.lock();
        let effects = q.step(ev, line);
        let closed = q.core.closed();
        drop(q);
        if effects.contains(&ConnEffect::Log) {
            tracing::info!(conn = self.conn, "{why}");
        }
        if effects.contains(&ConnEffect::Drop) || effects.contains(&ConnEffect::Pop) {
            self.drained.notify_waiters();
        }
        // the reader's choice: its socket, or this close
        if closed {
            self.closed
                .send_if_modified(|c| !std::mem::replace(c, true));
        }
        self.wake.notify_one();
        effects
    }

    /// Is the line just read served (true), or has reading stopped?
    pub fn line_read(&self) -> bool {
        self.step(ConnEvent::LineRead, "") == [ConnEffect::Serve]
    }

    /// Are the client's lines still read?
    pub fn reading(&self) -> bool {
        self.lock().core.reading()
    }

    /// Reading the client's socket failed (logged once, with WHY).
    pub fn read_error(&self, why: &str) {
        self.step(ConnEvent::ReadError, why);
    }

    /// A write made no progress for [`STUCK_AFTER`] (logged once, with WHY).
    pub fn stuck(&self, why: &str) {
        self.step(ConnEvent::WriteStuck, why);
    }

    /// The connection is MCP's from its next byte: no more lines are read; the writer ends after what is queued.
    pub fn attached(&self) {
        self.step(ConnEvent::Attach, "");
    }

    /// Whether the queue finished and was written whole, never closed (the writer's end: the write half is handed on).
    pub fn whole(&self) -> bool {
        self.lock().core.whole()
    }

    /// Every event fed to the core so far (tests).
    #[cfg(any(test, feature = "test-hooks"))]
    pub fn events(&self) -> Vec<ConnEvent> {
        self.lock().events.clone()
    }

    /// Wait until fewer than LIMIT bytes are queued (or the connection closed). Woken by each write, never by polling: a
    /// producer whose event was dropped for a backed-up queue tries again when this returns.
    pub async fn below(&self, limit: usize) {
        loop {
            let note = self.drained.notified();
            let mut note = std::pin::pin!(note);
            note.as_mut().enable();
            if self.lock().core.queued_bytes() < limit {
                return;
            }
            note.await;
        }
    }

    /// Wait until everything queued so far is written (or the connection closed), at most WITHIN on the hub's clock.
    /// Woken by each write, never by polling: on the virtual clock a poll's sleep would wait for an advance.
    pub async fn flushed(&self, within: Duration) {
        annall::done(
            eykt::clock::timeout(within, async {
                loop {
                    let note = self.drained.notified();
                    let mut note = std::pin::pin!(note);
                    note.as_mut().enable();
                    if self.lock().core.queued_bytes() == 0 {
                        return;
                    }
                    note.await;
                }
            })
            .await,
            "clock::timeout",
        );
    }

    /// What is queued, taken (tests: an outbox without a writer).
    #[cfg(any(test, feature = "test-hooks"))]
    pub fn take_lines(&self) -> Vec<Arc<str>> {
        let mut q = self.lock();
        let mut taken = Vec::new();
        while let Some(l) = q.lines.front().cloned() {
            q.step(ConnEvent::Written { len: l.len() }, None);
            taken.push(l);
        }
        taken
    }

    /// The client's end of file: no more lines; the writer ends after what is queued.
    pub fn finish(&self) {
        self.step(ConnEvent::ClientEof, "");
    }

    /// Resolves once the connection is closed.
    pub async fn closed(&self) {
        let mut rx = self.closed.subscribe();
        annall::done(rx.wait_for(|c| *c).await, "conn");
    }

    /// The line to write next (left queued until written); none when the writer is to end.
    pub async fn next(&self) -> Option<Arc<str>> {
        loop {
            {
                let q = self.lock();
                if !q.core.writing() {
                    return None;
                }
                if let Some(l) = q.lines.front() {
                    return Some(l.clone());
                }
            }
            self.wake.notified().await;
        }
    }

    /// The writer wrote LEN bytes of the line at the front.
    pub fn written(&self, len: usize) {
        self.step(ConnEvent::Written { len }, "");
    }

    /// EVENT with DATA on this connection only; an event over 16 MiB is not sent (logged).
    pub fn event(&self, event: &str, data: serde_json::Value) {
        let text = serde_json::to_string(&Event {
            event: event.into(),
            data,
        })
        .expect("an event serializes");
        if text.len() > line::MAX_HUB_LINE {
            tracing::warn!(
                conn = self.conn,
                event,
                bytes = text.len(),
                "an event over 16 MiB was not sent"
            );
            return;
        }
        self.push(format!("{text}\n").into());
    }
}
