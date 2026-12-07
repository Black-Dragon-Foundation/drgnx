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
    queue: VecDeque<FeedEvent>,
}

/// The subscribers of every job's log, by connection and job id.
#[derive(Default)]
pub struct LogFeed {
    subs: Mutex<BTreeMap<(u64, String), Sub>>,
}

impl LogFeed {
    /// The log of JOB (attempt ATTEMPT), kept at PATH, now ends at TO; the runner read the new bytes at AT_MS.
    pub fn wrote(&self, _job: &str, _attempt: u32, _path: &Path, _to: u64, _at_ms: u64) {}

    /// Connection CONN follows job JOB's log, kept at PATH, from byte AT. ENDED: how the job ended, when it did.
    pub fn subscribe(
        &self,
        conn: u64,
        job: &str,
        _path: &Path,
        at: u64,
        _ended: Option<ExecStatus>,
        sink: Sink,
    ) -> Result<Subscribed, villa::Error> {
        saman::lock(&self.subs).insert(
            (conn, job.to_string()),
            Sub {
                sink,
                next: at,
                queue: VecDeque::new(),
            },
        );
        Ok(Subscribed {
            from: at,
            pruned: None,
        })
    }

    /// Connection CONN no longer follows job JOB; whether it did.
    pub fn unsubscribe(&self, conn: u64, job: &str) -> bool {
        saman::lock(&self.subs)
            .get(&(conn, job.to_string()))
            .is_some_and(|s| {
                s.next == u64::MAX
                    && s.queue.is_empty()
                    && (s.sink)(&FeedEvent::Resync(LogResync {
                        id: job.to_string(),
                        end: 0,
                    })) == Delivery::Gone
            })
    }

    /// Connection CONN is gone.
    pub fn closed(&self, _conn: u64) {}

    /// Job JOB ended with its log at END bytes: its subscribers get what is left and the end, and are done.
    pub fn ended(&self, _job: &str, _path: &Path, _end: u64, _status: ExecStatus) {}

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
    fn append(path: &Path, bytes: &[u8]) -> u64 {
        let mut f = eitri::fs::append(path, true).unwrap();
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
        let dir = tempfile::tempdir().unwrap();
        let feed = LogFeed::default();
        let log = dir.path().join("log");
        let p = Probe::new(false);
        feed.subscribe(1, "j1", &log, 0, None, p.sink()).unwrap();
        let write = lines(2048);
        let to = append(&log, &write);
        feed.wrote("j1", 1, &log, to, 5);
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
        feed.subscribe(1, "j2", &long, 0, None, q.sink()).unwrap();
        let line = vec![b'a'; 100 * 1024];
        let to = append(&long, &line);
        feed.wrote("j2", 1, &long, to, 6);
        let chunks = q.chunks();
        assert_eq!(chunks.len(), 2, "{} chunks", chunks.len());
        assert!(chunks.iter().all(|c| c.text.len() <= CHUNK));
        assert_eq!(q.text().as_bytes(), &line[..]);
    }

    // [D] Review focus 1: a write whose 65,536th byte is inside `é` is cut before the character, never inside it
    #[test]
    fn a_cut_inside_a_character_is_whole_on_the_client() {
        let dir = tempfile::tempdir().unwrap();
        let feed = LogFeed::default();
        let log = dir.path().join("log");
        let p = Probe::new(false);
        feed.subscribe(1, "j1", &log, 0, None, p.sink()).unwrap();
        let mut write = vec![b'a'; CHUNK - 1];
        write.extend_from_slice("é".as_bytes());
        write.extend_from_slice(b"bbbbbbbbbb");
        let to = append(&log, &write);
        feed.wrote("j1", 1, &log, to, 0);
        let chunks = p.chunks();
        assert_eq!(chunks.len(), 2, "{} chunks", chunks.len());
        assert_eq!(chunks[0].to, (CHUNK - 1) as u64, "cut before the é");
        assert!(chunks[1].text.starts_with('é'));
        assert_eq!(p.text().as_bytes(), &write[..]);
    }

