//! The log feed (docs/develop/hub.md, "The log feed"): a job's log pushed to the connections that subscribed to it
//! (`exec/log/subscribe`), as `exec/log-chunk` events of at most 64 KiB, so a client never polls.
//!
//! One [`LogFeed`] for the hub. Its map of subscribers is changed only by its own methods, under one lock. Each log
//! writer (a runner's `log` frame, a keyed local job's pump) calls [`LogFeed::wrote`] after its append, and the job's
//! end calls [`LogFeed::ended`]. A subscriber has a queue of at most [`QUEUE`] events: a queue that is full (a client
//! that does not read) is dropped for one [`FeedEvent::Resync`], and the client reads the gap with `exec/log`.

use std::collections::{BTreeMap, VecDeque};
use std::path::Path;
use std::sync::Mutex;

use runstav::methods::exec::{ExecStatus, LogChunk, LogEnd, LogResync};

/// The most bytes of one chunk.
pub const CHUNK: usize = 64 * 1024;
/// The most events one subscriber has queued.
pub const QUEUE: usize = 256;

/// What the feed sends a subscriber.
#[derive(Clone, Debug, PartialEq)]
pub enum FeedEvent {
    Chunk(LogChunk),
    Resync(LogResync),
    End(LogEnd),
}

/// What became of an event handed to a subscriber's [`Sink`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Delivery {
    Sent,
    /// The connection's queue is backed up: the event stays queued here.
    Backed,
    /// The connection is gone.
    Gone,
}

/// Where a subscriber's events go: its connection.
pub type Sink = Box<dyn Fn(&FeedEvent) -> Delivery + Send + Sync>;

/// What a subscription follows ([`LogFeed::subscribe`]): connection CONN follows job JOB's log, kept at PATH, from byte
/// AT, read on a thread that may block (B).
pub struct Follow<'a> {
    pub b: &'a saman::Blocking,
    pub conn: u64,
    pub job: &'a str,
    pub path: &'a Path,
    pub at: u64,
}

impl<'a> Follow<'a> {
    pub fn new(
        b: &'a saman::Blocking,
        conn: u64,
        job: &'a str,
        path: &'a Path,
        at: u64,
    ) -> Follow<'a> {
        Follow {
            b,
            conn,
            job,
            path,
            at,
        }
    }
}

/// Where a subscription starts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Subscribed {
    pub from: u64,
    pub pruned: Option<u64>,
}

struct Sub {
    sink: Sink,
    /// The next byte to send.
    next: u64,
    /// The attempt the last chunk came from (0 before the first write the feed saw).
    attempt: u32,
    queue: VecDeque<FeedEvent>,
}

impl Sub {
    /// Hands the queued events to the sink, oldest first, until it takes no more; false when the connection is gone.
    fn drain(&mut self) -> bool {
        while let Some(e) = self.queue.front() {
            match (self.sink)(e) {
                Delivery::Sent => {
                    self.queue.pop_front();
                }
                Delivery::Backed => return true,
                Delivery::Gone => return false,
            }
        }
        true
    }

    /// Queues the chunks EVENTS: when they would pass [`QUEUE`], the queue is dropped for one resync to END (the log's
    /// end after them, which is where the next chunk starts); while a resync waits at the queue's end, more bytes only
    /// move it.
    fn push(&mut self, id: &str, events: Vec<FeedEvent>, end: u64) {
        if let Some(FeedEvent::Resync(r)) = self.queue.back_mut() {
            r.end = end;
            return;
        }
        if self.queue.len() + events.len() > QUEUE {
            self.queue.clear();
            self.queue.push_back(FeedEvent::Resync(LogResync {
                id: id.to_string(),
                end,
            }));
        } else {
            self.queue.extend(events);
        }
    }

    /// Queues the end of the job's log, after whatever waits (a resync stays before it).
    fn push_end(&mut self, id: &str, end: u64, status: ExecStatus) {
        if self.queue.len() >= QUEUE {
            self.queue.clear();
            self.queue.push_back(FeedEvent::Resync(LogResync {
                id: id.to_string(),
                end,
            }));
        }
        self.queue.push_back(FeedEvent::End(LogEnd {
            id: id.to_string(),
            end,
            status,
        }));
    }

