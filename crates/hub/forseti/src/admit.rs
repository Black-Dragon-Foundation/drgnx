//! Admission's machine checks: the rules of a start that no memory or pressure figure decides. The runner's controller
//! (`crate::control`) decides memory, CPU and pressure (the allocator design, 5.3); this decides the rest.

use crate::disk::hold::{self, disk_hold, floor_of};
use crate::model::{Job, Lane, Limits, MachineState, WaitReason};

/// The timing lane (design §5.6): an island run needs the machine's island, free; a whole-machine run needs the
/// machine empty (its drain, [`crate::drain`], has emptied it). Work passes.
fn timing(job: &Job, m: &MachineState) -> Result<(), WaitReason> {
    match job.spec.lane {
        Lane::Work => Ok(()),
        Lane::Timing { pinned: Some(_) } => match &m.island {
            None => Err(WaitReason::NoIsland),
            Some(i) if i.busy.is_some() => Err(WaitReason::IslandBusy),
            Some(_) => Ok(()),
        },
        Lane::Timing { pinned: None } if m.running.iter().any(|r| r.id != job.id) => {
            Err(WaitReason::DrainWaits)
        }
        Lane::Timing { pinned: None } => Ok(()),
    }
}

/// Whether a job that starts on M runs on battery under LIMITS only because the runner's `battery_ok` allows it (its
/// record and `jobs why` flag it), and whether a heavy job runs only because `heavy_until` lifted the light-only rule.
pub fn on_battery_run(limits: &Limits, m: &MachineState) -> bool {
    !m.on_ac && !limits.no_jobs_on_battery
}

/// Whether the machine is in laptop-only mode on M: light-only, with a `heavy_until` still ahead, so a heavy job that
/// starts does so by that leave (every such run says so).
pub fn heavy_by_leave(limits: &Limits, m: &MachineState) -> bool {
    limits.light_only && !limits.light_only_at(m.now)
}

/// The checks of a start that stay with the machine's own rules, in order: the timing lane ([`timing`]); a light-only
/// machine refuses a heavy job (`LightOnly`); the battery; the work disk's health and its stop floor ([`disk_hold`]).
pub fn machine_checks(job: &Job, m: &MachineState, limits: &Limits) -> Result<(), WaitReason> {
    timing(job, m)?;
    if limits.light_only_at(m.now) && job.spec.heavy() {
        return Err(WaitReason::LightOnly);
    }
    if limits.no_jobs_on_battery && !m.on_ac {
        return Err(WaitReason::OnBattery);
    }
    disk(job, m, limits)
}

