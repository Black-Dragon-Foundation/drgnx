//! `serve`'s writes to the hub (serve frame loop design, item 1a): the loop puts each whole frame in a bounded queue,
//! and one writer thread drains it into the link. The loop never waits on the link: a pipe the hub does not read
//! fills the queue, and a full queue is a link fault (the loop ends; the attempts run on in their units), never a wait.
//! The pattern of `kall::outbox`.

use std::io::{self, Write};
use std::sync::mpsc;

use crate::proto::JobRef;

/// How many frames the queue holds. A start value: the proof run measures it (the ledger says so).
pub const FRAMES: usize = 1024;

/// The loop's end of the queue: a [`Write`] whose each `write` is one whole frame ([`crate::proto::FrameWriter`]
/// writes a frame in one write).
pub struct Outbox {
    tx: mpsc::SyncSender<Vec<u8>>,
}

impl Write for Outbox {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        match self.tx.try_send(b.to_vec()) {
            Ok(()) => Ok(b.len()),
            Err(mpsc::TrySendError::Full(_)) => Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                format!("the link's write queue is full ({FRAMES} frames): the hub does not read"),
            )),
            Err(mpsc::TrySendError::Disconnected(_)) => Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "the link's writer ended",
            )),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// What the writer takes next from the [`Slots`].
#[derive(Debug, PartialEq, Eq)]
pub enum Out {
    /// A `ping`, stamped by the writer at write time: MS is the clock of this take.
    Ping { ms: u64 },
    /// A whole frame.
    Bytes(Vec<u8>),
    /// Read LEN bytes of R's log from FROM and send them as a `log` frame stamped AT_MS: the clock of the take that
    /// first sent these bytes, whatever the clock of a resend.
    Log {
        r: JobRef,
        from: u64,
        len: u64,
        at_ms: u64,
    },
}

/// One attempt's log slot: a cursor into its log file, never its bytes.
struct LogSlot {
    r: JobRef,
    /// The log's length now.
    len: u64,
    /// The next byte to send.
    sent: u64,
    /// The bytes the hub holds (its `Logged`), or the offset it attached at.
    acked: u64,
    /// The clock of the take that first sent the chunk that starts at each offset: a resend keeps it.
    stamps: std::collections::BTreeMap<u64, u64>,
}

/// The level-triggered outbox.
///
/// One slot per state kind and one per (attempt, log): a newer state replaces an older one of its kind, and a log slot is
/// a cursor into the attempt's log file, never its bytes. Events never merge and never wait. The writer takes events,
/// then a ping, then state, then logs; a log goes out only while its unacked bytes are under the window (the hub's
/// `Logged{upto}` is the ack). The size is bounded by the number of attempts and kinds. Nothing in it survives a
/// restart: a new `serve` has no slot until the hub attaches (at the length of its own copy) and a log grows.
pub struct Slots {
    window: u64,
    chunk: u64,
    events: std::collections::VecDeque<Vec<u8>>,
    ping: bool,
    states: std::collections::BTreeMap<&'static str, Vec<u8>>,
    logs: std::collections::BTreeMap<(String, u32, [u8; 16]), LogSlot>,
}

impl Slots {
    /// Slots with a credit WINDOW (bytes) and logs sent CHUNK bytes at a time.
    pub fn new(window: u64, chunk: u64) -> Slots {
        Slots {
            window,
            chunk,
            events: std::collections::VecDeque::new(),
            ping: false,
            states: std::collections::BTreeMap::new(),
            logs: std::collections::BTreeMap::new(),
        }
    }

    /// An event: kept as it is, in order, never merged.
    pub fn put_event(&mut self, bytes: Vec<u8>) {
        self.events.push_back(bytes);
    }

    /// The state of KIND: replaces the one before it that was not written yet.
    pub fn put_state(&mut self, kind: &'static str, bytes: Vec<u8>) {
        self.states.insert(kind, bytes);
    }

    /// A `ping` is due: written once, stamped when it is written.
    pub fn put_ping(&mut self) {
        self.ping = true;
    }

    fn slot(&mut self, r: &JobRef) -> &mut LogSlot {
        self.logs
            .entry((r.job.clone(), r.attempt, r.nonce.0))
            .or_insert_with(|| LogSlot {
                r: r.clone(),
                len: 0,
                sent: 0,
                acked: 0,
                stamps: std::collections::BTreeMap::new(),
            })
    }