    /// What a take of the log up to END does for this subscriber: nothing (it has the bytes), a gap (a resync waits at its
    /// queue's end: the client reads the gap itself), or a read of the log from a byte.
    fn want(&self, end: u64) -> Want {
        if self.next >= end {
            Want::Nothing
        } else if matches!(self.queue.back(), Some(FeedEvent::Resync(_))) {
            Want::Behind
        } else {
            Want::Read(self.next)
        }
    }

    /// Queues what a read WANT asked for found (CHUNKS, from [`read_chunks`]); END is the log's end the take is for.
    fn queue_take(&mut self, id: &str, end: u64, want: Want, chunks: Vec<Piece>) {
        match want {
            Want::Nothing => {}
            Want::Behind => {
                self.push(id, vec![], end);
                self.next = end;
            }
            Want::Read(from) => {
                let at = chunks.last().map_or(from, |c| c.to);
                let events = chunks
                    .into_iter()
                    .map(|c| {
                        FeedEvent::Chunk(LogChunk {
                            id: id.to_string(),
                            attempt: self.attempt,
                            from: c.from,
                            to: c.to,
                            at_ms: c.at_ms,
                            text: c.text,
                        })
                    })
                    .collect();
                self.push(id, events, at);
                self.next = at;
            }
        }
    }

    /// The bytes from `next` to END of the log at PATH, as chunks queued (each at its time AT_MS, or the log's own note
    /// of it when AT_MS is 0); `last`: the job ended, so a character cut at the end is sent as it is. For a subscriber
    /// that no map holds: one that sits in the map takes in two steps ([`LogFeed::wrote`]), its read outside the lock.
    fn take(
        &mut self,
        b: &saman::Blocking,
        id: &str,
        path: &Path,
        end: u64,
        at_ms: u64,
        last: bool,
    ) {
        let want = self.want(end);
        let chunks = match want {
            Want::Read(from) => read_chunks(b, path, from, end, at_ms, last),
            _ => Vec::new(),
        };
        self.queue_take(id, end, want, chunks);
    }
}

/// What a take does for a subscriber ([`Sub::want`]).
#[derive(Clone, Copy)]
enum Want {
    Nothing,
    Behind,
    Read(u64),
}

/// One chunk read from a log, before it is queued.
struct Piece {
    from: u64,
    to: u64,
    at_ms: u64,
    text: String,
}

/// The chunks of the bytes from FROM to END of the log at PATH, each at its time AT_MS (or the log's own note of it when
/// AT_MS is 0). It reads the file, so it holds no lock.
fn read_chunks(
    b: &saman::Blocking,
    path: &Path,
    from: u64,
    end: u64,
    at_ms: u64,
    last: bool,
) -> Vec<Piece> {
    let bytes = super::logbytes::read_range(b, path, from, end);
    let mut out = Vec::new();
    let mut at = from;
    for len in pieces(&bytes, last) {
        let piece = &bytes[(at - from) as usize..][..len];
        out.push(Piece {
            from: at,
            to: at + len as u64,
            at_ms: if at_ms == 0 {
                super::logbytes::time_of(b, path, at)
            } else {
                at_ms
            },
            text: String::from_utf8_lossy(piece).into_owned(),
        });
        at += len as u64;
    }
    out
}

/// The lengths of the chunks BYTES is cut into: each at most [`CHUNK`], cut after the last `\n` of its window when it
/// has one, else before a character; the end, unless LAST, stays out when it is the start of a character not all there.
fn pieces(bytes: &[u8], last: bool) -> Vec<usize> {
    let mut out = Vec::new();
    let mut pos = 0;
    while pos < bytes.len() {
        let rest = bytes.len() - pos;
        let end = if rest <= CHUNK {
            let tail = &bytes[pos..];
            match std::str::from_utf8(tail) {
                Err(e) if !last && e.error_len().is_none() => pos + e.valid_up_to(),
                _ => bytes.len(),
            }
        } else {
            let window = &bytes[pos..pos + CHUNK];
            match window.iter().rposition(|b| *b == b'\n') {
                Some(i) => pos + i + 1,
                None => {
                    let mut e = pos + CHUNK;
                    while e > pos && (0x80..0xc0).contains(&bytes[e]) {
                        e -= 1;
                    }
                    if e == pos { pos + CHUNK } else { e }
                }
            }
        };
        if end == pos {
            break;
        }
        out.push(end - pos);
        pos = end;
    }
    out
}

