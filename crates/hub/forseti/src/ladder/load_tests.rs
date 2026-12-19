//! test-pattern: pure (D): the machine, the jobs and the readings are values the test gives; the ladder reads no file and
//! no clock. The rules of other programs' load (job-sizing design §5.5, "Other programs' load"): the ladder never evicts a
//! job within its reservation for memory that others use, it names the signal with its numbers, and a frozen job goes
//! where there is room.

use super::*;
use crate::model::Priority;
use crate::testkit::{machine, running};

fn lj(id: &str, reserve: u64, current: u64) -> LadderJob {
    LadderJob {
        job: running(id, Priority::P4, 10, reserve, current),
        grew_mib: 0,
        evictions: 0,
        paused: false,
        user_paused: false,
    }
}

/// The ladder's second look, 20 s after the first (every bar that evicts is held by then), on a dedicated machine of
/// 32 GiB (floor 2048) with AVAIL MiB available, a fall of FALL MiB/s and memory `some` at SOME %.
fn look(avail: u64, fall: f64, some: f64, jobs: &[LadderJob]) -> StepOut {
    let lim = Limits::for_role(MachineRole::Dedicated, 32768, 16);
    let s = SizingSettings::default();
    let mut m = machine(MachineRole::Dedicated);
    m.mem_available_mib = avail;
    m.psi.mem_some10 = some;
    m.running = jobs.iter().map(|j| j.job.clone()).collect();
    let signals = Signals {
        fall_mib_s: fall,
        ..Default::default()
    };
    let at = |now: u64, st: &Ladder| {
        step(
            st,
            &LadderIn {
                m: &m,
                limits: &lim,
                s: &s,
                signals,
                jobs,
                now,
            },
        )
    };
    let (st, _) = at(1000, &Ladder::default());
    at(1020, &st).1
}

/// [D] pure (the proof runs of 2026-12-14: the ladder evicted a build twice with 24 GB available): a fall of the
/// available memory is read as a fall only when the memory is short or under pressure. 24 GB available with a fall of
/// 1500 MiB/s asks no danger and orders nothing, even with a job above its reservation. With 8 GB available and no
/// pressure it is still no danger; with the memory `some` over its bar, it is.
#[test]
fn a_fall_asks_danger_only_when_the_memory_is_short_or_under_pressure() {
    let over = [lj("a", 6000, 9000)];
    let out = look(24_272, 1500.0, 0.0, &over);
    assert!(out.level < Level::Danger, "{out:?}");
    assert_eq!(out.act, None, "{out:?}");
    let out = look(8000, 1500.0, 0.0, &over);
    assert!(out.level < Level::Danger, "{out:?}");
    assert_eq!(out.act, None, "{out:?}");
    let out = look(8000, 1500.0, 30.0, &over);
    assert_eq!(out.level, Level::Danger, "{out:?}");
    assert_eq!(out.cause, Some(Signal::MemFall), "{out:?}");
}

/// [D] pure: the memory is short because of others (1500 MiB available, our jobs use 4000 of 32768), and no job of ours
/// is above its reservation: the ladder freezes the job that uses most, and says why with the machine's numbers. It
/// never evicts a job within its reservation for another program's load.
#[test]
fn a_job_within_its_reserve_is_frozen_and_never_evicted_for_others_load() {
    let jobs = [lj("a", 6000, 3000), lj("b", 4000, 1000)];
    let out = look(1500, 0.0, 0.0, &jobs);
    assert_eq!(
        out.act,
        Some((
            Action::Pause(JobId("a".into())),
            LadderWhy::ExternalLoad {
                available_mib: 1500,
                floor_mib: 2048,
                ours_mib: 4000,
                others_mib: 32768 - 1500 - 4000,
            }
        )),
        "{out:?}"
    );
}

/// [D] pure (regression guard): a job above its reservation is the victim, as it was, when the memory is short.
#[test]
fn a_job_above_its_reserve_is_still_the_victim() {
    let jobs = [lj("a", 6000, 9000), lj("b", 4000, 1000)];
    let out = look(1500, 0.0, 0.0, &jobs);
    assert_eq!(
        out.act,
        Some((
            Action::Evict(JobId("a".into())),
            LadderWhy::AboveReserve { over_mib: 3000 }
        )),
        "{out:?}"
    );
}

/// [D] pure (the user's ruling, 2026-12-14: on a desktop the user uses, our jobs give way): on a workstation the memory is
/// short for others' sake and no job of ours is above its reservation. The ladder freezes the largest job; it never kills
/// one within its reservation. A job above its reservation is still killed.
#[test]
fn a_workstation_freezes_a_job_within_its_reserve_and_never_kills_it() {
    let lim = Limits::for_role(MachineRole::Shared, 32768, 16);
    let s = SizingSettings::default();
    let go = |jobs: &[LadderJob]| {
        let mut m = machine(MachineRole::Shared);
        m.mem_available_mib = 500;
        m.running = jobs.iter().map(|j| j.job.clone()).collect();
        let at = |now: u64, st: &Ladder| {
            step(
                st,
                &LadderIn {
                    m: &m,
                    limits: &lim,
                    s: &s,
                    signals: Signals::default(),
                    jobs,
                    now,
                },
            )
        };
        let (st, _) = at(1000, &Ladder::default());
        at(1030, &st).1
    };
    let out = go(&[lj("a", 6000, 3000), lj("b", 4000, 1000)]);
    assert!(
        matches!(
            out.act,
            Some((Action::Pause(ref id), LadderWhy::ExternalLoad { .. })) if id.0 == "a"
        ),
        "{out:?}"
    );
    let out = go(&[lj("a", 6000, 9000), lj("b", 4000, 1000)]);
    assert!(
        matches!(out.act, Some((Action::Kill(ref id), _)) if id.0 == "a"),
        "{out:?}"
    );
}