    /// R's log is LEN bytes long now.
    pub fn log_grew(&mut self, r: &JobRef, len: u64) {
        let s = self.slot(r);
        s.len = s.len.max(len);
    }

    /// The hub attached to R at OFFSET (the length of its own copy): the log is sent from there, the window starts there.
    /// LEN is the log's length now.
    pub fn attach(&mut self, r: &JobRef, offset: u64, len: u64) {
        let s = self.slot(r);
        s.len = len;
        s.sent = offset;
        s.acked = offset;
    }

    /// The hub holds R's log up to UPTO (its `Logged`): the window opens.
    pub fn acked(&mut self, r: &JobRef, upto: u64) {
        let s = self.slot(r);
        s.acked = s.acked.max(upto);
    }

    /// What the writer takes now (NOW_MS: its clock); none when nothing is due or every log waits for credit.
    pub fn next(&mut self, now_ms: u64) -> Option<Out> {
        if let Some(e) = self.events.pop_front() {
            return Some(Out::Bytes(e));
        }
        if std::mem::take(&mut self.ping) {
            return Some(Out::Ping { ms: now_ms });
        }
        if let Some(kind) = self.states.keys().next().copied() {
            return self.states.remove(kind).map(Out::Bytes);
        }
        let (window, chunk) = (self.window, self.chunk.max(1));
        for s in self.logs.values_mut() {
            if s.sent >= s.len || s.sent.saturating_sub(s.acked) >= window {
                continue;
            }
            let from = s.sent;
            let len = chunk.min(s.len - from);
            s.sent = from + len;
            let at_ms = *s.stamps.entry(from).or_insert(now_ms);
            return Some(Out::Log {
                r: s.r.clone(),
                from,
                len,
                at_ms,
            });
        }
        None
    }

    /// The slots held now (events waiting, state kinds, pings, attempts with a log slot).
    pub fn len(&self) -> usize {
        self.events.len() + self.states.len() + usize::from(self.ping) + self.logs.len()
    }

