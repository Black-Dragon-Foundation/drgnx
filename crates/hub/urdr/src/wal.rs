//! The frames that a store's WAL holds and that no checkpoint has copied back to the database file.
//!
//! The WAL file's size is no evidence of a checkpoint that is behind: after a checkpoint SQLite cuts the file back to
//! `journal_size_limit`, not to nothing, so a file can stay at that size with no frame left to copy. The store thread owns
//! one [`Frames`] and is its only writer. It has two sources, both events: SQLite's WAL hook (the frames in the log after
//! each commit) and the result of a checkpoint (the frames of the log and the frames copied back).

/// How many frames the WAL holds, and how many of them a checkpoint has copied back.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Frames {
    /// The frames in the log after the last commit.
    total: u64,
    /// The frames the last checkpoint of this log copied back.
    backfilled: u64,
}

impl Frames {
    /// A commit left N frames in the log. A log that holds fewer than before was restarted from its start (SQLite does
    /// it when a writer begins and a checkpoint had copied back every frame): nothing of the new log is copied back. The
    /// frames that this commit wrote.
    pub(crate) fn committed(&mut self, n: u64) -> u64 {
        let before = std::mem::replace(&mut self.total, n);
        if n < before {
            self.backfilled = 0;
            return n;
        }
        n - before
    }

    /// A checkpoint saw LOG frames in the log and copied DONE of them back. A report of more frames than the commits
    /// told of is of another log (this one was restarted since): it says nothing of this log. A report of no frame is of a
    /// log that was cut to nothing.
    pub(crate) fn checkpointed(&mut self, log: u64, done: u64) {
        if log == 0 {
            *self = Frames::default();
        } else if log <= self.total {
            self.backfilled = done.min(log);
        }
    }

    /// The frames in the log, copied back or not: the size of its file.
    pub(crate) fn total(&self) -> u64 {
        self.total
    }

    /// The frames that no checkpoint has copied back.
    pub(crate) fn pending(&self) -> u64 {
        self.total.saturating_sub(self.backfilled)
    }
}

#[cfg(test)]
mod tests {
    //! test-pattern: pure (no store, no clock, no process): the counts that the hook and a checkpoint report, in the
    //! orders SQLite gives them.
    use super::*;

    /// A checkpoint that copied every frame back leaves none pending, though the log (and its file) stays as large.
    #[test]
    fn a_checkpoint_that_copied_everything_back_leaves_nothing_pending() {
        let mut f = Frames::default();
        f.committed(16_000);
        assert_eq!(f.pending(), 16_000);
        f.checkpointed(16_000, 16_000);
        assert_eq!(f.pending(), 0);
    }

    /// A checkpoint that a reader held back leaves the rest pending, and the commits after it add to it.
    #[test]
    fn a_checkpoint_that_a_reader_held_back_leaves_the_rest_pending() {
        let mut f = Frames::default();
        f.committed(100);
        f.checkpointed(100, 60);
        assert_eq!(f.pending(), 40);
        f.committed(110);
        assert_eq!(f.pending(), 50);
    }

    /// A log that restarts from its start counts from nothing: the frames of the old log are not subtracted.
    #[test]
    fn a_log_that_restarts_counts_from_nothing() {
        let mut f = Frames::default();
        assert_eq!(f.committed(500), 500);
        f.checkpointed(500, 500);
        assert_eq!(f.committed(3), 3, "the frames of this commit alone");
        assert_eq!(f.pending(), 3);
        assert_eq!(f.committed(10), 7);
    }

    /// A log that was cut to nothing holds no frame, and none of it waits: before, all its frames counted as pending again
    /// until the next commit.
    #[test]
    fn a_log_that_was_cut_holds_nothing() {
        let mut f = Frames::default();
        f.committed(500);
        f.checkpointed(500, 500);
        f.checkpointed(0, 0);
        assert_eq!((f.total(), f.pending()), (0, 0));
        assert_eq!(f.committed(3), 3);
        assert_eq!(f.pending(), 3);
    }

    /// A report of a log that this log's commits do not reach is of an older one: it changes nothing.
    #[test]
    fn a_report_of_another_log_changes_nothing() {
        let mut f = Frames::default();
        f.committed(500);
        f.checkpointed(500, 500);
        f.committed(3);
        f.checkpointed(500, 500);
        assert_eq!(f.pending(), 3);
    }
}
