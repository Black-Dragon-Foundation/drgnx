//! test-pattern: pure (D). The one estimate of a key per run mode (allocator design 5.2): memory p95 of the need peak,
//! wall p50 and p95, CPU per wall second, the older-basis bound and the protected rule.

use forseti::estimate::{KeyEstimate, RunMode, ShedHistory, UsualFrom, of};
use forseti::history::{HistRow, MEM_BASIS, Reuse, RowSizing};
use forseti::{Grant, Verdict};

/// A pass at AT with PEAK MiB, WALL seconds and CPU seconds; warm (same epoch) or cold.
fn row(at: u64, peak: u64, wall_s: f64, cpu_s: f64, warm: bool) -> HistRow {
    HistRow {
        key: "k".into(),
        machine: "m".into(),
        grant: Grant {
            cores: 8,
            mem_cap_mib: 8192,
            reserve_mib: 8192,
        },
        wall_s,
        cpu_s,
        mem_peak_mib: peak,
        verdict: Verdict::Pass,
        disturbed: false,
        at,
        in_place: warm,
        disk_gib: None,
        io_mib: 0,
        sz: RowSizing {
            mem_basis: MEM_BASIS,
            reuse: if warm { Reuse::SameEpoch } else { Reuse::None },
            ..Default::default()
        },
    }
}

fn mem(at: u64, peak: u64, warm: bool) -> HistRow {
    row(at, peak, 10.0, 10.0, warm)
}

fn est(rows: &[HistRow], mode: RunMode) -> KeyEstimate {
    of(rows, mode, &ShedHistory::default(), 2, &Default::default())
}

/// [D] pure (F7, the estimate half): a warm run reads the warm rows; a cold row of 7 GiB does not size it.
#[test]
fn a_warm_run_reads_warm_rows() {
    let mut rows: Vec<HistRow> = (0..9).map(|i| mem(i, 300, true)).collect();
    rows.push(mem(9, 7168, false));
    assert_eq!(est(&rows, RunMode::Warm).mem_p95_mib, Some(300));
    assert_eq!(est(&rows, RunMode::Cold).mem_p95_mib, Some(7168));
}

/// [D] pure: with fewer than 20 rows the nearest-rank p95 is the maximum.
#[test]
fn fewer_than_20_rows_give_the_maximum() {
    let rows: Vec<HistRow> = (1..=5).map(|i| mem(i, i * 100, false)).collect();
    assert_eq!(est(&rows, RunMode::Cold).mem_p95_mib, Some(500));
}

/// [D] pure: only the last 20 rows of the mode count, and a key with no rows has no figure.
#[test]
fn only_the_last_20_rows_count_and_no_rows_is_none() {
    assert_eq!(forseti::history::Counts::default().window, 20);
    let mut rows = vec![mem(0, 9000, false)];
    rows.extend((1..=20).map(|i| mem(i, 100, false)));
    assert_eq!(est(&rows, RunMode::Cold).mem_p95_mib, Some(100));
    assert_eq!(est(&[], RunMode::Cold).mem_p95_mib, None);
}

/// [D] pure (the one estimator, the manager's call 2026-12-21): a censored row is a lower bound of the p95. A run that
/// died of memory (`oom`, `contention-oom`) needed more than its peak, so it counts at `peak × OOM_BUMP`; a run the
/// runner shed stopped at a peak it did reach, so it counts at that peak.
#[test]
fn a_censored_oom_row_counts_at_one_and_a_half_its_peak_and_a_shed_row_at_its_peak() {
    let censored = |verdict: Verdict| {
        let mut rows: Vec<HistRow> = (0..5).map(|i| mem(i, 1000, false)).collect();
        let mut r = mem(5, 1500, false);
        r.verdict = verdict;
        r.sz.censored_mem = true;
        rows.push(r);
        est(&rows, RunMode::Cold).mem_p95_mib
    };
    assert_eq!(censored(Verdict::Oom), Some(2250));
    assert_eq!(censored(Verdict::ContentionOom), Some(2250));
    assert_eq!(censored(Verdict::Shed), Some(1500));
}

