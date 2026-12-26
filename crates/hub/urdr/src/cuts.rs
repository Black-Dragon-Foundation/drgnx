//! Whether the log of a store is to be cut now: the one state of it ([`Cuts`]).
//!
//! A commit asks with the size that it leaves ([`Cuts::ask`]), and the sync thread says how each try ended
//! ([`Cuts::after`]). Both change the state at once, not through the report that the store takes in later: a report is behind
//! the commits that came meanwhile, and a rule that waited for it left a log at its limit when no more commit came.
//!
//! An ask that comes while a cut runs is refused. It is made good: after the end of each cut is noted, the sync thread looks
//! at the size of the log and asks as a commit does. A commit was refused before that note, so its bytes are in that size.
//!
//! A log that was not cut is held by a reader. The end of a read of this process is an event ([`crate::running`]), so the cut
//! is tried again then, until the log is cut. A reader outside this process gives no event, and each try holds the writes
//! for a moment: when it is clear that such a reader holds the log ([`Holder`]), the tries end, and the next one is asked
//! when the log has grown by a quarter of its limit.

use crate::sync::Report;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

/// How many times the background work of the store waits, in one cut, for the end of the reads that run. The first wait is
/// for the reads of an older state, which keep the newest frames from being copied back. The second is for those that began
/// meanwhile. After both the background work goes on, whoever holds the log.
pub(crate) const CUT_WAITS: u8 = 2;

/// The cut of a log.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Cut {
    /// None is asked.
    #[default]
    None,
    /// It runs or waits for reads, and the background work waits for it: for WAITS more ends of reads at most.
    Holds { waits: u8 },
    /// The background work goes on. The cut is tried again at the end of the reads that run.
    Behind,
}

/// Who holds the log, by what the tries of one cut found. Before each try, all reads of this process have ended that ran at
/// the end of the one before. So a holder that stands where it stood then is not one of them.
#[derive(Debug, Default)]
struct Holder {
    /// The frames that the log had at the last try.
    last: Option<i64>,
    /// How many tries, one after the other, found the holder where it was.
    still: u8,
}

impl Holder {
    /// The next try found TRIED. Whether the holder is a reader outside this process.
    fn is_outside(&mut self, tried: &Tried) -> bool {
        let r = &tried.report;
        // fewer frames: the log began again, and nobody held it then
        let last = self.last.replace(r.log).filter(|last| *last <= r.log);
        // a read that began after the last try is on a state that has all frames of that try, so it does not keep them from
        // being copied. When all is copied and the log has the frames of the last try, the numbers say nothing: a write can
        // hold the last step, and a log that began again can have as many frames with a new question on it. Then the holder
        // is outside only if no work of this process ran in that step
        let stood = last.is_some_and(|last| r.done < last || (!tried.ours && r.log == last));
        self.still = if stood { self.still + 1 } else { 0 };
        self.still >= 2
    }
}

#[derive(Debug, Default)]
struct State {
    cut: Cut,
    /// The size of the log at the last cut that let the background work go on without success (none: 0).
    tried: u64,
    holder: Holder,
}

impl State {
    /// Whether a log of SIZE bytes is to be cut: it is at its LIMIT, and has grown by a quarter of the limit since the last
    /// cut that failed.
    fn is_due(&self, size: u64, limit: u64) -> bool {
        size >= limit && (self.tried == 0 || size >= self.tried.saturating_add(limit / 4))
    }
}

/// What the end of a try leaves to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct After {
    /// The next try is due when the reads that run now have ended.
    pub again: bool,
    /// The background work goes on from here, and the log is not cut.
    pub gave_up: bool,
}

/// What a try of the cut found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Tried {
    pub report: Report,
    /// A read or a write of this process ran during its last step, so it can be what kept the log from being cut.
    pub ours: bool,
}

/// The state of the cut of one log.
pub(crate) struct Cuts {
    /// The limit that the store judged its last commit by. Its owner is the store's gauge, whose limits can change.
    limit: AtomicU64,
    state: Mutex<State>,
}

impl Cuts {
    /// LIMIT holds until the first commit.
    pub(crate) fn new(limit: u64) -> Cuts {
        Cuts {
            limit: limit.into(),
            state: Mutex::default(),
        }
    }

