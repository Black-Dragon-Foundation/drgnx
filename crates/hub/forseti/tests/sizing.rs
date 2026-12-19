//! test-pattern: property (P) and pure (D) over the sizing core: random run histories, ladder traces, `oom` re-runs and
//! trigger sets; every time is a number the test gives, nothing sleeps. `job_sizing_replays_the_switch_proof_run` replays
//! the five faults of the switch's proof run (2026-12-06): a dedicated machine of 30 GiB and 24 cores.

use forseti::estimate::{
    Class, Estimate, PartialWhy, Rows, UnknownWhy, classify, keep, window_of as of,
};
use forseti::grant::{SizeCtx, SizeWhy, size};
use forseti::history::{HistRow, Predicted, Reuse, RowSizing};
use forseti::ladder::{Ladder, LadderIn, LadderJob, Psi3, Signals, step};
use forseti::rerun::{OomEnd, OomGrant, Rerun, next};
use forseti::safety::{Action, Level};
use forseti::sizing::{RerunMode, SizingSettings, WarmReserve};
use forseti::trigger::{Bar, Signal, Trigger, Triggers, Window};
use forseti::warm::{WarmMode, mode, predict};
use forseti::{
    Expected, Grant, JobId, Limits, MachineRole, MachineState, Priority, Psi, Range, RunningJob,
    Verdict, WaitReason,
};
use proptest::prelude::*;

const DAY: u64 = 86_400;

fn grant() -> Grant {
    Grant {
        cores: 24,
        mem_cap_mib: 2048,
        reserve_mib: 2048,
    }
}

/// A row of the key on machine `m` at time `at`.
fn row(at: u64, peak: u64, verdict: Verdict, sz: RowSizing) -> HistRow {
    HistRow {
        key: "build".into(),
        machine: "m".into(),
        grant: grant(),
        wall_s: 600.0,
        cpu_s: 3000.0,
        mem_peak_mib: peak,
        verdict,
        disturbed: false,
        at,
        warm: true,
        disk_gib: None,
        io_mib: 0,
        sz,
    }
}

/// A cached pass: a reused folder at the same epoch, small.
fn warm(at: u64, peak: u64) -> HistRow {
    row(at, peak, Verdict::Pass, RowSizing::default())
}

/// A cold pass with the given units.
fn cold(at: u64, peak: u64, jobs: u32, units: &[(&str, u64)]) -> HistRow {
    row(
        at,
        peak,
        Verdict::Pass,
        RowSizing {
            reuse: Reuse::None,
            jobs,
            units: units.iter().map(|(n, p)| (n.to_string(), *p)).collect(),
            ..Default::default()
        },
    )
}

/// [D] (the proof run ipf11: a jobserver job's `parallel` reached no history) The most compilers a cold run ran at once
/// are a floor of the key's useful parallelism: 8 compilers against 5 cores' worth of CPU time give 8 × 1.25.
#[test]
fn the_compilers_a_cold_run_ran_at_once_floor_the_keys_parallelism() {
    let parallel = |par: u32| match est(
        &[row(
            DAY,
            1000,
            Verdict::Pass,
            RowSizing {
                reuse: Reuse::None,
                peak_par: par,
                ..Default::default()
            },
        )],
        &SizingSettings::default(),
    ) {
        Estimate::Known { parallel, .. } => parallel,
        other => panic!("{other:?}"),
    };
    // 3000 s of CPU over 600 s of wall time is 5 cores' worth
    assert_eq!(parallel(0), Some(6.25));
    assert_eq!(parallel(8), Some(10.0));
    // fewer compilers than the CPU time says change nothing
    assert_eq!(parallel(3), Some(6.25));
}

/// A run that ended `oom` at CAP: censored, cold.
fn oom(at: u64, cap: u64, jobs: u32) -> HistRow {
    row(
        at,
        cap,
        Verdict::Oom,
        RowSizing {
            censored_mem: true,
            reuse: Reuse::None,
            jobs,
            ..Default::default()
        },
    )
}

fn est(rows: &[HistRow], s: &SizingSettings) -> Estimate {
    of(
        &Rows {
            here: rows,
            neighbour: &[],
            elsewhere: &[],
        },
        s,
    )
}

fn ctx() -> SizeCtx {
    SizeCtx {
        key: "build".into(),
        mem: Range {
            min: 2048,
            max: 22_528,
        },
        cores: Range { min: 1, max: 24 },
        heavy: true,
        unit_mib: None,
        has_jobs: false,
        budget_mem_mib: 28_000,
        budget_cpu: 24.0,
        waiting_fit: 1,
        usable_mem_mib: 30_720,
        max_job_mib: None,
        reachable_mib: u64::MAX,
        predicted: Predicted::Cold,
        mode: WarmMode::Cold { hits: 0, needed: 5 },
        oom_jobs: None,
        probes_running: 0,
        probe_start_mib: u64::MAX,
    }
}

// ---- a probe's reservation follows its peak (proof 10e: nextest held 22528 MiB while it used a few GiB, and the other
// stages waited on it one by one)

/// [D] (proof ipf13: two running jobs held 24146 MiB and used 3640; F8: 18330 MiB held by two jobs that used 521) A
/// running job holds `peak × hold-margin` from the first peak told, at once and not after half of its time: a cached
/// clippy that lives a minute gives its grant back while it runs. Never over the grant, never under the peak or the floor,
/// and no peak told (and no history) holds the grant.
#[test]
fn a_running_job_holds_what_its_peak_needs_from_the_first_peak_told() {
    use forseti::grant::held_mib;
    let s = SizingSettings::default().hold();
    assert_eq!(held_mib(9000, 4000, None, &s), 5000, "peak 4000 at 1.25");
    assert_eq!(
        held_mib(9000, 300, None, &s),
        s.floor_mib,
        "a young job with a small peak holds the floor, not its grant of 9000"
    );
    assert_eq!(
        held_mib(9000, 0, None, &s),
        9000,
        "no peak told, no history"
    );
    assert_eq!(held_mib(3000, 2900, None, &s), 3000, "never over the grant");
    assert_eq!(held_mib(3000, 3500, None, &s), 3500, "never under the peak");
    // it follows the growth of the peak
    assert_eq!(held_mib(20_000, 6000, None, &s), 7500);
}

