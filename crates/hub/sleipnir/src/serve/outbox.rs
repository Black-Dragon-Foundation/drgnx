//! `serve`'s writes to the hub (serve frame loop design, item 1a): the loop puts each whole frame in a bounded queue,
//! and one writer thread drains it into the link. The loop never waits on the link: a pipe the hub does not read
//! fills the queue, and a full queue is a link fault (the loop ends; the attempts run on in their units), never a wait.
//! The pattern of `kall::outbox`.
//!
//! Two lanes keep the queue from filling with what only the latest of matters. A frame that is a level (`ready`: the
//! machine as it is now) or a clock (`ping`) goes into [`Slots`], one slot for each kind: a newer one replaces an older
//! one the writer did not write yet, and a `ping` is stamped when the writer writes it, not when it was asked for. Every
//! other frame is an event and is queued in order. A log is never queued past its credit ([`room`]): the hub's
//! `logged` frame is the ack, so an attempt's unacked log bytes are at most [`CREDIT_WINDOW`] and a hub that is slow
//! to read slows the logs, never the pings and events.

use std::collections::BTreeMap;
use std::io::{self, Write};
use std::sync::{Arc, Mutex, mpsc};

use crate::proto::{Frame, FrameWriter};

/// How many frames the queue holds. A start value: the proof run measures it (the ledger says so).
pub const FRAMES: usize = 1024;

/// How many bytes of one attempt's log may be sent and not yet acknowledged by the hub's `logged` frame (HTTP/2's flow
/// control window): four chunks of the largest size.
pub const CREDIT_WINDOW: u64 = 4 << 20;

/// The bytes of credit left to an attempt's log: WINDOW less what was SENT past what the hub ACKED. The hub's attach
/// (at the length of its own copy) sets both to that length, so a restarted hub or `serve` starts with the whole window.
pub fn room(window: u64, sent: u64, acked: u64) -> u64 {
    window.saturating_sub(sent.saturating_sub(acked))
}

/// When each part of an attempt's log was first read, for the log frames' `at_ms`: a chunk sent again (the hub attached at
/// a lower offset after a lost link) keeps the time its bytes were first read, so the hub measures the real age of a
/// line and not the time of the resend. Only the parts the hub did not acknowledge are kept (at most the credit window),
/// and nothing survives a restart of `serve`: after one, a chunk has the time it is read again.
#[derive(Clone, Debug, Default)]
pub struct Stamps {
    /// `(from, to, at_ms)`: the log's bytes FROM to TO were first read at AT_MS.
    parts: Vec<(u64, u64, u64)>,
}

impl Stamps {
    /// The `at_ms` of the chunk of LEN bytes read at OFFSET at NOW: the time of the first read of the bytes at OFFSET,
    /// else NOW (and NOW is kept for the bytes of the chunk that were not read before).
    pub fn at(&mut self, offset: u64, len: u64, now: u64) -> u64 {
        let end = offset.saturating_add(len);
        let first = self
            .parts
            .iter()
            .find(|p| p.0 <= offset && offset < p.1)
            .map(|p| p.2);
        // the chunk's bytes past the parts that are kept were never read: they are read now
        let mut reach = offset;
        while let Some(p) = self.parts.iter().find(|p| p.0 <= reach && reach < p.1) {
            reach = p.1;
        }
        if reach < end {
            self.parts.push((reach, end, now));
            self.parts.sort_unstable();
        }
        first.unwrap_or(now)
    }

    /// The hub holds the log up to UPTO: what lies before it is forgotten.
    pub fn acked(&mut self, upto: u64) {
        self.parts.retain(|p| p.1 > upto);
    }

    /// How many parts are kept.
    pub fn len(&self) -> usize {
        self.parts.len()
    }

    /// Whether none is kept.
    pub fn is_empty(&self) -> bool {
        self.parts.is_empty()
    }
}

/// What the writer takes next from the [`Slots`].
#[derive(Debug, PartialEq, Eq)]
pub enum Out {
    /// A `ping`, stamped by the writer at write time: MS is the clock of this take.
    Ping { ms: u64 },
    /// A whole frame (the newest of its kind).
    Bytes(Vec<u8>),
}

/// The level lane of the outbox: one slot for each kind of level frame, and the one `ping` that is due. The size is
/// bounded by the number of kinds, whatever the hub does or does not read. Nothing in it survives a restart: a new
/// `serve` has no slot until it has something new to say, and the hub hears its state again at its next hello.
#[derive(Default)]
pub struct Slots {
    ping: bool,
    states: BTreeMap<&'static str, Vec<u8>>,
}