/// The subscribers of every job's log, by connection and job id.
#[derive(Default)]
pub struct LogFeed {
    subs: Mutex<BTreeMap<(u64, String), Sub>>,
    /// The steps that read a log and change a subscriber with it ([`LogFeed::wrote`], [`LogFeed::subscribe`],
    /// [`LogFeed::ended`]): one at a time, so no write falls between a subscription's read of the log and its entry in
    /// the map. The map is locked for short looks and changes, never across a read of the log.
    step: saman::Serial,
}

impl LogFeed {
    /// The log of JOB (attempt ATTEMPT), kept at PATH, now ends at TO; the runner read the new bytes at AT_MS.
    pub fn wrote(
        &self,
        b: &saman::Blocking,
        job: &str,
        attempt: u32,
        path: &Path,
        to: u64,
        at_ms: u64,
    ) {
        let _turn = self.step.enter(b);
        let keys: Vec<(u64, String)> = saman::lock(&self.subs)
            .keys()
            .filter(|k| k.1 == job)
            .cloned()
            .collect();
        for key in keys {
            // the queue and the place of the take are read under the lock, the log outside it, the chunks queued under it
            // again: a subscription that ended meanwhile (`unsubscribe`, `closed`) is gone from the map and stays gone
            let (alive, want) = {
                let mut subs = saman::lock(&self.subs);
                let Some(sub) = subs.get_mut(&key) else {
                    continue;
                };
                let alive = sub.drain();
                sub.attempt = attempt;
                (alive, sub.want(to))
            };
            let chunks = match want {
                Want::Read(from) => read_chunks(b, path, from, to, at_ms, false),
                _ => Vec::new(),
            };
            let mut subs = saman::lock(&self.subs);
            let Some(sub) = subs.get_mut(&key) else {
                continue;
            };
            sub.queue_take(job, to, want, chunks);
            if !(alive && sub.drain()) {
                subs.remove(&key);
            }
        }
    }

    /// The subscription F ([`Follow`]): the bytes so far are queued first, then each write follows
    /// ([`LogFeed::wrote`]). ENDED: how the job ended, when it did: the rest and the end go at once and no subscription
    /// is kept. A start below the first byte the hub holds starts there and says so.
    pub fn subscribe(
        &self,
        b2: &saman::Blocking,
        f: Follow<'_>,
        ended: Option<ExecStatus>,
        sink: Sink,
    ) -> Result<Subscribed, villa::Error> {
        let Follow {
            b,
            conn,
            job,
            path,
            at,
        } = f;
        // the log's end, the read of the bytes and the entry in the map are one step, so no write falls between them: a
        // write told (`wrote`) before it is in the log's end read below, one told after it finds the entry
        let _turn = self.step.enter(b2);
        let len = eitri::fs::metadata(b2, path).map_or(0, |m| m.len());
        let first = super::logbytes::first_of(b, path);
        let (from, pruned) = if at < first {
            (first, Some(first))
        } else {
            (at, None)
        };
        let from = from.min(len);
        let mut sub = Sub {
            sink,
            next: from,
            attempt: 0,
            queue: VecDeque::new(),
        };
        sub.take(b, job, path, len, 0, ended.is_some());
        if let Some(status) = ended {
            sub.push_end(job, len, status);
            // an end that the client could not take now is not kept: it reads the job's row
            sub.drain();
            return Ok(Subscribed { from, pruned });
        }
        if sub.drain() {
            saman::lock(&self.subs).insert((conn, job.to_string()), sub);
        }
        Ok(Subscribed { from, pruned })
    }

    /// Connection CONN no longer follows job JOB; whether it did.
    pub fn unsubscribe(&self, conn: u64, job: &str) -> bool {
        saman::lock(&self.subs)
            .remove(&(conn, job.to_string()))
            .is_some()
    }

    /// Connection CONN is gone: none of its subscriptions stays.
    pub fn closed(&self, conn: u64) {
        saman::lock(&self.subs).retain(|(c, _), _| *c != conn);
    }

