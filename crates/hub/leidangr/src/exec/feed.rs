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

    /// The bytes from `next` to END of the log at PATH, as chunks queued (each at its time AT_MS, or the log's own note
    /// of it when AT_MS is 0); `last`: the job ended, so a character cut at the end is sent as it is.
    fn take(
        &mut self,
        b: &saman::Blocking,
        id: &str,
        path: &Path,
        end: u64,
        at_ms: u64,
        last: bool,
    ) {
        if self.next >= end {
            return;
        }
        if matches!(self.queue.back(), Some(FeedEvent::Resync(_))) {
            // still behind: the client reads the gap itself
            self.push(id, vec![], end);
            self.next = end;
            return;
        }
        let bytes = super::logbytes::read_range(b, path, self.next, end);
        let mut events = Vec::new();
        let mut at = self.next;
        for len in pieces(&bytes, last) {
            let piece = &bytes[(at - self.next) as usize..][..len];
            events.push(FeedEvent::Chunk(LogChunk {
                id: id.to_string(),
                attempt: self.attempt,
                from: at,
                to: at + len as u64,
                at_ms: if at_ms == 0 {
                    super::logbytes::time_of(b, path, at)
                } else {
                    at_ms
                },
                text: String::from_utf8_lossy(piece).into_owned(),
            }));
            at += len as u64;
        }
        self.push(id, events, at);
        self.next = at;
    }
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
        let mut subs = saman::lock(&self.subs);
        let mut gone = Vec::new();
        for (key, sub) in subs.iter_mut().filter(|(k, _)| k.1 == job) {
            let alive = sub.drain();
            sub.attempt = attempt;
            sub.take(b, job, path, to, at_ms, false);
            if !(alive && sub.drain()) {
                gone.push(key.clone());
            }
        }
        for key in gone {
            subs.remove(&key);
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
        // the log's end, the read of the bytes and the entry in the map are one step under the lock, so no write falls
        // between them: a write told (`wrote`) before this lock is in the log's end read below, one told after it finds
        // the entry
        let mut subs = saman::lock(&self.subs);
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
            subs.insert((conn, job.to_string()), sub);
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
        let mut subs = saman::lock(&self.subs);
        let keys: Vec<(u64, String)> = subs.keys().filter(|k| k.1 == job).cloned().collect();
        for key in keys {
            let Some(mut sub) = subs.remove(&key) else {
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
}