/// [D] A key with history holds its own p95 peak at the margin from its start: a build that is known to grow is not given
/// away while it is young, even when its first peak is small (the growth guard that the old half-of-its-time rule was).
#[test]
fn a_key_with_history_holds_its_p95_peak_from_its_start() {
    use forseti::grant::held_mib;
    let s = SizingSettings::default().hold();
    // p95 8000: 10000 from the start, at any first peak, and no peak told yet
    assert_eq!(held_mib(20_000, 300, Some(8000), &s), 10_000);
    assert_eq!(held_mib(20_000, 0, Some(8000), &s), 10_000);
    // a peak above the p95 at the margin raises it
    assert_eq!(held_mib(20_000, 9000, Some(8000), &s), 11_250);
    // a small p95 (a cached clippy) holds little: the floor
    assert_eq!(held_mib(9000, 300, Some(500), &s), s.floor_mib);
    // never over the grant, never under the peak
    assert_eq!(held_mib(9000, 300, Some(20_000), &s), 9000);
    assert_eq!(held_mib(9000, 9500, Some(20_000), &s), 9500);
}

// ---- a probe does not hold the machine (proof ipf13: xtask-bin asked 24312 MiB, hub-grammars 22 GB, conformance-1 24 GB,
// while their history said 3.7 GB)

/// [D] A heavy job with no row at all starts at the class figure (`probe-start`), not at the machine's room; one whose
/// ceiling is under the figure starts at the ceiling; the attempt after `evict-max` evictions keeps the whole ceiling.
#[test]
fn a_heavy_job_with_no_row_starts_at_the_class_figure_not_the_ceiling() {
    let s = SizingSettings::default();
    let e = est(&[], &s);
    let c = SizeCtx {
        probe_start_mib: s.probe_start_mib,
        reachable_mib: 24_312,
        mem: Range {
            min: 2048,
            max: forseti::ceiling::AUTO,
        },
        ..ctx()
    };
    let g = size(&e, &c, &s).unwrap();
    assert!(g.probe);
    assert_eq!(g.grant.reserve_mib, s.probe_start_mib, "{g:?}");
    assert_eq!(g.grant.mem_cap_mib, s.probe_start_mib, "{g:?}");
    let low = SizeCtx {
        reachable_mib: 6000,
        ..c.clone()
    };
    assert_eq!(
        size(&e, &low, &s).unwrap().grant.reserve_mib,
        6000,
        "never over the ceiling"
    );
    let evicted = SizeCtx {
        probe_start_mib: u64::MAX,
        ..c
    };
    assert_eq!(
        size(&e, &evicted, &s).unwrap().grant.reserve_mib,
        24_312,
        "after evictions: the whole ceiling"
    );
}

/// [D] A stage whose own key has no rows, with a sibling key of the same stage (another tree-size bucket) that has a cold
/// row, is estimated from the sibling: it starts at that need, not at the class figure or the ceiling.
#[test]
fn a_stage_on_a_new_tree_starts_at_its_sibling_keys_need() {
    let s = SizingSettings::default();
    let sibling = vec![(10u8, vec![cold(100, 3730, 1, &[])])];
    let e = of(
        &Rows {
            here: &[],
            neighbour: &sibling,
            elsewhere: &[],
        },
        &s,
    );
    let c = SizeCtx {
        probe_start_mib: s.probe_start_mib,
        reachable_mib: 24_312,
        ..ctx()
    };
    let g = size(&e, &c, &s).unwrap();
    assert!(!g.probe, "a known need is no probe: {g:?}");
    assert!(g.grant.reserve_mib <= 3730 * 2, "{g:?}");
    assert!(g.grant.reserve_mib >= 3730, "{g:?}");
}

/// [D] An `oom` row's `peak × oom-bump` is a guess at a lower bound: a clean cold run after it ends the guess, so the
/// figure falls to what the clean run measured.
#[test]
fn a_clean_run_ends_an_oom_rows_guess() {
    let s = SizingSettings::default();
    let after_oom = est(&[oom(100, 8000, 1)], &s);
    let Estimate::Known { envelope_mib, .. } = after_oom else {
        panic!("{after_oom:?}")
    };
    assert_eq!(envelope_mib, 12_000, "8000 x 1.5");
    let clean = est(&[oom(100, 8000, 1), cold(200, 9000, 1, &[])], &s);
    let Estimate::Known { envelope_mib, .. } = clean else {
        panic!("{clean:?}")
    };
    assert_eq!(
        envelope_mib, 9000,
        "the oom guess does not stay after a clean run"
    );
    // an oom row newer than the clean run still counts
    let again = est(&[cold(100, 9000, 1, &[]), oom(200, 10_000, 1)], &s);
    let Estimate::Known { envelope_mib, .. } = again else {
        panic!("{again:?}")
    };
    assert_eq!(envelope_mib, 15_000);
}

/// [D] A suite key's siblings are the same stage on another tree-size bucket or selection, nearest first (same selection
/// by bucket distance, then the others); another stage, dialect or project is never one.
#[test]
fn a_keys_siblings_are_the_same_stage_on_other_trees() {
    let k = |suite: &str, class: &str, bucket: u8, project: &str| {
        format!("check\u{1f}suite\u{1f}{suite}\u{1f}\u{1f}{class}\u{1f}{bucket}\u{1f}{project}")
    };
    let own = k("nextest", "all", 10, "p");
    let all = [
        own.clone(),
        k("nextest", "all", 12, "p"),
        k("nextest", "all", 9, "p"),
        k("nextest", "other", 10, "p"),
        k("clippy", "all", 10, "p"),
        k("nextest", "all", 11, "q"),
    ];
    let got = forseti::sibling_keys(&own, all.iter());
    let buckets: Vec<(u8, &str)> = got.iter().map(|(b, key)| (*b, key.as_str())).collect();
    assert_eq!(
        buckets,
        vec![
            (9, all[2].as_str()),
            (12, all[1].as_str()),
            (10, all[3].as_str())
        ]
    );
    assert!(forseti::sibling_keys("build\u{1f}cmd\u{1f}x", all.iter()).is_empty());
}