    /// A commit left a log of SIZE bytes, and its limit is LIMIT now: [`Cuts::ask`].
    pub(crate) fn committed(&self, size: u64, limit: u64) -> bool {
        self.limit.store(limit, Ordering::Release);
        self.ask(size)
    }

    /// The log has SIZE bytes. True when a cut begins with this ask: the asker sends it to the sync thread.
    pub(crate) fn ask(&self, size: u64) -> bool {
        let mut s = saman::lock(&self.state);
        let limit = self.limit.load(Ordering::Acquire);
        if size < limit {
            s.tried = 0;
            return false;
        }
        if matches!(s.cut, Cut::Holds { .. }) || !s.is_due(size, limit) {
            return false;
        }
        let begins = s.cut == Cut::None;
        // a cut that is behind has its next try already: the background work waits for it again
        s.cut = Cut::Holds { waits: CUT_WAITS };
        begins
    }

    /// Whether the background work waits for a cut.
    pub(crate) fn holds(&self) -> bool {
        matches!(saman::lock(&self.state).cut, Cut::Holds { .. })
    }

    /// A try of the cut ended with TRIED (none: an error of the disk or of SQLite). The log had SIZE bytes before it.
    pub(crate) fn after(&self, size: u64, tried: Option<&Tried>) -> After {
        let mut s = saman::lock(&self.state);
        let Some(t) = tried else {
            // no event tells that a disk is well again
            *s = State {
                tried: size,
                ..State::default()
            };
            return After {
                again: false,
                gave_up: true,
            };
        };
        // a cut log has no frame
        if t.report.log == 0 {
            *s = State::default();
            return After {
                again: false,
                gave_up: false,
            };
        }
        let outside = s.holder.is_outside(t);
        if let Cut::Holds { waits } = s.cut {
            if let Some(waits) = waits.checked_sub(1) {
                s.cut = Cut::Holds { waits };
                return After {
                    again: true,
                    gave_up: false,
                };
            }
            s.tried = size;
        }
        let gave_up = matches!(s.cut, Cut::Holds { .. });
        if outside {
            s.cut = Cut::None;
            s.holder = Holder::default();
        } else {
            s.cut = Cut::Behind;
        }
        After {
            again: !outside,
            gave_up,
        }
    }

    /// The log was cut to nothing by another way than a cut of this state.
    pub(crate) fn emptied(&self) {
        saman::lock(&self.state).tried = 0;
    }
}

#[cfg(test)]
mod tests {
    //! test-pattern: pure (no store, no clock, no process): the order of asks and ends of tries.
    use super::*;

    const LIMIT: u64 = 64;

    /// A try that did not cut the log, while nothing of this process ran.
    fn held(log: i64, done: i64) -> Tried {
        Tried {
            report: Report {
                busy: true,
                log,
                done,
            },
            ours: false,
        }
    }

    const CUT: Tried = Tried {
        report: Report {
            busy: false,
            log: 0,
            done: 0,
        },
        ours: false,
    };

    /// CUTS after the tries of one cut that a reader outside held at 10 frames, with a log of SIZE bytes.
    fn fails(cuts: &Cuts, size: u64) {
        for waits in (0..=CUT_WAITS).rev() {
            let after = cuts.after(size, Some(&held(20, 10)));
            assert_eq!((after.again, after.gave_up), (waits > 0, waits == 0));
        }
    }

    /// Each failed cut holds the writes for a moment: the next one is asked when the log has grown, and a log under its
    /// limit begins again.
    #[test]
    fn a_cut_that_failed_is_asked_again_when_the_log_has_grown() {
        let cuts = Cuts::new(LIMIT);
        let mut due = Vec::new();
        for size in [10, 64, 65, 79, 80, 81, 95, 100, 115, 116, 0, 63, 70, 71] {
            if cuts.ask(size) {
                due.push(size);
                fails(&cuts, size);
            }
        }
        assert_eq!(due, [64, 80, 100, 116, 70]);
    }

    /// A log that was cut begins again: the next commit at the limit asks, whatever the size of the log that is gone was.
    /// So it is after a cut to nothing by another way.
    #[test]
    fn the_first_commit_at_the_limit_after_a_cut_asks() {
        let cuts = Cuts::new(LIMIT);
        assert!(cuts.ask(100));
        assert!(!cuts.ask(200), "one runs");
        let after = cuts.after(100, Some(&CUT));
        assert!(!after.again && !after.gave_up);
        assert!(cuts.ask(64));
        fails(&cuts, 64);
        assert!(!cuts.ask(65));
        cuts.emptied();
        assert!(cuts.ask(65));
    }