    /// Job JOB ended with its log at END bytes (kept at PATH): its subscribers get what is left and the end, and are
    /// done. What a backed-up connection could not take then is lost with the subscription: it reads the job's row.
    pub fn ended(&self, b: &saman::Blocking, job: &str, path: &Path, end: u64, status: ExecStatus) {
        let _turn = self.step.enter(b);
        let keys: Vec<(u64, String)> = saman::lock(&self.subs)
            .keys()
            .filter(|k| k.1 == job)
            .cloned()
            .collect();
        for key in keys {
            let Some(mut sub) = saman::lock(&self.subs).remove(&key) else {
                continue;
            };
            if sub.drain() {
                sub.take(b, job, path, end, 0, true);
                sub.push_end(job, end, status);
                sub.drain();
            }
        }
    }

    /// The events queued for CONN's subscription to JOB, not yet taken by its sink.
    #[cfg(test)]
    fn queued(&self, conn: u64, job: &str) -> Vec<FeedEvent> {
        saman::lock(&self.subs)
            .get(&(conn, job.to_string()))
            .map(|s| s.queue.iter().cloned().collect())
            .unwrap_or_default()
    }

    /// How many subscriptions CONN has.
    #[cfg(test)]
    fn count(&self, conn: u64) -> usize {
        saman::lock(&self.subs)
            .keys()
            .filter(|(c, _)| *c == conn)
            .count()
    }

