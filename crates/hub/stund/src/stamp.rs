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
//! value is still true. Both read [`crate::Instant`], the installed clock's, so a virtual clock moves them.

use std::time::Duration;

use crate::Instant;

/// The time something in flight is given up: `Deadline::after(now, within)`, then [`Deadline::passed`] at a later reading.
///
/// What it is not: a cache. It never holds nor vouches for an answer; the entry that carries it is removed when it
/// resolves or when the deadline passes, and nothing is read from it after.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Deadline(Instant);

impl Deadline {
    /// The deadline WITHIN after NOW.
    pub fn after(now: Instant, within: Duration) -> Self {
        Deadline(now + within)
    }

    /// The deadline at the reading AT.
    pub fn at(at: Instant) -> Self {
        Deadline(at)
    }

    /// Whether NOW is at or after the deadline.
    pub fn passed(&self, now: Instant) -> bool {
        self.0 <= now
    }

    /// The time left at NOW; zero once it has passed.
    pub fn remaining(&self, now: Instant) -> Duration {
        self.0.saturating_duration_since(now)
    }

    /// The reading it falls at.
    pub fn moment(&self) -> Instant {
        self.0
    }
}

/// A minimum gap between two sends: [`Pace::ready`] says whether the gap has passed, [`Pace::sent`] starts the next.
///
/// What it is not: a cache. It remembers when something last went out, never what went out; the next send is made from
/// the owner's state as it is then.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pace {
    last: Instant,
}

impl Pace {
    /// A pace whose last send was at NOW.
    pub fn sent_at(now: Instant) -> Self {
        Pace { last: now }
    }

    /// Whether at least GAP has passed since the last send, at NOW.
    pub fn ready(&self, now: Instant, gap: Duration) -> bool {
        now.saturating_duration_since(self.last) >= gap
    }

    /// The reading of the last send.
    pub fn last(&self) -> Instant {
        self.last
    }

    /// The time since the last send, at NOW.
    pub fn since(&self, now: Instant) -> Duration {
        now.saturating_duration_since(self.last)
    }

    /// A send at NOW.
    pub fn sent(&mut self, now: Instant) {
        self.last = now;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_deadline_passes_at_its_time_and_not_before() {
        let t0 = Instant::ORIGIN;
        let d = Deadline::after(t0, Duration::from_secs(5));
        assert!(!d.passed(t0));
        assert!(!d.passed(t0 + Duration::from_secs(4)));
        assert!(d.passed(t0 + Duration::from_secs(5)));
        assert!(d.passed(t0 + Duration::from_secs(6)));
        assert_eq!(d.remaining(t0), Duration::from_secs(5));
        assert_eq!(d.remaining(t0 + Duration::from_secs(9)), Duration::ZERO);
    }

    #[test]
    fn a_pace_is_ready_a_gap_after_the_last_send() {
        let t0 = Instant::ORIGIN;
        let mut p = Pace::sent_at(t0);
        let gap = Duration::from_secs(2);
        assert!(!p.ready(t0 + Duration::from_secs(1), gap));
        assert!(p.ready(t0 + gap, gap));
        p.sent(t0 + gap);
        assert!(!p.ready(t0 + gap + Duration::from_secs(1), gap));
    }
}
