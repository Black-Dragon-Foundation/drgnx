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

/// [D] (the held-inputs findings, P3, 2026-12-20: an unpack was sized as a probe on every run) A warm start of a job that
/// borrows no output folder reused nothing: its row is cold (`Reuse::None`), so one run makes its key known. A job with
/// a kept output folder keeps `SameEpoch`; one whose folder is scratch reuses nothing either.
#[test]
fn a_warm_start_with_no_output_folder_leaves_a_cold_row() {
    use forseti::history::Reuse;
    let row = |outputs: bool, mode: forseti::OutputsMode| {
        let mut spec = blank_spec("x");
        if outputs {
            spec.derived.outputs = vec![forseti::OutputDecl {
                name: "target".into(),
                path: "target".into(),
                point: forseti::Point::Env("OUT_DIR".into()),
                mtime: true,
                reuse: forseti::Reuse::Always,
                trim: forseti::TrimDecl::default(),
            }];
        }
        spec.derived.outputs_mode = mode;
        let result = json!({
            "verdict": "Pass", "wall_s": 12.0, "cpu_s": 3.0, "mem_peak_mib": 144, "in_place": true,
            "grant": {"cores": 4, "mem_cap_mib": 4167, "reserve_mib": 1000},
        });
        super::super::hist_row(&spec, "m", &result, 1000)
            .expect("a pass leaves a row")
            .sz
            .reuse
    };
    use forseti::OutputsMode::{Keep, Scratch};
    assert_eq!(row(false, Keep), Reuse::None, "nothing to warm");
    assert_eq!(row(true, Keep), Reuse::SameEpoch, "a kept folder");
    assert_eq!(row(true, Scratch), Reuse::None, "a scratch folder");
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
