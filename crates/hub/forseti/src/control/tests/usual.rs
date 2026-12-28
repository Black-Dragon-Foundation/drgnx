//! test-pattern: pure (D). The usual need (the allocator design, 5.2.1): on a machine that can pause a job for memory a
//! start counts with the figure that most runs stay under, and every rule of the controller counts with the same one.

use super::*;

/// A key whose runs usually need 15,000 MiB, and 21,000 MiB at most.
fn build() -> KeyEstimate {
    KeyEstimate {
        mem_usual_mib: Some(15_000),
        wall_p50_s: Some(6000.0),
        wall_p95_s: Some(6000.0),
        ..est(21_000)
    }
}

/// A dedicated machine with FREE MiB free for jobs and with swap, for which a job of [`build`] waits.
fn waits(free: i64) -> Facts {
    let mut f = facts(MachineRole::Dedicated, Mode::Away);
    f.swap_free_mib = SWAP;
    f.ceiling_mib = 60_000;
    f.next = Some(super::super::Next {
        job: id("n"),
        est: build(),
        min_mib: 0,
    });
    f.waiting = true;
    f.avail_mib = (f.avail_mib as i64 + free - free_of(&f)) as u64;
    f
}

fn free_of(f: &Facts) -> i64 {
    free_for_jobs(f, &SizingSettings::default()).0
}

/// A running job of [`build`] that holds NEED MiB.
fn running(need: u64) -> Running {
    Running {
        est: build(),
        ..job("b", Priority::P3, need, need, 21_000, 10.0)
    }
}

/// [D] A start asks for the usual need and its margin; with no swap, and with a user at the machine, for the p95. The
/// hub and the runner's admission read the same figure from the state frame.
#[test]
fn a_start_counts_with_the_usual_need_where_a_job_can_be_paused() {
    let roomy = waits(16_501);
    let mut dry = waits(16_501);
    dry.swap_free_mib = 0;
    let mut present = waits(16_501);
    present.role = MachineRole::Shared;
    present.mode = Mode::Present;
    present.avail_mib = 25_000;
    for (what, f, starts) in [
        ("swap", roomy, true),
        ("one MiB short", waits(16_500), false),
        ("no swap", dry, false),
        ("a user is there", present, false),
    ] {
        let (_, a) = run(&ctl_in(&f, State::Fill), &f, Event::Window);
        assert_eq!(pulls(&a), usize::from(starts), "{what}: {a:?}");
        let fr = sent(&a);
        assert_eq!(admit_room(&build(), 0, &fr).is_ok(), starts, "{what}");
    }
}

/// [D] What a running job still owes: up to its usual need while it is under it; up to its p95 once it is over it, since it
/// is then one of the large runs; and up to its p95 after a freeze, so the start does not take its room again.
#[test]
fn a_job_over_its_usual_need_owes_up_to_the_careful_figure() {
    let s = SizingSettings::default();
    let owed_of = |r: Running| {
        let mut f = waits(0);
        f.running = vec![r];
        owed(&f, &s)
    };
    assert_eq!(owed_of(running(3000)), 12_000);
    assert_eq!(owed_of(running(15_000)), 0);
    assert_eq!(owed_of(running(15_001)), 5999);
    assert_eq!(owed_of(running(21_500)), 0);
    let mut again = running(3000);
    again.freezes = 1;
    assert_eq!(owed_of(again), 18_000);
}

/// [D] The room for a head and the backfill beside it count with the same figure.
#[test]
fn the_backfill_counts_with_the_usual_need() {
    let mut f = waits(3000);
    f.running = vec![Running {
        est: KeyEstimate {
            wall_p95_s: Some(100.0),
            ..est(20_000)
        },
        ..job("r", Priority::P3, 20_000, 20_000, 20_000, 40.0)
    }];
    let free = 3000;
    // the head's room is 15,000 + 1,500: 23,000 are free in 60 s, and 6,499 of them are spare
    let w = backfill_window(&f, &SizingSettings::default(), &build(), free);
    assert_eq!(
        w,
        Some(Backfill {
            before_s: 60,
            spare_mib: 6499,
        })
    );
    let mut fr = sent(&run(&ctl_in(&f, State::Fill), &f, Event::Window).1);
    fr.backfill = w;
    let long = |usual| KeyEstimate {
        mem_usual_mib: usual,
        wall_p95_s: Some(900.0),
        ..est(9000)
    };
    assert!(may_backfill(&long(Some(6000)), &fr));
    assert!(!may_backfill(&long(None), &fr));
}

/// [D] (the desktop, 2026-12-28: a build waited for the empty machine while a job of 1 GiB ran) A build whose p95 is the
/// whole machine starts beside a small job when its usual need fits, and waits there when it has the p95 only.
#[test]
fn a_small_job_does_not_hold_a_build_whose_usual_need_fits() {
    let mut f = waits(0);
    f.ceiling_mib = 29_169;
    f.swap_free_mib = 73_728;
    f.running = vec![job("s", Priority::P3, 1024, 1024, 1024, 10.0)];
    f.avail_mib = (f.avail_mib as i64 + 27_226 - free_of(&f)) as u64;
    for (usual, starts) in [(Some(13_870), true), (None, false)] {
        let big = KeyEstimate {
            mem_usual_mib: usual,
            ..est(28_487)
        };
        f.next.as_mut().expect("a job waits").est = big;
        let (_, a) = run(&ctl_in(&f, State::Fill), &f, Event::Window);
        assert_eq!(pulls(&a), usize::from(starts), "{usual:?}: {a:?}");
        assert_eq!(admit_room(&big, 0, &sent(&a)).is_ok(), starts, "{usual:?}");
    }
}

/// [D] (the manager, 2026-12-24: the freeze decides by what jobs really hold, not by the estimate) What a job may still
/// need holds a start; it ends and freezes no job while the machine has the memory.
#[test]
fn no_job_is_paused_for_memory_that_nobody_holds_yet() {
    let mut f = waits(0);
    let other = Running {
        job: id("o"),
        ..running(3000)
    };
    f.running = vec![running(3000), other];
    f.avail_mib = 9000;
    assert!(free_of(&f) < 0, "{}", free_of(&f));
    press(&mut f, Signal::MemFullWork, 40.0);
    let (_, a) = run(&ctl_in(&f, State::Fill), &f, Event::Window);
    assert!(!a.iter().any(ends_or_freezes), "{a:?}");
    f.avail_mib = 900;
    let (_, a) = run(&ctl_in(&f, State::Fill), &f, Event::Window);
    assert!(
        a.iter().any(|x| matches!(x, Action::Freeze { .. })),
        "{a:?}"
    );
}