/// [D] A probe starts at its ceiling, and what it holds then is `peak × hold-margin`: never under `hold-floor`, never
/// under its peak, never over its ceiling while the peak is under it (the same rule as every other job).
#[test]
fn a_probes_hold_follows_its_peak_and_never_goes_under_it() {
    use forseti::grant::held_mib;
    let s = SizingSettings::default().hold();
    assert_eq!(held_mib(22_528, 0, None, &s), 22_528, "no peak told yet");
    assert_eq!(held_mib(22_528, 4000, None, &s), 5000, "peak 4000 at 1.25");
    assert_eq!(held_mib(22_528, 100, None, &s), s.floor_mib, "the floor");
    assert_eq!(held_mib(22_528, 20_000, None, &s), 22_528, "never over");
    let flat = forseti::sizing::HoldRule {
        margin: 1.0,
        floor_mib: 0,
    };
    assert_eq!(held_mib(22_528, 9000, None, &flat), 9000);
    assert_eq!(
        held_mib(22_528, 30_000, None, &s),
        30_000,
        "never under its peak, though that is past the ceiling"
    );
}

/// [D] Two probes run at once when the budget holds both; `probes` is only the upper bound.
#[test]
fn two_probes_run_at_once_when_they_fit() {
    let s = SizingSettings::default();
    let e = est(&[], &s);
    let c = |running: u32, budget: i64| SizeCtx {
        probes_running: running,
        budget_mem_mib: budget,
        ..ctx()
    };
    assert!(
        size(&e, &c(1, 28_000), &s)
            .expect("a second probe fits")
            .probe,
        "the second probe starts while one runs"
    );
    assert!(
        matches!(size(&e, &c(1, 10_000), &s), Err(WaitReason::NoRoom { .. })),
        "the room decides, not the count"
    );
    assert!(
        matches!(
            size(&e, &c(s.probes, 28_000), &s),
            Err(WaitReason::Probe { .. })
        ),
        "the limit is the upper bound"
    );
}

// ---- the replay of the switch's proof run

/// The cold build's units on the desktop (MiB): the six the pack's comment names, then the smaller crates.
const UNITS: [(&str, u64); 12] = [
    ("ratatoskr", 4813),
    ("link", 4096),
    ("stjorn", 2765),
    ("leidangr", 2355),
    ("skyggna", 2048),
    ("einherjar", 1843),
    ("sleipnir", 1500),
    ("forseti", 1200),
    ("urdr", 900),
    ("saman", 700),
    ("villa", 500),
    ("stund", 300),
];

