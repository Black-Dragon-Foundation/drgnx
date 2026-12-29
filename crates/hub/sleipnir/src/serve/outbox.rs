//! `serve`'s writes to the hub (serve frame loop design, item 1a): the loop puts each whole frame in a bounded queue,
//! and one writer thread drains it into the link. The loop never waits on the link: a pipe the hub does not read
//! fills the queue, and a full queue is a link fault (the loop ends; the attempts run on in their units), never a wait.
//! The pattern of `kall::outbox`. A full queue names what filled it (the kinds queued) and whether its writer was inside
//! a write: it cannot say that the hub did not read, for a slow pipe or network fills it as well.
//!
//! The one producer of many frames, the log pump, asks [`Backlog::above_mark`] before a pass: over half the queue it
//! waits, and the writer tells the loop (`Event::Drained`) when the queue falls back to the mark. The attempts it left
//! stay `dirty`, so the pass that follows reads all that grew meanwhile, in one chunk for each.
//!
//! The other producer of many frames, an artifact copy's export, has a credit of its own: at most [`EXPORT_WINDOW`] bytes
//! (four chunks) of `export-chunk` frames wait in the queue ([`export_room`]), and the writer tells the loop each time it
//! takes one, so the next chunk is read on that event and never on a beat.
//!
//! What the attempts give back has one credit for the link: at most [`RETURNED_WINDOW`] bytes of `returned` pieces are on
//! their way, from this queue to the hub's own, which has no limit. The hub's `returned-taken` frame gives the bytes of a
//! piece back when it took the piece, and the end goes on at that event.
//!
//! Two lanes keep the queue from filling with what only the latest of matters. A frame that is a level (`ready`: the
//! machine as it is now; `starting`: where the start is; `pong`: the answer to the hub's last ping) or a clock (`ping`) goes
//! into [`Slots`], one slot for each kind: a newer one replaces an older one the writer did not write yet, and a `ping` is
//! stamped when the writer writes it, not when it was asked for. Every other frame is an event and is queued in order. A log
//! is never queued past its credit ([`room`]): the hub's `logged` frame is the ack, so an attempt's unacked log bytes are at
//! most [`CREDIT_WINDOW`] and a hub that is slow to read slows the logs, never the pings and events.

use std::collections::BTreeMap;
use std::io::{self, Write};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};

use hofr::{Frame, FrameWriter};

/// How many frames the queue holds. A start value: the proof run measures it (the ledger says so).
pub const FRAMES: usize = 1024;

/// How many bytes of one attempt's log may be sent and not yet acknowledged by the hub's `logged` frame (HTTP/2's flow
/// control window): four chunks of the largest size.
pub const CREDIT_WINDOW: u64 = 4 << 20;

/// How many bytes of `returned` pieces, of all the attempts of the link, may be sent and not yet taken by the hub (its
/// `returned-taken` frame): what a hub whose queue is slow holds in memory for this runner.
pub const RETURNED_WINDOW: u64 = 8 << 20;

/// The kind of the frame that carries a copy's chunk to the hub.
pub const EXPORT_CHUNK: &str = "export-chunk";

/// How many bytes of one export's chunks may wait in the link's queue (the credit window of a log: four chunks).
pub const EXPORT_WINDOW: u64 = CREDIT_WINDOW;

/// How many chunks of an export may be read now, when QUEUED of them wait in the link's queue: the window less them. The
/// writer tells the loop each time it takes one ([`Backlog::on_low`]), and that is when the next chunk is read.
pub fn export_room(queued: usize) -> usize {
    ((EXPORT_WINDOW / hofr::MAX_CHUNK as u64) as usize).saturating_sub(queued)
}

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

/// What the queue holds, by kind, for the loop's headroom check and for the word of a full queue: the one count of the
/// event frames queued and not yet taken by the writer (the level lane is bounded by its kinds and is not counted).
/// The loop's producers of many frames (the log pump) ask [`Backlog::above_mark`] before they read more; the writer
/// tells the loop once, as an event, when the queue falls back to the mark, so a held producer starts again at once and
/// never by a timer.
pub struct Backlog {
    /// The frames queued now.
    queued: AtomicUsize,
    /// The queue size and the mark: above it the log pump waits (half of the queue stays for events, pings and `ready`).
    frames: usize,
    mark: usize,
    /// How many of each kind are queued.
    kinds: Mutex<BTreeMap<String, usize>>,
    /// The writer is inside one write to the link now.
    writing: AtomicBool,
    /// What the writer does once the queue falls to the mark (the loop's event).
    low: Mutex<Option<Box<dyn Fn() + Send>>>,
}

impl Backlog {
    fn new(frames: usize) -> Backlog {
        Backlog {
            queued: AtomicUsize::new(0),
            frames,
            mark: frames / 2,
            kinds: Mutex::new(BTreeMap::new()),
            writing: AtomicBool::new(false),
            low: Mutex::new(None),
        }
    }

