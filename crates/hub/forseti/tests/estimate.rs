//! test-pattern: pure (D). The one estimate of a key per run mode (allocator design 5.2): memory p95 of the need peak,
//! wall p50 and p95, CPU per wall second, the older-basis bound and the protected rule.

use forseti::estimate::{KeyEstimate, RunMode, ShedHistory, WINDOW, of};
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
        warm,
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
    of(rows, mode, &ShedHistory::default(), 2)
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
    assert_eq!(WINDOW, 20);
    let mut rows = vec![mem(0, 9000, false)];
    rows.extend((1..=20).map(|i| mem(i, 100, false)));
    assert_eq!(est(&rows, RunMode::Cold).mem_p95_mib, Some(100));
    assert_eq!(est(&[], RunMode::Cold).mem_p95_mib, None);
}

/// [D] pure: a censored row (a real OOM) is a lower bound of the p95.
#[test]
fn a_censored_row_is_a_lower_bound() {
    let mut rows: Vec<HistRow> = (0..5).map(|i| mem(i, 1000, false)).collect();
    let mut oom = mem(5, 1500, false);
    oom.verdict = Verdict::Oom;
    oom.sz.censored_mem = true;
    rows.push(oom);
    assert_eq!(est(&rows, RunMode::Cold).mem_p95_mib, Some(1500));
}

/// [D] pure (the desktop, 2026-12-21: a build key's cold mode had two clean rows and one `Shed` row of 15 hours before,
/// censored at 14832 MiB, while 26 passes had run since): a censored row binds a mode's estimate only while it is among
/// the newest `WINDOW` rows of the key over all modes. A mode with few rows of its own does not carry a stale bound.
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

/// [D] pure: a cold run with no cold rows is one and a half times the largest warm row.
#[test]
fn a_cold_run_with_no_cold_rows_is_one_and_a_half_times_the_max() {
    let rows: Vec<HistRow> = [200, 400, 300]
        .iter()
        .enumerate()
        .map(|(i, p)| mem(i as u64, *p, true))
        .collect();
    assert_eq!(est(&rows, RunMode::Cold).mem_p95_mib, Some(600));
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

/// [D] pure: a job shed `evict-max` times is protected, and its figure is at least its need at the last shed.
#[test]
fn a_job_shed_evict_max_times_is_protected() {
    let rows: Vec<HistRow> = (0..5).map(|i| mem(i, 3000, false)).collect();
    let shed = ShedHistory {
        sheds: 2,
        last_need_mib: Some(5000),
    };
    let e = of(&rows, RunMode::Cold, &shed, 2);
    assert!(e.protected);
    assert_eq!(e.mem_p95_mib, Some(5000));
    let once = ShedHistory {
        sheds: 1,
        last_need_mib: Some(5000),
    };
    let e = of(&rows, RunMode::Cold, &once, 2);
    assert!(!e.protected);
    assert_eq!(e.mem_p95_mib, Some(3000));
}