    /// The limits of a store can change while it is open: a commit brings the limit of now, and the look after a cut uses it.
    #[test]
    fn a_commit_brings_the_limit_of_now() {
        let cuts = Cuts::new(LIMIT);
        assert!(!cuts.ask(10));
        assert!(cuts.committed(10, 8));
        cuts.after(10, Some(&CUT));
        assert!(cuts.ask(8));
        cuts.after(8, Some(&CUT));
        assert!(!cuts.committed(10, LIMIT));
        assert!(!cuts.ask(10));
    }

    /// Questions of this process that follow each other, with commits between them: the background work goes on after its
    /// waits, and the cut is tried until the log is cut. When the log grows meanwhile, the background work waits again, and
    /// no second cut begins.
    #[test]
    fn a_log_that_reads_of_this_process_hold_is_tried_until_it_is_cut() {
        let cuts = Cuts::new(LIMIT);
        assert!(cuts.ask(64));
        for n in 1..=20 {
            // the oldest read is on the state that the try before found
            let after = cuts.after(64, Some(&held(10 * n + 10, 10 * n)));
            assert!(after.again, "try {n}");
            assert_eq!(after.gave_up, n == i64::from(CUT_WAITS) + 1, "try {n}");
        }
        assert!(!cuts.holds());
        assert!(!cuts.ask(79));
        assert!(!cuts.holds());
        assert!(!cuts.ask(80), "the next try is on its way");
        assert!(cuts.holds());
        cuts.after(80, Some(&CUT));
        assert!(!cuts.holds());
        assert!(cuts.ask(64));
    }

    /// A reader outside stands still. It is known by the frames that it keeps from being copied, also when commits go on;
    /// and with no commit, by a third try that finds the same.
    #[test]
    fn a_holder_that_stands_still_is_outside() {
        let found = |tries: &[(i64, i64)]| {
            let mut holder = Holder::default();
            let outside = |(log, done): &(i64, i64)| holder.is_outside(&held(*log, *done));
            tries.iter().map(outside).collect::<Vec<_>>()
        };
        assert_eq!(found(&[(20, 10), (30, 10), (40, 10)]), [false, false, true]);
        assert_eq!(found(&[(20, 20), (20, 20), (20, 20)]), [false, false, true]);
        // it was on the newest state, and commits came after the first try
        assert_eq!(
            found(&[(20, 20), (30, 20), (40, 20), (50, 20)]),
            [false, false, false, true]
        );
        // a try between that found another holder begins the count again
        assert_eq!(
            found(&[(20, 10), (30, 10), (40, 30), (50, 30), (60, 30)]),
            [false, false, false, false, true]
        );
        // the log began again
        assert_eq!(found(&[(50, 10), (20, 10), (20, 10)]), [false; 3]);
    }

    /// A try fails too when a write of this process runs, or a question that began after the copy. The numbers of the log
    /// then stand still as with a reader outside, so what the store knows of its own work decides, not the numbers.
    #[test]
    fn work_of_this_process_during_a_try_is_no_holder_outside() {
        let cuts = Cuts::new(LIMIT);
        assert!(cuts.ask(64));
        let ours = Tried {
            ours: true,
            ..held(20, 20)
        };
        for n in 1..=10 {
            assert!(cuts.after(64, Some(&ours)).again, "try {n}");
        }
        // frames that a read of an older state keeps: no work of this process is on such a state any more
        let old = Tried {
            ours: true,
            ..held(30, 10)
        };
        assert!(cuts.after(64, Some(&old)).again);
        assert!(!cuts.after(64, Some(&old)).again);
    }

    /// An error of the disk ends the cut: nobody can say when the disk is well again, so the growth of the log asks.
    #[test]
    fn an_error_ends_the_cut_until_the_log_has_grown() {
        let cuts = Cuts::new(LIMIT);
        assert!(cuts.ask(64));
        let after = cuts.after(64, None);
        assert!(!after.again && after.gave_up);
        assert!(!cuts.ask(79));
        assert!(cuts.ask(80));
    }
}
