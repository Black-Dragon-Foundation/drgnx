//! Tier 2 and the stores' pressure (Hrafn redesign, disk pressure design 4.5 and 4.6).
//!
//! Each store thread judges its own disk and publishes a [`Reading`] ([`urdr::pressure`]); this module only reads them.
//! Tier 2 holds while a store it writes to is under pressure, with the reason (`Wait::StoreSlow`), and goes on when the
//! thread's reading moves or goes stale: it keeps no copy of the state and polls nothing.

use runstav::methods::hub::StorePressure;
use std::time::Duration;
use stund::Instant;
use urdr::pressure::{Pressure, PressureWhy, Reading};

/// What holds tier 2 now, given the readings of the stores it writes to: a fresh `Saturated` reading holds it always
/// (`index now` too: the disk cannot take more), a fresh `Elevated` one unless the user asked for `index now`. A stale
/// reading holds nothing ([`Reading::effective`]). The reason is the worst reading's.
pub(super) fn holds(readings: &[Reading], overriding: bool, now: Instant) -> Option<PressureWhy> {
    let mut elevated = None;
    for r in readings {
        match r.effective(now) {
            Pressure::Saturated { why, .. } => return Some(why),
            Pressure::Elevated { why, .. } if !overriding => {
                elevated.get_or_insert(why);
            }
            Pressure::Elevated { .. } | Pressure::Normal => {}
        }
    }
    elevated
}

/// How long until the readings that hold tier 2 go stale (the wait's own bound: a store that is idle changes nothing, so
/// the hold ends when its reading is no evidence any more). None: no reading holds.
pub(super) fn recheck_in(readings: &[Reading], overriding: bool, now: Instant) -> Option<Duration> {
    readings
        .iter()
        .filter(|r| match r.effective(now) {
            Pressure::Saturated { .. } => true,
            Pressure::Elevated { .. } => !overriding,
            Pressure::Normal => false,
        })
        .filter_map(|r| r.fresh_for(now))
        .min()
}

/// Returns once STORE's thread does not say its disk is saturated (a stale reading is no evidence, as for tier 2): the
/// index's merges wait here between steps. The wait ends on the thread's next reading (an event: after a checkpoint
/// reports the frames fell), and by the clock only where the reading goes stale.
pub(super) async fn calm(store: &hrafn::CodeStore) {
    loop {
        let mut watch = store.pressure_watch();
        let reading = *watch.borrow_and_update();
        let now = crate::clock::now();
        if holds(&[reading], true, now).is_none() {
            return;
        }
        let stale = recheck_in(&[reading], true, now);
        tokio::select! {
            changed = watch.changed() => {
                // a store whose thread ended says nothing more: its merges have nothing to wait for
                if changed.is_err() {
                    return;
                }
            }
            () = async {
                match stale {
                    // timer: peer-may-vanish — the reading goes stale when its thread says nothing more
                    Some(d) => crate::clock::sleep(d).await,
                    None => std::future::pending().await,
                }
            } => {}
        }
    }
}

/// Whether an answer says `store-busy`: tier 1 is BEHIND and the code store's thread says its disk is saturated (a fresh
/// reading: a stale one is no evidence of the disk now).
pub(super) fn store_busy(reading: &Reading, behind: bool, now: Instant) -> bool {
    behind && matches!(reading.effective(now), Pressure::Saturated { .. })
}

/// The wire's entry for STORE's reading at NOW: the state, the reason in words, and the seconds since the thread measured.
pub fn wire(store: &str, reading: &Reading, now: Instant) -> StorePressure {
    StorePressure {
        store: store.to_owned(),
        state: reading.pressure.name().to_owned(),
        why: reading.pressure.why().map(|w| w.text()),
        seen_ago_s: reading.age(now).map(|a| a.as_secs()),
        since_s: None,
    }
}

#[cfg(test)]
mod tests {
    //! test-pattern: pure (no store, no process): readings at instants on a clock the test moves.
    use super::*;

    fn reading(p: Pressure, at: Instant) -> Reading {
        Reading {
            pressure: p,
            seen_at: Some(at),
            settle_at: None,
        }
    }

    fn slow(at: Instant) -> Pressure {
        Pressure::Elevated {
            since: at,
            why: PressureWhy::CommitSlow { ms: 400 },
        }
    }

    fn jammed(at: Instant) -> Pressure {
        Pressure::Saturated {
            since: at,
            why: PressureWhy::CheckpointBehind {
                wal_bytes: 80 << 20,
            },
        }
    }

