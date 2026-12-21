//! test-pattern: property (P) and pure (D) over the sizing core: random run histories and `oom` re-runs; every time is
//! a number the test gives, nothing sleeps.

use forseti::estimate::{
    Class, Estimate, PartialWhy, Rows, UnknownWhy, classify, keep, window_of as of,
};
use forseti::history::{HistRow, Predicted, Reuse, RowSizing};
use forseti::rerun::{OomEnd, OomGrant, Rerun, next};
use forseti::sizing::{RerunMode, SizingSettings};
use forseti::warm::{WarmMode, mode, predict};
use forseti::{Grant, Range, Verdict};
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

/// [D] (allocator design 5.7) The 9 dead `jobs.sizing` keys that the old grant still read are gone from the settings: no
/// code can read them, and the figures that stay are fixed in their one owner.
#[test]
fn the_sizing_settings_have_no_dead_fields() {
    let v = serde_json::to_value(SizingSettings::default()).unwrap();
    let dead = [
        "cap_margin",
        "reserve_margin",
        "warm_reserve",
        "hold_margin",
        "hold_floor_mib",
        "probe_start_mib",
        "unit_mib",
        "light_cap_mib",
        "oom_bump",
    ];
    let left: Vec<&str> = dead.into_iter().filter(|k| v.get(k).is_some()).collect();
    assert!(left.is_empty(), "still in the settings: {left:?}");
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

/// [D] An `oom` row's `peak × OOM_BUMP` is a guess at a lower bound: a clean cold run after it ends the guess, so the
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

/// [D] (B11 finding, 2026-12-20) A censored run stopped early, so its unit peaks are no known peaks: a unit that only a
/// censored row measured is no heavy unit, and a warm row that measures it stays warm. The class of a row does not
/// change when the prune drops the censored row.
#[test]
fn a_censored_rows_units_are_no_known_heavy_units() {
    let s = SizingSettings::default();
    let clean = cold(10, 9000, 12, &[("ratatoskr", 4000)]);
    let mut censored = oom(20, 12_000, 12);
    censored.sz.units = vec![("hrafn".into(), 5000)];
    let mut partial = warm(30, 6000);
    partial.sz.units = vec![("hrafn".into(), 4500)];
    let with = [clean.clone(), censored, partial.clone()];
    assert_eq!(
        classify(&with, &s),
        vec![Class::Cold, Class::Cold, Class::Warm]
    );
    let pruned = [clean, partial];
    assert_eq!(classify(&pruned, &s)[1], classify(&with, &s)[2]);
}

/// [D] (B11 finding, 2026-12-20) The estimate names its heavy units by the same rule as the classes: a unit that only a
/// censored cold row measured is not one of them.
#[test]
fn the_estimates_heavy_units_leave_a_censored_rows_units_out() {
    let s = SizingSettings::default();
    let clean = cold(10, 9000, 12, &[("ratatoskr", 4000)]);
    let mut censored = oom(20, 12_000, 12);
    censored.sz.units = vec![("hrafn".into(), 5000)];
    match est(&[clean, censored], &s) {
        Estimate::Known { heavy, .. } => assert_eq!(heavy, vec!["ratatoskr".to_string()]),
        other => panic!("{other:?}"),
    }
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

/// [D] (the c42 desktop, 2026-12-21: every build ran at one core) a job's grant and its `{jobs}` are its whole core
/// range, learned parallelism or not: the CPU is shared by `cpu.weight` and the jobserver tokens (design 5.3.4), and a
/// `par_peak` learned under a cap must never keep the next run at that cap.
#[test]
fn a_grant_takes_the_whole_core_range() {
    let mut spec = forseti_spec();
    spec.command = vec!["cargo".into(), "build".into(), "-j{jobs}".into()];
    let (grant, jobs) = forseti::grant::grant_for(&spec, 2048, 4096, 24);
    assert_eq!((grant.cores, jobs), (4, 4));
}

/// [D] (M4 and L7 of the 2026-12-21 audit) a stage with no `cores` (the range up to 1024) gets the machine's cores as its
/// grant and its `{jobs}`, never 1024 processes.
#[test]
fn a_grant_never_passes_the_machines_cores() {
    let mut spec = forseti_spec();
    spec.command = vec!["cargo".into(), "build".into(), "-j{jobs}".into()];
    spec.cores = forseti::Range { min: 1, max: 1024 };
    let (grant, jobs) = forseti::grant::grant_for(&spec, 2048, 4096, 24);
    assert_eq!((grant.cores, jobs), (24, 24));
}

/// [D] (the c42 desktop, 2026-12-21) a pass whose parallelism reached its grant's cores was bound by the cap: it gives no
/// `par_peak`, so a key learned under the one-core cap falls back to the whole core range until an uncapped pass exists.
#[test]
fn a_pass_bound_by_its_cores_gives_no_par_peak() {
    use forseti::estimate::{RunMode, ShedHistory};
    let capped = |at: u64| {
        let mut r = warm(at, 1000);
        r.grant.cores = 1;
        r.cpu_s = r.wall_s;
        r
    };
    let rows = vec![capped(1), capped(2)];
    let est = forseti::estimate::of(&rows, RunMode::Warm, &ShedHistory::default(), 0);
    assert_eq!(est.par_peak, None, "only capped passes");
    // an uncapped pass (cpu 3000 s over 600 s on 24 cores: 5) is the key's figure
    let mut rows = rows;
    rows.push(warm(3, 1000));
    let est = forseti::estimate::of(&rows, RunMode::Warm, &ShedHistory::default(), 0);
    assert_eq!(est.par_peak, Some(5));
}

/// [D] (H4 of the 2026-12-21 utilization audit) a pass that ran as many compilers as its pool held tokens was bound by
/// the tokens: it gives no `par_peak`; a pass with tokens to spare gives its compilers.
#[test]
fn a_pass_bound_by_its_tokens_gives_no_par_peak() {
    use forseti::estimate::{RunMode, ShedHistory};
    let ran = |at: u64, tokens: u32| {
        let mut r = warm(at, 1000);
        r.sz.peak_par = 8;
        r.sz.tokens = tokens;
        r
    };
    let est = |rows: &[HistRow]| {
        forseti::estimate::of(rows, RunMode::Warm, &ShedHistory::default(), 0).par_peak
    };
    assert_eq!(est(&[ran(1, 8), ran(2, 6)]), None, "bound by the tokens");
    assert_eq!(est(&[ran(1, 8), ran(2, 16)]), Some(8));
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

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    /// Random histories and clock steps: the envelope never falls on warm rows or time, and the prune never changes the
    /// cold window.
    #[test]
    fn estimates_hold_for_random_histories(
        ops in prop::collection::vec((0u8..6, 100u64..30_000, 0u32..16, 1u64..(90 * DAY)), 1..40),
    ) {
        let s = SizingSettings::default();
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

    /// After a censored row of peak P at jobs m, the need at jobs >= m is at least P × `OOM_BUMP` (a row at more jobs is
    /// no bound for fewer, the design's §5.3).
    #[test]
    fn a_censored_row_raises_every_later_need(peak in 1000u64..12_000, jobs in 1u32..8, warm_n in 0usize..30) {
        let s = SizingSettings::default();
        let mut rows: Vec<HistRow> = (0..warm_n as u64).map(|i| warm(100 + i, 200)).collect();
        rows.push(oom(500, peak, jobs));
        let e = est(&rows, &s);
        let want = (peak as f64 * forseti::estimate::OOM_BUMP) as u64;
        let need = forseti::grant::need(&e, jobs, forseti::grant::UNIT_MIB);
        prop_assert!(need >= want, "{} < {}", need, want);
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

    /// The `oom` re-run (5.3.7, a count only): the count never passes the mode's maximum; every job ends.
    #[test]
    fn oom_reruns_are_counted_and_end(
        mode_n in 0u8..3,
        max in 1u32..6,
        ceiling in 4000u64..30_000,
        cap in 500u64..4000,
        jobs0 in 1u32..12,
    ) {
        let m = [RerunMode::Off, RerunMode::Once, RerunMode::Smart][mode_n as usize];
        let g = OomGrant { cap_mib: cap.min(ceiling), jobs: jobs0 };
        let mut prior = vec![g];
        let mut reruns = 0u32;
        let allowed = match m { RerunMode::Off => 0, RerunMode::Once => 1, RerunMode::Smart => max };
        for _ in 0..12 {
            match next(m, max, &prior, ceiling) {
                Rerun::Again => {
                    reruns += 1;
                    prop_assert!(reruns <= allowed, "{} re-runs, allowed {}", reruns, allowed);
                    prior.push(g);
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
}