#[test]
fn job_sizing_replays_the_switch_proof_run() {
    let s = SizingSettings::default();

    // F1: three heavy stages of `mem = [2048, 22528]`: one starts (a probe, the whole cap), two wait on the probe slot.
    for rows in [
        vec![],
        (0..7).map(|i| warm(100 + i, 254)).collect::<Vec<_>>(),
    ] {
        let e = est(&rows, &s);
        let first = size(&e, &ctx(), &s).expect("the first probe starts");
        assert!(first.probe, "{e:?}");
        assert_eq!(first.grant.mem_cap_mib, 22_528);
        assert_eq!(
            first.grant.reserve_mib, 22_528,
            "a probe reserves its whole cap"
        );
        // the `probes` limit is an upper bound: at it, the next probe waits
        let c = SizeCtx {
            probes_running: s.probes,
            ..ctx()
        };
        for _ in 0..2 {
            assert!(
                matches!(size(&e, &c, &s), Err(WaitReason::Probe { .. })),
                "the next probe waits: {e:?}"
            );
        }
    }

    // F3: seven cached rows and one `oom` row at 2048 MiB: the row is kept and the next cap is above 2048 × 1.5.
    let mut rows: Vec<HistRow> = (0..7).map(|i| warm(100 + i, 254)).collect();
    rows.push(oom(200, 2048, 1));
    let e = est(&rows, &s);
    assert!(matches!(e, Estimate::Known { .. }), "{e:?}");
    let g = size(&e, &ctx(), &s).unwrap();
    assert!(g.grant.mem_cap_mib >= 3072, "{g:?}");
    // the measured cold peak: the cap is at least that × 1.2, within 22528
    rows.push(cold(300, 17_000, 0, &[]));
    let e = est(&rows, &s);
    let g = size(&e, &ctx(), &s).unwrap();
    assert_eq!(g.grant.mem_cap_mib, 20_400, "{g:?}");
    // 50 warm rows and 60 days later: the cap does not fall
    for i in 0..50 {
        rows.push(warm(400 + i, 254));
    }
    let late = est(&rows, &s);
    let later = size(&late, &ctx(), &s).unwrap();
    assert_eq!(
        later.grant.mem_cap_mib, 20_400,
        "60 days and 50 warm rows: {later:?}"
    );
    assert!(60 * DAY > s.keep_for_s, "the clock passes keep-for");

    // F2: the four running jobs at a memory-fact pressure and a PSI `some` of 30 % (avg60 4.6 %)
    let lim = Limits::for_role(MachineRole::Dedicated, 30_720, 24);
    let jobs = vec![
        lj("build", Priority::P4, 100, 2048, 14_000, true),
        lj("clippy", Priority::P4, 120, 2048, 3000, false),
        lj("xtask", Priority::P4, 130, 512, 800, false),
        lj("fetch", Priority::P4, 140, 256, 200, false),
    ];
    let psi_only = Signals {
        some: Psi3 {
            avg10: 30.0,
            avg60: 4.6,
            avg300: 1.0,
        },
        ..Default::default()
    };
    let mut quiet = machine(10_000, 1000);
    quiet.psi.mem_some10 = 30.0;
    let (_, out) = step(
        &Ladder::default(),
        &LadderIn {
            m: &quiet,
            limits: &lim,
            s: &s,
            signals: psi_only,
            jobs: &jobs,
            now: 1000,
        },
    );
    assert!(
        !out.stop_admitting,
        "PSI some alone, with memory to spare, stops no admission"
    );
    assert_eq!(out.act, None, "PSI some alone evicts nothing");
    // memory facts: MemAvailable under floor + 1 GiB; one step per settle, and never the fetch job
    // (each eviction gives its memory back; a pause gives none)
    let mut avail = 2500u64;
    let mut jobs = jobs;
    let mut state = Ladder::default();
    let mut acts = vec![];
    for t in 1000..1040u64 {
        let m = machine(avail, t);
        let (next_state, out) = step(
            &state,
            &LadderIn {
                m: &m,
                limits: &lim,
                s: &s,
                signals: Signals::default(),
                jobs: &jobs,
                now: t,
            },
        );
        state = next_state;
        if let Some((a, _)) = out.act {
            match &a {
                Action::Pause(id) => jobs
                    .iter_mut()
                    .filter(|j| j.job.id == *id)
                    .for_each(|j| j.paused = true),
                Action::Evict(id) | Action::Kill(id) => {
                    avail += jobs
                        .iter()
                        .find(|j| j.job.id == *id)
                        .map_or(0, |j| j.job.current_mib);
                    jobs.retain(|j| j.job.id != *id);
                }
                Action::StopAdmitting => {}
            }
            acts.push((t, a));
        }
    }
    assert_eq!(
        acts.len(),
        2,
        "one pause, then one eviction, then it is calm: {acts:?}"
    );
    assert!(matches!(acts[0].1, Action::Pause(_)), "{acts:?}");
    assert!(
        matches!(acts[1].1, Action::Evict(ref id) if id.0 == "build"),
        "{acts:?}"
    );
    assert!(
        acts[1].0 - acts[0].0 >= s.danger_settle_s,
        "one step per settle: {acts:?}"
    );
    assert_eq!(jobs.len(), 3, "the fetch job and the others still run");

    // F4: a stage with no `cores` on an idle 24-core machine gets more than one core
    let e = est(&[], &s);
    let c = SizeCtx {
        heavy: false,
        mem: Range {
            min: 512,
            max: 2048,
        },
        ..ctx()
    };
    assert!(size(&e, &c, &s).unwrap().grant.cores > 1);

    // F5: the real unit peaks: the n biggest plus the base, × 1.2, fit 22528 MiB and n + 1 do not
    let cold_row = cold(300, 18_000, 12, &UNITS);
    let e = est(&[cold_row], &s);
    let c = SizeCtx {
        has_jobs: true,
        ..ctx()
    };
    let got = size(&e, &c, &s).unwrap();
    let fits = |n: usize| {
        let sum: u64 = UNITS.iter().take(n).map(|u| u.1).sum();
        ((256 + sum) as f64 * 1.2).ceil() as u64
    };
    assert!(fits(got.jobs as usize) <= 22_528, "{got:?}");
    assert!(fits(got.jobs as usize + 1) > 22_528, "{got:?}");
    assert_eq!(got.jobs, 6);
    assert!(matches!(got.why, SizeWhy::Need { .. }));
}

fn lj(id: &str, p: Priority, started: u64, reserve: u64, current: u64, long: bool) -> LadderJob {
    LadderJob {
        job: RunningJob {
            id: JobId(id.into()),
            priority: p,
            started,
            reserve_mib: reserve,
            current_mib: current,
            cores: 4,
            expected: Expected {
                minutes: 3.0,
                cpu: 1.0,
                mem_p95_mib: Some(reserve),
                io_p95_mbps: None,
            },
            restartable: true,
            evicted_once: false,
            long_build: long,
        },
        grew_mib: current / 2,
        evictions: 0,
        paused: false,
        user_paused: false,
    }
}

fn machine(avail: u64, now: u64) -> MachineState {
    MachineState {
        name: "m".into(),
        role: MachineRole::Dedicated,
        now,
        boot_id: "b".into(),
        mem_total_mib: 30_720,
        mem_available_mib: avail,
        psi: Psi::default(),
        disk_free_gb: 500,
        disk_total_gb: 1000,
        disk_unused_gib: 0,
        disk_health: Default::default(),
        on_ac: true,
        last_start: None,
        last_start_small: false,
        running: vec![],
        features: vec![],
        reachable: true,
        others: vec![],
        island: None,
    }
}

// ---- the estimate

#[test]
fn an_estimate_has_a_reason_when_it_is_not_known() {
    let s = SizingSettings::default();
    assert_eq!(
        est(&[], &s),
        Estimate::Unknown {
            why: UnknownWhy::NoRows
        }
    );
    let rows: Vec<HistRow> = (0..4).map(|i| warm(i, 300)).collect();
    assert!(matches!(
        est(&rows, &s),
        Estimate::Partial {
            why: PartialWhy::NoColdRow,
            warm_mib: 300
        }
    ));
}

#[test]
fn a_partial_cache_that_rebuilds_a_heavy_unit_counts_as_cold() {
    let s = SizingSettings::default();
    let heavy = cold(10, 17_000, 12, &UNITS);
    // a same-epoch run that measured `ratatoskr` at 90 % of its known peak is a cold run
    let mut partial = warm(20, 16_000);
    partial.sz.units = vec![("ratatoskr".into(), 4400)];
    let rows = [heavy, partial];
    assert_eq!(classify(&rows, &s), vec![Class::Cold, Class::Cold]);
    // a light unit does not
    let mut light = warm(30, 800);
    light.sz.units = vec![("stund".into(), 290)];
    let rows = [rows[0].clone(), light];
    assert_eq!(classify(&rows, &s)[1], Class::Warm);
}

