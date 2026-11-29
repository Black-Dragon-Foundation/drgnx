//! The only two shapes of a stored point in time (data-flow design P6, `no-ttl`): a [`Deadline`] and a [`Pace`].
//!
//! A map or a list that holds an `Instant` next to its entries is a TTL cache in the making: an entry that expires by time
//! can be stale, and a cache is keyed by a version, never by time. The scanner (`no-ttl`) refuses an `Instant` held in a
//! collection, and a local wrapper of `Instant` the same. These two types are what a stored time may be, each with its
//! meaning stated, so reading one says what it is for:
//!
//! - a [`Deadline`] is the time something in flight is given up, or a hold ends (a request's, a member left out until it
//!   is tried again). It holds no answer: what waits on it is dropped, told it timed out or tried again, and nothing is
//!   ever served from it.
//! - a [`Pace`] is when something last happened, read as a minimum gap between two sends (a throttle, a debounce) or as
//!   the time since (a run's start). It holds no answer either: it says only whether the gap has passed.
//!
//! Neither is a cache: neither stands in for a value that could be asked again, and neither decides whether a stored
//! value is still true.

use std::time::Duration;

/// A reading of a clock that [`Deadline`] and [`Pace`] compare: `std::time::Instant`, `tokio::time::Instant`, and
/// [`crate::Instant`] (which follows the installed clock) are.
pub trait Moment: Copy + Ord {
    /// The time from EARLIER to this one; zero when EARLIER is later.
    fn since(self, earlier: Self) -> Duration;
    /// This one moved on by D.
    fn after(self, d: Duration) -> Self;
}

impl Moment for std::time::Instant {
    fn since(self, earlier: Self) -> Duration {
        self.saturating_duration_since(earlier)
    }
    fn after(self, d: Duration) -> Self {
        self + d
    }
}

impl Moment for tokio::time::Instant {
    fn since(self, earlier: Self) -> Duration {
        self.saturating_duration_since(earlier)
    }
    fn after(self, d: Duration) -> Self {
        self + d
    }
}

impl Moment for crate::Instant {
    fn since(self, earlier: Self) -> Duration {
        self.saturating_duration_since(earlier)
    }
    fn after(self, d: Duration) -> Self {
        self + d
    }
}

/// The time a request in flight is given up: `Deadline::after(now, within)`, then [`Deadline::passed`] at a later reading.
///
/// What it is not: a cache. It never holds nor vouches for an answer; the entry that carries it is removed when it
/// resolves or when the deadline passes, and nothing is read from it after.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Deadline<I: Moment>(I);

impl<I: Moment> Deadline<I> {
    /// The deadline WITHIN after NOW.
    pub fn after(now: I, within: Duration) -> Self {
        Deadline(now.after(within))
    }

    /// The deadline at the reading AT.
    pub fn at(at: I) -> Self {
        Deadline(at)
    }

    /// Whether NOW is at or after the deadline.
    pub fn passed(&self, now: I) -> bool {
        self.0 <= now
    }

    /// The time left at NOW; zero once it has passed.
    pub fn remaining(&self, now: I) -> Duration {
        self.0.since(now)
    }

    /// The reading it falls at.
    pub fn moment(&self) -> I {
        self.0
    }
}

/// A minimum gap between two sends: [`Pace::ready`] says whether the gap has passed, [`Pace::sent`] starts the next.
///
/// What it is not: a cache. It remembers when something last went out, never what went out; the next send is made from
/// the owner's state as it is then.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pace<I: Moment> {
    last: I,
}

impl<I: Moment> Pace<I> {
    /// A pace whose last send was at NOW.
    pub fn sent_at(now: I) -> Self {
        Pace { last: now }
    }

    /// Whether at least GAP has passed since the last send, at NOW.
    pub fn ready(&self, now: I, gap: Duration) -> bool {
        now.since(self.last) >= gap
    }

    /// The reading of the last send.
    pub fn last(&self) -> I {
        self.last
    }

    /// The time since the last send, at NOW.
    pub fn since(&self, now: I) -> Duration {
        now.since(self.last)
    }

    /// A send at NOW.
    pub fn sent(&mut self, now: I) {
        self.last = now;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn a_deadline_passes_at_its_time_and_not_before() {
        let t0 = Instant::now();
        let d = Deadline::after(t0, Duration::from_secs(5));
        assert!(!d.passed(t0));
        assert!(!d.passed(t0 + Duration::from_secs(4)));
        assert!(d.passed(t0 + Duration::from_secs(5)));
        assert!(d.passed(t0 + Duration::from_secs(6)));
    }

    #[test]
    fn a_pace_is_ready_a_gap_after_the_last_send() {
        let t0 = Instant::now();
        let mut p = Pace::sent_at(t0);
        let gap = Duration::from_secs(2);
        assert!(!p.ready(t0 + Duration::from_secs(1), gap));
        assert!(p.ready(t0 + gap, gap));
        p.sent(t0 + gap);
        assert!(!p.ready(t0 + gap + Duration::from_secs(1), gap));
    }
}