    /// Whether nothing is held.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// The writer thread over W, with a queue of FRAMES frames: the loop's end, and the thread (joined at the end of
/// `serve`: it writes out what is queued, or ends at the link's first write error).
pub fn start<W: Write + Send + 'static>(
    w: W,
    frames: usize,
) -> villa::Result<(Outbox, std::thread::JoinHandle<()>)> {
    let (tx, rx) = mpsc::sync_channel::<Vec<u8>>(frames);
    let writer = saman::spawn_thread("serve-write", move |_b| {
        let mut w = w;
        for frame in rx {
            if let Err(e) = w.write_all(&frame).and_then(|()| w.flush()) {
                annall::eline!("sleipnir serve: the channel: {e}");
                return;
            }
        }
    })?;
    Ok((Outbox { tx }, writer))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proto::Nonce;

    const MIB: u64 = 1 << 20;

    fn r(job: &str) -> JobRef {
        JobRef {
            job: job.into(),
            attempt: 1,
            nonce: Nonce([1; 16]),
        }
    }

    fn drain(s: &mut Slots, now: u64) -> Vec<Out> {
        std::iter::from_fn(|| s.next(now)).collect()
    }

    /// A log take of JOB: LEN bytes from FROM, first sent at AT_MS.
    fn log(job: &str, from: u64, len: u64, at_ms: u64) -> Out {
        Out::Log {
            r: r(job),
            from,
            len,
            at_ms,
        }
    }

    /// [D] pure: a state of one kind replaces the one before it that was not written; events never merge, come first, and
    /// a ping is written once, stamped at the write.
    #[test]
    fn state_replaces_state_events_never_merge_and_a_ping_is_stamped_at_the_write() {
        let mut s = Slots::new(4 * MIB, MIB);
        s.put_state("telemetry", b"t1".to_vec());
        s.put_ping();
        s.put_event(b"done".to_vec());
        s.put_state("telemetry", b"t2".to_vec());
        s.put_ping();
        s.put_event(b"done".to_vec());
        s.put_state("idle", b"i".to_vec());
        assert_eq!(
            drain(&mut s, 5000),
            vec![
                Out::Bytes(b"done".to_vec()),
                Out::Bytes(b"done".to_vec()),
                Out::Ping { ms: 5000 },
                Out::Bytes(b"i".to_vec()),
                Out::Bytes(b"t2".to_vec()),
            ]
        );
        assert!(s.is_empty());
    }

    /// [D] pure: a flood of state and log growth holds a slot for each kind and each attempt, nothing more.
    #[test]
    fn the_size_is_bounded_by_the_attempts_and_the_kinds() {
        let mut s = Slots::new(4 * MIB, MIB);
        for i in 0..10_000u64 {
            for kind in ["telemetry", "idle", "disk"] {
                s.put_state(kind, i.to_le_bytes().to_vec());
            }
            s.put_ping();
            for job in ["a", "b", "c", "d", "e"] {
                s.log_grew(&r(job), i * 10);
            }
        }
        // 3 state kinds, 1 ping, 5 log cursors
        assert_eq!(s.len(), 9);
    }

    /// [D] pure: a log goes out a chunk at a time while its unacked bytes are under the window; a full window stops the
    /// log and never an event; the hub's ack opens it.
    #[test]
    fn a_log_waits_for_credit_and_an_event_does_not() {
        let mut s = Slots::new(4 * MIB, MIB);
        s.log_grew(&r("a"), 10 * MIB);
        let sent = drain(&mut s, 1);
        assert_eq!(
            sent,
            (0..4)
                .map(|i| log("a", i * MIB, MIB, 1))
                .collect::<Vec<_>>(),
            "four chunks fill the window"
        );
        s.put_event(b"done".to_vec());
        assert_eq!(drain(&mut s, 2), vec![Out::Bytes(b"done".to_vec())]);
        s.acked(&r("a"), 2 * MIB);
        assert_eq!(
            drain(&mut s, 3),
            vec![log("a", 4 * MIB, MIB, 3), log("a", 5 * MIB, MIB, 3)]
        );
    }

    /// [D] pure: a chunk sent again after an attach goes with the time of its first send, so the hub's copy keeps
    /// the time the runner read it.
    #[test]
    fn a_resent_chunk_keeps_its_first_time() {
        let mut s = Slots::new(4 * MIB, MIB);
        s.log_grew(&r("a"), 2 * MIB);
        assert_eq!(
            drain(&mut s, 10),
            vec![log("a", 0, MIB, 10), log("a", MIB, MIB, 10)]
        );
        // the hub lost its copy past the first chunk and attaches there
        s.attach(&r("a"), MIB, 3 * MIB);
        s.log_grew(&r("a"), 3 * MIB);
        assert_eq!(
            drain(&mut s, 99),
            vec![log("a", MIB, MIB, 10), log("a", 2 * MIB, MIB, 99)]
        );
    }

    /// [D] pure: the last chunk ends at the log's length, and the next growth goes on from there.
    #[test]
    fn a_log_chunk_ends_at_the_logs_length() {
        let mut s = Slots::new(4 * MIB, MIB);
        s.log_grew(&r("a"), 100);
        assert_eq!(drain(&mut s, 1), vec![log("a", 0, 100, 1)]);
        s.log_grew(&r("a"), 150);
        assert_eq!(drain(&mut s, 2), vec![log("a", 100, 50, 2)]);
    }

    /// [D] pure (the restart story): a new `serve` holds no slot; the hub's attach at its own copy's length starts the
    /// log there with a window of its own, whatever a serve before it had sent. A hub that restarts attaches at the
    /// length of its copy on its disk the same way.
    #[test]
    fn an_attach_starts_the_log_and_its_window_at_the_hubs_copy() {
        let mut s = Slots::new(4 * MIB, MIB);
        assert!(s.is_empty(), "a new serve holds nothing");
        s.attach(&r("a"), 3 * MIB, 10 * MIB);
        let sent = drain(&mut s, 1);
        assert_eq!(sent.len(), 4, "a window from the attach");
        assert_eq!(sent[0], log("a", 3 * MIB, MIB, 1));
        // attaching again at the same copy starts over from it
        s.attach(&r("a"), 3 * MIB, 10 * MIB);
        assert_eq!(drain(&mut s, 2).len(), 4);
    }
}