    /// `elevated` holds tier 2 unless `index now`; `saturated` holds it always; `normal` never; the worst reason is named.
    #[test]
    fn elevated_holds_unless_index_now_and_saturated_always() {
        let clock = stund::Manual::default();
        let _on = clock.on_this_thread();
        let now = Instant::ORIGIN;
        let normal = reading(Pressure::Normal, now);
        let elevated = reading(slow(now), now);
        let saturated = reading(jammed(now), now);
        assert_eq!(holds(&[normal], false, now), None);
        assert_eq!(
            holds(&[Reading::UNSEEN], false, now),
            None,
            "never measured: no evidence"
        );
        assert!(matches!(
            holds(&[normal, elevated], false, now),
            Some(PressureWhy::CommitSlow { .. })
        ));
        assert_eq!(
            holds(&[normal, elevated], true, now),
            None,
            "index now goes through `elevated`"
        );
        assert!(matches!(
            holds(&[elevated, saturated], true, now),
            Some(PressureWhy::CheckpointBehind { .. })
        ));
        assert!(matches!(
            holds(&[elevated, saturated], false, now),
            Some(PressureWhy::CheckpointBehind { .. })
        ));
    }

    /// A reading older than `STALE` holds nobody, and the wait on a fresh one ends when it would go stale.
    #[test]
    fn a_stale_reading_holds_nothing_and_the_wait_ends_with_it() {
        let at = Instant::ORIGIN;
        let elevated = reading(slow(at), at);
        let now = at + Duration::from_secs(20);
        assert!(holds(&[elevated], false, now).is_some());
        assert_eq!(
            recheck_in(&[elevated], false, now),
            Some(urdr::pressure::STALE - Duration::from_secs(20))
        );
        assert_eq!(
            recheck_in(&[reading(Pressure::Normal, at)], false, now),
            None
        );
        assert_eq!(
            recheck_in(&[elevated], true, now),
            None,
            "index now is held by no `elevated`"
        );
        let now = now + urdr::pressure::STALE;
        assert_eq!(
            holds(&[elevated], false, now),
            None,
            "a stale reading is no evidence"
        );
        assert_eq!(recheck_in(&[elevated], false, now), None);
    }

    /// At the edge of `STALE` the two questions the wait asks, what holds and how long until it stops, agree at one
    /// instant: a reading that holds has time left, and one with none left holds nothing (one instant for each decision;
    /// two reads of the clock gave `holds` and a recheck in zero together, and the wait spun once).
    #[test]
    fn at_the_edge_of_stale_holds_and_the_recheck_agree() {
        let at = Instant::ORIGIN;
        let elevated = reading(slow(at), at);
        let now = at + (urdr::pressure::STALE - Duration::from_millis(1));
        assert!(holds(&[elevated], false, now).is_some());
        assert_eq!(
            recheck_in(&[elevated], false, now),
            Some(Duration::from_millis(1))
        );
        let now = now + Duration::from_millis(1);
        assert_eq!(holds(&[elevated], false, now), None);
        assert_eq!(recheck_in(&[elevated], false, now), None);
    }

    /// An answer says `store-busy` only when tier 1 is behind and the thread's fresh reading is `saturated`.
    #[test]
    fn store_busy_needs_a_fresh_saturated_reading_and_tier_1_behind() {
        let at = Instant::ORIGIN;
        let saturated = reading(jammed(at), at);
        let elevated = reading(slow(at), at);
        let now = at;
        assert!(store_busy(&saturated, true, now));
        assert!(!store_busy(&saturated, false, now), "tier 1 is not behind");
        assert!(!store_busy(&elevated, true, now), "elevated is no stall");
        assert!(!store_busy(&Reading::UNSEEN, true, now));
        assert!(
            !store_busy(&saturated, true, at + urdr::pressure::STALE),
            "a stale reading is no evidence"
        );
    }

    /// The wire says the state, the words of the reason and how old the reading is.
    #[test]
    fn the_wire_entry_says_the_reason_and_the_age() {
        let at = Instant::ORIGIN;
        let later = at + Duration::from_secs(40);
        let w = wire("code/ab.db", &reading(slow(at), at), later);
        assert_eq!(w.store, "code/ab.db");
        assert_eq!(w.state, "elevated");
        assert_eq!(w.why.as_deref(), Some("commits take 400 ms"));
        assert_eq!(w.seen_ago_s, Some(40));
        let n = wire("code/ab.db", &Reading::UNSEEN, later);
        assert_eq!(
            (n.state.as_str(), n.why, n.seen_ago_s),
            ("normal", None, None)
        );
    }
}