/// [D] pure (the thaw is the job store's decision; this is its rule): a job frozen at 100 goes on only when the settle
/// (20 s) has passed and the memory is calm: available above the floor (2048) by the tight headroom.
#[test]
fn a_frozen_job_thaws_only_after_the_settle_and_with_the_memory_calm() {
    let floor = 2048;
    let calm = floor + TIGHT_HEADROOM_MIB;
    assert!(!thaw_due(100, 119, 20, 20_000, floor), "before the settle");
    assert!(!thaw_due(100, 130, 20, calm - 1, floor), "short of memory");
    assert!(thaw_due(100, 120, 20, calm, floor), "settled and calm");
    assert!(thaw_due(100, 500, 20, 20_000, floor), "a long time after");
}

/// [D] pure: every step names the signal that set the level and the numbers it read: the machine's available memory, the
/// floor, the fall, the wait and the pressure. The text names them for the log, the event and `jobs why`.
#[test]
fn every_step_names_the_signal_with_its_numbers() {
    let s = SizingSettings::default();
    let out = look(1500, 0.0, 0.0, &[lj("a", 6000, 9000)]);
    let want = CauseDetail {
        signal: Signal::MemAvailable,
        available_mib: 1500,
        floor_mib: 2048,
        fall_mib_s: 0.0,
        settle_s: s.danger_settle_s,
        psi: 0.0,
    };
    assert_eq!(out.detail.as_ref(), Some(&want), "{out:?}");
    let text = want.text();
    for part in ["mem-available", "1500", "2048"] {
        assert!(text.contains(part), "{part} in {text}");
    }
    let line = crate::why::ladder_line(&out, &Ladder::default(), 1020).unwrap();
    assert!(line.contains("1500") && line.contains("2048"), "{line}");
}

/// [D] pure: what the others use is the machine's total less what is available less what our jobs use (their used
/// memory, never their page cache).
#[test]
fn the_load_of_others_is_the_machine_less_ours() {
    let mut m = machine(MachineRole::Dedicated);
    m.mem_total_mib = 32768;
    m.mem_available_mib = 20_000;
    m.running = vec![
        running("a", Priority::P4, 10, 6000, 5000),
        running("b", Priority::P4, 10, 4000, 3000),
    ];
    assert_eq!(split_load(&m), (8000, 32768 - 20_000 - 8000));
    // ours more than the machine's own count (a reading that lags): the others are none, never a wrap
    m.mem_available_mib = 30_000;
    assert_eq!(split_load(&m), (8000, 0));
}

/// [D] pure: a job frozen for others' load goes to the first runner that has room for its reservation; a runner's room
/// is taken by the jobs sent to it; a job no runner has room for stays.
#[test]
fn a_frozen_job_moves_to_a_runner_with_room() {
    let f = |id: &str, mib: u64| Frozen {
        job: JobId(id.into()),
        reserve_mib: mib,
    };
    let runners = [("r2".to_string(), 7000), ("r3".to_string(), 20_000)];
    assert_eq!(
        moves(&[f("a", 6000), f("b", 4000), f("c", 30_000)], &runners),
        vec![
            (JobId("a".into()), "r2".to_string()),
            (JobId("b".into()), "r3".to_string()),
        ]
    );
    assert_eq!(moves(&[f("a", 6000)], &[]), vec![]);
}

/// [`look`] with the platform's own memory-pressure level (a Mac's event) as the signal, and plenty of memory available.
fn look_platform(level: Level, jobs: &[LadderJob]) -> StepOut {
    let lim = Limits::for_role(MachineRole::Dedicated, 32768, 16);
    let s = SizingSettings::default();
    let mut m = machine(MachineRole::Dedicated);
    m.mem_available_mib = 8000;
    m.running = jobs.iter().map(|j| j.job.clone()).collect();
    let signals = Signals {
        platform: Some(level),
        ..Default::default()
    };
    let at = |now: u64, st: &Ladder| {
        step(
            st,
            &LadderIn {
                m: &m,
                limits: &lim,
                s: &s,
                signals,
                jobs,
                now,
            },
        )
    };
    let (st, _) = at(1000, &Ladder::default());
    at(1020, &st).1
}

/// [D] pure (audit fault 1): a job the user paused is no victim below the last level (its memory is the user's to give back:
/// `jobs resume`), whatever it holds above its reservation; at the last level (the kernel's OOM is near) it is one, as any job
/// above its reservation, and the hub's end reason says whose pause it was.
#[test]
fn a_job_the_user_paused_is_a_victim_only_at_the_last_level() {
    let evict_a = Some(Action::Evict(JobId("a".into())));
    let act = |o: &StepOut| o.act.as_ref().map(|(a, _)| a.clone());
    let mut a = lj("a", 6000, 9000);
    a.paused = true;
    a.user_paused = true;
    let paused = [a, lj("b", 4000, 1000)];
    let plain = [lj("a", 6000, 9000), lj("b", 4000, 1000)];
    // the same memory with the job not paused by the user: it is the victim (so the rule below is told from no act at all)
    let base = look_platform(Level::Pressure, &plain);
    assert_eq!(act(&base), evict_a, "{base:?}");
    let calm = look_platform(Level::Pressure, &paused);
    assert_ne!(act(&calm), evict_a, "{calm:?}");
    let last = look_platform(Level::Danger, &paused);
    assert_eq!(act(&last), evict_a, "{last:?}");
}