impl Slots {
    /// The state of KIND: replaces the one before it that was not written yet.
    pub fn put_state(&mut self, kind: &'static str, bytes: Vec<u8>) {
        self.states.insert(kind, bytes);
    }

    /// A `ping` is due: written once, stamped when it is written.
    pub fn put_ping(&mut self) {
        self.ping = true;
    }

    /// What the writer takes now (NOW_MS: its clock): the ping, then the states by kind; none when nothing is held.
    pub fn next(&mut self, now_ms: u64) -> Option<Out> {
        if std::mem::take(&mut self.ping) {
            return Some(Out::Ping { ms: now_ms });
        }
        let kind = self.states.keys().next().copied()?;
        self.states.remove(kind).map(Out::Bytes)
    }

    /// The slots held now (state kinds and the ping).
    pub fn len(&self) -> usize {
        self.states.len() + usize::from(self.ping)
    }

    /// Whether nothing is held.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// The kind of the frame whose whole bytes are BYTES: the `t` its line opens with (`{"t":"ping",...}`).
fn kind_of(bytes: &[u8]) -> Option<&str> {
    let rest = bytes.strip_prefix(br#"{"t":""#)?;
    let end = rest.iter().position(|&c| c == b'"')?;
    std::str::from_utf8(&rest[..end]).ok()
}

/// What the loop's end of the queue holds for the writer.
enum Msg {
    /// An event, whole.
    Frame(Vec<u8>),
    /// Something is in the level lane.
    Wake,
}

/// The loop's end of the queue: a [`Write`] whose each `write` is one whole frame ([`crate::proto::FrameWriter`]
/// writes a frame in one write).
pub struct Outbox {
    tx: mpsc::SyncSender<Msg>,
    latest: Arc<Mutex<Slots>>,
}

impl Outbox {
    /// The writer is told the level lane has something. A full queue is fine: the writer looks at the lane after each
    /// message it takes.
    fn wake(&self) -> io::Result<()> {
        match self.tx.try_send(Msg::Wake) {
            Err(mpsc::TrySendError::Disconnected(_)) => Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "the link's writer ended",
            )),
            _ => Ok(()),
        }
    }
}

