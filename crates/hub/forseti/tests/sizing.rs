//! test-pattern: property (P) and pure (D) over the sizing core: random run histories and `oom` re-runs; every time is
//! a number the test gives, nothing sleeps.

use forseti::estimate::{RunMode, ShedHistory, keep, of};
use forseti::history::{HistRow, Reuse, RowSizing};
use forseti::rerun::{OomEnd, OomGrant, Rerun, next};
use forseti::sizing::{RerunMode, SizingSettings};
use forseti::warm::mode;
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
        in_place: true,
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
/// code can read them, and the figures that stay are fixed in their one owner. The 4 keys of the second estimator's
/// prune (`cold-runs`, `heavy-units`, `keep-warm`, `keep-for`) went with it (the one estimator, 2026-12-21).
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
        "cold_runs",
        "heavy_units",
        "keep_warm",
        "keep_for_s",
    ];
    for key in ["cold-runs", "heavy-units", "keep-warm", "keep-for"] {
        assert!(!forseti::sizing::SIZING_KEYS.contains(&key), "{key}");
    }
    let left: Vec<&str> = dead.into_iter().filter(|k| v.get(k).is_some()).collect();
    assert!(left.is_empty(), "still in the settings: {left:?}");
}

/// [D] (the proof run ipf11: a jobserver job's `parallel` reached no history) The most compilers a cold run ran at once
/// are a floor of the key's useful parallelism: 8 compilers against 5 cores' worth of CPU time give 8.
#[test]
fn the_compilers_a_cold_run_ran_at_once_floor_the_keys_parallelism() {
    let parallel = |par: u32| {
        let r = row(
            DAY,
            1000,
            Verdict::Pass,
            RowSizing {
                reuse: Reuse::None,
                peak_par: par,
                ..Default::default()
            },
        );
        of(
            &[r],
            RunMode::Cold,
            &ShedHistory::default(),
            0,
            &Default::default(),
        )
        .par_peak
    };
    // 3000 s of CPU over 600 s of wall time is 5 cores' worth
    assert_eq!(parallel(0), Some(5));
    assert_eq!(parallel(8), Some(8));
    // fewer compilers than the CPU time says change nothing
    assert_eq!(parallel(3), Some(5));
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
    // the runs that do the same work: no other selection, and no tree over four times larger or smaller
    let mut sizes = all.to_vec();
    sizes.extend([13, 8, 7, 14].map(|b| k("nextest", "all", b, "p")));
    let near = forseti::near_size_keys(&own, sizes.iter());
    assert_eq!(near, vec![&sizes[2], &sizes[7], &sizes[1]]);
    let no_size = own.replace("\u{1f}10\u{1f}", "\u{1f}\u{1f}");
    assert!(forseti::near_size_keys(&no_size, sizes.iter()).is_empty());
    assert!(forseti::sibling_keys("build\u{1f}cmd\u{1f}x", all.iter()).is_empty());
}

