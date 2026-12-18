//! The owner's side of a file's upkeep: what the thread that writes a file keeps (the pressure gauge, the frames that wait
//! for a checkpoint, the sync thread) and the events that move it. The store thread ([`crate::Store`]) and a caller that
//! keeps its own connection ([`crate::open_owned`]) both hold one, so the checkpoint trigger, the pressure and the disk's
//! report have one code. The holder is the one writer of it.

use crate::pressure::{Event, Gauge};
use crate::sync::Syncer;
use crate::thread::{Out, WAL_SOFT, asks_again, feed};
use crate::wal::Frames;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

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
    syncer: Option<Syncer>,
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
        let pending = self.frames.pending() * self.page;
        self.feed(Event::Checkpointed(pending));
        if asks_again(copied, pending)
            && let Some(s) = &self.syncer
        {
            s.ask();
        }
    }

    /// A write committed: the frames it left in the log go to the gauge, and a log past `WAL_SOFT` makes a checkpoint due.
    pub(crate) fn committed(&mut self) {
        self.frames.committed(self.log.load(Ordering::Relaxed));
        let wal = self.frames.pending() * self.page;
        self.feed(Event::Wal(wal));
        if wal > WAL_SOFT {
            self.due = true;
        }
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

    /// The store's own pressure reading now.
    pub(crate) fn reading(&self) -> crate::pressure::Reading {
        self.gauge.reading()
    }

    /// The sync thread ends, and its connection closes.
    pub(crate) fn end(self, b: &saman::Blocking) {
        if let Some(s) = self.syncer {
            s.end(b);
        }
    }
}
