//! Tier 2 and the stores' pressure (Hrafn redesign, disk pressure design 4.5 and 4.6).
//!
//! urdr judges each disk ([`urdr::disk`]) and says it to every store on it ([`Reading`]); nothing is judged here.
//! Tier 2 holds while a disk that it writes to is under pressure, with the reason and the store that holds the disk
//! ([`Slow`]), and goes on when the disk's reading moves or goes stale: it keeps no copy of the state and polls nothing.

use runstav::methods::hub::StorePressure;
use stund::Instant;
use urdr::pressure::{Pressure, PressureWhy, Reading};

/// What a disk says of itself: its reading, and the store whose level it is (none: `normal`, or the disk has ended).
#[derive(Clone, Debug)]
pub struct Disk {
    pub reading: Reading,
    pub held_by: Option<String>,
}

/// Why a disk holds tier 2: the reason, and the store of that disk that gave it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Slow {
    pub why: PressureWhy,
    pub held_by: Option<String>,
}

impl Slow {
    pub fn text(&self) -> String {
        match &self.held_by {
            Some(store) => format!("{}, {store}", self.why.text()),
            None => self.why.text(),
        }
    }
}

/// What holds tier 2 now of DISKS, by urdr's rule ([`urdr::pressure::holds`]), and when that reading goes stale.
pub(super) fn held(
    disks: &[Disk],
    overriding: bool,
    now: Instant,
) -> Option<(Slow, Option<Instant>)> {
    let readings: Vec<Reading> = disks.iter().map(|d| d.reading).collect();
    let why = urdr::pressure::holds(&readings, overriding, now)?;
    let held_by = disks
        .iter()
        .find(|d| d.reading.effective(now).why() == Some(why))
        .and_then(|d| d.held_by.clone());
    let stale = urdr::pressure::recheck_in(&readings, overriding, now).map(|d| now + d);
    Some((Slow { why, held_by }, stale))
}

/// One store that tier 2 writes to, with its disk and the watch of that disk.
pub(super) struct StoreAt {
    pub name: String,
    /// The disk's id; none once the disk has ended.
    pub device: Option<u64>,
    pub disk: Disk,
    pub watch: urdr::pressure::Watch,
}

impl StoreAt {
    /// The reading is taken from the watch, so the watch tells only what moves after it.
    pub fn new(
        name: String,
        mut watch: urdr::pressure::Watch,
        view: Option<urdr::disk::DiskView>,
    ) -> StoreAt {
        let reading = *watch.borrow_and_update();
        StoreAt {
            name,
            device: view.as_ref().map(|v| v.device),
            disk: Disk {
                reading,
                held_by: view.and_then(|v| v.held_by),
            },
            watch,
        }
    }
}

/// STORES with one for each disk: the stores of one disk share its reading and its watch.
pub(super) fn by_disk(stores: Vec<StoreAt>) -> Vec<StoreAt> {
    let mut seen = std::collections::BTreeSet::new();
    stores
        .into_iter()
        .filter(|s| s.device.is_none_or(|d| seen.insert(d)))
        .collect()
}

/// Returns once STORE's disk is not saturated ([`urdr::pressure::calm`]): the index's merges wait here between steps.
pub(super) async fn calm(store: &hrafn::CodeStore) {
    urdr::pressure::calm(&mut store.pressure_watch()).await;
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
    use std::time::Duration;
    use urdr::pressure::{holds, recheck_in};

    fn store(name: &str, device: Option<u64>, held_by: Option<&str>, reading: Reading) -> StoreAt {
        StoreAt {
            name: name.to_owned(),
            device,
            disk: Disk {
                reading,
                held_by: held_by.map(str::to_owned),
            },
            watch: tokio::sync::watch::channel(reading).1,
        }
    }

    /// The stores of one disk are one entry. A store whose disk has ended has no id, and stays.
    #[test]
    fn stores_are_kept_one_for_each_disk() {
        let r = reading(Pressure::Normal, Instant::ORIGIN);
        let kept: Vec<String> = by_disk(vec![
            store("code/a.db", Some(1), None, r),
            store("vectors/x.db", Some(1), None, r),
            store("history/a.db", Some(2), None, r),
            store("vectors/y.db", None, None, r),
            store("vectors/z.db", None, None, r),
        ])
        .into_iter()
        .map(|s| s.name)
        .collect();
        assert_eq!(
            kept,
            ["code/a.db", "history/a.db", "vectors/y.db", "vectors/z.db"]
        );
    }

    /// The wait names the store that holds the disk whose reason it says, also when another disk is under pressure too.
    #[test]
    fn the_store_that_holds_the_slow_disk_is_named() {
        let now = Instant::ORIGIN;
        let disk = |held_by: &str, p: Pressure| Disk {
            reading: reading(p, now),
            held_by: Some(held_by.to_owned()),
        };
        let disks = [
            disk("code/a.db", slow(now)),
            disk("vectors/x.db", jammed(now)),
        ];
        let (why, stale) = held(&disks, false, now).expect("a disk is saturated");
        assert_eq!(why.held_by.as_deref(), Some("vectors/x.db"));
        assert_eq!(why.text(), "the WAL holds 80 MiB, vectors/x.db");
        assert_eq!(stale, Some(now + urdr::pressure::STALE));
        let (why, _) = held(&disks[..1], false, now).expect("a disk is elevated");
        assert_eq!(why.held_by.as_deref(), Some("code/a.db"));
        assert_eq!(held(&disks[..1], true, now), None, "index now goes through");
    }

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