/// The work disk's health and its stop floor.
fn disk(job: &Job, m: &MachineState, limits: &Limits) -> Result<(), WaitReason> {
    // the work disk's health (Task 28): a read-only flip holds every job that writes there; a heavy job also waits on
    // a network filesystem and on btrfs with under 4 GiB unallocated
    let health = &m.disk_health;
    if health.read_only {
        return Err(WaitReason::DiskReadOnly);
    }
    if job.spec.derived.io_heavy {
        if health.network {
            return Err(WaitReason::DiskNetwork);
        }
        if health.unallocated.is_some_and(|u| u < 4 * crate::disk::GIB) {
            return Err(WaitReason::DiskAlloc);
        }
    }
    // the stop floor stays free after the job's need and the need of the jobs admitted before it that have not written
    // yet; the floor is the runner's policy (`limits.disk_stop_gb`), a pass that runs holds nothing
    let mib = |gib: u64| gib.saturating_mul(1024);
    let stop = floor_of(mib(limits.disk_stop_gb), hold::low(&job.spec));
    match disk_hold(
        mib(m.disk_free_gb),
        mib(u64::from(job.spec.disk_gib)),
        mib(m.disk_unused_gib),
        stop,
    ) {
        Some(why) => Err(why),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Island, JobId, MachineRole, Priority, Range};
    use crate::testkit::{job, machine, running};

    /// Job NAME in the timing lane: on the island (PINNED cores), or the whole machine (none).
    fn timing(name: &str, pinned: Option<u8>) -> Job {
        let mut j = job(name, Priority::P3, 0);
        j.spec.lane = Lane::Timing { pinned };
        j
    }

    #[test]
    fn a_second_timing_job_waits_island_busy() {
        // [D] pure (design §5.6): one timing job holds the island; a second waits for it
        let lim = Limits::for_role(MachineRole::Dedicated, 32768, 24);
        let mut m = machine(MachineRole::Dedicated);
        m.island = Some(Island {
            cpus: 12,
            busy: Some(JobId("t1".into())),
        });
        m.running = vec![running("t1", Priority::P3, m.now - 60, 512, 512)];
        let t2 = timing("t2", Some(4));
        assert_eq!(machine_checks(&t2, &m, &lim), Err(WaitReason::IslandBusy));
        // a work job is no timing job: it doesn't wait for the island
        let w = job("w", Priority::P3, 0);
        assert_eq!(machine_checks(&w, &m, &lim), Ok(()));
        m.island.as_mut().unwrap().busy = None;
        m.running.clear();
        assert_eq!(machine_checks(&t2, &m, &lim), Ok(()));
    }

    #[test]
    fn whole_machine_is_refused_without_the_flag() {
        // [D] pure (design §5.6, memory desktop-perf-island): a timing run asked for the island never silently takes
        // a machine that has none; only a whole-machine run (asked with `whole_machine`) may, once the machine is
        // empty
        let lim = Limits::for_role(MachineRole::Dedicated, 32768, 24);
        let mut m = machine(MachineRole::Dedicated);
        let island_run = timing("t", Some(4));
        assert_eq!(
            machine_checks(&island_run, &m, &lim),
            Err(WaitReason::NoIsland)
        );
        let whole = timing("t", None);
        assert_eq!(machine_checks(&whole, &m, &lim), Ok(()));
        m.running = vec![running("w1", Priority::P5, m.now - 60, 512, 512)];
        assert_eq!(
            machine_checks(&whole, &m, &lim),
            Err(WaitReason::DrainWaits)
        );
    }

    #[test]
    fn a_machine_refuses_on_battery_only_when_the_pause_is_set() {
        // [D] pure: of either role
        let j = job("j", Priority::P3, 0);
        for role in [MachineRole::Shared, MachineRole::Dedicated] {
            let mut m = machine(role);
            m.on_ac = false;
            let lim = Limits::for_role(role, 32768, 16);
            assert_eq!(machine_checks(&j, &m, &lim), Ok(()), "{role:?}");
            let paused = lim.with_battery_ok(false);
            assert_eq!(
                machine_checks(&j, &m, &paused),
                Err(WaitReason::OnBattery),
                "{role:?}"
            );
            m.on_ac = true;
            assert_eq!(machine_checks(&j, &m, &paused), Ok(()), "{role:?}");
        }
    }

    #[test]
    fn admission_reads_the_stop_floor_and_the_running_jobs_unused_need() {
        // [D] pure (§4.8): the stop floor (20 GB) stays free after the job's need and the running jobs' unused need,
        // on a disk of any size (the old 10 % rule is gone)
        let lim = Limits::for_role(MachineRole::Dedicated, 32768, 16);
        let mut j = job("j", Priority::P3, 0);
        let mut m = machine(MachineRole::Dedicated);
        let mut at = |total: u64, free: u64, unused: u64, need: u32| {
            m.disk_total_gb = total;
            m.disk_free_gb = free;
            m.disk_unused_gib = unused;
            j.spec.disk_gib = need;
            machine_checks(&j, &m, &lim)
        };
        assert_eq!(at(100, 30, 0, 10), Ok(()));
        let need = |free_gib: u64, need_gib: u64, reserved_gib: u64| {
            Err(WaitReason::DiskNeed {
                free_mib: free_gib * 1024,
                need_mib: need_gib * 1024,
                reserved_mib: reserved_gib * 1024,
                stop_mib: 20 * 1024,
            })
        };
        assert_eq!(at(100, 30, 0, 11), need(30, 11, 0));
        assert_eq!(at(4000, 30, 0, 10), Ok(()));
        assert_eq!(at(100, 30, 1, 10), need(30, 10, 1));
        assert_eq!(at(100, 19, 0, 1), need(19, 1, 0));
        // under the floor with no need named: the floor alone is the reason
        assert_eq!(
            at(100, 19, 0, 0),
            Err(WaitReason::DiskFloorStop {
                free_mib: 19 * 1024,
                stop_mib: 20 * 1024
            })
        );
    }

    // [D] pure: a disk full of results that jobs need: no build starts, and the jobs over the results do, or nothing ever
    // frees the disk
    #[test]
    fn a_job_over_a_result_starts_under_the_floor_that_holds_a_build() {
        let lim = Limits::for_role(MachineRole::Dedicated, 32768, 16);
        let mut m = machine(MachineRole::Dedicated);
        m.disk_total_gb = 224;
        let build = job("b", Priority::P3, 0);
        let mut tests = job("t", Priority::P3, 0);
        tests.spec.derived.start_from = Some(crate::StartFrom {
            job: "b1".into(),
            key: "k".into(),
            may_build: false,
            fresh_only: None,
        });
        // a runner with a new bundle takes no job before its canary passed
        let mut canary = job("c", Priority::P1, 0);
        canary.spec.kind = crate::Kind::Canary;
        m.disk_free_gb = 15;
        assert!(machine_checks(&build, &m, &lim).is_err());
        assert_eq!(machine_checks(&tests, &m, &lim), Ok(()));
        assert_eq!(machine_checks(&canary, &m, &lim), Ok(()));
        m.disk_free_gb = 9;
        assert!(machine_checks(&tests, &m, &lim).is_err());
        assert!(machine_checks(&canary, &m, &lim).is_err());
    }

    #[test]
    fn unallocated_under_4_gib_holds_io_heavy_jobs() {
        // [D] pure (Task 28): btrfs with under 4 GiB unallocated holds a job that writes the disk hard, not others
        let lim = Limits::for_role(MachineRole::Dedicated, 32768, 16);
        let mut m = machine(MachineRole::Dedicated);
        let mut heavy = job("h", Priority::P3, 0);
        heavy.spec.derived.io_heavy = true;
        let light = job("l", Priority::P3, 0);
        m.disk_health.unallocated = Some(4 << 30);
        assert_eq!(machine_checks(&heavy, &m, &lim), Ok(()));
        m.disk_health.unallocated = Some((4 << 30) - 1);
        assert_eq!(machine_checks(&heavy, &m, &lim), Err(WaitReason::DiskAlloc));
        assert_eq!(machine_checks(&light, &m, &lim), Ok(()));
    }

    #[test]
    fn io_heavy_never_places_on_a_network_fs() {
        // [D] pure (Task 28): NFS, SMB, 9p and virtiofs: a heavy job waits (`DiskNetwork`); a light one runs
        let lim = Limits::for_role(MachineRole::Dedicated, 32768, 16);
        let mut m = machine(MachineRole::Dedicated);
        m.disk_health.network = true;
        let mut heavy = job("h", Priority::P3, 0);
        heavy.spec.derived.io_heavy = true;
        assert_eq!(
            machine_checks(&heavy, &m, &lim),
            Err(WaitReason::DiskNetwork)
        );
        assert_eq!(machine_checks(&job("l", Priority::P3, 0), &m, &lim), Ok(()));
    }

    #[test]
    fn a_read_only_work_disk_holds_every_job() {
        // [D] pure (Task 28): an `errors=remount-ro` flip holds every job that writes there, light ones too
        let lim = Limits::for_role(MachineRole::Dedicated, 32768, 16);
        let mut m = machine(MachineRole::Dedicated);
        m.disk_health.read_only = true;
        assert_eq!(
            machine_checks(&job("l", Priority::P3, 0), &m, &lim),
            Err(WaitReason::DiskReadOnly)
        );
    }

    #[test]
    fn a_light_only_machine_refuses_a_heavy_job() {
        // [D] pure: the laptop as a runner takes light jobs only
        let mut lim = Limits::for_role(MachineRole::Shared, 32768, 16);
        lim.light_only = true;
        let m = machine(MachineRole::Shared);
        let light = job("l", Priority::P3, 0);
        assert_eq!(machine_checks(&light, &m, &lim), Ok(()));
        let mut heavy = job("h", Priority::P3, 0);
        heavy.spec.weight = crate::model::Weight::Heavy;
        assert_eq!(machine_checks(&heavy, &m, &lim), Err(WaitReason::LightOnly));
        lim.light_only = false;
        assert_eq!(machine_checks(&heavy, &m, &lim), Ok(()));
    }

    #[test]
    fn a_light_runners_limits_hold_a_heavy_job_and_keep_the_users_reserve() {
        // [D] pure: `light_runner` is light-only with 2 GiB for the user; the heavy-mode switch lifts only the light rule
        let lim = Limits::for_role(MachineRole::Shared, 32768, 16).light_runner();
        assert_eq!(
            (lim.light_only, lim.reserve_user_mib),
            (true, crate::model::LIGHT_RESERVE_MIB)
        );
        let m = machine(MachineRole::Shared);
        let mut heavy = job("h", Priority::P3, 0);
        heavy.spec.weight = crate::model::Weight::Heavy;
        assert_eq!(machine_checks(&heavy, &m, &lim), Err(WaitReason::LightOnly));
        let lifted = lim.with_heavy_until(Some(m.now + 60));
        assert_eq!(machine_checks(&heavy, &m, &lifted), Ok(()));
    }

    /// [D] pure (Task 33): a run that starts on battery is flagged; with the pause set none starts, so none is flagged.
    #[test]
    fn a_run_on_battery_is_flagged() {
        let mut m = machine(MachineRole::Shared);
        m.on_ac = false;
        let lim = Limits::for_role(MachineRole::Shared, 32768, 16);
        assert!(on_battery_run(&lim, &m));
        assert!(!on_battery_run(&lim.with_battery_ok(false), &m));
        m.on_ac = true;
        assert!(!on_battery_run(&lim, &m));
    }

    /// [D] pure (Task 33): `heavy_until` lifts the light-only rule until its time and the rule is back by itself.
    #[test]
    fn heavy_until_expires() {
        let mut j = job("j", Priority::P3, 0);
        j.spec.mem_mib = Range {
            min: 4096,
            max: 8192,
        };
        j.spec.weight = crate::Weight::Heavy;
        let mut m = machine(MachineRole::Shared);
        let mut lim = Limits::for_role(MachineRole::Shared, 65_536, 16);
        lim.light_only = true;
        let until = m.now + 600;
        let lim = lim.with_heavy_until(Some(until));
        assert!(j.spec.heavy());
        assert_eq!(machine_checks(&j, &m, &lim), Ok(()));
        assert!(heavy_by_leave(&lim, &m));
        m.now = until;
        assert_eq!(machine_checks(&j, &m, &lim), Err(WaitReason::LightOnly));
        assert!(!heavy_by_leave(&lim, &m));
    }
}
