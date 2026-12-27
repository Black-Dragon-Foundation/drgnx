//! The windows of a machine's pressure as the rule for a full disk counted them ([`crate::control::DiskFreeze`]), kept so
//! that the report can ask how often another rule would start to hold.
//!
//! They are the machine's and not a job's: every job that ran in a minute carries the same ones, and the report takes each
//! minute of the machine once.

use super::{LOOK_S, Run};
use crate::control::{DiskWindow, WINDOW_MS};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, VecDeque};

/// The most windows of one minute that the number has a place for. A minute has 30 windows of 2 s.
const MOST: u32 = 32;

/// A calm time longer than this many windows says nothing more: no rule that the report asks for holds over it.
const CALM_MOST: u64 = 4;

/// The windows of one minute in their order, in one number: two bits for each, the first one lowest, and 0 after the last.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Windows(pub(super) u64);

impl Windows {
    /// More windows closed than the number has a place for: which ones is not known.
    const TOO_MANY: Windows = Windows(u64::MAX);

    /// Window W closed, which was MS long. Only a window that is not calm counts once whatever its length, as in the rule;
    /// a calm one stands for all the windows that fit in its time.
    pub fn push(&mut self, w: DiskWindow, ms: u64) {
        let (code, times) = match w {
            DiskWindow::Calm => (1, (ms / WINDOW_MS).clamp(1, CALM_MOST)),
            DiskWindow::Full => (2, 1),
            DiskWindow::Paused => (3, 1),
        };
        for _ in 0..times {
            let n = self.len();
            if n == MOST {
                *self = Windows::TOO_MANY;
                return;
            }
            self.0 |= code << (2 * n);
        }
    }

    fn len(self) -> u32 {
        (u64::BITS - self.0.leading_zeros()).div_ceil(2)
    }

    /// Whether the first windows are those of SHORT, which is not longer.
    fn begins_with(self, short: Windows) -> bool {
        let n = short.len();
        if n == MOST {
            return self == short;
        }
        self.0 & ((1 << (2 * n)) - 1) == short.0
    }

    pub fn iter(self) -> impl Iterator<Item = DiskWindow> {
        (0..self.len()).map(move |i| match (self.0 >> (2 * i)) & 3 {
            2 => DiskWindow::Full,
            3 => DiskWindow::Paused,
            _ => DiskWindow::Calm,
        })
    }
}

/// One minute of a machine, from all the jobs that ran in it.
#[derive(Clone, Copy)]
struct Of {
    windows: Windows,
    /// A job ran on after it, so no window at its end is missing.
    whole: bool,
    /// The jobs say the same windows; one that ended in the minute knows only the first ones.
    agree: bool,
}

impl Of {
    fn join(&mut self, m: Of) {
        let (long, short) = if m.windows.0 > self.windows.0 {
            (m, *self)
        } else {
            (*self, m)
        };
        let same = long.windows == short.windows;
        self.agree &= long.windows.begins_with(short.windows) && (same || !short.whole);
        self.whole |= m.whole;
        self.windows = long.windows;
    }
}

/// The recorded minutes of a machine, by their end.
pub(super) struct Machine(BTreeMap<u64, Of>);

/// What a rule for a full disk would have done.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Held {
    /// How often it would start to hold.
    pub starts: usize,
    /// The full windows in which it would hold, the one of the start too.
    pub full: usize,
}

/// What the windows of a machine are, all together.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Count {
    pub full: usize,
    /// Left out: a job was paused in it, or the runner had just begun to record.
    pub paused: usize,
    /// Minutes left out: more windows than places, and jobs that do not say the same.
    pub too_many: usize,
    pub unlike: usize,
}

impl Machine {
    pub(super) fn of(runs: &[Run]) -> Machine {
        let mut out: BTreeMap<u64, Of> = BTreeMap::new();
        for r in runs {
            let minutes = r.minutes.as_deref().unwrap_or_default();
            for (i, m) in minutes.iter().enumerate() {
                // a runner that started again does not know the windows of the time before
                if m.gap() {
                    continue;
                }
                let one = Of {
                    windows: m.windows,
                    whole: i + 1 < minutes.len(),
                    agree: true,
                };
                out.entry(m.at).and_modify(|o| o.join(one)).or_insert(one);
            }
        }
        out.retain(|_, o| o.windows != Windows::default());
        Machine(out)
    }

