//! The owner's side of a file's upkeep: what the thread that writes a file keeps (the pressure gauge, the frames that wait
//! for a checkpoint, the sync thread) and the events that move it. The store thread ([`crate::Store`]) and a caller that
//! writes on its own thread ([`crate::open_owned`]) both hold one, so the checkpoint trigger, the pressure and the disk's
//! report have one code. The holder is the one writer of it.

use crate::pressure::{Event, Gauge};
use crate::sync::Syncer;
use crate::thread::{Out, WAL_SOFT, asks_again, feed};
use crate::wal::Frames;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

/// The owner's upkeep state of one file.
pub(crate) struct Keeper {
    gauge: Gauge,
    out: Out,
    /// The frames that wait for a checkpoint: the owner is their one writer.
    frames: Frames,
    /// A write left the WAL past `WAL_SOFT`: a checkpoint is due (an event of a write, never a timer).
    due: bool,
    /// The bytes of a WAL page.
    page: u64,
    /// The frames in the log after the last commit: SQLite's WAL hook on the owner's connection sets it.
    log: Arc<AtomicU64>,
    /// What was said of a log that is far over its limit.
    over: Over,
    /// When a cut of the log was last asked.
    asked: Asked,
    syncer: Option<Syncer>,
}

/// The size of the log at which a cut was last asked (none: 0). While something that is no read of this process holds the
/// log, each cut fails and each holds the writes for a moment, so the next one is asked only when the log has grown.
#[derive(Default)]
struct Asked(u64);

impl Asked {
    /// A commit left a log of SIZE bytes. It asks for a cut when the log is at its LIMIT, and has grown by a quarter of
    /// the limit since the last ask. A log under its limit begins again, and so does one that was cut. ASK says whether it
    /// was taken: one that came while a cut runs is none, and the next commit asks again.
    fn commit(&mut self, size: u64, limit: u64, ask: impl FnOnce() -> bool) {
        if size < limit {
            self.0 = 0;
        } else if (self.0 == 0 || size >= self.0.saturating_add(limit / 4)) && ask() {
            self.0 = size;
        }
    }
}

/// The size at which a log over its limit was last said (none: 0), so that it is said each time that it has doubled and not
/// at each commit.
#[derive(Default)]
struct Over(u64);

impl Over {
    /// Whether a log of SIZE bytes is to be said now: it is twice its LIMIT, or twice the size said last. A log under its
    /// limit begins again.
    fn doubled(&mut self, size: u64, limit: u64) -> bool {
        if size < limit {
            self.0 = 0;
            return false;
        }
        let due = size >= self.0.max(limit).saturating_mul(2);
        if due {
            self.0 = size;
        }
        due
    }
}

impl Keeper {
    pub(crate) fn new(
        gauge: Gauge,
        out: Out,
        page: u64,
        log: Arc<AtomicU64>,
        syncer: Option<Syncer>,
    ) -> Keeper {
        Keeper {
            gauge,
            out,
            frames: Frames::default(),
            due: false,
            page,
            log,
            over: Over::default(),
            asked: Asked::default(),
            syncer,
        }
    }

    /// A measurement of the owner's work (a commit's time, a request's age) goes to the gauge.
    pub(crate) fn feed(&mut self, event: Event) {
        feed(&mut self.gauge, &self.out, event);
    }

    /// A checkpoint ran: what it copied back is no longer pending, and the gauge hears it. The report asks the next
    /// checkpoint while frames wait over the soft limit and this one made progress (no progress is a reader holding the
    /// log: a write asks again).
    pub(crate) fn checkpointed(&mut self, in_log: u64, copied: u64) {
        self.frames.checkpointed(in_log, copied);
        if in_log == 0 {
            // a write that changes nothing runs no hook: it must not find the count of the log that was cut
            self.log.store(0, Ordering::Relaxed);
            // the next commit can be larger than the limit
            self.asked = Asked::default();
        }
        let pending = self.frames.pending() * self.page;
        self.feed(Event::Checkpointed(pending));
        if asks_again(copied, pending)
            && let Some(s) = &self.syncer
        {
            s.ask();
        }
    }

    /// A write committed: its time (when the owner measures it) with the bytes that it wrote, then the frames that wait in
    /// the log, go to the gauge, and a log past `WAL_SOFT` makes a checkpoint due.
    pub(crate) fn committed(&mut self, took: Option<Duration>) {
        let written = self.frames.committed(self.log.load(Ordering::Relaxed));
        if let Some(took) = took {
            let bytes = written * self.page;
            self.feed(Event::Commit { took, bytes });
        }
        let wal = self.frames.pending() * self.page;
        self.feed(Event::Wal(wal));
        if wal > WAL_SOFT {
            self.due = true;
        }
        let (size, limit) = (
            self.frames.total() * self.page,
            self.gauge.limits().wal_hard,
        );
        if let Some(s) = &self.syncer {
            self.asked.commit(size, limit, || s.cut());
        }
        if self.over.doubled(size, limit) {
            tracing::warn!(
                store = %self.out.name,
                bytes = size,
                limit,
                "urdr: the log of the store is over its limit: a read that does not end keeps it from being cut"
            );
        }
    }