#[test]
fn an_optimized_build_has_a_history_of_its_own() {
    use forseti::history::history_key;
    let mut spec = forseti_spec();
    spec.suite = Some("build".into());
    let normal = history_key(&spec);
    spec.derived.optimized = true;
    let optimized = history_key(&spec);
    assert_ne!(normal, optimized);
    // a stage's other keys are its past only while it has no run of its own, and never of the same work
    let all = [normal.clone(), optimized.clone()];
    assert!(forseti::near_size_keys(&normal, all.iter()).is_empty());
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

/// [D] a count that a job names in a variable (a preset's `jobs-env`) or in a step of a build is the grant's cores as it is
/// in the command: with 1 there, a `go build` of a 24-core grant ran at one core. A job that names no count keeps 1.
#[test]
fn a_count_outside_the_command_is_the_grants_cores() {
    let jobs = |spec: &forseti::JobSpec| forseti::grant::grant_for(spec, 2048, 4096, 24).1;
    let mut spec = forseti_spec();
    spec.command = vec!["go".into(), "build".into()];
    assert_eq!(jobs(&spec), 1);
    spec.derived.env = vec![("GOMAXPROCS".into(), "{jobs}".into())];
    assert_eq!(jobs(&spec), 4, "in a variable");
    spec.derived.env.clear();
    spec.derived.build = Some(forseti::ArtifactBuild {
        kind: "command".into(),
        key: forseti::ArtifactKey("0a1b".into()),
        name: "lib".into(),
        steps: vec![
            vec!["./configure".into()],
            vec!["make".into(), "-j{jobs}".into()],
        ],
        keep: None,
        image: None,
    });
    assert_eq!(jobs(&spec), 4, "in a later step");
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
    let est = forseti::estimate::of(
        &rows,
        RunMode::Warm,
        &ShedHistory::default(),
        0,
        &Default::default(),
    );
    assert_eq!(est.par_peak, None, "only capped passes");
    // an uncapped pass (cpu 3000 s over 600 s on 24 cores: 5) is the key's figure
    let mut rows = rows;
    rows.push(warm(3, 1000));
    let est = forseti::estimate::of(
        &rows,
        RunMode::Warm,
        &ShedHistory::default(),
        0,
        &Default::default(),
    );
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
        forseti::estimate::of(
            rows,
            RunMode::Warm,
            &ShedHistory::default(),
            0,
            &Default::default(),
        )
        .par_peak
    };
    assert_eq!(est(&[ran(1, 8), ran(2, 6)]), None, "bound by the tokens");
    assert_eq!(est(&[ran(1, 8), ran(2, 16)]), Some(8));
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    /// Random histories of every kind of row (warm, cold, `oom`, shed, disturbed, red, older basis), up to past two
    /// windows: the prune keeps exactly what the readers read, so the estimate of both modes, the warm mode, the CPU limit
    /// and the expected time are the same over the kept rows as over all of them (the one estimator, 2026-12-21).
    #[test]
    fn the_prune_never_changes_an_estimate_or_the_warm_mode(
        ops in prop::collection::vec((0u8..8, 100u64..30_000, 0u32..16, 0u64..(2 * DAY)), 1..60),
    ) {
        let s = SizingSettings::default();
        let mut rows: Vec<HistRow> = vec![];
        let mut at = 1000u64;
        for (kind, peak, jobs, dt) in ops {
            at += dt;
            rows.push(match kind {
                0 | 1 => warm(at, peak % 1500 + 100),
                2 => cold(at, peak, jobs, &[]),
                3 => oom(at, peak, jobs.max(1)),
                4 => { let mut r = cold(at, peak, jobs, &[]); r.disturbed = true; r }
                5 => {
                    let mut r = warm(at, peak);
                    r.verdict = Verdict::Shed;
                    r.sz.censored_mem = peak % 2 == 0;
                    r
                }
                6 => row(at, peak, Verdict::Red, RowSizing { reuse: Reuse::None, ..Default::default() }),
                _ => { let mut r = cold(at, peak, jobs, &[]); r.sz.mem_basis = 1; r }
            });
        }
        let kept: Vec<bool> = keep(&rows, &s);
        prop_assert_eq!(kept.len(), rows.len());
        let kept_rows: Vec<HistRow> =
            rows.iter().zip(&kept).filter(|(_, k)| **k).map(|(r, _)| r.clone()).collect();
        let shed = ShedHistory::default();
        for m in [RunMode::Warm, RunMode::Cold] {
            prop_assert_eq!(of(&rows, m, &shed, 2, &Default::default()), of(&kept_rows, m, &shed, 2, &Default::default()), "{:?}", m);
        }
        prop_assert_eq!(mode(&rows, &s), mode(&kept_rows, &s), "a prune never changes the warm mode");
        let any = |_: &HistRow| true;
        prop_assert_eq!(
            forseti::history::cpu_limit_s(&rows, &any, &Default::default()),
            forseti::history::cpu_limit_s(&kept_rows, &any, &Default::default())
        );
        prop_assert_eq!(
            forseti::history::expected(&rows, &[], 1.0, None, &Default::default()),
            forseti::history::expected(&kept_rows, &[], 1.0, None, &Default::default())
        );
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
            match next(m, max, &prior, ceiling, None) {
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