/// [D] pure (the desktop, 2026-12-21: a build key's cold mode had two clean rows and one `Shed` row of 15 hours before,
/// censored at 14832 MiB, while 26 passes had run since): a censored row binds a mode's estimate only while it is among
/// the newest `window` rows of the key over all modes. A mode with few rows of its own does not carry a stale bound.
#[test]
fn a_stale_censored_row_does_not_bind_a_sparse_mode() {
    let mut oom = mem(0, 14832, false);
    oom.verdict = Verdict::Shed;
    oom.sz.censored_mem = true;
    let mut rows = vec![oom];
    // twenty-two warm passes since, then two clean cold ones
    rows.extend((1..=22).map(|i| mem(i, 10_000 + i, true)));
    rows.push(mem(23, 11_239, false));
    rows.push(mem(24, 10_381, false));
    assert_eq!(est(&rows, RunMode::Cold).mem_p95_mib, Some(11_239));
    // the same row, with fewer than a window of rows after it, still binds
    let mut few = vec![rows[0].clone()];
    few.push(mem(23, 11_239, false));
    few.push(mem(24, 10_381, false));
    assert_eq!(est(&few, RunMode::Cold).mem_p95_mib, Some(14_832));
}

/// [D] pure: a warm run with no warm rows uses the cold rows.
#[test]
fn a_warm_run_with_no_warm_rows_uses_cold_rows() {
    let rows: Vec<HistRow> = (1..=3).map(|i| mem(i, 400 + i, false)).collect();
    assert_eq!(est(&rows, RunMode::Warm).mem_p95_mib, Some(403));
}

/// [D] pure (manager's call, 2026-12-21): a cold run with no cold rows reads the other rows by the same rule: the p95
/// of the fresh rows; one and a half times the largest only for rows of an older basis.
#[test]
fn a_cold_run_with_no_cold_rows_reads_the_p95_of_the_other_rows() {
    let rows: Vec<HistRow> = [200, 400, 300]
        .iter()
        .enumerate()
        .map(|(i, p)| mem(i as u64, *p, true))
        .collect();
    assert_eq!(est(&rows, RunMode::Cold).mem_p95_mib, Some(400));
    let older: Vec<HistRow> = rows
        .iter()
        .cloned()
        .map(|mut r| {
            r.sz.mem_basis = MEM_BASIS - 1;
            r
        })
        .collect();
    assert_eq!(est(&older, RunMode::Cold).mem_p95_mib, Some(600));
}

/// [D] pure (the desktop, 2026-12-21: the nextest key's 20 runs since 04:10 were all warm and peaked at 11003 MiB at
/// most, while two older `Shed` rows were censored at 14628 and 12444; the cold mode read `1.5 x` the censored 14628 and
/// every nextest reserved 21942 MiB of the 31 GiB desktop). A censored row out of the window bounds nothing, in the
/// cold mode's fallback too: the need stays under 13 GB.
#[test]
fn a_stale_censored_row_does_not_size_a_cold_run_with_only_warm_rows() {
    let shed = |at: u64, peak: u64| {
        let mut r = mem(at, peak, true);
        r.verdict = Verdict::Shed;
        r.sz.censored_mem = true;
        r
    };
    let mut rows = vec![shed(0, 12_444), shed(1, 14_628)];
    let peaks = [
        8_753, 1_377, 126, 9_027, 9_044, 150, 10_218, 126, 127, 145, 127, 130, 9_794, 11_003, 126,
        152, 130, 1_145, 137, 9_832,
    ];
    rows.extend(
        peaks
            .iter()
            .enumerate()
            .map(|(i, p)| mem(2 + i as u64, *p, true)),
    );
    let need = est(&rows, RunMode::Cold).mem_p95_mib.unwrap_or(0);
    assert!(need < 13_000, "the cold need is {need} MiB");
    assert!(
        need >= 9_832,
        "it still covers the measured peaks: {need} MiB"
    );
}