    /// The event frames queued now.
    pub fn queued(&self) -> usize {
        self.queued.load(Ordering::Acquire)
    }

    /// Whether more than the mark is queued: a producer of many frames waits for [`Backlog::on_low`].
    pub fn above_mark(&self) -> bool {
        self.queued.load(Ordering::Acquire) > self.mark
    }

    /// How many frames of KIND are queued now.
    pub fn queued_of(&self, kind: &str) -> usize {
        saman::lock(&self.kinds).get(kind).copied().unwrap_or(0)
    }

    /// F runs, on the writer's thread, each time the queue falls from above the mark to it, and each time the writer
    /// takes an export chunk ([`EXPORT_CHUNK`]).
    pub fn on_low(&self, f: impl Fn() + Send + 'static) {
        *saman::lock(&self.low) = Some(Box::new(f));
    }

    /// A frame of KIND is queued.
    fn put(&self, kind: &str) {
        self.queued.fetch_add(1, Ordering::AcqRel);
        *saman::lock(&self.kinds)
            .entry(kind.to_string())
            .or_default() += 1;
    }

    /// A frame of KIND is not queued after all (the queue was full or its writer was gone).
    fn undo(&self, kind: &str) {
        self.queued.fetch_sub(1, Ordering::AcqRel);
        self.drop_kind(kind);
    }

    fn drop_kind(&self, kind: &str) {
        let mut kinds = saman::lock(&self.kinds);
        if let Some(n) = kinds.get_mut(kind) {
            *n -= 1;
            if *n == 0 {
                kinds.remove(kind);
            }
        }
    }

    /// The writer took a frame of KIND.
    fn took(&self, kind: &str) {
        self.drop_kind(kind);
        // the fall to the mark, or an export chunk taken (the export's credit grew): the loop hears it either way
        let fell = self.queued.fetch_sub(1, Ordering::AcqRel) == self.mark + 1;
        if (fell || kind == EXPORT_CHUNK)
            && let Some(f) = saman::lock(&self.low).as_ref()
        {
            f();
        }
    }

    /// What the queue holds, for the word of a full queue: `FRAMES frames: log 900, finished 3; its writer is in a
    /// write` (the largest kind first), so the fault names what filled it and whether the link was taking bytes.
    pub fn describe(&self) -> String {
        let mut by: Vec<(String, usize)> = saman::lock(&self.kinds)
            .iter()
            .map(|(k, n)| (k.clone(), *n))
            .collect();
        by.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        let kinds: Vec<String> = by.iter().map(|(k, n)| format!("{k} {n}")).collect();
        format!(
            "{} frames: {}; its writer is {}",
            self.frames,
            kinds.join(", "),
            if self.writing.load(Ordering::Acquire) {
                "inside one write to the link"
            } else {
                "not in a write"
            }
        )
    }
}

/// The loop's end of the queue: a [`Write`] whose each `write` is one whole frame ([`hofr::FrameWriter`]
/// writes a frame in one write). A copy writes to the same queue; the writer ends with the last one.
#[derive(Clone)]
pub struct Outbox {
    tx: mpsc::SyncSender<Msg>,
    latest: Arc<Mutex<Slots>>,
    backlog: Arc<Backlog>,
}

