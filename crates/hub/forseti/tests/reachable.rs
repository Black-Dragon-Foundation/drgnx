//! test-pattern: pure (D) and property (P): a job never asks for more memory than the machine can ever free for jobs, so
//! no job waits for ever on an idle machine (proof ipf12, 2026-12-17: the artifact `hub-grammars`, an automatic stage with
//! no history, asked a probe of 27,121 MiB = total less floor and reserve, while the OS and the user's programs kept the
//! free memory for jobs at 24,335 MiB: it waited for ever, and every job behind it). And the waiting jobs count in the pool's
//! room (`alloc::after_waiting`).

use forseti::alloc::after_waiting;
use forseti::ceiling::AUTO;
use forseti::estimate::{Estimate, Rows, window_of as of};
use forseti::grant::{SizeCtx, size};
use forseti::history::{HistRow, Predicted, Reuse, RowSizing};
use forseti::sizing::SizingSettings;
use forseti::warm::WarmMode;
use forseti::{Grant, Range, Verdict, WaitReason};
use proptest::prelude::*;

/// An automatic stage of an idle machine: it gives jobs REACHABLE MiB, which is also what is free now.
fn idle(usable: u64, reachable: u64, heavy: bool) -> SizeCtx {
    SizeCtx {
        key: "hub-grammars".into(),
        mem: Range {
            min: 512,
            max: AUTO,
        },
        cores: Range { min: 1, max: 8 },
        heavy,
        unit_mib: None,
        has_jobs: false,
        budget_mem_mib: i64::try_from(reachable).unwrap(),
        budget_cpu: 8.0,
        waiting_fit: 1,
        usable_mem_mib: usable,
        max_job_mib: None,
        reachable_mib: reachable,
        predicted: Predicted::Cold,
        mode: WarmMode::Cold { hits: 0, needed: 5 },
        oom_jobs: None,
        probes_running: 0,
        probe_start_mib: u64::MAX,
    }
}

fn unknown() -> Estimate {
    of(
        &Rows {
            here: &[],
            neighbour: &[],
            elsewhere: &[],
        },
        &SizingSettings::default(),
    )
}

fn pass(peak: u64) -> HistRow {
    HistRow {
        key: "hub-grammars".into(),
        machine: "m".into(),
        grant: Grant {
            cores: 8,
            mem_cap_mib: 4096,
            reserve_mib: 4096,
        },
        wall_s: 300.0,
        cpu_s: 600.0,
        mem_peak_mib: peak,
        verdict: Verdict::Pass,
        disturbed: false,
        at: 100,
        warm: false,
        disk_gib: None,
        io_mib: 0,
        sz: RowSizing {
            reuse: Reuse::None,
            jobs: 1,
            ..Default::default()
        },
    }
}

/// [D] pure (ipf12): the machine's room by its total is 27,121 MiB and the OS keeps 2,786 of it: a stage with no history
/// and no maximum, a heavy one by its class, asks a probe of what can be free (24,335), and the idle machine admits it.
#[test]
fn a_probe_asks_no_more_than_the_machine_can_ever_free() {
    let s = SizingSettings::default();
    let sized = size(&unknown(), &idle(27_121, 24_335, true), &s).unwrap();
    assert!(sized.probe);
    assert!(sized.grant.reserve_mib <= 24_335, "{sized:?}");
    assert!(sized.grant.mem_cap_mib <= 24_335, "{sized:?}");
}

/// [D] pure: a key whose learned need is above everything the machine can free is granted the reachable room, not a wait
/// for ever.
#[test]
fn a_learned_need_above_the_reachable_room_is_clamped_to_it() {
    let s = SizingSettings::default();
    let e = of(
        &Rows {
            here: &[pass(28_000)],
            neighbour: &[],
            elsewhere: &[],
        },
        &s,
    );
    let sized = size(&e, &idle(27_121, 24_335, true), &s).unwrap();
    assert!(sized.grant.reserve_mib <= 24_335, "{sized:?}");
}

proptest! {
    /// [P] What a job reserves is never more than what the machine can ever free; and an idle machine (free memory is
    /// all of the reachable room) never leaves a job waiting for memory, whatever its history, class and maximum.
    #[test]
    fn no_job_waits_for_ever_on_an_idle_machine(
        usable in 8_000u64..60_000,
        gap in 0u64..8_000,
        heavy in any::<bool>(),
        peak in proptest::option::of(1_000u64..60_000),
        min in 256u64..4_000,
    ) {
        let reachable = usable.saturating_sub(gap).max(min);
        let s = SizingSettings::default();
        let e = match peak {
            Some(p) => of(&Rows { here: &[pass(p)], neighbour: &[], elsewhere: &[] }, &s),
            None => unknown(),
        };
        let mut ctx = idle(usable, reachable, heavy);
        ctx.mem = Range { min, max: AUTO };
        match size(&e, &ctx, &s) {
            Ok(sized) => prop_assert!(sized.grant.reserve_mib <= reachable.max(min), "{sized:?}"),
            Err(WaitReason::NoRoom { need_mib, free_mib }) => {
                prop_assert!(false, "an idle machine waits: needs {need_mib}, free {free_mib}");
            }
            Err(other) => prop_assert!(false, "{other:?}"),
        }
    }
}

/// [D] pure (ipf12 F5): the jobs that wait for room make the running jobs give memory back, smallest need first, as many as
/// the room covers; a need the room cannot cover whole is left out.
#[test]
fn waiting_jobs_take_their_need_out_of_the_pool_room() {
    assert_eq!(after_waiting(14_000, &[]), 14_000);
    assert_eq!(after_waiting(14_000, &[11_387]), 2_613);
    // two waiting: the smaller first; the second would not fit after it
    assert_eq!(after_waiting(14_000, &[11_387, 9_000]), 5_000);
    // a need beyond the room is left out: no giving back for a job that still could not start
    assert_eq!(after_waiting(14_000, &[30_000]), 14_000);
}

proptest! {
    /// [P] The room after the waiting jobs is never more than before, and never less than before less all their needs.
    #[test]
    fn the_room_after_waiting_jobs_is_between_the_two_bounds(
        mem in 0u64..100_000,
        needs in proptest::collection::vec(1u64..60_000, 0..6),
    ) {
        let after = after_waiting(mem, &needs);
        prop_assert!(after <= mem);
        prop_assert!(after >= mem.saturating_sub(needs.iter().sum::<u64>()));
    }
}
