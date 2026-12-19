//! test-pattern: pure (D). What a history row's peak means (`HistRow::mem_peak_mib`: the job's non-reclaimable memory, never
//! its page cache) and what the estimate does with a row of an older definition (2026-12-13: a build's written files made
//! the learned peak 22 GiB, which held room the machine had).

use forseti::estimate::{Estimate, Rows, RunMode, ShedHistory, of, window_of};
use forseti::grant::{SizeCtx, size};
use forseti::history::{HistRow, MEM_BASIS, Predicted, Reuse, RowSizing};
use forseti::sizing::SizingSettings;
use forseti::warm::WarmMode;
use forseti::{Grant, Range, Verdict};

/// A cold pass at AT with PEAK MiB, under the sizing SZ.
fn row(at: u64, peak: u64, sz: RowSizing) -> HistRow {
    HistRow {
        key: "build".into(),
        machine: "m".into(),
        grant: Grant {
            cores: 24,
            mem_cap_mib: 22_528,
            reserve_mib: 22_528,
        },
        wall_s: 600.0,
        cpu_s: 3000.0,
        mem_peak_mib: peak,
        verdict: Verdict::Pass,
        disturbed: false,
        at,
        warm: false,
        disk_gib: None,
        io_mib: 0,
        sz,
    }
}

fn cold(at: u64, peak: u64, mem_basis: u32) -> HistRow {
    row(
        at,
        peak,
        RowSizing {
            mem_basis,
            reuse: Reuse::None,
            ..Default::default()
        },
    )
}

fn est(rows: &[HistRow]) -> Estimate {
    window_of(
        &Rows {
            here: rows,
            neighbour: &[],
            elsewhere: &[],
        },
        &SizingSettings::default(),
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

/// [D] pure: a row of the old definition (basis 0: `memory.peak`, page cache counted) never sizes a job; the rows of the
/// current definition do, and the reservation is near their peak, not the old rows' 22 GiB.
#[test]
fn a_row_that_counted_the_page_cache_does_not_size_a_job() {
    let old: Vec<HistRow> = (0..4).map(|i| cold(100 + i, 22_528, 0)).collect();
    assert!(
        !matches!(est(&old), Estimate::Known { .. }),
        "an old row is no sample: {:?}",
        est(&old)
    );
    let mut rows = old;
    rows.extend((0..3).map(|i| cold(200 + i, 3000, MEM_BASIS)));
    let e = est(&rows);
    assert!(
        matches!(
            e,
            Estimate::Known {
                envelope_mib: 3000,
                ..
            }
        ),
        "{e:?}"
    );
    let granted = size(&e, &ctx(), &SizingSettings::default()).expect("a job of known need starts");
    assert!(
        (3000..8192).contains(&granted.grant.reserve_mib),
        "the reservation follows the job's own peak: {:?}",
        granted.grant
    );
}

/// [D] pure: a stored row that lacks the field has basis 0; a row made now has the current one.
#[test]
fn a_stored_row_without_a_basis_is_old_and_a_new_row_is_current() {
    let now = RowSizing::default();
    assert_eq!(now.mem_basis, MEM_BASIS);
    let mut v = serde_json::to_value(&now).unwrap();
    v.as_object_mut().unwrap().remove("mem_basis");
    let stored: RowSizing = serde_json::from_value(v).unwrap();
    assert_eq!(stored.mem_basis, 0);
}

/// [D] pure (allocator, 5.2) The peak of a row is the job's `need` (`anon + shmem + (kernel − slab_reclaimable)`), a new
/// definition: basis 2. Rows of the charge-based definition (basis 1) are older.
#[test]
fn the_basis_counts_the_new_need() {
    assert_eq!(MEM_BASIS, 2);
}

/// [D] pure (allocator, 5.2): rows of an older basis give `1.5 × max` as a lower bound until a row of the new basis in
/// the same mode replaces them.
#[test]
fn older_basis_rows_are_a_lower_bound() {
    let shed = ShedHistory::default();
    let old: Vec<HistRow> = [1000, 2000, 1500]
        .iter()
        .enumerate()
        .map(|(i, p)| cold(100 + i as u64, *p, 1))
        .collect();
    assert_eq!(of(&old, RunMode::Cold, &shed, 2).mem_p95_mib, Some(3000));
    let mut rows = old;
    rows.push(cold(200, 500, MEM_BASIS));
    assert_eq!(of(&rows, RunMode::Cold, &shed, 2).mem_p95_mib, Some(500));
}

/// [D] pure (proof ipf9, conformance-2): one old row of the key ended `oom` at a cap of 12288 MiB, and the pack now
/// declares the job at 2048 to 6144 MiB. The learned need (`12288 × oom-bump` = 18432) is above the job's own range, so it
/// never reaches the reservation: the job waits for at most its maximum, never for 18432 that no spec of it can hold.
#[test]
fn a_learned_need_above_the_jobs_maximum_never_raises_its_floor() {
    let oom = row(
        100,
        12_288,
        RowSizing {
            censored_mem: true,
            reuse: Reuse::None,
            ..Default::default()
        },
    );
    let e = est(&[HistRow {
        verdict: Verdict::Oom,
        ..oom
    }]);
    let mut c = ctx();
    c.heavy = false;
    c.mem = Range {
        min: 2048,
        max: 6144,
    };
    c.budget_mem_mib = 4582;
    match size(&e, &c, &SizingSettings::default()) {
        Err(forseti::WaitReason::NoRoom { need_mib, .. }) => assert_eq!(need_mib, 6144),
        other => panic!("{other:?}"),
    }
    c.budget_mem_mib = 28_000;
    let g = size(&e, &c, &SizingSettings::default()).expect("with room the job starts");
    assert_eq!(
        (g.grant.reserve_mib, g.grant.mem_cap_mib),
        (6144, 6144),
        "{g:?}"
    );
}