/// [D] pure (F11): the CPU per wall second is read per mode.
#[test]
fn cpu_estimates_are_per_mode() {
    let mut rows: Vec<HistRow> = (0..5).map(|i| row(i, 100, 10.0, 20.0, true)).collect();
    rows.extend((5..10).map(|i| row(i, 100, 10.0, 80.0, false)));
    assert_eq!(est(&rows, RunMode::Warm).cpu_p50, Some(2.0));
    assert_eq!(est(&rows, RunMode::Cold).cpu_p50, Some(8.0));
}

/// [D] pure: the wall p95 and p50 are nearest-rank values of the mode's last 20 passes.
#[test]
fn wall_p95_is_per_mode() {
    let mut rows: Vec<HistRow> = (1..=20).map(|i| row(i, 100, i as f64, 1.0, true)).collect();
    rows.extend((21..=24).map(|i| row(i, 100, 500.0, 1.0, false)));
    let e = est(&rows, RunMode::Warm);
    assert_eq!(e.wall_p95_s, Some(19.0));
    assert_eq!(e.wall_p50_s, Some(10.0));
    assert_eq!(est(&rows, RunMode::Cold).wall_p95_s, Some(500.0));
}

/// [D] pure (the manager's call, 2026-12-21: offers always wrote `predicted = cold`, so a mode counted from predictions
/// stayed cold for every key): the warm mode comes from what the newest rows measured. The key is warm when its newest
/// `warm-hits` rows on the machine all borrowed a folder at the same epoch and are not censored.
#[test]
fn the_warm_mode_comes_from_the_rows_measured_runs() {
    use forseti::sizing::SizingSettings;
    use forseti::warm::{WarmMode, mode};
    let s = SizingSettings::default();
    let mut rows: Vec<HistRow> = (0..4).map(|i| mem(i, 300, true)).collect();
    assert_eq!(mode(&rows, &s), WarmMode::Cold { hits: 4, needed: 5 });
    rows.push(mem(4, 300, true));
    assert_eq!(mode(&rows, &s), WarmMode::Warm);
    rows.push(mem(5, 7000, false));
    assert_eq!(
        mode(&rows, &s),
        WarmMode::Cold { hits: 0, needed: 5 },
        "a cold run"
    );
    rows.extend((6..11).map(|i| mem(i, 300, true)));
    assert_eq!(mode(&rows, &s), WarmMode::Warm, "five warm runs again");
    let mut cut = mem(11, 300, true);
    cut.verdict = Verdict::Shed;
    cut.sz.censored_mem = true;
    rows.push(cut);
    assert_eq!(
        mode(&rows, &s),
        WarmMode::Cold { hits: 0, needed: 5 },
        "a censored run"
    );
}

/// [D] pure (the one estimator: the prune keeps what the estimate reads, by the same censored rule): a censored row stays
/// while it is among the newest `window` rows of the key over all modes, and goes after that; it is never kept as one
/// of the cold rows.
#[test]
fn the_prune_keeps_a_censored_row_only_inside_the_window() {
    use forseti::estimate::keep;
    use forseti::sizing::SizingSettings;
    let s = SizingSettings::default();
    let mut shed = mem(0, 14_628, false);
    shed.verdict = Verdict::Shed;
    shed.sz.censored_mem = true;
    let mut rows = vec![shed];
    rows.extend((1..=5).map(|i| mem(i, 9000, true)));
    assert!(keep(&rows, &s)[0], "inside the window it stays");
    rows.extend((6..=s.history.window as u64 + 1).map(|i| mem(i, 9000, true)));
    assert!(!keep(&rows, &s)[0], "past the window it goes");
}

/// [D] pure: a job shed `evict-max` times is protected, and its figure is at least its need at the last shed.
#[test]
fn a_job_shed_evict_max_times_is_protected() {
    let rows: Vec<HistRow> = (0..5).map(|i| mem(i, 3000, false)).collect();
    let shed = ShedHistory {
        sheds: 2,
        last_need_mib: Some(5000),
    };
    let e = of(&rows, RunMode::Cold, &shed, 2, &Default::default());
    assert!(e.protected);
    assert_eq!(e.mem_p95_mib, Some(5000));
    let once = ShedHistory {
        sheds: 1,
        last_need_mib: Some(5000),
    };
    let e = of(&rows, RunMode::Cold, &once, 2, &Default::default());
    assert!(!e.protected);
    assert_eq!(e.mem_p95_mib, Some(3000));
}

