//! The remote sources whose probe failed, each with its backoff (Hrafn B3, design section 4, `PROBE_POLL`).
//!
//! A probe that fails for a cause an event ends (the engine is not installed, has no consent, waits for a device; the
//! built-in model is not installed) arms no clock: the engine owner's snapshot, an install's end or `set_sources` wakes
//! tier 2. A remote server that starts sends no event; only for it there is one one-shot deadline, which doubles for each
//! failure ([`PROBE_BACKOFF`]).

use super::tier2::PROBE_BACKOFF;
use crate::search::sources::SourceKind;
use std::collections::HashMap;
use std::time::Duration;
use stund::{Deadline, Instant};

/// The failed probes of one project's remote sources.
#[derive(Debug, Default)]
pub struct Probes {
    /// By source id: the failures in a row, and when the source is asked again.
    failed: HashMap<String, (u32, Deadline)>,
}

impl Probes {
    pub fn new() -> Probes {
        Probes::default()
    }

    /// The source ID of KIND did not answer its probe at NOW. A local source records nothing: its events wake tier 2.
    pub fn failed(&mut self, id: &str, kind: SourceKind, now: Instant) {
        if kind.local() {
            return;
        }
        let failures = self.failed.get(id).map_or(0, |(n, _)| *n).saturating_add(1);
        // timer: a remote server that starts sends no event
        let due = Deadline::after(now, PROBE_BACKOFF.after(failures));
        self.failed.insert(id.to_owned(), (failures, due));
    }

    /// The source ID answered.
    pub fn answered(&mut self, id: &str) {
        self.failed.remove(id);
    }

    /// Whether the source ID is in its backoff at NOW: it is not asked again before its deadline.
    pub fn waiting(&self, id: &str, now: Instant) -> bool {
        self.failed.get(id).is_some_and(|(_, due)| !due.passed(now))
    }

    /// How long until the first failed source is asked again (none: none has a clock).
    pub fn due(&self, now: Instant) -> Option<Duration> {
        self.failed
            .values()
            .map(|(_, due)| due.remaining(now))
            .min()
    }

    /// The sources changed (`set_sources`): every backoff ends, a new source is asked at once.
    pub fn clear(&mut self) {
        self.failed.clear();
    }
}

#[cfg(test)]
mod tests {
    //! test-pattern: pure (D). Sources, kinds and instants in; deadlines out.
    use super::*;

    fn at(s: u64) -> Instant {
        Instant::ORIGIN + Duration::from_secs(s)
    }

    #[test]
    fn a_failed_remote_probe_has_a_doubling_deadline_and_a_local_one_has_none() {
        let mut p = Probes::new();
        p.failed("tei", SourceKind::Embed, at(0));
        assert_eq!(p.due(at(0)), Some(Duration::from_secs(30)));
        assert!(p.waiting("tei", at(29)));
        assert!(!p.waiting("tei", at(30)), "due: it is asked again");
        p.failed("tei", SourceKind::Embed, at(30));
        assert_eq!(p.due(at(30)), Some(Duration::from_secs(60)));
        p.failed("engine", SourceKind::LocalEngine, at(30));
        p.failed("builtin", SourceKind::Builtin, at(30));
        assert!(!p.waiting("engine", at(30)), "its events wake tier 2");
        assert_eq!(
            p.due(at(30)),
            Some(Duration::from_secs(60)),
            "only the remote source has a clock"
        );
    }

    #[test]
    fn an_answer_or_a_change_of_sources_ends_the_backoff() {
        let mut p = Probes::new();
        p.failed("a", SourceKind::Lookup, at(0));
        p.failed("b", SourceKind::Embed, at(0));
        p.answered("a");
        assert!(!p.waiting("a", at(1)));
        assert!(p.waiting("b", at(1)));
        p.clear();
        assert!(!p.waiting("b", at(1)));
        assert_eq!(p.due(at(1)), None, "no failed source: no clock");
    }

    #[test]
    fn the_failures_count_again_after_an_answer() {
        let mut p = Probes::new();
        p.failed("a", SourceKind::Embed, at(0));
        p.failed("a", SourceKind::Embed, at(30));
        p.answered("a");
        p.failed("a", SourceKind::Embed, at(100));
        assert_eq!(p.due(at(100)), Some(Duration::from_secs(30)));
    }
}
