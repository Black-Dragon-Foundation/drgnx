//! The tests feed (docs/develop/hub.md, "Test progress"): each change of a running job's test progress goes, as a
//! `jobs/tests` event, to the connections that subscribed (`jobs/tests/subscribe`). The queue's owner calls
//! [`TestsFeed::changed`] when it sets a job's progress; this struct's own methods are the only writers of its map, under
//! one lock. A subscriber has at most [`QUEUE`] events queued: past that its queue is dropped, and once it has room the
//! latest progress of each job it follows goes (the newer state wins, nothing older is replayed).

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::Mutex;

use runstav::methods::runners::{TestProgress, TestsEvent};

use crate::exec::feed::Delivery;

/// The most events one subscriber has queued.
pub const QUEUE: usize = 256;

/// Where a subscriber's events go: its connection.
pub type Sink = Box<dyn Fn(&TestsEvent) -> Delivery + Send + Sync>;

struct Sub {
    sink: Sink,
    /// The jobs it follows; none: every running job.
    ids: BTreeSet<String>,
    queue: VecDeque<TestsEvent>,
    /// Set when the queue was dropped for being full: the latest of each job waits here until there is room.
    latest: BTreeMap<String, TestProgress>,
}

impl Sub {
    fn follows(&self, job: &str) -> bool {
        self.ids.is_empty() || self.ids.contains(job)
    }

    /// Queues EV; a full queue is dropped for the latest of each job it held.
    fn offer(&mut self, ev: TestsEvent) {
        if !self.latest.is_empty() {
            self.latest.insert(ev.job, ev.progress);
            return;
        }
        if self.queue.len() >= QUEUE {
            for e in self.queue.drain(..) {
                self.latest.insert(e.job, e.progress);
            }
            self.latest.insert(ev.job, ev.progress);
            return;
        }
        self.queue.push_back(ev);
    }

    /// Hands the queue to the sink, oldest first, until it takes no more; then, with room, the latest of each job that
    /// was dropped. False when the connection is gone.
    fn drain(&mut self) -> bool {
        loop {
            while let Some(e) = self.queue.front() {
                match (self.sink)(e) {
                    Delivery::Sent => {
                        self.queue.pop_front();
                    }
                    Delivery::Backed => return true,
                    Delivery::Gone => return false,
                }
            }
            if self.latest.is_empty() {
                return true;
            }
            let latest = std::mem::take(&mut self.latest);
            self.queue.extend(
                latest
                    .into_iter()
                    .map(|(job, progress)| TestsEvent { job, progress }),
            );
        }
    }
}

/// The subscribers of the test progress, by connection.
#[derive(Default)]
pub struct TestsFeed {
    subs: Mutex<BTreeMap<u64, Sub>>,
}

impl TestsFeed {
    /// Connection CONN hears the progress of IDS (none: every job) from now on; a second call adds to the jobs it
    /// follows (and replaces its sink).
    pub fn subscribe(&self, conn: u64, ids: &[String], sink: Sink) {
        let mut subs = saman::lock(&self.subs);
        let sub = subs.entry(conn).or_insert_with(|| Sub {
            sink,
            ids: BTreeSet::new(),
            queue: VecDeque::new(),
            latest: BTreeMap::new(),
        });
        sub.ids.extend(ids.iter().cloned());
    }

    /// Connection CONN no longer hears IDS (none: any); true when it had a subscription.
    pub fn unsubscribe(&self, conn: u64, ids: &[String]) -> bool {
        let mut subs = saman::lock(&self.subs);
        let Some(sub) = subs.get_mut(&conn) else {
            return false;
        };
        if ids.is_empty() {
            subs.remove(&conn);
        } else if sub.ids.is_empty() {
            // it follows every job: a name it leaves is no change, and it stays subscribed
        } else {
            for id in ids {
                sub.ids.remove(id);
            }
            if sub.ids.is_empty() {
                subs.remove(&conn);
            }
        }
        true
    }

    /// Connection CONN is gone: its subscription goes with it.
    pub fn closed(&self, conn: u64) {
        saman::lock(&self.subs).remove(&conn);
    }

    /// Job JOB's progress is now PROGRESS: each subscriber that follows it is told.
    pub fn changed(&self, job: &str, progress: &TestProgress) {
        let mut subs = saman::lock(&self.subs);
        let mut gone = vec![];
        for (conn, sub) in subs.iter_mut() {
            if sub.follows(job) {
                sub.offer(TestsEvent {
                    job: job.to_string(),
                    progress: progress.clone(),
                });
            }
            if !sub.drain() {
                gone.push(*conn);
            }
        }
        for conn in gone {
            subs.remove(&conn);
        }
    }

    /// How many connections hold a subscription.
    pub fn count(&self) -> usize {
        saman::lock(&self.subs).len()
    }
}