/// [D] pure (R8 and R9 of the control-loops inventory): the window is `jobs.sizing.history.window`: with a window of 2
/// the third newest row sizes nothing, and with every count at 1 the prune lets it go
#[test]
fn the_window_and_the_kept_rows_are_the_settings() {
    use forseti::estimate::keep;
    use forseti::sizing::SizingSettings;
    let mut s = SizingSettings::default();
    s.history.window = 2;
    s.history.expected_runs = 1;
    s.history.last_runs = 1;
    s.history.cpu_cold_kept = 1;
    s.warm_hits = 1;
    let rows = vec![mem(1, 9000, false), mem(2, 100, false), mem(3, 100, false)];
    let e = of(&rows, RunMode::Cold, &ShedHistory::default(), 2, &s.history);
    assert_eq!(e.mem_p95_mib, Some(100));
    assert!(!keep(&rows, &s)[0], "the oldest is outside every count");
}

/// A key's peaks on the desktop on 2026-12-24, in the order of their size; the last run was shed, so its peak is a lower
/// bound.
fn builds() -> Vec<HistRow> {
    let peaks = [
        10_533, 10_846, 12_251, 12_969, 13_210, 14_091, 14_985, 19_929, 20_056,
    ];
    let mut rows: Vec<HistRow> = (0..).zip(peaks).map(|(i, p)| mem(i, p, false)).collect();
    if let Some(last) = rows.last_mut() {
        last.verdict = Verdict::Shed;
        last.sz.censored_mem = true;
    }
    rows
}

/// [D] pure (the user, 2026-12-24: a start plans with the usual need): the usual need is the figure that three of four runs
/// stay under; the careful one stays the p95.
#[test]
fn the_usual_need_is_what_three_of_four_runs_stay_under() {
    let e = est(&builds(), RunMode::Cold);
    assert_eq!(e.mem_usual_mib, Some(14_985));
    assert_eq!(e.mem_p95_mib, Some(20_056));
}

/// [D] pure: a key with few measured runs, one whose rows are of an older basis and a protected job have no usual need.
#[test]
fn a_key_with_few_runs_keeps_the_careful_figure() {
    let rows = builds();
    let usual = |rows: &[HistRow]| est(rows, RunMode::Cold).mem_usual_mib;
    assert_eq!(usual(&rows[..7]), None, "seven runs");
    assert_eq!(usual(&rows[..8]), Some(14_091), "eight runs");
    let mut older = rows.clone();
    older
        .iter_mut()
        .for_each(|r| r.sz.mem_basis = MEM_BASIS - 1);
    assert_eq!(usual(&older), None, "an older basis");
    let shed = ShedHistory {
        sheds: 2,
        last_need_mib: None,
    };
    let e = of(&rows, RunMode::Cold, &shed, 2, &Default::default());
    assert_eq!((e.protected, e.mem_usual_mib), (true, None));
}

/// [D] pure (the manager, 2026-12-24: the start must learn from a pair that freezes each time): a run that was paused
/// counts with the peak it did reach, so a kind that is paused for its size gets a larger usual need; a paused run that
/// stayed small lowers nothing, and its time counts for nothing.
#[test]
fn a_paused_run_raises_the_usual_need_and_never_lowers_it() {
    let with = |peak: u64| {
        let mut rows: Vec<HistRow> = (0..8).map(|i| mem(i, 10_000, false)).collect();
        rows.extend((8..11).map(|i| {
            let mut r = row(i, peak, 5000.0, 10.0, false);
            r.disturbed = true;
            r
        }));
        est(&rows, RunMode::Cold)
    };
    let big = with(20_000);
    assert_eq!(big.mem_usual_mib, Some(20_000));
    assert_eq!(big.mem_p95_mib, Some(20_000));
    assert_eq!(big.wall_p95_s, Some(10.0));
    let small = with(100);
    assert_eq!(small.mem_usual_mib, Some(10_000));
    assert_eq!(small.mem_p95_mib, Some(10_000));
}

