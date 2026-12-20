//! Two schedulers on one machine (a hub and jobq, or two hubs): the reservation format and the counting rule.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// One running job's claim on a machine, written by its scheduler (`sleipnir::linux::reserve` keeps them as files).
/// It counts only while its process lives (pid and start time), on the boot it was written in, and until `expires`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reservation {
    pub scheduler: String,
    pub pid: u32,
    pub boot_id: String,
    /// The process's start time (`/proc/<pid>/stat` field 22), so a reused pid isn't taken for it.
    pub start_time: u64,
    pub job: String,
    pub reserve_mib: u64,
    pub current_mib: u64,
    pub expires: u64,
}

/// The memory other schedulers hold: Σ `max(reserve, current)` over the reservations that are another scheduler's
/// (not `own_scheduler`), on `boot_id`, alive (`alive(pid, start_time)`) and unexpired at `now`. A job written twice
/// counts once, at its larger figure.
pub fn count_others(
    rs: &[Reservation],
    boot_id: &str,
    alive: &dyn Fn(u32, u64) -> bool,
    own_scheduler: &str,
    now: u64,
) -> u64 {
    let mut once: BTreeMap<(&str, &str), u64> = BTreeMap::new();
    for r in rs {
        if r.scheduler == own_scheduler
            || r.boot_id != boot_id
            || r.expires <= now
            || !alive(r.pid, r.start_time)
        {
            continue;
        }
        let held = r.reserve_mib.max(r.current_mib);
        let e = once.entry((&r.scheduler, &r.job)).or_default();
        *e = (*e).max(held);
    }
    once.values().sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(scheduler: &str, job: &str, reserve: u64, current: u64) -> Reservation {
        Reservation {
            scheduler: scheduler.into(),
            pid: 4242,
            boot_id: "boot-a".into(),
            start_time: 77,
            job: job.into(),
            reserve_mib: reserve,
            current_mib: current,
            expires: 2000,
        }
    }

    const LIVE: &dyn Fn(u32, u64) -> bool = &|_, _| true;

    #[test]
    fn others_count_max_of_reserve_and_current_once() {
        // [D] pure
        let rs = [
            r("jobq", "a", 1000, 400),
            r("jobq", "b", 500, 900),
            r("jobq", "a", 1000, 600), // written twice: once
            r("hub", "mine", 8000, 8000),
            r("other-hub", "a", 300, 0), // the same job name of another scheduler is another job
        ];
        assert_eq!(
            count_others(&rs, "boot-a", LIVE, "hub", 1000),
            1000 + 900 + 300
        );
        let mut late = r("jobq", "c", 700, 0);
        late.expires = 1000;
        assert_eq!(
            count_others(&[late], "boot-a", LIVE, "hub", 1000),
            0,
            "expired"
        );
    }

    #[test]
    fn a_dead_or_other_boot_reservation_is_ignored() {
        // [D] pure
        let mut other_boot = r("jobq", "a", 1000, 0);
        other_boot.boot_id = "boot-b".into();
        assert_eq!(count_others(&[other_boot], "boot-a", LIVE, "hub", 1000), 0);
        let mut reused = r("jobq", "a", 1000, 0);
        reused.start_time = 99;
        let alive = |pid: u32, start: u64| pid == 4242 && start == 77;
        assert_eq!(count_others(&[reused], "boot-a", &alive, "hub", 1000), 0);
        assert_eq!(
            count_others(&[r("jobq", "a", 1000, 0)], "boot-a", &alive, "hub", 1000),
            1000
        );
    }
}