#[test]
fn a_neighbour_bucket_and_another_machine_give_a_known_estimate() {
    let s = SizingSettings::default();
    let near = vec![(12u8, vec![cold(5, 9000, 4, &[])])];
    let e = of(
        &Rows {
            here: &[],
            neighbour: &near,
            elsewhere: &[],
        },
        &s,
    );
    assert!(matches!(
        e,
        Estimate::Known {
            source: forseti::estimate::Source::NeighbourKey(12),
            ..
        }
    ));
    let mut other = cold(5, 9000, 4, &[]);
    other.machine = "laptop".into();
    let e = of(
        &Rows {
            here: &[],
            neighbour: &[],
            elsewhere: &[other],
        },
        &s,
    );
    assert!(matches!(
        e,
        Estimate::Known {
            source: forseti::estimate::Source::OtherMachine(ref m),
            ..
        } if m == "laptop"
    ));
}

#[test]
fn the_command_key_writes_jobs_for_any_parallelism_flag() {
    use forseti::history::history_key;
    let key = |cmd: &[&str]| {
        let mut sp = forseti_spec();
        sp.command = cmd.iter().map(|c| c.to_string()).collect();
        history_key(&sp)
    };
    let a = key(&["cargo", "build", "-j", "6"]);
    assert_eq!(a, key(&["cargo", "build", "-j", "4"]));
    assert_eq!(a, key(&["cargo", "build", "-j8"]));
    assert_eq!(
        key(&["cargo", "build", "--build-jobs=4"]),
        key(&["cargo", "build", "--build-jobs", "9"])
    );
    assert_ne!(a, key(&["cargo", "test", "-j", "6"]));
}

fn forseti_spec() -> forseti::JobSpec {
    use std::path::PathBuf;
    forseti::JobSpec {
        os: Default::default(),
        name: "j".into(),
        kind: forseti::Kind::Build,
        weight: forseti::Weight::Heavy,
        suite: None,
        tree: PathBuf::from("/src/project"),
        cwd: PathBuf::from("."),
        command: vec![],
        select: None,
        needs: vec![],
        inputs_extra: vec![],
        inputs_outside: vec![],
        features: vec![],
        cores: Range { min: 1, max: 4 },
        mem_mib: Range {
            min: 1024,
            max: 4096,
        },
        disk_gib: 1,
        timeout_s: 1200,
        restartable: true,
        writes_tree: false,
        priority: None,
        for_user: None,
        gate: None,
        expect: forseti::Expect::default(),
        outputs: vec![],
        state: vec![],
        on: None,
        lane: forseti::Lane::Work,
        fresh: false,
        stop_on_red: false,
        project: "alpha".into(),
        role: Default::default(),
        trust: forseti::JobTrust::Private,
        keys: vec![],
        local_only: false,
        writes: vec![],
        derived: Default::default(),
        artifacts: Default::default(),
    }
}

// ---- the prediction and the warm mode

fn predicted(at: u64, peak: u64, reserve: u64, figure: u64, censored: bool) -> HistRow {
    let mut r = warm(at, peak);
    r.sz.predicted = Some(Predicted::Warm);
    r.sz.warm_figure_mib = figure;
    r.sz.censored_mem = censored;
    r.grant.reserve_mib = reserve;
    r
}

#[test]
fn a_key_earns_the_warm_figure_after_five_hits_and_loses_it_at_the_first_miss() {
    let s = SizingSettings::default();
    let mut rows: Vec<HistRow> = (0..4)
        .map(|i| predicted(i, 300, 2000, 400, false))
        .collect();
    assert_eq!(mode(&rows, &s), WarmMode::Cold { hits: 4, needed: 5 });
    rows.push(predicted(4, 300, 2000, 400, false));
    assert_eq!(mode(&rows, &s), WarmMode::Warm);
    rows.push(predicted(5, 900, 400, 400, false));
    assert!(
        matches!(mode(&rows, &s), WarmMode::Cold { hits: 0, .. }),
        "a peak above the figure is a miss"
    );
    for i in 6..11 {
        rows.push(predicted(i, 300, 2000, 400, false));
    }
    assert_eq!(
        mode(&rows, &s),
        WarmMode::Warm,
        "five new hits earn it back"
    );
    rows.push(predicted(11, 400, 400, 400, true));
    assert!(
        matches!(mode(&rows, &s), WarmMode::Cold { .. }),
        "a censored row is a miss"
    );
}

#[test]
fn a_run_is_predicted_warm_only_at_the_same_epoch_with_no_heavy_unit_to_rebuild() {
    let s = SizingSettings::default();
    let mut rows = vec![cold(10, 17_000, 12, &UNITS)];
    rows.extend((0..3).map(|i| warm(20 + i, 300)));
    let e = est(&rows, &s);
    let none: &[String] = &[];
    let heavy = vec!["ratatoskr".to_string()];
    let light = vec!["stund".to_string()];
    assert_eq!(predict(&e, Reuse::SameEpoch, Some(none)), Predicted::Warm);
    assert_eq!(predict(&e, Reuse::SameEpoch, Some(&light)), Predicted::Warm);
    assert_eq!(predict(&e, Reuse::SameEpoch, Some(&heavy)), Predicted::Cold);
    assert_eq!(predict(&e, Reuse::OtherEpoch, Some(none)), Predicted::Cold);
    assert_eq!(predict(&e, Reuse::None, Some(none)), Predicted::Cold);
    assert_eq!(
        predict(&e, Reuse::SameEpoch, None),
        Predicted::Cold,
        "an unknown context is cold"
    );
}