    #[cfg(test)]
    fn next_of(&self, conn: u64, job: &str) -> Option<u64> {
        saman::lock(&self.subs)
            .get(&(conn, job.to_string()))
            .map(|s| s.next)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    /// A sink that keeps what it is sent and, while BACKED, takes nothing.
    struct Probe {
        got: Arc<Mutex<Vec<FeedEvent>>>,
        backed: Arc<AtomicBool>,
    }

    impl Probe {
        fn new(backed: bool) -> Probe {
            Probe {
                got: Arc::default(),
                backed: Arc::new(AtomicBool::new(backed)),
            }
        }

        fn sink(&self) -> Sink {
            let (got, backed) = (self.got.clone(), self.backed.clone());
            Box::new(move |e| {
                if backed.load(Ordering::SeqCst) {
                    return Delivery::Backed;
                }
                saman::lock(&got).push(e.clone());
                Delivery::Sent
            })
        }

        fn events(&self) -> Vec<FeedEvent> {
            saman::lock(&self.got).clone()
        }

        fn chunks(&self) -> Vec<LogChunk> {
            self.events()
                .into_iter()
                .filter_map(|e| match e {
                    FeedEvent::Chunk(c) => Some(c),
                    _ => None,
                })
                .collect()
        }

        fn text(&self) -> String {
            self.chunks().into_iter().map(|c| c.text).collect()
        }
    }

    /// Appends BYTES to the log at PATH: the log's end after it.
    fn append(b: &saman::Blocking, path: &Path, bytes: &[u8]) -> u64 {
        let mut f = eitri::fs::append(b, path, true).unwrap();
        f.write_all(bytes).unwrap();
        f.metadata().unwrap().len()
    }

    fn lines(n: usize) -> Vec<u8> {
        let mut one = vec![b'x'; 99];
        one.push(b'\n');
        one.repeat(n)
    }

    // [D] Review focus 1 (a file): a 200 KiB write of 100-byte lines is chunks of at most 64 KiB that each end at a line
    // end and join to the write; one line of 100 KiB is two chunks that join to the line
    #[test]
    fn a_chunk_is_at_most_64_kib_and_cut_at_a_line_end() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let feed = LogFeed::default();
            let log = dir.path().join("log");
            let p = Probe::new(false);
            feed.subscribe(b, Follow::new(b, 1, "j1", &log, 0), None, p.sink())
                .unwrap();
            let write = lines(2048);
            let to = append(b, &log, &write);
            feed.wrote(b, "j1", 1, &log, to, 5);
            let chunks = p.chunks();
            assert!(chunks.len() >= 4, "{} chunks", chunks.len());
            for c in &chunks {
                assert!(c.text.len() <= CHUNK, "a chunk of {} bytes", c.text.len());
                assert!(c.text.ends_with('\n'), "a chunk not cut at a line end");
                assert_eq!((c.to - c.from) as usize, c.text.len());
                assert_eq!(c.at_ms, 5);
            }
            assert_eq!(p.text().as_bytes(), &write[..]);

            let long = dir.path().join("long");
            let q = Probe::new(false);
            feed.subscribe(b, Follow::new(b, 1, "j2", &long, 0), None, q.sink())
                .unwrap();
            let line = vec![b'a'; 100 * 1024];
            let to = append(b, &long, &line);
            feed.wrote(b, "j2", 1, &long, to, 6);
            let chunks = q.chunks();
            assert_eq!(chunks.len(), 2, "{} chunks", chunks.len());
            assert!(chunks.iter().all(|c| c.text.len() <= CHUNK));
            assert_eq!(q.text().as_bytes(), &line[..]);
        })
        .unwrap();
    }

    // [D] Review focus 1: a write whose 65,536th byte is inside `é` is cut before the character, never inside it
    #[test]
    fn a_cut_inside_a_character_is_whole_on_the_client() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let feed = LogFeed::default();
            let log = dir.path().join("log");
            let p = Probe::new(false);
            feed.subscribe(b, Follow::new(b, 1, "j1", &log, 0), None, p.sink())
                .unwrap();
            let mut write = vec![b'a'; CHUNK - 1];
            write.extend_from_slice("é".as_bytes());
            write.extend_from_slice(b"bbbbbbbbbb");
            let to = append(b, &log, &write);
            feed.wrote(b, "j1", 1, &log, to, 0);
            let chunks = p.chunks();
            assert_eq!(chunks.len(), 2, "{} chunks", chunks.len());
            assert_eq!(chunks[0].to, (CHUNK - 1) as u64, "cut before the é");
            assert!(chunks[1].text.starts_with('é'));
            assert_eq!(p.text().as_bytes(), &write[..]);
        })
        .unwrap();
    }

    // [D] a client that does not read: 300 writes with nothing taken leave at most 256 events, the last a resync to the
    // log's end, and no chunk after it
    #[test]
    fn a_full_queue_drops_its_chunks_and_sends_one_resync() {
        saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let feed = LogFeed::default();
        let log = dir.path().join("log");
        let p = Probe::new(true);
        feed.subscribe(b, Follow::new(b,1, "j1", &log, 0), None,p.sink()).unwrap();
        let mut end = 0;
        for _ in 0..300 {
            end = append(b, &log, b"line\n");
            feed.wrote(b, "j1", 1, &log, end, 0);
        }
        assert_eq!(end, 1500);
        let queued = feed.queued(1, "j1");
        assert!(
            !queued.is_empty() && queued.len() <= QUEUE,
            "{}",
            queued.len()
        );
        assert_eq!(
            queued.last(),
            Some(&FeedEvent::Resync(LogResync {
                id: "j1".into(),
                end: 1500
            }))
        );
        assert_eq!(feed.next_of(1, "j1"), Some(1500));
        // the client reads again: the next chunk starts at the resync's end
        p.backed.store(false, Ordering::SeqCst);
        let end = append(b, &log, b"after\n");
        feed.wrote(b, "j1", 1, &log, end, 0);
        let got = p.events();
        assert!(
            matches!(got.first(), Some(FeedEvent::Resync(r)) if r.end == 1500),
            "{got:?}"
        );
        assert!(
            matches!(got.last(), Some(FeedEvent::Chunk(c)) if c.from == 1500 && c.text == "after\n"),
            "{got:?}"
        );
    }).unwrap();
    }

    // [D] a subscribe below `log.first` starts at it and says so
    #[test]
    fn a_subscribe_below_the_first_byte_answers_pruned() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let feed = LogFeed::default();
            let log = dir.path().join("log");
            append(b, &log, &lines(82));
            hlaup::write(b, &dir.path().join("log.first"), "4096").unwrap();
            let p = Probe::new(false);
            let s = feed
                .subscribe(b, Follow::new(b, 1, "j1", &log, 0), None, p.sink())
                .unwrap();
            assert_eq!(
                s,
                Subscribed {
                    from: 4096,
                    pruned: Some(4096)
                }
            );
            let first = p.chunks().into_iter().next().expect("a chunk");
            assert_eq!(first.from, 4096);
            // at the first byte or above: nothing pruned
            let s = feed
                .subscribe(
                    b,
                    Follow::new(b, 2, "j1", &log, 5000),
                    None,
                    Probe::new(false).sink(),
                )
                .unwrap();
            assert_eq!(
                s,
                Subscribed {
                    from: 5000,
                    pruned: None
                }
            );
        })
        .unwrap();
    }

    // [D] a subscribe from the middle sends the rest of the log, then each new write from where the rest ended
    #[test]
    fn subscribe_from_the_middle_sends_the_rest_then_follows() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let feed = LogFeed::default();
            let log = dir.path().join("log");
            append(b, &log, b"zero\none\ntwo\n");
            let p = Probe::new(false);
            let s = feed
                .subscribe(b, Follow::new(b, 1, "j1", &log, 5), None, p.sink())
                .unwrap();
            assert_eq!(s.from, 5);
            assert_eq!(p.text(), "one\ntwo\n");
            let end = append(b, &log, b"three\n");
            feed.wrote(b, "j1", 1, &log, end, 0);
            assert_eq!(p.text(), "one\ntwo\nthree\n");
            let chunks = p.chunks();
            assert_eq!(chunks.last().map(|c| (c.from, c.to)), Some((13, 19)));
        })
        .unwrap();
    }

    // [D] Review focus 3: a job that ended gets the rest of its log and its end at once, and no subscription stays
    #[test]
    fn subscribe_after_the_end_sends_the_rest_and_the_end() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let feed = LogFeed::default();
            let log = dir.path().join("log");
            append(b, &log, b"one\ntwo\n");
            let p = Probe::new(false);
            feed.subscribe(
                b,
                Follow::new(b, 1, "j1", &log, 4),
                Some(ExecStatus::Done),
                p.sink(),
            )
            .unwrap();
            let got = p.events();
            assert!(
                matches!(&got[0], FeedEvent::Chunk(c) if c.text == "two\n"),
                "{got:?}"
            );
            assert_eq!(
                got.last(),
                Some(&FeedEvent::End(LogEnd {
                    id: "j1".into(),
                    end: 8,
                    status: ExecStatus::Done
                }))
            );
            assert_eq!(got.len(), 2, "{got:?}");
            assert_eq!(feed.count(1), 0, "no subscription stays");
        })
        .unwrap();
    }

    // [D] a running job's end: the subscribers get the end after the last chunk and are done
    #[test]
    fn a_running_jobs_end_reaches_its_subscribers_once() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let feed = LogFeed::default();
            let log = dir.path().join("log");
            let p = Probe::new(false);
            feed.subscribe(b, Follow::new(b, 1, "j1", &log, 0), None, p.sink())
                .unwrap();
            let end = append(b, &log, b"last\n");
            feed.ended(b, "j1", &log, end, ExecStatus::Done);
            let got = p.events();
            assert!(
                matches!(&got[0], FeedEvent::Chunk(c) if c.text == "last\n"),
                "{got:?}"
            );
            assert!(
                matches!(&got[1], FeedEvent::End(e) if e.end == 5),
                "{got:?}"
            );
            assert_eq!(feed.count(1), 0);
        })
        .unwrap();
    }

    // [D] Review focus 5: a connection that closed has no subscription, and a later write queues nothing for it
    #[test]
    fn a_closed_connection_drops_its_log_subscriptions() {
        saman::entry(|b2| {
            let dir = tempfile::tempdir().unwrap();
            let feed = LogFeed::default();
            let log = dir.path().join("log");
            let (a, b) = (Probe::new(false), Probe::new(true));
            feed.subscribe(b2, Follow::new(b2, 1, "j1", &log, 0), None, a.sink())
                .unwrap();
            feed.subscribe(b2, Follow::new(b2, 1, "j2", &log, 0), None, b.sink())
                .unwrap();
            feed.subscribe(
                b2,
                Follow::new(b2, 2, "j1", &log, 0),
                None,
                Probe::new(false).sink(),
            )
            .unwrap();
            assert_eq!(feed.count(1), 2);
            feed.closed(1);
            assert_eq!(feed.count(1), 0);
            assert_eq!(feed.count(2), 1, "another connection's subscription stays");
            let end = append(b2, &log, b"later\n");
            feed.wrote(b2, "j1", 1, &log, end, 0);
            assert!(a.events().is_empty(), "{:?}", a.events());
            assert!(feed.queued(1, "j2").is_empty());
            // an unsubscribe of a job it does not follow says so
            assert!(!feed.unsubscribe(1, "j1"));
            assert!(feed.unsubscribe(2, "j1"));
        })
        .unwrap();
    }

    /// A subscription to job `j` of the log at LOG (one line in it), whose sink is held at its first event until DONE
    /// is set (or a bound of spins passes: the call that must wait for the subscription ends it). The first event is
    /// sent after the log's end and the bytes are read and before the entry in the map: the step's middle. Returns the
    /// thread of the subscribe, and the flag that is set when the sink is held.
    fn subscribing_held(
        feed: &Arc<LogFeed>,
        log: &Path,
        probe: &Probe,
        done: &Arc<AtomicBool>,
    ) -> (std::thread::JoinHandle<()>, Arc<AtomicBool>) {
        let held = Arc::new(AtomicBool::new(false));
        let (feed, log, done, held2) = (
            Arc::clone(feed),
            log.to_path_buf(),
            Arc::clone(done),
            Arc::clone(&held),
        );
        let got = Arc::clone(&probe.got);
        let sink: Sink = Box::new(move |e| {
            if !held2.swap(true, Ordering::SeqCst) {
                for _ in 0..5_000_000 {
                    if done.load(Ordering::SeqCst) {
                        break;
                    }
                    std::hint::spin_loop();
                }
            }
            saman::lock(&got).push(e.clone());
            Delivery::Sent
        });
        let thread = saman::spawn_thread("feed-subscribe", move |b| {
            feed.subscribe(b, Follow::new(b, 1, "j", &log, 0), None, sink)
                .unwrap();
        })
        .unwrap();
        (thread, held)
    }

    /// Spins until FLAG is set; a bound fails the test instead of hanging it.
    fn until(flag: &AtomicBool) {
        for _ in 0..500_000_000u64 {
            if flag.load(Ordering::SeqCst) {
                return;
            }
            std::hint::spin_loop();
        }
        panic!("a thread did not reach its step");
    }

    // a write told while a subscription is between its read of the log and its entry in the map is not lost: the write
    // waits for the subscription, then finds the entry
    #[test]
    fn a_write_told_while_a_subscription_starts_reaches_it() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let log = dir.path().join("log");
            append(b, &log, b"first\n");
            let feed = Arc::new(LogFeed::default());
            let probe = Probe::new(false);
            let done = Arc::new(AtomicBool::new(false));
            let (subscribing, held) = subscribing_held(&feed, &log, &probe, &done);
            until(&held);
            let end = append(b, &log, b"second\n");
            feed.wrote(b, "j", 1, &log, end, 1);
            done.store(true, Ordering::SeqCst);
            saman::join(b, subscribing).expect("the subscribe ends");
            assert_eq!(
                probe.text(),
                "first\nsecond\n",
                "no byte lost or sent twice"
            );
            let chunks = probe.chunks();
            assert!(
                chunks.windows(2).all(|w| w[0].to == w[1].from),
                "the chunks join: {chunks:?}"
            );
        })
        .unwrap();
    }

    // the end of a job told while a subscription is between its read and its entry reaches it: the end waits for the
    // subscription, then finds the entry
    #[test]
    fn a_jobs_end_told_while_a_subscription_starts_reaches_it() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let log = dir.path().join("log");
            let first = append(b, &log, b"first\n");
            let feed = Arc::new(LogFeed::default());
            let probe = Probe::new(false);
            let done = Arc::new(AtomicBool::new(false));
            let (subscribing, held) = subscribing_held(&feed, &log, &probe, &done);
            until(&held);
            feed.ended(b, "j", &log, first, ExecStatus::Done);
            done.store(true, Ordering::SeqCst);
            saman::join(b, subscribing).expect("the subscribe ends");
            let got = probe.events();
            assert!(
                matches!(got.last(), Some(FeedEvent::End(e)) if e.end == first),
                "the subscriber got the end: {got:?}"
            );
            assert_eq!(
                feed.count(1),
                0,
                "a subscription to an ended job is not kept"
            );
        })
        .unwrap();
    }
}
