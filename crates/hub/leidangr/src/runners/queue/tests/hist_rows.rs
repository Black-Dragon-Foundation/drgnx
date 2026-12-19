//! The history row a runner's result leaves (the allocator design, 5.3.7): which verdicts censor a peak.
//!
//! test-pattern: pure (D): a result as JSON in, a row out.

use super::*;

/// The row `hist_row` makes of a result that ended VERDICT with PEAK MiB, under a grant of 4167 MiB.
fn row_of(verdict: &str, peak: u64) -> forseti::history::HistRow {
    let spec = blank_spec("x");
    let result = json!({
        "verdict": verdict, "wall_s": 12.0, "cpu_s": 3.0, "mem_peak_mib": peak,
        "grant": {"cores": 4, "mem_cap_mib": 4167, "reserve_mib": 1000},
    });
    super::super::hist_row(&spec, "m", &result, 1000).expect("the verdict leaves a row")
}

/// [D] (allocator, 5.3.7) An `oom` at the job's own limit is a lower bound of its need (a censored row); a `contention-oom`
/// says nothing of the job's size (no censored row); a `shed` under its reservation is none either.
#[test]
fn a_contention_oom_is_no_censored_row() {
    assert!(
        row_of("Oom", 6144).sz.censored_mem,
        "the live cap is a bound"
    );
    let row = row_of("ContentionOom", 900);
    assert!(!row.sz.censored_mem, "a crowd's stop is no bound");
    assert_eq!(row.mem_peak_mib, 900);
    assert!(
        !row_of("Shed", 500).sz.censored_mem,
        "under its reservation"
    );
}