    // [D] a client that does not read: 300 writes with nothing taken leave at most 256 events, the last a resync to the
    // log's end, and no chunk after it
    #[test]
    fn a_full_queue_drops_its_chunks_and_sends_one_resync() {
        let dir = tempfile::tempdir().unwrap();
        let feed = LogFeed::default();
        let log = dir.path().join("log");
        let p = Probe::new(true);
        feed.subscribe(1, "j1", &log, 0, None, p.sink()).unwrap();
        let mut end = 0;
        for _ in 0..300 {
            end = append(&log, b"line\n");
            feed.wrote("j1", 1, &log, end, 0);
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
        let end = append(&log, b"after\n");
        feed.wrote("j1", 1, &log, end, 0);
        let got = p.events();
        assert!(
            matches!(got.first(), Some(FeedEvent::Resync(r)) if r.end == 1500),
            "{got:?}"
        );
        assert!(
            matches!(got.last(), Some(FeedEvent::Chunk(c)) if c.from == 1500 && c.text == "after\n"),
            "{got:?}"
        );
    }

    // [D] a subscribe below `log.first` starts at it and says so
    #[test]
    fn a_subscribe_below_the_first_byte_answers_pruned() {
        let dir = tempfile::tempdir().unwrap();
        let feed = LogFeed::default();
        let log = dir.path().join("log");
        append(&log, &lines(82));
        hlaup::write(&dir.path().join("log.first"), "4096").unwrap();
        let p = Probe::new(false);
        let s = feed.subscribe(1, "j1", &log, 0, None, p.sink()).unwrap();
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
            .subscribe(2, "j1", &log, 5000, None, Probe::new(false).sink())
            .unwrap();
        assert_eq!(
            s,
            Subscribed {
                from: 5000,
                pruned: None
            }
        );
    }

    // [D] a subscribe from the middle sends the rest of the log, then each new write from where the rest ended
    #[test]
    fn subscribe_from_the_middle_sends_the_rest_then_follows() {
        let dir = tempfile::tempdir().unwrap();
        let feed = LogFeed::default();
        let log = dir.path().join("log");
        append(&log, b"zero\none\ntwo\n");
        let p = Probe::new(false);
        let s = feed.subscribe(1, "j1", &log, 5, None, p.sink()).unwrap();
        assert_eq!(s.from, 5);
        assert_eq!(p.text(), "one\ntwo\n");
        let end = append(&log, b"three\n");
        feed.wrote("j1", 1, &log, end, 0);
        assert_eq!(p.text(), "one\ntwo\nthree\n");
        let chunks = p.chunks();
        assert_eq!(chunks.last().map(|c| (c.from, c.to)), Some((13, 19)));
    }

    // [D] Review focus 3: a job that ended gets the rest of its log and its end at once, and no subscription stays
    #[test]
    fn subscribe_after_the_end_sends_the_rest_and_the_end() {
        let dir = tempfile::tempdir().unwrap();
        let feed = LogFeed::default();
        let log = dir.path().join("log");
        append(&log, b"one\ntwo\n");
        let p = Probe::new(false);
        feed.subscribe(1, "j1", &log, 4, Some(ExecStatus::Done), p.sink())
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
    }

    // [D] a running job's end: the subscribers get the end after the last chunk and are done
    #[test]
    fn a_running_jobs_end_reaches_its_subscribers_once() {
        let dir = tempfile::tempdir().unwrap();
        let feed = LogFeed::default();
        let log = dir.path().join("log");
        let p = Probe::new(false);
        feed.subscribe(1, "j1", &log, 0, None, p.sink()).unwrap();
        let end = append(&log, b"last\n");
        feed.ended("j1", &log, end, ExecStatus::Done);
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
    }

    // [D] Review focus 5: a connection that closed has no subscription, and a later write queues nothing for it
    #[test]
    fn a_closed_connection_drops_its_log_subscriptions() {
        let dir = tempfile::tempdir().unwrap();
        let feed = LogFeed::default();
        let log = dir.path().join("log");
        let (a, b) = (Probe::new(false), Probe::new(true));
        feed.subscribe(1, "j1", &log, 0, None, a.sink()).unwrap();
        feed.subscribe(1, "j2", &log, 0, None, b.sink()).unwrap();
        feed.subscribe(2, "j1", &log, 0, None, Probe::new(false).sink())
            .unwrap();
        assert_eq!(feed.count(1), 2);
        feed.closed(1);
        assert_eq!(feed.count(1), 0);
        assert_eq!(feed.count(2), 1, "another connection's subscription stays");
        let end = append(&log, b"later\n");
        feed.wrote("j1", 1, &log, end, 0);
        assert!(a.events().is_empty(), "{:?}", a.events());
        assert!(feed.queued(1, "j2").is_empty());
        // an unsubscribe of a job it does not follow says so
        assert!(!feed.unsubscribe(1, "j1"));
        assert!(feed.unsubscribe(2, "j1"));
    }
}