#[test]
fn a_key_in_warm_mode_reserves_the_warm_figure_and_caps_at_the_need() {
    let s = SizingSettings::default();
    let mut rows = vec![cold(10, 17_000, 0, &[])];
    rows.extend((0..5).map(|i| warm(20 + i, 300)));
    let e = est(&rows, &s);
    let mut c = ctx();
    c.predicted = Predicted::Warm;
    c.mode = WarmMode::Warm;
    let g = size(&e, &c, &s).unwrap();
    assert_eq!(g.grant.reserve_mib, 330, "warm p95 300 × 1.1");
    assert!(
        g.grant.mem_cap_mib >= 17_000,
        "the cap follows the cold envelope: {g:?}"
    );
    c.mode = WarmMode::Cold { hits: 2, needed: 5 };
    let g = size(&e, &c, &s).unwrap();
    assert!(
        g.grant.reserve_mib >= 17_000,
        "not earned: reserves the need"
    );
    let typical = SizingSettings {
        warm_reserve: WarmReserve::Typical,
        ..s.clone()
    };
    let g = size(&e, &c, &typical).unwrap();
    assert_eq!(g.grant.reserve_mib, 330);
    let cold_only = SizingSettings {
        warm_reserve: WarmReserve::Cold,
        ..s
    };
    c.mode = WarmMode::Warm;
    let g = size(&e, &c, &cold_only).unwrap();
    assert!(g.grant.reserve_mib >= 17_000);
}

// ---- the grant