impl Write for Outbox {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        match kind_of(b) {
            Some("ping") => {
                saman::lock(&self.latest).put_ping();
                self.wake()?;
            }
            Some("ready") => {
                saman::lock(&self.latest).put_state("ready", b.to_vec());
                self.wake()?;
            }
            _ => match self.tx.try_send(Msg::Frame(b.to_vec())) {
                Ok(()) => {}
                Err(mpsc::TrySendError::Full(_)) => {
                    return Err(io::Error::new(
                        io::ErrorKind::WouldBlock,
                        format!(
                            "the link's write queue is full ({FRAMES} frames): the hub does not read"
                        ),
                    ));
                }
                Err(mpsc::TrySendError::Disconnected(_)) => {
                    return Err(io::Error::new(
                        io::ErrorKind::BrokenPipe,
                        "the link's writer ended",
                    ));
                }
            },
        }
        Ok(b.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// The writer thread over W, with a queue of FRAMES frames: the loop's end, and the thread (joined at the end of
/// `serve`: it writes out what is queued, or ends at the link's first write error).
pub fn start<W: Write + Send + 'static>(
    w: W,
    frames: usize,
) -> villa::Result<(Outbox, std::thread::JoinHandle<()>)> {
    let (tx, rx) = mpsc::sync_channel::<Msg>(frames);
    let latest = Arc::new(Mutex::new(Slots::default()));
    let lane = latest.clone();
    let writer = saman::spawn_thread("serve-write", move |_b| {
        let mut w = w;
        let mut put = |bytes: &[u8]| -> bool {
            match w.write_all(bytes).and_then(|()| w.flush()) {
                Ok(()) => true,
                Err(e) => {
                    annall::eline!("sleipnir serve: the channel: {e}");
                    false
                }
            }
        };
        for msg in rx {
            if let Msg::Frame(frame) = msg
                && !put(&frame)
            {
                return;
            }
            // the level lane, after each message: its newest of each kind, a ping stamped now
            loop {
                let next = saman::lock(&lane).next(super::now_ms());
                let sent = match next {
                    None => break,
                    Some(Out::Bytes(bytes)) => put(&bytes),
                    Some(Out::Ping { ms }) => {
                        let mut f = FrameWriter::new(Vec::new());
                        match f.write(&Frame::Ping { at: ms / 1000, ms }) {
                            Ok(()) => put(&f.into_inner()),
                            Err(e) => {
                                annall::eline!("sleipnir serve: a ping not written: {e}");
                                true
                            }
                        }
                    }
                };
                if !sent {
                    return;
                }
            }
        }
    })?;
    Ok((Outbox { tx, latest }, writer))
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIB: u64 = 1 << 20;

    fn drain(s: &mut Slots, now: u64) -> Vec<Out> {
        std::iter::from_fn(|| s.next(now)).collect()
    }

    /// [D] pure: a state of one kind replaces the one before it that was not written, and a ping is written once,
    /// stamped at the write.
    #[test]
    fn state_replaces_state_and_a_ping_is_stamped_at_the_write() {
        let mut s = Slots::default();
        s.put_state("ready", b"r1".to_vec());
        s.put_ping();
        s.put_state("ready", b"r2".to_vec());
        s.put_ping();
        s.put_state("idle", b"i".to_vec());
        assert_eq!(
            drain(&mut s, 5000),
            vec![
                Out::Ping { ms: 5000 },
                Out::Bytes(b"i".to_vec()),
                Out::Bytes(b"r2".to_vec()),
            ]
        );
        assert!(s.is_empty());
    }

    /// [D] pure: a flood of level frames holds a slot for each kind and the one ping, nothing more.
    #[test]
    fn the_size_is_bounded_by_the_kinds() {
        let mut s = Slots::default();
        for i in 0..10_000u64 {
            for kind in ["ready", "idle", "disk"] {
                s.put_state(kind, i.to_le_bytes().to_vec());
            }
            s.put_ping();
        }
        assert_eq!(s.len(), 4);
    }

    /// [D] pure: the kind of a frame is the `t` its line opens with; a line that does not open so has none, and a
    /// level frame is told from an event by it.
    #[test]
    fn a_frames_kind_is_read_from_its_line() {
        assert_eq!(kind_of(br#"{"t":"ping","at":1,"ms":1000}"#), Some("ping"));
        assert_eq!(kind_of(br#"{"t":"ready"}"#), Some("ready"));
        assert_eq!(kind_of(br#"{"at":1,"t":"ping"}"#), None);
        assert_eq!(kind_of(b"nonsense"), None);
        let mut w = FrameWriter::new(Vec::new());
        w.write(&Frame::Ping { at: 1, ms: 1000 }).unwrap();
        assert_eq!(kind_of(&w.into_inner()), Some("ping"));
    }

    /// [D] pure (the proof 9 link: a log sent again after a redial carried the time of its resend, so the hub could not see
    /// how old a line was): a chunk read again keeps the time of its first read, whatever its size or start; what the hub
    /// acknowledged is forgotten, and a part past the ack is kept.
    #[test]
    fn a_resent_chunk_keeps_its_first_read_time() {
        let mut st = Stamps::default();
        assert_eq!(st.at(0, 100, 1000), 1000, "a first read has its own time");
        assert_eq!(st.at(100, 50, 1200), 1200);
        assert_eq!(st.at(0, 100, 5000), 1000, "the same chunk, sent again");
        assert_eq!(
            st.at(40, 100, 5000),
            1000,
            "a chunk that starts inside a part that was read"
        );
        assert_eq!(
            st.at(150, 10, 5100),
            5100,
            "bytes never read before are read now"
        );
        st.acked(100);
        assert_eq!(st.len(), 2, "the part before the ack is gone");
        assert_eq!(st.at(100, 50, 6000), 1200, "a part past the ack is kept");
        st.acked(1000);
        assert!(st.is_empty());
    }

    /// [D] pure: the credit left to a log is the window less the bytes sent past the hub's ack; the hub's attach (at its
    /// own copy's length) gives the whole window back, however far the log was sent before.
    #[test]
    fn a_log_has_credit_by_what_the_hub_acked() {
        let w = 4 * MIB;
        assert_eq!(room(w, 0, 0), w);
        assert_eq!(room(w, 4 * MIB, 0), 0, "a full window stops the log");
        assert_eq!(room(w, 5 * MIB, 0), 0, "never below none");
        assert_eq!(room(w, 4 * MIB, 3 * MIB), 3 * MIB, "the ack opens it");
        // an attach at the hub's copy of 10 MiB: sent and acked both start there
        assert_eq!(room(w, 10 * MIB, 10 * MIB), w);
    }
}