impl Outbox {
    /// The queue's backlog: what the loop's producers ask before they make many frames, and what a full queue says.
    pub fn backlog(&self) -> Arc<Backlog> {
        self.backlog.clone()
    }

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
            // where the start is now: the hub needs only the last word
            Some("starting") => {
                saman::lock(&self.latest).put_state("starting", b.to_vec());
                self.wake()?;
            }
            // the answer to the hub's last ping: behind a queue of logs and events it would come too late, and the hub reads the
            // link's health and this runner's clock from it
            Some("pong") => {
                saman::lock(&self.latest).put_state("pong", b.to_vec());
                self.wake()?;
            }
            _ => {
                let kind = kind_of(b).unwrap_or("unknown");
                self.backlog.put(kind);
                match self.tx.try_send(Msg::Frame(b.to_vec())) {
                    Ok(()) => {}
                    Err(mpsc::TrySendError::Full(_)) => {
                        self.backlog.undo(kind);
                        // what filled it, and whether the writer was in a write: the queue cannot say that the hub did
                        // not read (a slow pipe or network fills it as well)
                        return Err(io::Error::new(
                            io::ErrorKind::WouldBlock,
                            format!(
                                "the link's write queue is full ({})",
                                self.backlog.describe()
                            ),
                        ));
                    }
                    Err(mpsc::TrySendError::Disconnected(_)) => {
                        self.backlog.undo(kind);
                        return Err(io::Error::new(
                            io::ErrorKind::BrokenPipe,
                            "the link's writer ended",
                        ));
                    }
                }
            }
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
    let backlog = Arc::new(Backlog::new(frames));
    let mine = backlog.clone();
    let writer = saman::spawn_thread("serve-write", move |_b| {
        let mut w = w;
        let mut put = |bytes: &[u8]| -> bool {
            mine.writing.store(true, Ordering::Release);
            let wrote = w.write_all(bytes).and_then(|()| w.flush());
            mine.writing.store(false, Ordering::Release);
            match wrote {
                Ok(()) => true,
                Err(e) => {
                    annall::eline!("sleipnir serve: the channel: {e}");
                    false
                }
            }
        };
        for msg in rx {
            if let Msg::Frame(frame) = msg {
                // taken: the queue has room again (and the loop hears it when it fell to the mark) before the write
                mine.took(kind_of(&frame).unwrap_or("unknown"));
                if !put(&frame) {
                    return;
                }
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
    Ok((
        Outbox {
            tx,
            latest,
            backlog,
        },
        writer,
    ))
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

    /// A link the test holds: each write says it began, then waits for the test's word (or the end of its sender).
    struct Gate {
        entered: mpsc::Sender<()>,
        word: mpsc::Receiver<()>,
        open: bool,
    }

    impl Write for Gate {
        fn write(&mut self, b: &[u8]) -> io::Result<usize> {
            annall::done(self.entered.send(()), "the test is gone");
            if !self.open {
                // the writer thread is no runtime's, and `Write::write` carries no token: this makes its own
                self.open = saman::entry(|b2| saman::recv(b2, &self.word))
                    .expect("the writer's thread takes the token")
                    .is_err();
            }
            Ok(b.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    /// An outbox of FRAMES over a held link: the test's word lets one write pass (its end lets all pass), and ENTERED
    /// hears each write begin.
    struct Held {
        out: Outbox,
        writer: std::thread::JoinHandle<()>,
        word: mpsc::Sender<()>,
        entered: mpsc::Receiver<()>,
    }

    fn held(frames: usize) -> Held {
        let (word, word_rx) = mpsc::channel();
        let (entered_tx, entered) = mpsc::channel();
        let (out, writer) = start(
            Gate {
                entered: entered_tx,
                word: word_rx,
                open: false,
            },
            frames,
        )
        .unwrap();
        Held {
            out,
            writer,
            word,
            entered,
        }
    }

    /// [D] (proof run 10j2: five builds' logs filled the 1024 frames while the hub's reader was current) The queue's
    /// backlog counts the event frames queued: above its mark (half the queue) a producer of many frames waits, and the
    /// writer says so once, as an event, when the queue falls back to the mark; a ping and a `ready` are not counted.
    #[test]
    fn the_backlog_is_above_its_mark_while_the_writer_is_held_and_the_fall_to_it_is_told_once() {
        saman::entry(|b| {
            let Held {
                mut out,
                writer,
                word,
                entered,
            } = held(8);
            let backlog = out.backlog();
            let (low_tx, low) = mpsc::channel();
            backlog.on_low(move || {
                annall::done(low_tx.send(()), "the test is gone");
            });
            let frame = |t: &str| format!(r#"{{"t":"{t}"}}"#).into_bytes();
            // the writer takes the first frame and waits in its write: it is not counted as queued
            out.write_all(&frame("log")).unwrap();
            saman::recv(b, &entered).unwrap();
            assert!(!backlog.above_mark());
            for _ in 0..4 {
                out.write_all(&frame("log")).unwrap();
            }
            assert!(!backlog.above_mark(), "at the mark is not above it");
            out.write_all(&frame("log")).unwrap();
            assert!(backlog.above_mark());
            // levels are not counted
            out.write_all(&frame("ping")).unwrap();
            out.write_all(&frame("ready")).unwrap();
            assert_eq!(backlog.queued(), 5);
            // the writer finishes its write, writes the ping and the `ready` (a write each), and takes the next frame: 5
            // to 4 is the fall to the mark
            for _ in 0..3 {
                word.send(()).unwrap();
            }
            saman::recv_timeout(b, &low, std::time::Duration::from_secs(20))
                .expect("the fall to the mark is told");
            assert!(!backlog.above_mark());
            // the rest go out with no further word of a fall
            drop(word);
            drop(out);
            saman::join(b, writer).unwrap();
            assert!(low.try_recv().is_err(), "told once");
            assert_eq!(backlog.queued(), 0);
        })
        .unwrap();
    }

    /// [D] (runners repair batch 11: a copy's chunks filled the 1024 frames, 1 GiB of memory, and ended the link) The
    /// backlog counts the export chunks queued, and the writer tells the loop each time it takes one, far below the
    /// mark: that word is the credit that lets the export read its next chunk.
    #[test]
    fn taking_an_export_chunk_is_told_to_the_loop_and_the_chunks_are_counted_by_kind() {
        saman::entry(|b| {
            let Held {
                mut out,
                writer,
                word,
                entered,
            } = held(64);
            let backlog = out.backlog();
            let (low_tx, low) = mpsc::channel();
            backlog.on_low(move || {
                annall::done(low_tx.send(()), "the test is gone");
            });
            let frame = |t: &str| format!(r#"{{"t":"{t}"}}"#).into_bytes();
            out.write_all(&frame(EXPORT_CHUNK)).unwrap();
            saman::recv(b, &entered).unwrap();
            // taking the first chunk was told already
            saman::recv_timeout(b, &low, std::time::Duration::from_secs(20))
                .expect("the take of the first chunk is told");
            for _ in 0..3 {
                out.write_all(&frame(EXPORT_CHUNK)).unwrap();
            }
            out.write_all(&frame("log")).unwrap();
            assert_eq!(backlog.queued_of(EXPORT_CHUNK), 3);
            assert!(!backlog.above_mark(), "far below the mark");
            // the writer ends its write and takes the next chunk: the loop hears it
            word.send(()).unwrap();
            saman::recv_timeout(b, &low, std::time::Duration::from_secs(20))
                .expect("the loop is told that a chunk was taken");
            assert_eq!(backlog.queued_of(EXPORT_CHUNK), 2);
            drop(word);
            drop(out);
            saman::join(b, writer).unwrap();
            assert_eq!(backlog.queued_of(EXPORT_CHUNK), 0);
        })
        .unwrap();
    }

    /// [D] pure: the credit of an export is its window less the chunks queued: four chunks of 1 MiB, never more.
    #[test]
    fn an_exports_credit_is_the_window_less_the_chunks_queued() {
        assert_eq!(export_room(0), 4);
        assert_eq!(export_room(1), 3);
        assert_eq!(export_room(4), 0);
        assert_eq!(export_room(40), 0, "never below zero");
    }

    /// [D] (the same run: the runner said "the hub does not read" and nothing could tell it from a slow pipe) A full
    /// queue says what filled it, by kind, and that its writer was inside a write.
    #[test]
    fn a_full_queue_names_what_filled_it_and_what_its_writer_was_doing() {
        saman::entry(|b| {
            let Held {
                mut out,
                writer,
                word,
                entered,
            } = held(4);
            let frame = |t: &str| format!(r#"{{"t":"{t}"}}"#).into_bytes();
            out.write_all(&frame("log")).unwrap();
            saman::recv(b, &entered).unwrap();
            for t in ["log", "log", "log", "finished"] {
                out.write_all(&frame(t)).unwrap();
            }
            let e = out.write(&frame("log")).unwrap_err().to_string();
            for part in ["4 frames", "log 3", "finished 1", "inside one write"] {
                assert!(e.contains(part), "{part} not in {e}");
            }
            assert!(!e.contains("does not read"), "{e}");
            // the frame that failed is not counted, and the others go out
            assert_eq!(out.backlog().queued(), 4);
            drop(word);
            drop(out);
            saman::join(b, writer).unwrap();
        })
        .unwrap();
    }

    /// A held link that keeps the kind of each frame it was given.
    struct Kinds {
        gate: Gate,
        wrote: Arc<Mutex<Vec<String>>>,
    }

    impl Write for Kinds {
        fn write(&mut self, b: &[u8]) -> io::Result<usize> {
            saman::lock(&self.wrote).push(kind_of(b).unwrap_or_default().into());
            self.gate.write(b)
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    /// [D] (the desktop, 2026-12-29: a ping was answered after 27 s) The answer to the hub's ping does not wait behind the
    /// frames that are queued: the writer takes it next, and only the newest one.
    #[test]
    fn a_pong_goes_before_the_frames_that_wait() {
        saman::entry(|b| {
            let (word, word_rx) = mpsc::channel();
            let (entered_tx, entered) = mpsc::channel();
            let wrote = Arc::new(Mutex::new(vec![]));
            let gate = Gate {
                entered: entered_tx,
                word: word_rx,
                open: false,
            };
            let link = Kinds {
                gate,
                wrote: wrote.clone(),
            };
            let (mut out, writer) = start(link, 8).unwrap();
            let frame = |t: &str| format!(r#"{{"t":"{t}"}}"#).into_bytes();
            out.write_all(&frame("log")).unwrap();
            saman::recv(b, &entered).unwrap();
            for t in ["log", "evicted", "pong", "pong"] {
                out.write_all(&frame(t)).unwrap();
            }
            drop(word);
            drop(out);
            saman::join(b, writer).unwrap();
            assert_eq!(*saman::lock(&wrote), ["log", "pong", "log", "evicted"]);
        })
        .unwrap();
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