    /// The ends of the minutes that have a window.
    pub(super) fn minutes(&self) -> impl Iterator<Item = u64> {
        self.0.keys().copied()
    }

    pub(super) fn count(&self) -> Count {
        let mut n = Count::default();
        for o in self.0.values() {
            if o.windows == Windows::TOO_MANY {
                n.too_many += 1;
            } else if !o.agree {
                n.unlike += 1;
            } else {
                for w in o.windows.iter() {
                    match w {
                        DiskWindow::Full => n.full += 1,
                        DiskWindow::Paused => n.paused += 1,
                        DiskWindow::Calm => {}
                    }
                }
            }
        }
        n
    }

    /// What a rule would have done that needs NEED full windows of the last LAST. A row of windows goes on over the
    /// end of a minute; a pause, a minute that is missing or not known, and one whose end is not known end it.
    pub(super) fn held(&self, need: usize, last: usize) -> Held {
        let mut row: VecDeque<bool> = VecDeque::new();
        let (mut holds, mut out) = (false, Held::default());
        // the end of the minute whose windows the row goes on from
        let mut from = None;
        for (at, o) in &self.0 {
            if from != Some(at.saturating_sub(LOOK_S)) {
                (row, holds) = (VecDeque::new(), false);
            }
            let known = o.agree && o.windows != Windows::TOO_MANY;
            from = (known && o.whole).then_some(*at);
            if !known {
                continue;
            }
            for w in o.windows.iter() {
                if w == DiskWindow::Paused {
                    (row, holds) = (VecDeque::new(), false);
                    continue;
                }
                row.push_back(w == DiskWindow::Full);
                if row.len() > last {
                    row.pop_front();
                }
                let now = row.iter().filter(|full| **full).count() >= need;
                out.starts += usize::from(now && !holds);
                out.full += usize::from(now && w == DiskWindow::Full);
                holds = now;
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    //! test-pattern: [D] pure, windows made by hand.
    use super::super::Minute;
    use super::*;
    use DiskWindow::{Calm, Full, Paused};

    fn of(all: &[DiskWindow]) -> Windows {
        let mut out = Windows::default();
        for w in all {
            out.push(*w, WINDOW_MS);
        }
        out
    }

    /// A job whose minutes from the one that ends at minute FROM on have these windows; the last one is where it ended.
    fn job(from: u64, minutes: &[Windows]) -> Run {
        let minute = |(i, w): (usize, &Windows)| Minute {
            at: (from + i as u64) * LOOK_S,
            ms: 60_000,
            windows: *w,
            ..Minute::default()
        };
        Run {
            minutes: Some(minutes.iter().enumerate().map(minute).collect()),
            ..Run::default()
        }
    }

    fn starts(runs: &[Run], need: usize, last: usize) -> usize {
        Machine::of(runs).held(need, last).starts
    }

    // [D] the windows come back in their order; a long calm one stands for the windows of its time, a long full one for one,
    // as in the rule; and more than there are places for is said and is no other row of windows
    #[test]
    fn a_minutes_windows_come_back_in_their_order() {
        let order = [Full, Calm, Paused, Full, Full];
        assert_eq!(of(&order).iter().collect::<Vec<_>>(), order);
        assert_eq!(of(&[]).iter().count(), 0);
        let mut long = Windows::default();
        long.push(Full, 9 * WINDOW_MS);
        long.push(Calm, 3 * WINDOW_MS);
        long.push(Calm, 500 * WINDOW_MS);
        assert_eq!(long.iter().filter(|w| *w == Full).count(), 1);
        assert_eq!(long.iter().filter(|w| *w == Calm).count(), 7);
        let most = of(&[Full; 32]);
        assert_eq!(most.iter().count(), 32);
        assert_ne!(most, Windows::TOO_MANY);
        assert_eq!(of(&[Full; 33]), Windows::TOO_MANY);
        let full = job(1, &[of(&[Full; 33]), of(&[Calm])]);
        let count = Machine::of(std::slice::from_ref(&full)).count();
        assert_eq!((count.too_many, count.full), (1, 0));
        assert_eq!(starts(&[full], 15, 15), 0);
    }

    // [D] a row of full windows goes on into the next minute, and never over a minute that is missing, over the end of a job
    // that nobody measured after, or over a pause
    #[test]
    fn a_row_of_windows_goes_on_only_where_nothing_is_missing() {
        let (eight, calm) = (of(&[Full; 8]), of(&[Calm]));
        assert_eq!(starts(&[job(1, &[eight, eight, calm])], 15, 15), 1);
        let apart = [job(1, &[eight, calm]), job(3, &[eight, calm])];
        assert_eq!(starts(&apart, 15, 15), 0, "a calm minute");
        let mut hole = job(1, &[eight, calm, eight, calm]);
        hole.minutes.as_mut().unwrap().remove(1);
        assert_eq!(starts(&[hole], 15, 15), 0, "a minute is missing");
        let ended = [job(1, &[eight]), job(2, &[eight, calm])];
        assert_eq!(starts(&ended, 15, 15), 0, "the end of a minute is missing");
        let mut paused = vec![Full; 8];
        paused.push(Paused);
        paused.extend([Full; 8]);
        let paused = [job(1, &[of(&paused), calm])];
        assert_eq!(starts(&paused, 15, 15), 0);
        assert_eq!(starts(&paused, 12, 15), 0, "eight before, eight after");
    }

    // [D] two jobs in the same minutes carry the machine's windows once; one that ended in a minute knows its first ones only;
    // and jobs that say other windows make a minute that is not known
    #[test]
    fn the_windows_of_a_minute_count_once_for_all_its_jobs() {
        let (full, calm) = (of(&[Full; 20]), of(&[Calm]));
        let one = job(1, &[full, calm]);
        let runs = [one.clone(), one.clone(), job(1, &[of(&[Full; 9])])];
        let count = Machine::of(&runs).count();
        assert_eq!((count.full, count.unlike), (20, 0));
        assert_eq!(starts(&runs, 15, 15), 1);
        for other in [job(1, &[of(&[Calm; 9])]), job(1, &[of(&[Full; 9]), calm])] {
            for runs in [[one.clone(), other.clone()], [other, one.clone()]] {
                assert_eq!(Machine::of(&runs).count().unlike, 1);
                assert_eq!(starts(&runs, 15, 15), 0);
            }
        }
    }

    // [D] twelve of the last fifteen hold where three calm windows end the row of fifteen; a rule that goes on to hold starts
    // once, and starts again after it stopped
    #[test]
    fn a_rule_starts_when_its_windows_are_there() {
        let mut broken = vec![Full; 7];
        broken.extend([Calm; 3]);
        broken.extend([Full; 7]);
        let runs = [job(1, &[of(&broken), of(&[Calm])])];
        assert_eq!((starts(&runs, 15, 15), starts(&runs, 12, 15)), (0, 1));
        let row = of(&[Full; 30]);
        let calm = of(&[Calm; 15]);
        let twice = [job(1, &[row, row, calm, row, calm])];
        assert_eq!((starts(&twice, 15, 15), starts(&twice, 12, 15)), (2, 2));
    }

    // [D] the wider rule can start less often and hold longer: it holds on over one calm window, where the row of fifteen starts
    // again; so the full windows in which each one holds are counted too
    #[test]
    fn the_wider_rule_holds_longer_with_fewer_starts() {
        let mut row = vec![Full; 15];
        row.push(Calm);
        row.extend([Full; 15]);
        let machine = Machine::of(&[job(1, &[of(&row), of(&[Calm])])]);
        let (strict, wide) = (machine.held(15, 15), machine.held(12, 15));
        assert_eq!((strict.starts, strict.full), (2, 2));
        assert_eq!((wide.starts, wide.full), (1, 19));
    }
}