/// The peaks of a stage's cold runs on the desktop on 2026-12-28: on the tree's size of that day (the last one is the run
/// that made each next build ask for the whole machine), and on the size before it.
const FEW: [u64; 5] = [20_005, 13_870, 127, 12_478, 28_487];
const NEAR: [u64; 11] = [
    12_357, 15_867, 770, 9_307, 13_306, 16_637, 13_226, 12_841, 9_424, 7_071, 11_581,
];

fn cold(peaks: &[u64]) -> Vec<HistRow> {
    (0..).zip(peaks).map(|(i, p)| mem(i, *p, false)).collect()
}

fn beside(own: &[HistRow], near: &[&[HistRow]]) -> Option<u64> {
    beside_from(own, near).map(|(usual, _)| usual)
}

fn beside_from(own: &[HistRow], near: &[&[HistRow]]) -> Option<(u64, UsualFrom)> {
    forseti::estimate::usual_beside(own, near, RunMode::Cold, &Default::default())
}

/// [D] pure (the desktop, 2026-12-28): a key with few runs reads the runs on trees of a near size beside its own, so one
/// large run is not its usual need; the nearest size counts first, and a further one only when runs are still missing.
#[test]
fn a_key_with_few_runs_takes_its_usual_need_with_its_neighbours() {
    let (own, near) = (cold(&FEW), cold(&NEAR));
    assert_eq!(beside(&own, &[]), None, "five runs alone");
    let with = beside_from(&own, &[&near]);
    assert_eq!(with, Some((13_870, UsualFrom::Near)));
    assert_eq!(beside(&cold(&[28_487]), &[&near]), Some(13_306), "one run");
    let far = cold(&[30_000; 20]);
    assert_eq!(
        beside(&own, &[&near, &far]),
        Some(13_870),
        "enough are nearer"
    );
    assert_eq!(
        beside(&own, &[&near[..2], &far]),
        Some(30_000),
        "seven are not"
    );
    assert_eq!(
        beside_from(&cold(&[9_000; 8]), &[&far]),
        Some((9_000, UsualFrom::Own)),
        "its own only"
    );
}

/// [D] pure: a tree that truly needs more is not hidden by its smaller neighbours: half of its own runs stay under the
/// figure. Runs of the other mode and of an older basis say nothing.
#[test]
fn the_neighbours_do_not_hide_a_tree_that_needs_more() {
    let near = cold(&NEAR);
    let half = beside_from(&cold(&[28_000, 29_000]), &[&near]);
    assert_eq!(half, Some((28_000, UsualFrom::Half)));
    let mut stopped = cold(&[27_000, 28_000, 29_000]);
    stopped.iter_mut().for_each(|r| r.disturbed = true);
    assert_eq!(beside(&stopped, &[&near]), Some(28_000), "paused runs");
    let warm: Vec<HistRow> = (0..20).map(|i| mem(i, 9_000, true)).collect();
    let mut older = near.clone();
    older
        .iter_mut()
        .for_each(|r| r.sz.mem_basis = MEM_BASIS - 1);
    assert_eq!(beside(&cold(&FEW), &[&warm, &older]), None);
}

/// [D] pure: the usual need counts only where a freeze can push out what the run may need more than it: the free swap holds
/// the difference of the two figures.
#[test]
fn the_usual_need_counts_only_where_a_freeze_can_help() {
    let e = KeyEstimate {
        mem_p95_mib: Some(21_000),
        mem_usual_mib: Some(15_000),
        ..KeyEstimate::default()
    };
    assert_eq!(e.counted_mib(0), Some(21_000), "no freeze here");
    assert_eq!(e.counted_mib(5999), Some(21_000));
    assert_eq!(e.counted_mib(6000), Some(15_000));
    assert_eq!(KeyEstimate::default().counted_mib(6000), None);
}
