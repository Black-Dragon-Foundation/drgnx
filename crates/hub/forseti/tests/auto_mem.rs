//! test-pattern: pure (D) and property (P): a job's memory ceiling is automatic. The spec's `mem_mib.max` is `AUTO`, the
//! only hard limit is the machine's room, and the key's own figure comes from its rows. `ipf11` (2026-12-16) is the replay:
//! a clippy stage with a grant of 4,198 MiB and a peak of 4,566 ended `oom` against a written ceiling of 5,120, and no
//! grow and no re-run could pass it.

use forseti::ceiling::{AUTO, hard};
use forseti::estimate::{Estimate, Rows, window_of as of};
use forseti::history::{HistRow, Reuse, RowSizing};
use forseti::rerun::{OomGrant, Rerun, next};
use forseti::sizing::SizingSettings;
use forseti::{Grant, Verdict};
use proptest::prelude::*;

fn row(at: u64, peak: u64, verdict: Verdict, disturbed: bool, sz: RowSizing) -> HistRow {
    HistRow {
        key: "clippy".into(),
        machine: "m".into(),
        grant: Grant {
            cores: 8,
            mem_cap_mib: 4198,
            reserve_mib: 4198,
        },
        wall_s: 300.0,
        cpu_s: 2000.0,
        mem_peak_mib: peak,
        verdict,
        disturbed,
        at,
        warm: false,
        disk_gib: None,
        io_mib: 0,
        sz,
    }
}

/// A cold pass.
fn cold(at: u64, peak: u64, disturbed: bool) -> HistRow {
    let sz = RowSizing {
        reuse: Reuse::None,
        jobs: 1,
        ..Default::default()
    };
    row(at, peak, Verdict::Pass, disturbed, sz)
}

/// A run that ended `oom`: censored, its peak is only a lower bound.
fn oom(at: u64, peak: u64) -> HistRow {
    let sz = RowSizing {
        censored_mem: true,
        reuse: Reuse::None,
        jobs: 1,
        ..Default::default()
    };
    row(at, peak, Verdict::Oom, false, sz)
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

/// [D] pure: the ceiling of an automatic job is the machine's room; an explicit maximum (a user's own `mem_mib`) still
/// limits, and never past the machine.
#[test]
fn an_auto_ceiling_is_the_machines_room_and_an_explicit_maximum_still_limits() {
    assert_eq!(hard(AUTO, Some(30_000)), 30_000);
    assert_eq!(hard(AUTO, None), u64::MAX);
    assert_eq!(hard(5120, Some(30_000)), 5120);
    assert_eq!(hard(5120, Some(4000)), 4000);
    assert_eq!(hard(5120, None), 5120);
}

/// [D] pure (ipf11): the key's one run ended `oom` at a cap of 4,198 MiB, its peak 4,566. The need is above the old
/// written ceiling of 5,120: the censored row counts as `peak × OOM_BUMP`.
#[test]
fn a_key_that_ended_oom_at_its_cap_needs_more_than_the_old_written_ceiling() {
    let s = SizingSettings::default();
    let e = est(&[oom(100, 4566)], &s);
    let need = (4566.0 * forseti::estimate::OOM_BUMP).ceil() as u64;
    assert!(need > 5120);
    assert_eq!(forseti::grant::need(&e, 1, forseti::grant::UNIT_MIB), need);
}

/// [D] pure (ipf11): the `oom` re-run reaches past the old ceiling. After one `oom` at 4,198 the second attempt asks what
/// the estimate wants (above 5,120) and every later one is larger, up to the machine's room, never `OomRerunsUsed` or
/// `NeedsMoreThanTheMachine` while the machine has room.
#[test]
fn an_oom_rerun_reaches_past_the_old_ceiling_up_to_the_machines_room() {
    let s = SizingSettings::default();
    let room = hard(AUTO, Some(30_000));
    let want = 8300;
    let mut prior = vec![OomGrant {
        cap_mib: 4198,
        jobs: 1,
    }];
    let Rerun::Again { cap_mib, jobs } = next(s.oom_rerun, s.oom_rerun_max, &prior, want, room)
    else {
        panic!("a second attempt is allowed");
    };
    assert!(cap_mib > 5120, "{cap_mib}");
    assert_eq!(jobs, 1);
    // each attempt that ends `oom` again gets a strictly larger cap until the machine's room is reached
    prior.push(OomGrant { cap_mib, jobs });
    let Rerun::Again { cap_mib: more, .. } = next(s.oom_rerun, s.oom_rerun_max, &prior, want, room)
    else {
        panic!("a third attempt is allowed while the machine has room");
    };
    assert!(more > cap_mib && more <= room, "{more}");
}

/// [D] pure: a peak measured while the run was disturbed (memory under pressure, paused, squeezed) never lowers the
/// figure: the key's biggest cold sample stays while three newer, disturbed and lower runs pass.
#[test]
fn a_disturbed_run_never_lowers_the_figure() {
    let s = SizingSettings::default();
    let calm = [cold(10, 9000, false)];
    let mut rows = calm.to_vec();
    for (i, peak) in [3000, 3100, 3200].into_iter().enumerate() {
        rows.push(cold(20 + i as u64, peak, true));
    }
    let Estimate::Known {
        envelope_mib: before,
        ..
    } = est(&calm, &s)
    else {
        panic!("known");
    };
    let Estimate::Known {
        envelope_mib: after,
        ..
    } = est(&rows, &s)
    else {
        panic!("known");
    };
    assert_eq!(before, 9000);
    assert_eq!(after, 9000);
}

proptest! {
    /// [P] The figure follows the peaks: the envelope is never under the biggest undisturbed peak of the last `cold-runs`
    /// cold runs, whatever order they come in, and restarts (the same rows again) give the same figure.
    #[test]
    fn the_figure_follows_the_undisturbed_peaks(
        peaks in proptest::collection::vec((600u64..20_000, any::<bool>()), 1..8)
    ) {
        let s = SizingSettings::default();
        let rows: Vec<HistRow> = peaks
            .iter()
            .enumerate()
            .map(|(i, (p, d))| cold(10 + i as u64, *p, *d))
            .collect();
        let window: Vec<u64> = peaks
            .iter()
            .rev()
            .filter(|(_, d)| !*d)
            .take(s.cold_runs)
            .map(|(p, _)| *p)
            .collect();
        let again = est(&rows, &s);
        prop_assert_eq!(&again, &est(&rows, &s));
        if let (Some(top), Estimate::Known { envelope_mib, .. }) = (window.iter().max(), &again) {
            prop_assert!(*envelope_mib >= *top, "{again:?} {top}");
        }
    }
}
