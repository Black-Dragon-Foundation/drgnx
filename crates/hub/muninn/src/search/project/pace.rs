//! When the driver may list the main checkout again. A git change, an overflow and a change of the rules each make a pass
//! over everything due, and each such pass lists every file. When they keep coming, two bounds hold: the pass is not put
//! off for ever ([`LONGEST`]), and the listings take at most half of the time.
//!
//! Only the driver keeps this pace. A query does not wait for it.

use std::time::Duration;
use stund::Instant;

/// The longest that the quiet period can put a pass off, from the first change that asked for it.
pub(super) const LONGEST: Duration = Duration::from_secs(30);

#[derive(Debug, Default)]
pub(super) struct Pace {
    /// When the first change came that no listing has begun after.
    first: Option<Instant>,
    /// The end of the last listing, plus the time that it took.
    rest_until: Option<Instant>,
}

impl Pace {
    /// A change at NOW makes a pass over everything due.
    pub fn asked(&mut self, now: Instant) {
        self.first.get_or_insert(now);
    }

    /// A listing begins: it is newer than each change up to now.
    pub fn begins(&mut self) {
        self.first = None;
    }

    /// The listing ended at NOW and took TOOK.
    pub fn ended(&mut self, now: Instant, took: Duration) {
        self.rest_until = Some(now + took);
    }

    /// How long from NOW a pass over everything waits, whose changes have been quiet when QUIET is over.
    pub fn wait(&self, quiet: Duration, now: Instant) -> Duration {
        let left = |at: Instant| at.saturating_duration_since(now);
        let quiet = self
            .first
            .map_or(quiet, |first| quiet.min(left(first + LONGEST)));
        quiet.max(self.rest_until.map_or(Duration::ZERO, left))
    }
}

#[cfg(test)]
mod tests {
    //! test-pattern: pure (instants made here, no clock).
    use super::*;

    const S: fn(u64) -> Duration = Duration::from_secs;

    /// Changes that keep coming move the quiet period on, up to the bound from the first one. A listing that begins ends
    /// that count.
    #[test]
    fn a_pass_is_put_off_at_most_for_the_bound() {
        let t0 = Instant::ORIGIN + S(100);
        let mut p = Pace::default();
        assert_eq!(p.wait(S(2), t0), S(2), "nothing else holds it");
        p.asked(t0);
        assert_eq!(p.wait(S(2), t0), S(2));
        p.asked(t0 + S(29));
        assert_eq!(
            p.wait(S(2), t0 + S(29)),
            S(1),
            "30 s after the first change"
        );
        assert_eq!(p.wait(S(2), t0 + S(31)), Duration::ZERO);
        p.begins();
        p.asked(t0 + S(31));
        assert_eq!(p.wait(S(2), t0 + S(31)), S(2), "a new count");
    }

    /// After a listing the next one waits for as long as that one took, also when the bound has passed.
    #[test]
    fn listings_take_at_most_half_of_the_time() {
        let t0 = Instant::ORIGIN + S(100);
        let mut p = Pace::default();
        p.asked(t0);
        p.begins();
        p.asked(t0 + S(1));
        p.ended(t0 + S(40), S(40));
        assert_eq!(p.wait(Duration::ZERO, t0 + S(40)), S(40));
        assert_eq!(p.wait(S(2), t0 + S(60)), S(20));
        assert_eq!(p.wait(Duration::ZERO, t0 + S(80)), Duration::ZERO);
    }
}