    /// Whether the log is being cut, or waits for the reads that hold it: background work waits for the report of its end.
    /// When something that is no read of this process holds the log, the cut ends without success and the work goes on; its
    /// next commit asks for a cut again.
    pub(crate) fn is_cutting(&self) -> bool {
        self.syncer.as_ref().is_some_and(Syncer::is_cutting)
    }

    /// When a checkpoint is due, ask the sync thread (which flushes on a connection of its own: nothing here waits) and say
    /// so.
    pub(crate) fn ask_if_due(&mut self) -> bool {
        if !self.due {
            return false;
        }
        self.due = false;
        if let Some(s) = &self.syncer {
            s.ask();
        }
        true
    }

    /// A `TRUNCATE` checkpoint is asked of the sync thread, which answers REPLY when it has run (a store with no sync
    /// thread, a read-only one, answers that it cannot).
    pub(crate) fn truncate(&mut self, reply: tokio::sync::oneshot::Sender<crate::Result<bool>>) {
        match &self.syncer {
            Some(s) => s.truncate(reply),
            None => {
                saman::delivered(reply.send(Err(crate::Error::ReadOnly)), "urdr truncate");
            }
        }
    }

    /// Another file stands at the path and is open now: its pages are PAGE bytes, nothing of it waits for a checkpoint,
    /// and SYNCER is its sync thread (the old one ends).
    pub(crate) fn reopened(&mut self, b: &saman::Blocking, page: u64, syncer: Option<Syncer>) {
        if let Some(s) = self.syncer.take() {
            s.end(b);
        }
        self.syncer = syncer;
        self.page = page;
        self.frames = Frames::default();
        self.due = false;
        self.log.store(0, Ordering::Relaxed);
    }

    /// The sync thread ends and its connection closes, before the store opens another file at its path
    /// ([`Keeper::reopened`] gives the next one).
    pub(crate) fn let_go(&mut self, b: &saman::Blocking) {
        if let Some(s) = self.syncer.take() {
            s.end(b);
        }
    }

    /// The sync thread ends, and its connection closes.
    pub(crate) fn end(self, b: &saman::Blocking) {
        if let Some(s) = self.syncer {
            s.end(b);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Asked, Over};

    /// A cut is asked at the limit, and after one that failed only when the log has grown by a quarter of it, not at each
    /// commit; a log under its limit begins again.
    #[test]
    fn a_cut_that_failed_is_asked_again_when_the_log_has_grown() {
        let mut asked = Asked::default();
        let mut due = Vec::new();
        for size in [10, 64, 65, 79, 80, 81, 95, 100, 115, 116, 0, 63, 70, 71] {
            asked.commit(size, 64, || {
                due.push(size);
                true
            });
        }
        assert_eq!(due, [64, 80, 100, 116, 70]);
    }

    /// Catches: a commit whose ask came while a cut ran counted as an ask. That cut failed, and the next one came only when
    /// the log had grown by a further quarter.
    #[test]
    fn an_ask_that_was_not_taken_does_not_count() {
        let mut asked = Asked::default();
        let mut due = Vec::new();
        for (size, runs) in [(64, false), (80, true), (81, false), (82, false)] {
            asked.commit(size, 64, || {
                due.push(size);
                !runs
            });
        }
        assert_eq!(due, [64, 80, 81]);
    }

    /// The log over its limit is said at twice the limit and then each time that it has doubled, not at each commit; after a
    /// cut it begins again.
    #[test]
    fn a_log_over_its_limit_is_said_each_time_that_it_has_doubled() {
        let mut over = Over::default();
        let said = |over: &mut Over, sizes: &[u64]| -> Vec<u64> {
            let due = |s: &&u64| over.doubled(**s, 64);
            sizes.iter().filter(due).copied().collect()
        };
        assert_eq!(
            said(&mut over, &[10, 64, 127, 130, 140, 259, 260, 500, 530]),
            [130, 260, 530]
        );
        assert_eq!(said(&mut over, &[0, 100, 128]), [128], "after a cut");
        assert_eq!(said(&mut Over::default(), &[u64::MAX - 1]), [u64::MAX - 1]);
    }
}