#[test]
fn after_an_oom_at_n_jobs_the_next_grant_has_fewer() {
    let s = SizingSettings::default();
    let e = est(&[cold(10, 17_000, 8, &UNITS)], &s);
    let free = SizeCtx {
        has_jobs: true,
        ..ctx()
    };
    let before = size(&e, &free, &s).unwrap().jobs;
    assert!(before > 3, "without an oom the job runs {before} units");
    let c = SizeCtx {
        has_jobs: true,
        oom_jobs: Some(4),
        ..ctx()
    };
    assert!(size(&e, &c, &s).unwrap().jobs <= 3);
    let one = SizeCtx {
        oom_jobs: Some(1),
        ..c
    };
    assert_eq!(
        size(&e, &one, &s).unwrap().jobs,
        1,
        "after an oom at 1 it stays 1"
    );
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    /// Random histories and clock steps: the grant keeps its bounds, the envelope never falls on warm rows or time, a
    /// censored row raises the cap, and the prune never changes the cold window.
    #[test]
    fn estimates_and_grants_hold_for_random_histories(
        ops in prop::collection::vec((0u8..6, 100u64..30_000, 0u32..16, 1u64..(90 * DAY)), 1..40),
        mem_min in 512u64..4096,
        extra in 0u64..24_000,
    ) {
        let s = SizingSettings::default();
        let mem = Range { min: mem_min, max: mem_min + extra };
        let mut rows: Vec<HistRow> = vec![];
        let mut at = 1000u64;
        let mut last_envelope: Option<(u64, usize)> = None; // (envelope, cold rows seen)
        let mut cold_n = 0usize;
        let mut saw_cold = false;
        for (kind, peak, jobs, dt) in ops {
            at += dt;
            let r = match kind {
                0 | 1 => warm(at, peak % 1500 + 100),
                2 => cold(at, peak, jobs, &[("a", peak / 2), ("b", peak / 4)]),
                3 => oom(at, peak, jobs.max(1)),
                4 => { let mut r = cold(at, peak, jobs, &[]); r.disturbed = true; r }
                _ => predicted(at, peak % 1500 + 100, 2000, 400, peak % 7 == 0),
            };
            // a disturbed run that was not censored says nothing of memory (F2: it never moves the figure)
            let was_cold = classify(std::slice::from_ref(&r), &s)[0] == Class::Cold
                && !(r.disturbed && !r.sz.censored_mem);
            saw_cold |= was_cold;
            cold_n += usize::from(was_cold);
            rows.push(r);
            let e = est(&rows, &s);
            prop_assert_eq!(matches!(e, Estimate::Known { .. }), saw_cold, "a cold row makes a key known: {:?}", e);
            if let Estimate::Known { envelope_mib, cold: win, .. } = &e {
                prop_assert!(win.len() <= s.cold_runs);
                let top = win.iter().map(|c| c.sample_mib).max().unwrap_or(0);
                prop_assert_eq!(*envelope_mib, top);
                // the window drops a cold row only when more than `cold-runs` cold rows exist
                // (an `oom` row's guess goes at once when a clean cold run follows it: `a_clean_run_ends_an_oom_rows_guess`)
                if let Some((prev, _)) = last_envelope
                    && cold_n <= s.cold_runs
                    && !rows.iter().any(|r| r.sz.censored_mem)
                {
                    prop_assert!(*envelope_mib >= prev, "falls with only {cold_n} cold rows");
                }
                last_envelope = Some((*envelope_mib, cold_n));
            }
            for has_jobs in [false, true] {
                let c = SizeCtx { mem, has_jobs, heavy: false, ..ctx() };
                if let Ok(g) = size(&e, &c, &s) {
                    prop_assert!(g.jobs >= 1);
                    prop_assert!(g.grant.reserve_mib <= g.grant.mem_cap_mib);
                    prop_assert!(g.grant.mem_cap_mib >= mem.min && g.grant.mem_cap_mib <= mem.max,
                        "cap {} outside {:?}", g.grant.mem_cap_mib, mem);
                    prop_assert!(g.grant.cores >= 1);
                }
            }
        }
        // the prune keeps what the estimate reads: the same cold window and units
        let kept: Vec<bool> = keep(&rows, at + 90 * DAY, &s);
        prop_assert_eq!(kept.len(), rows.len());
        let kept_rows: Vec<HistRow> = rows.iter().zip(&kept).filter(|(_, k)| **k).map(|(r, _)| r.clone()).collect();
        match (est(&rows, &s), est(&kept_rows, &s)) {
            (Estimate::Known { cold: a, units: ua, envelope_mib: ea, .. },
             Estimate::Known { cold: b, units: ub, envelope_mib: eb, .. }) => {
                prop_assert_eq!(a, b);
                prop_assert_eq!(ua, ub);
                prop_assert_eq!(ea, eb);
            }
            // warm rows older than `keep-for` go: a key with no cold row may fall from partial to unknown, never a
            // known key to another state
            (a @ Estimate::Known { .. }, b) => prop_assert_eq!(std::mem::discriminant(&a), std::mem::discriminant(&b)),
            (_, Estimate::Known { .. }) => prop_assert!(false, "the prune made a key known"),
            _ => {}
        }
        prop_assert_eq!(mode(&rows, &s), mode(&kept_rows, &s), "a prune never changes the warm mode");
    }

    /// After a censored row of peak P at jobs m, every grant at jobs <= m has a cap of at least P × oom-bump, or the
    /// cap is the maximum.
    #[test]
    fn a_censored_row_raises_every_later_cap(peak in 1000u64..12_000, jobs in 1u32..8, warm_n in 0usize..30) {
        let s = SizingSettings::default();
        let mut rows: Vec<HistRow> = (0..warm_n as u64).map(|i| warm(100 + i, 200)).collect();
        rows.push(oom(500, peak, jobs));
        let e = est(&rows, &s);
        let mem = Range { min: 512, max: 40_000 };
        for has_jobs in [false, true] {
            let c = SizeCtx { mem, has_jobs, heavy: false, oom_jobs: Some(jobs), ..ctx() };
            let g = size(&e, &c, &s).unwrap();
            // a row at more jobs is no bound for fewer (the design's §5.3): the cap rises for every grant at jobs >= m
            if g.jobs >= jobs {
                let want = (peak as f64 * s.oom_bump) as u64;
                prop_assert!(g.grant.mem_cap_mib >= want.min(mem.max), "{} < {}", g.grant.mem_cap_mib, want);
            }
        }
    }

    /// Under `auto`, the warm figure is reserved only when the last `warm-hits` warm predictions are all hits.
    #[test]
    fn the_warm_mode_is_the_last_five_predictions(
        mut hits in prop::collection::vec(any::<bool>(), 0..24),
        earned in any::<bool>(),
    ) {
        let s = SizingSettings::default();
        if earned {
            hits.extend([true; 5]);
        }
        let rows: Vec<HistRow> = hits.iter().enumerate()
            .map(|(i, h)| if *h { predicted(i as u64, 300, 2000, 400, false) } else { predicted(i as u64, 900, 2000, 400, false) })
            .collect();
        let expect_warm = hits.len() >= s.warm_hits && hits[hits.len() - s.warm_hits..].iter().all(|h| *h);
        prop_assert_eq!(mode(&rows, &s) == WarmMode::Warm, expect_warm);
    }

    /// The ladder: the level state follows the level on the same tick; at most one step per settle window; PSI `some`
    /// alone never evicts; every victim frees a share of the deficit when such a job exists.
    #[test]
    fn the_ladder_acts_one_step_per_window(
        trace in prop::collection::vec((500u64..12_000, 0f64..60.0, 0f64..90.0, 1u64..6), 1..80),
        workstation in any::<bool>(),
    ) {
        let s = SizingSettings::default();
        let profile = if workstation { MachineRole::Shared } else { MachineRole::Dedicated };
        let lim = Limits::for_role(profile, 30_720, 24);
        let jobs = vec![
            lj("a", Priority::P4, 10, 1000, 6000, true),
            lj("b", Priority::P3, 20, 1000, 2000, false),
            lj("c", Priority::P5, 30, 500, 100, false),
        ];
        let mut state = Ladder::default();
        let mut now = 1000u64;
        let mut last_act: Option<u64> = None;
        for (avail, some, full, dt) in trace {
            now += dt;
            let mut m = machine(avail, now);
            m.role = profile;
            m.psi.mem_some10 = some;
            let sig = Signals {
                some: Psi3 { avg10: some, avg60: some / 2.0, avg300: some / 4.0 },
                full: Psi3 { avg10: full, avg60: full / 2.0, avg300: full / 4.0 },
                ..Default::default()
            };
            let (n, out) = step(&state, &LadderIn { m: &m, limits: &lim, s: &s, signals: sig, jobs: &jobs, now });
            state = n;
            let base = if profile == MachineRole::Shared {
                lim.reserve_user_mib + lim.floor_mib
            } else {
                lim.floor_mib
            };
            prop_assert_eq!(
                out.stop_admitting,
                out.level >= Level::Tight && avail < base + forseti::ladder::TIGHT_HEADROOM_MIB
            );
            prop_assert_eq!(out.shrink_pool, out.level >= Level::Pressure);
            if let Some((a, _)) = &out.act {
                if let Some(t) = last_act {
                    prop_assert!(now - t >= s.danger_settle_s.min(s.settle_s), "{} then {}", t, now);
                }
                last_act = Some(now);
                let _ = a;
            }
            let base = if workstation { lim.reserve_user_mib + lim.floor_mib } else { lim.floor_mib };
            if avail >= base + 2048 && full < 50.0 {
                prop_assert!(out.act.is_none(), "PSI some alone never evicts: {:?}", out);
            }
        }
    }

    /// The `oom` re-run: no two attempts have the same cap and jobs; each re-run has a larger cap, or the same cap
    /// and fewer jobs; the count never passes the mode's maximum; every job ends.
    #[test]
    fn oom_reruns_are_strictly_larger_and_end(
        mode_n in 0u8..3,
        max in 1u32..6,
        ceiling in 4000u64..30_000,
        start_cap in 500u64..4000,
        jobs0 in 1u32..12,
        wants in prop::collection::vec(0u64..40_000, 12),
    ) {
        let m = [RerunMode::Off, RerunMode::Once, RerunMode::Smart][mode_n as usize];
        let mut prior = vec![OomGrant { cap_mib: start_cap.min(ceiling), jobs: jobs0 }];
        let mut reruns = 0u32;
        let allowed = match m { RerunMode::Off => 0, RerunMode::Once => 1, RerunMode::Smart => max };
        for want in wants {
            match next(m, max, &prior, want, ceiling) {
                Rerun::Again { cap_mib, jobs } => {
                    reruns += 1;
                    prop_assert!(reruns <= allowed, "{} re-runs, allowed {}", reruns, allowed);
                    prop_assert!(cap_mib <= ceiling);
                    prop_assert!(jobs >= 1);
                    for p in &prior {
                        prop_assert!(cap_mib > p.cap_mib || (cap_mib == p.cap_mib && jobs < p.jobs),
                            "{:?} is not larger than {:?}", (cap_mib, jobs), p);
                    }
                    prior.push(OomGrant { cap_mib, jobs });
                }
                Rerun::End(OomEnd::OomRerunsUsed { attempts }) => {
                    prop_assert_eq!(attempts as usize, prior.len());
                    break;
                }
                Rerun::End(OomEnd::NeedsMoreThanTheMachine { ceiling_mib, jobs, .. }) => {
                    prop_assert_eq!(ceiling_mib, ceiling);
                    prop_assert_eq!(jobs, prior.last().unwrap().jobs);
                    break;
                }
            }
        }
        prop_assert!(reruns <= allowed);
    }

    /// A trigger set with an evicting trigger at `for = 0` falls back to the defaults with a notice; a signal never
    /// causes a level above its `up-to`.
    #[test]
    fn a_trigger_set_resolves_or_falls_back(
        up in prop::collection::vec(0u8..5, 5),
        fors in prop::collection::vec(0u64..30, 5),
    ) {
        let lv = |n: u8| match n { 0 => None, 1 => Some(Level::Tight), 2 => Some(Level::Pressure), _ => Some(Level::Danger) };
        let t = |i: usize| Trigger { bar: Bar::Builtin, window: Window::Avg10, for_s: fors[i], up_to: lv(up[i]), settle_s: None };
        let set = Triggers { mem_available: t(0), mem_fall: t(1), psi_full: t(2), psi_some: t(3), app_psi: t(4) };
        let bad = Signal::ALL.iter().any(|sg| { let tr = set.get(*sg); tr.up_to.is_some_and(|l| l >= Level::Pressure) && tr.for_s == 0 });
        let (got, notice) = set.resolve();
        if bad {
            prop_assert_eq!(&got, &Triggers::default());
            prop_assert!(notice.is_some());
        } else {
            prop_assert_eq!(&got, &set);
            prop_assert!(notice.is_none());
        }
        // PSI some with any up-to never causes a higher level
        let lim = Limits::for_role(MachineRole::Dedicated, 30_720, 24);
        let s = SizingSettings { triggers: got.clone(), ..Default::default() };
        let m = machine(20_000, 5000);
        let sig = Signals { some: Psi3 { avg10: 80.0, avg60: 80.0, avg300: 80.0 }, ..Default::default() };
        let mut mm = m.clone();
        mm.psi.mem_some10 = 80.0;
        let jobs = vec![lj("a", Priority::P4, 10, 1000, 6000, true)];
        let mut state = Ladder::default();
        for t in 0..20u64 {
            mm.now = 5000 + t;
            let (n, out) = step(&state, &LadderIn { m: &mm, limits: &lim, s: &s, signals: sig, jobs: &jobs, now: 5000 + t });
            state = n;
            match got.psi_some.up_to {
                Some(cap) if out.cause == Some(Signal::PsiSome) => prop_assert!(out.level <= cap),
                None => prop_assert!(out.cause != Some(Signal::PsiSome)),
                Some(_) => {}
            }
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(128))]

    /// [P] (proof ipf13: free for jobs fell to -5551 MiB) The grant at a start is the one bound on the budget: whatever the
    /// history, the maximum and the budget (negative too), a job that is granted reserves no more than the budget has, so
    /// the budget after the start is never below zero. A job that is refused says the budget it saw.
    #[test]
    fn a_start_never_takes_the_budget_below_zero(
        ops in prop::collection::vec((0u8..6, 100u64..30_000, 0u32..16, 1u64..(90 * DAY)), 0..12),
        mem_min in 256u64..4096,
        extra in 0u64..24_000,
        budget in -8000i64..40_000,
        heavy in any::<bool>(),
        has_jobs in any::<bool>(),
        probes_running in 0u32..3,
    ) {
        let s = SizingSettings::default();
        let mut rows: Vec<HistRow> = vec![];
        let mut at = 1000u64;
        for (kind, peak, jobs, dt) in ops {
            at += dt;
            rows.push(match kind {
                0 | 1 => warm(at, peak % 1500 + 100),
                2 => cold(at, peak, jobs, &[("a", peak / 2), ("b", peak / 4)]),
                3 => oom(at, peak, jobs.max(1)),
                4 => { let mut r = cold(at, peak, jobs, &[]); r.disturbed = true; r }
                _ => predicted(at, peak % 1500 + 100, 2000, 400, peak % 7 == 0),
            });
        }
        let e = est(&rows, &s);
        let c = SizeCtx {
            mem: Range { min: mem_min, max: mem_min + extra },
            heavy,
            has_jobs,
            budget_mem_mib: budget,
            probes_running,
            ..ctx()
        };
        match size(&e, &c, &s) {
            Ok(g) => prop_assert!(
                g.grant.reserve_mib as i64 <= budget,
                "reserves {} MiB of a budget of {budget}: {:?}", g.grant.reserve_mib, g
            ),
            Err(WaitReason::NoRoom { free_mib, .. }) => prop_assert_eq!(free_mib, budget),
            Err(_) => {}
        }
    }
}
