//! test-pattern: pure (D). The controller's rules, one step at a time: facts and an event in, state and actions out. No
//! clock: the facts carry `now_ms`.

use std::collections::BTreeMap;

use super::*;

mod pause;
mod usual;

/// The free swap of a machine that has some, MiB: more than all the jobs of a test hold.
const SWAP: u64 = 64_000;

fn id(s: &str) -> JobId {
    JobId(s.into())
}

/// A key with no rows at all.
fn no_rows() -> KeyEstimate {
    KeyEstimate {
        mem_p95_mib: None,
        mem_usual_mib: None,
        wall_p50_s: None,
        wall_p95_s: None,
        cpu_p50: None,
        par_peak: None,
        protected: false,
    }
}

fn est(p95: u64) -> KeyEstimate {
    KeyEstimate {
        mem_p95_mib: Some(p95),
        wall_p50_s: Some(60.0),
        wall_p95_s: Some(60.0),
        ..no_rows()
    }
}

fn facts(role: MachineRole, mode: Mode) -> Facts {
    Facts {
        now_ms: 100_000,
        role,
        mode,
        avail_mib: 20_000,
        floor_mib: 1536,
        ceiling_mib: 26_112,
        user_need_mib: 0,
        swap_free_mib: 0,
        cores: 8,
        pressure: Pressure::default(),
        running: vec![],
        next: None,
        head: None,
        waiting: false,
        psi: true,
    }
}

fn job(name: &str, p: Priority, need: u64, current: u64, p95: u64, elapsed: f64) -> Running {
    Running {
        job: id(name),
        priority: p,
        need_mib: need,
        current_mib: current,
        peak_mib: need,
        est: est(p95),
        elapsed_s: elapsed,
        acted: 0,
        slowed: false,
        frozen_since_ms: None,
        frozen_for: None,
        tokens: 1,
        freezes: 0,
        cool_until_ms: 0,
        frozen_signal: None,
        swap_mib: 0,
        push: Push::Can,
        may_swap: true,
        test_job: false,
        shares_lock: false,
        read_mib: 0,
        held: false,
    }
}

/// [D] (the installed c42, 2026-12-21, "the allocator count is wrong"): MemAvailable 25.8 GB, two builds young by
/// their `wall_p95`: one past its peak (need 19 MiB between steps, `memory.peak` 14 583 MiB, p95 14 000), one early
/// (need 153 MiB, peak 2658, p95 13 900). The controller said 0.8 to 1.0 GiB free for jobs: the owed growth counted
/// each job's whole p95 less its need between steps. A job owes only the growth it can still have: p95 less the larger
/// of its need and its peak. Each term is printed.
#[test]
fn owed_counts_only_the_growth_a_job_can_still_have() {
    let mut f = facts(MachineRole::Dedicated, Mode::Away);
    f.avail_mib = 25_800 * 1000 / 1024 * 1000 / 1024;
    f.floor_mib = 2048;
    f.ceiling_mib = 30_720;
    let mut a = job("x1a2960fd3639b", Priority::P3, 19, 8069, 14_000, 30.0);
    a.peak_mib = 14_583;
    let mut b = job("x1a29610c3409f", Priority::P3, 153, 153, 13_900, 30.0);
    b.peak_mib = 2658;
    f.running = vec![a, b];
    let s = SizingSettings::default();
    let (free, terms) = free_for_jobs(&f, &s);
    let line = format!(
        "avail {} floor {} reserve {} owed {} -> free {free}",
        terms.avail_mib, terms.floor_mib, terms.reserve_mib, terms.owed_mib
    );
    assert_eq!(terms.avail_mib, f.avail_mib, "{line}");
    // the first job reached its estimate: it owes nothing; the second owes 13 900 - 2658
    assert_eq!(terms.owed_mib, 13_900 - 2658, "{line}");
    assert_eq!(
        free,
        terms.avail_mib as i64
            - terms.floor_mib as i64
            - terms.reserve_mib as i64
            - terms.owed_mib as i64,
        "{line}"
    );
}

/// J frozen since SINCE_MS, with the whole of its memory pushed to swap.
fn frozen(mut j: Running, since_ms: u64) -> Running {
    j.frozen_since_ms = Some(since_ms);
    j.swap_mib = j.need_mib;
    j
}

fn map(v: &[(Signal, f64)]) -> BTreeMap<Signal, f64> {
    v.iter().copied().collect()
}

fn spec_disk_freeze() -> DiskFreeze {
    DiskFreeze {
        over: 70.0,
        windows: 15,
        under: 40.0,
        fall: 10.0,
        look: 5,
    }
}

/// The table of the design (5.3.2), written out: the default must equal it.
fn spec_targets() -> Targets {
    Targets {
        dedicated: StageTargets {
            hold: map(&[(Signal::MemSomeSystem, 2.0), (Signal::IoFullSystem, 10.0)]),
            hold_band: map(&[(Signal::IoFullSystem, 5.0)]),
            slow: map(&[(Signal::MemSomeSystem, 10.0)]),
            shed: map(&[(Signal::MemFullWork, 20.0)]),
            freeze: map(&[]),
            disk_freeze: Some(spec_disk_freeze()),
            disk_limit: None,
            runner_weight: 100,
        },
        away: StageTargets {
            hold: map(&[
                (Signal::MemSomeSystem, 1.0),
                (Signal::CpuSomeWork, 50.0),
                (Signal::IoFullSystem, 10.0),
            ]),
            hold_band: map(&[(Signal::IoFullSystem, 5.0)]),
            slow: map(&[(Signal::MemSomeSystem, 5.0)]),
            shed: map(&[(Signal::MemFullWork, 10.0)]),
            freeze: map(&[]),
            disk_freeze: Some(spec_disk_freeze()),
            disk_limit: None,
            runner_weight: 100,
        },
        present: StageTargets {
            hold: map(&[
                (Signal::MemSomeUser, 0.1),
                (Signal::CpuSomeUser, 2.0),
                (Signal::CpuSomeWork, 30.0),
                (Signal::IoFullSystem, 2.0),
            ]),
            hold_band: map(&[(Signal::IoFullSystem, 0.5)]),
            slow: map(&[(Signal::MemSomeUser, 0.5), (Signal::CpuSomeUser, 5.0)]),
            shed: map(&[]),
            freeze: map(&[(Signal::MemSomeUser, 2.0)]),
            disk_freeze: None,
            disk_limit: None,
            runner_weight: 1,
        },
    }
}

fn ctl_in(f: &Facts, state: State) -> Ctl {
    Ctl {
        state,
        ..Ctl::start(f)
    }
}

fn run(c: &Ctl, f: &Facts, e: Event) -> (Ctl, Vec<Action>) {
    step(c, f, &e, &spec_targets(), &SizingSettings::default())
}

fn press(f: &mut Facts, s: Signal, v: f64) {
    f.pressure.pct.insert(s, v);
}

fn pulls(a: &[Action]) -> usize {
    a.iter()
        .filter(|x| matches!(x, Action::Pull { .. }))
        .count()
}

fn over(signal: Signal) -> Reason {
    Reason::Over {
        signal,
        pct: 9.0,
        target: 1.0,
    }
}

#[test]
fn the_cap_has_a_cache_margin() {
    assert_eq!(cache_margin(300), 1024);
    assert_eq!(cache_margin(20_000), 2000);
    assert_eq!(cache_margin(10_241), 1025);
}

#[test]
fn the_default_targets_are_the_spec_table() {
    assert_eq!(Targets::default(), spec_targets());
    let t = spec_targets();
    assert_eq!(t.of(MachineRole::Dedicated, Mode::Present), &t.dedicated);
    assert_eq!(t.of(MachineRole::Shared, Mode::Away), &t.away);
    assert_eq!(t.of(MachineRole::Shared, Mode::Present), &t.present);
}

#[test]
fn a_job_with_no_rows_is_estimated_by_the_mode() {
    let none = no_rows();
    let away = facts(MachineRole::Shared, Mode::Away);
    assert_eq!(est_mib(&none, &away), 1024);
    assert_eq!(est_mib(&est(300), &away), 300);
    let present = facts(MachineRole::Shared, Mode::Present);
    assert_eq!(est_mib(&none, &present), 13_056);
    let dedicated = facts(MachineRole::Dedicated, Mode::Present);
    assert_eq!(est_mib(&none, &dedicated), 1024);
}

#[test]
fn free_for_jobs_is_one_formula() {
    let mut f = facts(MachineRole::Shared, Mode::Present);
    f.avail_mib = 19_456;
    f.running = (0..3)
        .map(|i| job(&format!("t{i}"), Priority::P3, 100, 100, 200, 30.0))
        .collect();
    let (free, terms) = free_for_jobs(&f, &SizingSettings::default());
    assert_eq!(
        terms,
        FreeTerms {
            avail_mib: 19_456,
            floor_mib: 1536,
            reserve_mib: 4096,
            owed_mib: 300
        }
    );
    assert_eq!(free, 19_456 - 1536 - 4096 - 300);
}

/// [D] (M6 of the 2026-12-21 utilization audit, the manager's call) on a dedicated machine the cache margin is the one
/// margin: the floor is no term of `free for jobs`, so a job whose estimate and cache margin fit the rest starts.
#[test]
fn a_dedicated_machine_keeps_one_margin() {
    let mut f = facts(MachineRole::Dedicated, Mode::Away);
    f.avail_mib = 15_000;
    f.floor_mib = 2048;
    let (free, terms) = free_for_jobs(&f, &SizingSettings::default());
    assert_eq!(terms.floor_mib, 0, "{terms:?}");
    assert_eq!(
        free,
        15_000 - terms.reserve_mib as i64 - terms.owed_mib as i64
    );
}

#[test]
fn owed_counts_in_every_mode_until_wall_p95() {
    let s = SizingSettings::default();
    for (role, mode) in [
        (MachineRole::Shared, Mode::Away),
        (MachineRole::Shared, Mode::Present),
        (MachineRole::Dedicated, Mode::Away),
    ] {
        let mut f = facts(role, mode);
        f.running = vec![job("a", Priority::P3, 400, 400, 1000, 30.0)];
        assert_eq!(
            owed(&f, &s),
            600,
            "{role:?} {mode:?}: young, below its estimate"
        );
        f.running[0].elapsed_s = 60.0;
        assert_eq!(owed(&f, &s), 0, "past its wall p95");
        f.running[0].elapsed_s = 30.0;
        f.running[0].need_mib = 1200;
        assert_eq!(owed(&f, &s), 0, "at or over its estimate");
    }
}

/// [D] At a shortage, memory pressure at the slow target slows one job.
#[test]
fn a_shortage_with_memory_pressure_slows_one_job() {
    let mut f = facts(MachineRole::Shared, Mode::Away);
    f.avail_mib = 900;
    f.running = vec![job("a", Priority::P3, 1200, 3000, 4000, 20.0)];
    press(&mut f, Signal::MemSomeOutside, 6.0);
    let c = ctl_in(&f, State::Fill);
    let (n, a) = run(&c, &f, Event::Window);
    assert!(a.contains(&Action::Slow { job: id("a") }), "{a:?}");
    assert!(
        matches!(n.state, State::Slow { windows: 0, .. }),
        "{:?}",
        n.state
    );
    assert_eq!(n.slowed, vec![id("a")]);
}

// [A] a job whose memory reads 0 (just started, or not read yet) is no slow candidate: the slow names the next job of the
// rank.
#[test]
fn a_job_whose_memory_reads_zero_is_never_slowed() {
    let mut f = facts(MachineRole::Shared, Mode::Away);
    f.avail_mib = 900;
    f.running = vec![
        job("new", Priority::P3, 0, 0, 4000, 1.0),
        job("old", Priority::P3, 1200, 3000, 4000, 20.0),
    ];
    press(&mut f, Signal::MemSomeOutside, 6.0);
    let (n, a) = run(&ctl_in(&f, State::Fill), &f, Event::Window);
    assert!(a.contains(&Action::Slow { job: id("old") }), "{a:?}");
    assert_eq!(n.slowed, vec![id("old")]);
    // the priority room's slow skips it too
    let mut f = room_facts();
    f.running[0].need_mib = 0;
    let (_, a) = run(
        &ctl_in(&f, State::Fill),
        &f,
        Event::Head(head_of(Priority::P1)),
    );
    assert_eq!(room_acts(&a), vec![&Action::Slow { job: id("b") }], "{a:?}");
}

#[test]
fn several_starts_in_one_window_settle_by_effect() {
    let mut f = facts(MachineRole::Shared, Mode::Away);
    f.next = Some(Next {
        min_mib: 0,
        job: id("n"),
        est: est(3000),
    });
    let mut c = ctl_in(&f, State::Fill);
    let mut started = 0;
    for i in 0..20 {
        let (n, a) = run(&c, &f, Event::Window);
        c = n;
        if pulls(&a) == 0 {
            break;
        }
        started += 1;
        f.running
            .push(job(&format!("j{i}"), Priority::P3, 0, 0, 3000, 0.0));
    }
    assert_eq!(
        started, 5,
        "each start puts its full estimate into owed at once"
    );
    let (free, _) = free_for_jobs(&f, &SizingSettings::default());
    assert!(free >= 0, "{free}");
    assert!(
        matches!(c.state, State::Hold(Reason::NoFit { .. })),
        "{:?}",
        c.state
    );
}

#[test]
fn no_start_over_the_ceiling() {
    let mut f = facts(MachineRole::Shared, Mode::Present);
    f.ceiling_mib = 4000;
    f.next = Some(Next {
        min_mib: 0,
        job: id("n"),
        est: est(2000),
    });
    let c = ctl_in(&f, State::Fill);
    let (_, a) = run(&c, &f, Event::Window);
    assert_eq!(
        pulls(&a),
        1,
        "2000 and its margin fit under 4000 of ceiling: {a:?}"
    );
    f.running = vec![job("a", Priority::P3, 2500, 2500, 2500, 100.0)];
    let (n, a) = run(&c, &f, Event::Window);
    assert_eq!(pulls(&a), 0, "{a:?}");
    // 20 GB are free: the hold says that the ceiling refuses it, never that memory is short
    let over = Reason::OverCeiling {
        need_mib: 2000,
        used_mib: 2500,
        ceiling_mib: 4000,
    };
    assert_eq!(n.state, State::Hold(over.clone()));
    let refused = admit_room(&est(2000), 0, &sent(&a));
    assert_eq!(
        refused,
        Err(over.wait_reason(Mode::Present)),
        "the admission says the same"
    );
    // the memory is short too: that comes first, as before
    f.avail_mib = 3000;
    let (n, _) = run(&c, &f, Event::Window);
    assert!(
        matches!(n.state, State::Hold(Reason::NoFit { .. })),
        "{:?}",
        n.state
    );
}

#[test]
fn one_no_rows_start_per_window() {
    let mut f = facts(MachineRole::Shared, Mode::Away);
    f.next = Some(Next {
        min_mib: 0,
        job: id("n"),
        est: no_rows(),
    });
    let c = ctl_in(&f, State::Fill);
    let (c1, a) = run(&c, &f, Event::Window);
    assert_eq!(pulls(&a), 1, "{a:?}");
    assert!(a.contains(&Action::ArmSettle { at_ms: 102_000 }), "{a:?}");
    assert_eq!(c1.settle_until_ms, Some(102_000));
    let (c2, a) = run(&c1, &f, Event::Window);
    assert_eq!(
        pulls(&a),
        0,
        "no other no-rows start until SettleDone: {a:?}"
    );
    assert_eq!(c2.state, State::Hold(Reason::Settle));
    let (c3, a) = run(&c2, &f, Event::SettleDone);
    assert_eq!(pulls(&a), 1, "{a:?}");
    assert_eq!(c3.settle_until_ms, Some(102_000));
}

#[test]
fn a_hold_target_over_stops_a_start() {
    let mut f = facts(MachineRole::Shared, Mode::Away);
    f.next = Some(Next {
        min_mib: 0,
        job: id("n"),
        est: est(500),
    });
    let c = ctl_in(&f, State::Fill);
    assert_eq!(pulls(&run(&c, &f, Event::Window).1), 1);
    press(&mut f, Signal::CpuSomeWork, 55.0);
    let (n, a) = run(&c, &f, Event::Window);
    assert_eq!(pulls(&a), 0, "{a:?}");
    assert!(
        matches!(
            n.state,
            State::Hold(Reason::Over {
                signal: Signal::CpuSomeWork,
                ..
            })
        ),
        "{:?}",
        n.state
    );
    press(&mut f, Signal::CpuSomeWork, 45.0);
    let (n, a) = run(&n, &f, Event::Window);
    assert_eq!(pulls(&a), 1, "under the hold target again: {a:?}");
    assert_eq!(n.state, State::Fill);
}

#[test]
fn a_protected_job_is_never_shed_frozen_or_killed() {
    // away, at a shortage: the shed names the unprotected job
    let mut f = facts(MachineRole::Shared, Mode::Away);
    f.avail_mib = 900;
    let mut p = job("prot", Priority::P5, 500, 500, 600, 10.0);
    p.est.protected = true;
    f.running = vec![p.clone(), job("b", Priority::P3, 500, 500, 600, 20.0)];
    press(&mut f, Signal::MemFullWork, 30.0);
    let c = ctl_in(&f, State::Fill);
    let (_, a) = run(&c, &f, Event::Window);
    assert!(a.contains(&Action::Shed { job: id("b") }), "{a:?}");
    assert!(!a.contains(&Action::Shed { job: id("prot") }), "{a:?}");
    // present, with swap: the freeze names the unprotected job
    let mut g = facts(MachineRole::Shared, Mode::Present);
    g.swap_free_mib = SWAP;
    g.running = f.running.clone();
    press(&mut g, Signal::MemSomeUser, 5.0);
    let (_, a) = run(&ctl_in(&g, State::Fill), &g, Event::Window);
    assert!(
        a.iter()
            .any(|x| matches!(x, Action::Freeze { job, .. } if *job == id("b"))),
        "{a:?}"
    );
    // present, no swap: the kill names it
    g.swap_free_mib = 0;
    let (_, a) = run(&ctl_in(&g, State::Fill), &g, Event::Window);
    assert!(a.contains(&Action::KillPresent { job: id("b") }), "{a:?}");
    // only the protected job runs: nothing is shed, frozen or killed
    for f in [&f, &g] {
        let mut only = f.clone();
        only.running = vec![p.clone()];
        let (_, a) = run(&ctl_in(&only, State::Fill), &only, Event::Window);
        assert!(
            !a.iter().any(|x| matches!(
                x,
                Action::Shed { .. } | Action::Freeze { .. } | Action::KillPresent { .. }
            )),
            "{a:?}"
        );
    }
}

#[test]
fn no_freeze_without_swap_kills_one_present() {
    let mut f = facts(MachineRole::Shared, Mode::Present);
    f.running = vec![
        job("a", Priority::P3, 800, 800, 900, 100.0),
        job("b", Priority::P5, 800, 800, 900, 50.0),
        job("c", Priority::P5, 800, 800, 900, 10.0),
    ];
    press(&mut f, Signal::MemSomeUser, 3.0);
    let (n, a) = run(&ctl_in(&f, State::Fill), &f, Event::Window);
    let kills: Vec<_> = a
        .iter()
        .filter(|x| matches!(x, Action::KillPresent { .. }))
        .collect();
    assert_eq!(
        kills,
        vec![&Action::KillPresent { job: id("c") }],
        "lowest priority, then youngest"
    );
    assert!(
        !a.iter()
            .any(|x| matches!(x, Action::Freeze { .. } | Action::Shed { .. }))
    );
    assert!(
        matches!(n.state, State::Shed { .. }),
        "one window after the kill: {:?}",
        n.state
    );
    f.swap_free_mib = SWAP;
    let (n, a) = run(&ctl_in(&f, State::Fill), &f, Event::Window);
    assert!(
        a.contains(&Action::Freeze {
            job: id("c"),
            reclaim_mib: 800,
            for_prio: None,
            disk_mbs: None,
        }),
        "{a:?}"
    );
    assert!(!a.iter().any(|x| matches!(x, Action::KillPresent { .. })));
    assert!(matches!(n.state, State::Freeze { .. }), "{:?}", n.state);
}

#[test]
fn a_thaw_needs_memory_too() {
    let mut f = facts(MachineRole::Shared, Mode::Present);
    f.swap_free_mib = SWAP;
    f.running = vec![frozen(
        job("c", Priority::P5, 3000, 100, 3500, 30.0),
        50_000,
    )];
    f.avail_mib = 5000;
    let c = ctl_in(
        &f,
        State::Freeze {
            reason: over(Signal::MemSomeUser),
            job: id("c"),
            windows: 3,
        },
    );
    let (n, a) = run(&c, &f, Event::Window);
    assert!(a.contains(&Action::Thaw { job: id("c") }), "{a:?}");
    assert!(matches!(n.state, State::Slow { .. }), "{:?}", n.state);
    f.avail_mib = 3500;
    let (_, a) = run(&c, &f, Event::Window);
    assert!(
        !a.iter().any(|x| matches!(x, Action::Thaw { .. })),
        "need 3000 + margin 1024: {a:?}"
    );
    f.avail_mib = 5000;
    press(&mut f, Signal::MemSomeUser, 0.3);
    let (_, a) = run(&c, &f, Event::Window);
    assert!(
        !a.iter().any(|x| matches!(x, Action::Thaw { .. })),
        "pressure over the hold target: {a:?}"
    );
}

#[test]
fn the_freeze_cooldown_doubles() {
    assert_eq!(freeze::cooldown_windows(1), 2);
    assert_eq!(freeze::cooldown_windows(2), 4);
    assert_eq!(freeze::cooldown_windows(3), 8);
    let mut f = facts(MachineRole::Shared, Mode::Present);
    f.swap_free_mib = SWAP;
    let mut c = frozen(job("c", Priority::P5, 500, 100, 600, 30.0), 50_000);
    c.freezes = 2;
    f.running = vec![c];
    let c = ctl_in(
        &f,
        State::Freeze {
            reason: over(Signal::MemSomeUser),
            job: id("c"),
            windows: 3,
        },
    );
    let (_, a) = run(&c, &f, Event::Window);
    assert!(a.contains(&Action::Thaw { job: id("c") }), "{a:?}");
    assert!(
        a.contains(&Action::Cool {
            job: id("c"),
            until_ms: 100_000 + 4 * 2 * 1000,
        }),
        "2 x 2^(2-1) windows: {a:?}"
    );
    // inside the cooldown (the record's) the job is not frozen again: the next one in the rank is
    let mut g = facts(MachineRole::Shared, Mode::Present);
    g.swap_free_mib = SWAP;
    let mut c = job("c", Priority::P5, 500, 500, 600, 10.0);
    c.cool_until_ms = 101_000;
    g.running = vec![job("b", Priority::P4, 500, 500, 600, 20.0), c];
    press(&mut g, Signal::MemSomeUser, 3.0);
    let cd = ctl_in(&g, State::Fill);
    let (_, a) = run(&cd, &g, Event::Window);
    assert!(
        a.iter()
            .any(|x| matches!(x, Action::Freeze { job, .. } if *job == id("b"))),
        "{a:?}"
    );
    // all in cooldown: the stall of the user's session goes to the one-job kill
    g.running[0].cool_until_ms = 101_000;
    let (_, a) = run(&cd, &g, Event::Window);
    assert!(a.contains(&Action::KillPresent { job: id("c") }), "{a:?}");
}

#[test]
fn a_job_frozen_past_freeze_max_is_killed_once() {
    let mut f = facts(MachineRole::Shared, Mode::Present);
    f.swap_free_mib = SWAP;
    f.now_ms = 1_000_000;
    f.running = vec![
        frozen(
            job("c", Priority::P5, 500, 100, 600, 30.0),
            1_000_000 - 601_000,
        ),
        job("a", Priority::P3, 500, 500, 600, 100.0),
    ];
    // the user's pressure is under the hold target but memory is short: no thaw
    f.avail_mib = 100;
    let c = ctl_in(
        &f,
        State::Freeze {
            reason: over(Signal::MemSomeUser),
            job: id("c"),
            windows: 100,
        },
    );
    let (n, a) = run(&c, &f, Event::Window);
    assert_eq!(
        a.iter()
            .filter(|x| matches!(x, Action::KillPresent { .. }))
            .count(),
        1,
        "{a:?}"
    );
    assert!(a.contains(&Action::KillPresent { job: id("c") }), "{a:?}");
    let (_, a) = run(&n, &f, Event::Window);
    assert!(
        !a.iter().any(|x| matches!(x, Action::KillPresent { .. })),
        "once: {a:?}"
    );
}

#[test]
fn slow_escalates_to_shed_only_on_the_others_after_four_windows() {
    let mut f = facts(MachineRole::Shared, Mode::Away);
    f.avail_mib = 900;
    let mut a = job("a", Priority::P5, 2000, 2000, 2500, 10.0);
    a.slowed = true;
    f.running = vec![a, job("b", Priority::P4, 500, 500, 600, 100.0)];
    press(&mut f, Signal::MemSomeSystem, 6.0);
    f.pressure.per_job_mem_some.insert(id("b"), 30.0);
    let mut c = ctl_in(
        &f,
        State::Slow {
            reason: over(Signal::MemSomeSystem),
            windows: 3,
        },
    );
    c.slowed = vec![id("a")];
    let (_, acts) = run(&c, &f, Event::Window);
    assert!(
        acts.contains(&Action::Shed { job: id("a") }),
        "after four windows: {acts:?}"
    );
    // fewer than four windows: no shed
    let early = Ctl {
        state: State::Slow {
            reason: over(Signal::MemSomeSystem),
            windows: 1,
        },
        ..c.clone()
    };
    let (_, acts) = run(&early, &f, Event::Window);
    assert!(
        !acts.iter().any(|x| matches!(x, Action::Shed { .. })),
        "{acts:?}"
    );
    // the memory is free again and the jobs still stall (they read page cache again): never an escalation, and the slow
    // itself is undone (the design, 5.3.5)
    f.avail_mib = 20_000;
    f.pressure.per_job_mem_some.insert(id("a"), 90.0);
    let mut late = c.clone();
    let mut undone = false;
    for _ in 0..10 {
        let (n, acts) = run(&late, &f, Event::Window);
        assert!(
            !acts.iter().any(|x| matches!(x, Action::Shed { .. })),
            "{acts:?}"
        );
        undone |= acts.contains(&Action::Unslow { job: id("a") });
        late = n;
    }
    assert!(undone, "a slow stays with memory free");
    assert!(
        !matches!(late.state, State::Slow { .. }),
        "{:?}",
        late.state
    );
}

#[test]
fn a_slow_is_undone_in_reverse_after_two_windows_under() {
    let mut f = facts(MachineRole::Shared, Mode::Away);
    let mut a = job("a", Priority::P5, 500, 500, 600, 10.0);
    let mut b = job("b", Priority::P4, 500, 500, 600, 10.0);
    a.slowed = true;
    b.slowed = true;
    f.running = vec![a, b];
    let mut c = ctl_in(
        &f,
        State::Slow {
            reason: over(Signal::MemSomeSystem),
            windows: 5,
        },
    );
    c.slowed = vec![id("a"), id("b")];
    c.under_windows = 0;
    let (c1, acts) = run(&c, &f, Event::Window);
    assert!(
        acts.is_empty() || !acts.iter().any(|x| matches!(x, Action::Unslow { .. })),
        "{acts:?}"
    );
    assert_eq!(c1.under_windows, 1);
    let (c2, acts) = run(&c1, &f, Event::Window);
    assert!(
        acts.contains(&Action::Unslow { job: id("b") }),
        "reverse order: {acts:?}"
    );
    f.running[1].slowed = false;
    let (c3, acts) = run(&c2, &f, Event::Window);
    assert!(acts.contains(&Action::Unslow { job: id("a") }), "{acts:?}");
    assert!(c3.slowed.is_empty());
    assert!(!matches!(c3.state, State::Slow { .. }), "{:?}", c3.state);
}

/// The fault of the installed c41 (2026-12-20, desktop): one slowed build stalls on memory in its slice (93 %), the whole
/// system's memory some reads 81 % from that stall alone, and 19 GB are free. A slow ends after two windows with memory
/// free, whatever the job's own stall, and the system's own file holds no start.
#[test]
fn a_slow_ends_while_memory_is_free_whatever_the_jobs_stall() {
    let mut f = facts(MachineRole::Dedicated, Mode::Away);
    f.avail_mib = 19_400;
    let mut a = job("a", Priority::P3, 8000, 8859, 8000, 300.0);
    a.slowed = true;
    f.running = vec![a];
    press(&mut f, Signal::MemSomeSystem, 81.0);
    f.pressure.per_job_mem_some.insert(id("a"), 93.0);
    f.next = Some(Next {
        min_mib: 0,
        job: id("next"),
        est: est(2000),
    });
    f.waiting = true;
    let mut c = ctl_in(
        &f,
        State::Slow {
            reason: over(Signal::MemSomeSystem),
            windows: 5,
        },
    );
    c.slowed = vec![id("a")];
    let (c1, a1) = run(&c, &f, Event::Window);
    let (c2, a2) = run(&c1, &f, Event::Window);
    assert!(
        a1.iter()
            .chain(&a2)
            .any(|x| *x == Action::Unslow { job: id("a") }),
        "the slow stays: {a1:?} {a2:?}"
    );
    assert!(c2.slowed.is_empty() && !matches!(c2.state, State::Slow { .. }));
    // the job no longer stalls: the next look starts the waiting job, though the system's file still reads 81 %
    f.running[0].slowed = false;
    f.pressure.per_job_mem_some.clear();
    let (c2, _) = run(&c2, &f, Event::Window);
    assert!(
        !matches!(
            c2.state,
            State::Hold(Reason::Over {
                signal: Signal::MemSomeSystem,
                ..
            })
        ),
        "the system's own file holds every start: {:?}",
        c2.state
    );
}

/// [D] (H2 of the 2026-12-21 audit, approved by the user) the token total is the free cores at once: our own jobs' CPU
/// pressure never halves it, it does not climb by one per window, and present mode keeps the user's threads (8 - 4).
#[test]
fn tokens_follow_the_free_cores() {
    let mut f = facts(MachineRole::Dedicated, Mode::Away);
    let mut j = job("a", Priority::P3, 500, 500, 600, 10.0);
    j.est.par_peak = Some(8);
    f.running = vec![j];
    let mut c = ctl_in(&f, State::Fill);
    c.tokens = 1;
    press(&mut f, Signal::CpuSomeWork, 95.0);
    let (n, a) = run(&c, &f, Event::Window);
    assert!(a.contains(&Action::Tokens { total: 8 }), "{a:?}");
    assert_eq!(n.tokens, 8);
    // present: the cores less the user's reserve threads, on the first look, not one window later
    let mut p = facts(MachineRole::Shared, Mode::Present);
    p.running = f.running.clone();
    let cp = ctl_in(&p, State::Fill);
    let (n, a) = run(&cp, &p, Event::JobEnded(id("x")));
    assert!(a.contains(&Action::Tokens { total: 4 }), "{a:?}");
    let (_, a) = run(&n, &p, Event::Window);
    assert!(
        !a.iter().any(|x| matches!(x, Action::Tokens { .. })),
        "no change, no action: {a:?}"
    );
}

/// [D] (H3 of the 2026-12-21 audit, approved by the user) on a dedicated runner CPU pressure never holds a start; a
/// shared machine's still does.
#[test]
fn cpu_pressure_never_holds_a_start_on_a_dedicated_runner() {
    for role in [MachineRole::Dedicated, MachineRole::Shared] {
        let mut f = facts(role, Mode::Away);
        f.next = Some(Next {
            min_mib: 0,
            job: id("n"),
            est: est(500),
        });
        press(&mut f, Signal::CpuSomeWork, 90.0);
        let c = ctl_in(&f, State::Fill);
        let (_, a) = run(&c, &f, Event::Window);
        let want = usize::from(role == MachineRole::Dedicated);
        assert_eq!(pulls(&a), want, "{role:?}: {a:?}");
    }
}

/// [D] (M1 of the 2026-12-21 audit, the manager's call) the runner's `--io-pct` is the IO hold target of a dedicated
/// runner: with 35, an IO pressure of 20 % does not hold a start; over 35 it does (a job of ours runs: the IO hold holds
/// nothing on a machine where none does).
#[test]
fn the_io_pct_is_the_dedicated_io_hold() {
    let mut f = facts(MachineRole::Dedicated, Mode::Away);
    f.running = vec![job("a", Priority::P3, 500, 500, 600, 10.0)];
    f.next = Some(Next {
        min_mib: 0,
        job: id("n"),
        est: est(500),
    });
    let tg = spec_targets().with_io_pct(Some(35.0));
    let c = ctl_in(&f, State::Fill);
    press(&mut f, Signal::IoFullSystem, 20.0);
    let (_, a) = step(&c, &f, &Event::Window, &tg, &SizingSettings::default());
    assert_eq!(pulls(&a), 1, "{a:?}");
    press(&mut f, Signal::IoFullSystem, 40.0);
    let (_, a) = step(&c, &f, &Event::Window, &tg, &SizingSettings::default());
    assert_eq!(pulls(&a), 0, "{a:?}");
}

#[test]
fn a_mode_change_writes_weights_and_tokens_only() {
    let mut f = facts(MachineRole::Shared, Mode::Present);
    f.running = vec![job("a", Priority::P3, 500, 500, 600, 10.0)];
    f.next = Some(Next {
        min_mib: 0,
        job: id("n"),
        est: est(100),
    });
    let c = ctl_in(&f, State::Fill);
    let (n, a) = run(&c, &f, Event::Presence(Mode::Present));
    assert!(
        a.contains(&Action::RunnerWeights { cpu: 1, io: 1 }),
        "{a:?}"
    );
    assert!(a.contains(&Action::Tokens { total: 4 }), "{a:?}");
    assert_eq!(n.state, State::Hold(Reason::ModeChange));
    assert!(
        !a.iter().any(|x| matches!(
            x,
            Action::Slow { .. }
                | Action::Shed { .. }
                | Action::Freeze { .. }
                | Action::KillPresent { .. }
                | Action::Pull { .. }
        )),
        "{a:?}"
    );
    // back to away: the weights are 100, and a frozen job thaws when memory allows
    let mut g = facts(MachineRole::Shared, Mode::Away);
    g.running = vec![frozen(job("c", Priority::P5, 500, 100, 600, 30.0), 50_000)];
    let (n, a) = run(&n, &g, Event::Presence(Mode::Away));
    assert!(
        a.contains(&Action::RunnerWeights { cpu: 100, io: 100 }),
        "{a:?}"
    );
    assert!(a.contains(&Action::Thaw { job: id("c") }), "{a:?}");
    // the change holds one window, as each change does; the thaw does not end it
    assert_eq!(n.state, State::Hold(Reason::ModeChange));
}

#[test]
fn the_re_read_arms_only_while_not_fill_and_a_job_waits() {
    let mut f = facts(MachineRole::Shared, Mode::Away);
    f.waiting = true;
    f.next = Some(Next {
        min_mib: 0,
        job: id("n"),
        est: est(40_000),
    });
    let c = ctl_in(&f, State::Fill);
    let (n, a) = run(&c, &f, Event::Window);
    let arms = a
        .iter()
        .filter(|x| matches!(x, Action::ArmReRead { .. }))
        .count();
    assert_eq!(arms, 1, "not Fill and a job waits: {a:?}");
    assert!(a.contains(&Action::ArmReRead { at_ms: 102_000 }));
    assert_eq!(n.reread_at_ms, Some(102_000));
    // a look that is no window (a refusal's read): one armed already, none more
    let (same, a) = run(&n, &f, Event::JobWaiting);
    assert!(
        !a.iter().any(|x| matches!(x, Action::ArmReRead { .. })),
        "{a:?}"
    );
    assert_eq!(same.reread_at_ms, Some(102_000));
    // none armed: that look arms one, or a refused job on an idle runner (no window comes) would wait for ever
    let unarmed = Ctl {
        reread_at_ms: None,
        ..n.clone()
    };
    let (armed, a) = run(&unarmed, &f, Event::JobWaiting);
    assert!(
        a.iter().any(|x| matches!(x, Action::ArmReRead { .. })),
        "{a:?}"
    );
    assert!(armed.reread_at_ms.is_some());
    // no job waits: disarm
    f.waiting = false;
    let (m, a) = run(&n, &f, Event::Window);
    assert!(a.contains(&Action::DisarmReRead), "{a:?}");
    assert!(!a.iter().any(|x| matches!(x, Action::ArmReRead { .. })));
    assert_eq!(m.reread_at_ms, None);
    // Fill: no re-read
    let mut g = facts(MachineRole::Shared, Mode::Away);
    g.waiting = true;
    let (m, a) = run(&ctl_in(&g, State::Fill), &g, Event::Window);
    assert_eq!(m.state, State::Fill);
    assert!(
        !a.iter()
            .any(|x| matches!(x, Action::ArmReRead { .. } | Action::DisarmReRead)),
        "{a:?}"
    );
}

#[test]
fn a_job_waiting_event_pulls_at_once_in_fill() {
    let mut f = facts(MachineRole::Shared, Mode::Away);
    f.waiting = true;
    f.next = Some(Next {
        min_mib: 0,
        job: id("n"),
        est: est(500),
    });
    let (_, a) = run(&ctl_in(&f, State::Fill), &f, Event::JobWaiting);
    assert_eq!(pulls(&a), 1, "{a:?}");
}

#[test]
fn the_draining_head_blocks_other_pulls() {
    let mut f = facts(MachineRole::Shared, Mode::Away);
    f.head = Some(Head {
        job: id("h"),
        est: est(30_000),
        drain_here: true,
    });
    f.next = Some(Next {
        min_mib: 0,
        job: id("small"),
        est: est(500),
    });
    let (n, a) = run(&ctl_in(&f, State::Fill), &f, Event::Window);
    assert_eq!(n.state, State::Hold(Reason::Drain { head: id("h") }));
    assert_eq!(pulls(&a), 0, "{a:?}");
    // the head fits: the runner pulls (the hub gives the head)
    f.head.as_mut().unwrap().est = est(12_000);
    let (n, a) = run(&ctl_in(&f, State::Fill), &f, Event::Window);
    assert_eq!(pulls(&a), 1, "{a:?}");
    assert_eq!(n.state, State::Fill);
    // not drain_here: the small job starts
    f.head.as_mut().unwrap().drain_here = false;
    f.head.as_mut().unwrap().est = est(30_000);
    let (_, a) = run(&ctl_in(&f, State::Fill), &f, Event::Window);
    assert_eq!(pulls(&a), 1, "{a:?}");
}

/// The state frame among ACTS.
fn sent(a: &[Action]) -> StateFrame {
    a.iter()
        .find_map(|x| match x {
            Action::Send(fr) => Some(fr.clone()),
            _ => None,
        })
        .expect("a state frame")
}

/// [D] (the installed c42, 2026-12-21: a held 13.9 GB head, three smaller jobs waiting, nothing started; backfill
/// approved by the user 2026-12-21) a runner that drains for a head that does not fit says a backfill window: the head's
/// room exists when the running job ends by its estimate (30 s), with the spare room then. A job backfills when it
/// ends before then or its room is spare then; a job with no estimate never does; every other job is still held.
#[test]
fn a_draining_runner_backfills_jobs_that_never_delay_the_head() {
    let mut f = facts(MachineRole::Dedicated, Mode::Away);
    f.avail_mib = 14_000;
    // one running job: need and peak at its p95 (it owes nothing), 30 s of its wall_p95 left
    let mut a = job("a", Priority::P3, 8000, 8000, 8000, 30.0);
    a.peak_mib = 8000;
    f.running = vec![a];
    f.head = Some(Head {
        job: id("h"),
        est: est(13_900),
        drain_here: true,
    });
    let (n, acts) = run(&ctl_in(&f, State::Fill), &f, Event::Window);
    assert_eq!(n.state, State::Hold(Reason::Drain { head: id("h") }));
    let fr = sent(&acts);
    // the head's need in the one formula: 13 900 and its cache margin (1390)
    let need = 13_900 + 1390;
    let room = fr.free_for_jobs_mib + 8000;
    assert!(
        fr.free_for_jobs_mib <= need,
        "the head does not fit now: {fr:?}"
    );
    assert_eq!(
        fr.backfill,
        Some(Backfill {
            before_s: 30,
            spare_mib: (room - need - 1) as u64,
        }),
        "{fr:?}"
    );
    assert!(fr.takes_pulls(), "a draining runner with a window pulls");
    let short = KeyEstimate {
        wall_p95_s: Some(20.0),
        ..est(4000)
    };
    let long_small = KeyEstimate {
        wall_p95_s: Some(600.0),
        ..est(100)
    };
    let long_big = KeyEstimate {
        wall_p95_s: Some(600.0),
        ..est(fr.backfill.unwrap().spare_mib + 1)
    };
    assert!(may_backfill(&short, &fr), "ends before the head can start");
    assert!(may_backfill(&long_small, &fr), "its room is spare then");
    assert!(!may_backfill(&long_big, &fr), "it would delay the head");
    assert!(!may_backfill(&no_rows(), &fr), "no estimate: never");
    let p3 = Priority::P3;
    assert_eq!(holds_for(&fr, &id("s"), p3, &short, true), None);
    assert_eq!(
        holds_for(&fr, &id("b"), p3, &long_big, true),
        Some(Reason::Drain { head: id("h") })
    );
    assert_eq!(
        holds_for(&fr, &id("h"), p3, &est(13_900), true),
        None,
        "the head itself"
    );
    // no running job gives room back: no window, and only the head may start
    f.running.clear();
    f.avail_mib = 10_000;
    let (_, acts) = run(&ctl_in(&f, State::Fill), &f, Event::Window);
    let fr = sent(&acts);
    assert_eq!(fr.backfill, None, "{fr:?}");
    assert!(!fr.takes_pulls());
}

#[test]
fn start_takes_the_slowed_and_frozen_jobs_from_the_facts() {
    let mut f = facts(MachineRole::Shared, Mode::Away);
    f.running = vec![job("a", Priority::P3, 500, 500, 600, 10.0)];
    let c = Ctl::start(&f);
    assert_eq!(c.state, State::Hold(Reason::ModeChange));
    assert!(c.slowed.is_empty());
    assert_eq!(c.tokens, 8);
    let mut s = job("s", Priority::P3, 500, 500, 600, 10.0);
    s.slowed = true;
    f.running.push(s);
    let c = Ctl::start(&f);
    assert_eq!(c.slowed, vec![id("s")]);
    assert!(
        matches!(
            c.state,
            State::Slow {
                reason: Reason::ModeChange,
                windows: 0
            }
        ),
        "{:?}",
        c.state
    );
    f.running
        .push(frozen(job("z", Priority::P5, 500, 100, 600, 30.0), 5000));
    let c = Ctl::start(&f);
    assert!(
        matches!(&c.state, State::Freeze { job, .. } if *job == id("z")),
        "{:?}",
        c.state
    );
}

#[test]
fn without_pressure_files_the_controller_never_sheds() {
    let mut f = facts(MachineRole::Shared, Mode::Away);
    f.avail_mib = 900;
    f.running = vec![job("a", Priority::P3, 500, 500, 600, 10.0)];
    press(&mut f, Signal::MemFullWork, 50.0);
    let (_, a) = run(&ctl_in(&f, State::Fill), &f, Event::Window);
    assert!(a.contains(&Action::Shed { job: id("a") }), "{a:?}");
    f.psi = false;
    let (_, a) = run(&ctl_in(&f, State::Fill), &f, Event::Window);
    assert!(
        !a.iter().any(|x| matches!(
            x,
            Action::Shed { .. } | Action::Freeze { .. } | Action::KillPresent { .. }
        )),
        "{a:?}"
    );
    // the platform's signal (carried as memory some of the system) still holds and slows, with memory free too: it is the
    // machine's own word that memory is short
    f.avail_mib = 20_000;
    press(&mut f, Signal::MemSomeSystem, 6.0);
    let (n, a) = run(&ctl_in(&f, State::Fill), &f, Event::Window);
    assert!(a.contains(&Action::Slow { job: id("a") }), "{a:?}");
    assert!(matches!(n.state, State::Slow { .. }));
    // and with room, the start rule works on the estimates alone
    let mut g = facts(MachineRole::Shared, Mode::Away);
    g.psi = false;
    g.next = Some(Next {
        min_mib: 0,
        job: id("n"),
        est: est(500),
    });
    let (_, a) = run(&ctl_in(&g, State::Fill), &g, Event::Window);
    assert_eq!(pulls(&a), 1);
}

/// A Mac's facts at critical memory: no pressure file, the machine's level as the shell gives it.
fn critical(role: MachineRole, mode: Mode) -> Facts {
    let mut f = facts(role, mode);
    f.psi = false;
    f.running = vec![
        job("a", Priority::P3, 800, 800, 900, 100.0),
        job("b", Priority::P5, 800, 800, 900, 50.0),
        job("c", Priority::P5, 800, 800, 900, 10.0),
    ];
    press(&mut f, Signal::MemSomeSystem, 20.0);
    press(&mut f, Signal::MemCritical, 20.0);
    f
}

fn ends_a_job(a: &[Action]) -> Vec<&Action> {
    a.iter()
        .filter(|x| {
            matches!(
                x,
                Action::Shed { .. } | Action::KillPresent { .. } | Action::Freeze { .. }
            )
        })
        .collect()
}

/// [D] (a Mac at critical memory, c60) A Mac can neither slow nor freeze a job, and has no pressure file: at critical the
/// lowest priority, youngest job is shed (away, dedicated) or killed by the one-job rule (present, with swap or not).
#[test]
fn critical_memory_ends_one_job_with_no_pressure_file() {
    for (role, mode) in [
        (MachineRole::Shared, Mode::Away),
        (MachineRole::Dedicated, Mode::Away),
    ] {
        let f = critical(role, mode);
        let (n, a) = run(&ctl_in(&f, State::Fill), &f, Event::Window);
        assert_eq!(ends_a_job(&a), [&Action::Shed { job: id("c") }], "{a:?}");
        assert!(matches!(n.state, State::Shed { .. }), "{:?}", n.state);
    }
    for swap in [false, true] {
        let mut f = critical(MachineRole::Shared, Mode::Present);
        f.swap_free_mib = if swap { SWAP } else { 0 };
        let (n, a) = run(&ctl_in(&f, State::Fill), &f, Event::Window);
        assert_eq!(
            ends_a_job(&a),
            [&Action::KillPresent { job: id("c") }],
            "swap {swap}: {a:?}"
        );
        assert!(matches!(n.state, State::Shed { .. }), "{:?}", n.state);
    }
}

/// [D] A warning ends no job; one job ends for each window, and a protected job none at all.
#[test]
fn critical_memory_ends_one_job_each_window_and_no_protected_one() {
    let mut warned = critical(MachineRole::Shared, Mode::Away);
    warned.pressure = Pressure::default();
    press(&mut warned, Signal::MemSomeSystem, 3.0);
    let (_, a) = run(&ctl_in(&warned, State::Fill), &warned, Event::Window);
    assert!(ends_a_job(&a).is_empty(), "{a:?}");

    let mut f = critical(MachineRole::Shared, Mode::Away);
    let (n, a) = run(&ctl_in(&f, State::Fill), &f, Event::Window);
    assert_eq!(ends_a_job(&a), [&Action::Shed { job: id("c") }]);
    f.running.retain(|r| r.job != id("c"));
    // an event that closes no window ends nothing
    let (n, a) = run(&n, &f, Event::Killed(id("c")));
    assert!(ends_a_job(&a).is_empty(), "{a:?}");
    // the window after a kill says nothing of its effect yet
    f.now_ms += WINDOW_MS;
    let (n, a) = run(&n, &f, Event::Window);
    assert!(ends_a_job(&a).is_empty(), "{a:?}");
    // still critical one window later: the next job
    f.now_ms += WINDOW_MS;
    let (_, a) = run(&n, &f, Event::Window);
    assert_eq!(ends_a_job(&a), [&Action::Shed { job: id("b") }], "{a:?}");

    for mode in [Mode::Away, Mode::Present] {
        let mut only = critical(MachineRole::Shared, mode);
        only.running.truncate(1);
        only.running[0].est.protected = true;
        let (_, a) = run(&ctl_in(&only, State::Fill), &only, Event::Window);
        assert!(ends_a_job(&a).is_empty(), "{mode:?}: {a:?}");
    }
}

/// [D] The system needs time to take a stopped job's memory back and to say its new level: while the job that was ended
/// for critical memory still runs, it is asked again each window and no other is; one window after it is gone the next
/// may go.
#[test]
fn critical_memory_waits_for_the_ended_job_to_be_gone() {
    let mut f = critical(MachineRole::Shared, Mode::Away);
    let (mut n, a) = run(&ctl_in(&f, State::Fill), &f, Event::Window);
    assert_eq!(ends_a_job(&a), [&Action::Shed { job: id("c") }]);
    for _ in 0..3 {
        f.now_ms += WINDOW_MS;
        let (next, a) = run(&n, &f, Event::Window);
        assert_eq!(ends_a_job(&a), [&Action::Shed { job: id("c") }], "{a:?}");
        n = next;
    }
    f.running.retain(|r| r.job != id("c"));
    f.now_ms += WINDOW_MS;
    let (n, a) = run(&n, &f, Event::Window);
    assert!(ends_a_job(&a).is_empty(), "{a:?}");
    f.now_ms += WINDOW_MS;
    let (_, a) = run(&n, &f, Event::Window);
    assert_eq!(ends_a_job(&a), [&Action::Shed { job: id("b") }], "{a:?}");
}

/// [D] A job that does not end after four windows is named once, and the next job is ended though the first still runs;
/// the first is not asked again.
#[test]
fn critical_memory_goes_on_past_a_job_that_does_not_end() {
    let mut f = critical(MachineRole::Shared, Mode::Away);
    let (mut n, _) = run(&ctl_in(&f, State::Fill), &f, Event::Window);
    for _ in 0..3 {
        f.now_ms += WINDOW_MS;
        n = run(&n, &f, Event::Window).0;
    }
    f.now_ms += WINDOW_MS;
    let (mut n, a) = run(&n, &f, Event::Window);
    assert!(a.contains(&Action::Unended { job: id("c") }), "{a:?}");
    assert_eq!(ends_a_job(&a), [&Action::Shed { job: id("b") }], "{a:?}");
    for _ in 0..3 {
        f.now_ms += WINDOW_MS;
        let (next, a) = run(&n, &f, Event::Window);
        assert_eq!(ends_a_job(&a), [&Action::Shed { job: id("b") }], "{a:?}");
        n = next;
    }
}

#[test]
fn a_dedicated_machine_is_always_away() {
    let mut f = facts(MachineRole::Dedicated, Mode::Present);
    f.avail_mib = 900;
    f.running = vec![job("a", Priority::P3, 500, 500, 600, 10.0)];
    press(&mut f, Signal::MemFullWork, 25.0);
    let (_, a) = run(&ctl_in(&f, State::Fill), &f, Event::Window);
    assert!(a.contains(&Action::Shed { job: id("a") }), "{a:?}");
    assert!(
        !a.iter()
            .any(|x| matches!(x, Action::Freeze { .. } | Action::KillPresent { .. }))
    );
    let (_, a) = run(
        &ctl_in(&f, State::Fill),
        &f,
        Event::Role(MachineRole::Dedicated),
    );
    assert!(
        a.contains(&Action::RunnerWeights { cpu: 100, io: 100 }),
        "{a:?}"
    );
}

#[test]
fn a_contention_oom_holds_one_window() {
    let mut f = facts(MachineRole::Shared, Mode::Away);
    f.next = Some(Next {
        min_mib: 0,
        job: id("n"),
        est: est(500),
    });
    let c = ctl_in(&f, State::Fill);
    let (n, a) = run(&c, &f, Event::WorkEvents { oom_grew: true });
    assert_eq!(n.state, State::Hold(Reason::ContentionOom));
    assert_eq!(pulls(&a), 0, "{a:?}");
    let (n, a) = run(&n, &f, Event::Window);
    assert_eq!(pulls(&a), 1, "{a:?}");
    assert_eq!(n.state, State::Fill);
}

#[test]
fn a_frame_goes_out_only_on_change() {
    let mut f = facts(MachineRole::Shared, Mode::Away);
    let c = ctl_in(&f, State::Fill);
    let (c1, a) = run(&c, &f, Event::Window);
    let sent = a.iter().filter(|x| matches!(x, Action::Send(_))).count();
    assert_eq!(sent, 1, "{a:?}");
    let (c2, a) = run(&c1, &f, Event::Window);
    assert!(!a.iter().any(|x| matches!(x, Action::Send(_))), "{a:?}");
    f.mode = Mode::Present;
    let (_, a) = run(&c2, &f, Event::Presence(Mode::Present));
    assert!(a.iter().any(|x| matches!(x, Action::Send(_))), "{a:?}");
}

// The priority room (docs/specs/drgnx/2026-12-20-priority-room-design.md): a waiting urgent or gate head gets room from
// running jobs of a lower priority, slowed first, then frozen; priority never kills.

/// The hub's head that waits for room: priority PRIO, 15 000 MiB.
fn head_of(prio: Priority) -> Option<RoomHead> {
    Some(RoomHead {
        prio,
        need_mib: 15_000,
    })
}

/// A controller in `Fill` that heard the hub's head of PRIO.
fn room_ctl(f: &Facts, prio: Priority) -> Ctl {
    Ctl {
        room_head: head_of(prio),
        ..ctl_in(f, State::Fill)
    }
}

/// A shared machine, away, with swap, where the job offered (the head) needs 15 000 MiB: 17 000 MiB available, so
/// 14 440 MiB are free for jobs, short of 15 000 + 1500. Three jobs run: `a` (P5, the youngest, 4000 MiB), `b` (P5,
/// 3000 MiB) and `c` (P3, 2000 MiB).
fn room_facts() -> Facts {
    let mut f = facts(MachineRole::Shared, Mode::Away);
    f.swap_free_mib = SWAP;
    f.avail_mib = 17_000;
    f.running = vec![
        job("a", Priority::P5, 4000, 4000, 4000, 10.0),
        job("b", Priority::P5, 3000, 3000, 3000, 30.0),
        job("c", Priority::P3, 2000, 2000, 2000, 50.0),
    ];
    for r in &mut f.running {
        // long jobs: none is near its end, and none still owes growth
        r.est.wall_p50_s = Some(600.0);
        r.est.wall_p95_s = Some(5.0);
    }
    f.next = Some(Next {
        min_mib: 0,
        job: id("head"),
        est: est(15_000),
    });
    f.waiting = true;
    f
}

/// A job frozen for a P1 head at SINCE_MS.
fn prio_frozen(j: Running, since_ms: u64) -> Running {
    let mut j = frozen(j, since_ms);
    j.frozen_for = Some(Priority::P1);
    j
}

fn room_acts(a: &[Action]) -> Vec<&Action> {
    a.iter()
        .filter(|x| {
            matches!(
                x,
                Action::Slow { .. }
                    | Action::Freeze { .. }
                    | Action::Shed { .. }
                    | Action::KillPresent { .. }
            )
        })
        .collect()
}

#[test]
fn an_author_or_background_head_takes_no_room() {
    for p in [Priority::P3, Priority::P5] {
        let f = room_facts();
        let (n, a) = run(&room_ctl(&f, p), &f, Event::Window);
        assert!(room_acts(&a).is_empty(), "{p:?}: {a:?}");
        assert!(
            matches!(n.state, State::Hold(Reason::NoFit { .. })),
            "{:?}",
            n.state
        );
    }
}

#[test]
fn a_head_of_equal_or_lower_priority_slows_and_freezes_nothing() {
    let mut f = room_facts();
    for r in &mut f.running {
        r.priority = Priority::P2;
    }
    let (_, a) = run(&room_ctl(&f, Priority::P2), &f, Event::Window);
    assert!(room_acts(&a).is_empty(), "{a:?}");
}

#[test]
fn an_urgent_head_slows_the_youngest_lowest_job_first() {
    let f = room_facts();
    // the hub's `job waiting` with the head: the event writes the head into the state and acts at once
    let (n, a) = run(
        &ctl_in(&f, State::Fill),
        &f,
        Event::Head(head_of(Priority::P1)),
    );
    assert_eq!(n.room_head, head_of(Priority::P1));
    assert_eq!(room_acts(&a), vec![&Action::Slow { job: id("a") }], "{a:?}");
    assert_eq!(
        n.state,
        State::Slow {
            reason: Reason::PriorityRoom { prio: Priority::P1 },
            windows: 0
        }
    );
    assert_eq!(n.slowed, vec![id("a")]);
    assert_eq!(pulls(&a), 0);
}

#[test]
fn the_freeze_follows_a_window_that_still_finds_no_room() {
    let mut f = room_facts();
    let (n, _) = run(&room_ctl(&f, Priority::P1), &f, Event::Window);
    f.running[0].slowed = true;
    // the same window: no second stage yet
    let (n1, a) = run(&n, &f, Event::JobWaiting);
    assert!(room_acts(&a).is_empty(), "{a:?}");
    // one window later the head still does not fit: the first job of the rank is frozen, for the head
    f.now_ms += WINDOW_MS;
    let (n2, a) = run(&n1, &f, Event::Window);
    assert_eq!(
        room_acts(&a),
        vec![&Action::Freeze {
            job: id("a"),
            reclaim_mib: 4000,
            for_prio: Some(Priority::P1),
            disk_mbs: None,
        }],
        "{a:?}"
    );
    assert!(
        matches!(
            n2.state,
            State::Freeze {
                reason: Reason::PriorityRoom { prio: Priority::P1 },
                ..
            }
        ),
        "{:?}",
        n2.state
    );
}

/// The room of `room_facts` after its freeze of `a` for a P1 head: the controller, and the facts one window after the
/// freeze with `a` frozen (as `serve` says it) and FREED MiB more available (what the freeze and its reclaim truly freed).
fn room_after_freeze(freed: u64) -> (Ctl, Facts) {
    let mut f = room_facts();
    let (n, _) = run(&room_ctl(&f, Priority::P1), &f, Event::Window);
    f.running[0].slowed = true;
    f.now_ms += WINDOW_MS;
    let (n, a) = run(&n, &f, Event::Window);
    assert!(
        a.iter()
            .any(|x| matches!(x, Action::Freeze { job, .. } if *job == id("a"))),
        "{a:?}"
    );
    let since = f.now_ms;
    f.running[0] = prio_frozen(f.running[0].clone(), since);
    f.now_ms += WINDOW_MS;
    f.avail_mib += freed;
    (n, f)
}

/// [D] (the freeze hang of 2026-12-21; choice A, the user 2026-12-21) A freeze that frees nothing (no swap taken, its
/// reclaim moved nothing) is seen one window later by the free memory that did not rise: the room thaws its frozen job
/// and ends at once; it freezes nothing more, and nothing waits for `freeze-max`.
#[test]
fn a_room_whose_freeze_frees_nothing_thaws_and_ends_one_window_later() {
    let (n, f) = room_after_freeze(0);
    let (n2, a) = run(&n, &f, Event::Window);
    assert!(a.contains(&Action::Thaw { job: id("a") }), "{a:?}");
    assert!(
        !a.iter().any(|x| matches!(x, Action::Freeze { .. })),
        "{a:?}"
    );
    assert_eq!(n2.room, None);
    assert!(
        !matches!(
            n2.state,
            State::Freeze { .. }
                | State::Slow {
                    reason: Reason::PriorityRoom { .. },
                    ..
                }
        ),
        "{:?}",
        n2.state
    );
    assert!(
        cool_of(&a, "a").is_some_and(|t| t > f.now_ms),
        "a thaw starts its cooldown: {a:?}"
    );
}

/// [D] (choice A) A freeze whose memory truly left (the free memory rose) keeps its job frozen: the room goes on.
#[test]
fn a_room_whose_freeze_freed_memory_keeps_it() {
    let (n, f) = room_after_freeze(2000);
    let (_, a) = run(&n, &f, Event::Window);
    assert!(!a.contains(&Action::Thaw { job: id("a") }), "{a:?}");
}

/// [D] (the freeze hang of 2026-12-21) A freeze the platform refused (`serve` undid the job's record): its job goes into
/// its cooldown, no state names it frozen, and the room's next stage freezes another candidate, never it again.
#[test]
fn a_refused_freeze_puts_its_job_in_cooldown_and_the_room_moves_on() {
    let mut f = room_facts();
    let (n, _) = run(&room_ctl(&f, Priority::P1), &f, Event::Window);
    f.running[0].slowed = true;
    f.now_ms += WINDOW_MS;
    let (n, _) = run(&n, &f, Event::Window);
    // `a` is not frozen: the facts say it runs
    let (n2, a) = run(&n, &f, Event::FreezeFailed(id("a")));
    let until = cool_of(&a, "a").expect("a cooldown");
    assert!(until > f.now_ms, "{a:?}");
    assert!(
        !a.iter()
            .any(|x| matches!(x, Action::Freeze { job, .. } if *job == id("a"))),
        "not again in the same step: {a:?}"
    );
    // `serve` wrote it in the record: the facts carry it
    f.running[0].cool_until_ms = until;
    assert!(
        !matches!(&n2.state, State::Freeze { job, .. } if *job == id("a")),
        "{:?}",
        n2.state
    );
    f.now_ms += WINDOW_MS;
    let (_, a) = run(&n2, &f, Event::Window);
    assert!(
        !a.iter()
            .any(|x| matches!(x, Action::Freeze { job, .. } if *job == id("a"))),
        "{a:?}"
    );
}

#[test]
fn no_freeze_when_candidates_cannot_free_the_head_need() {
    let mut f = room_facts();
    // 1000 + 500 + 300 MiB is short of the 2060 MiB the head lacks
    for (r, need) in f.running.iter_mut().zip([1000, 500, 300]) {
        r.need_mib = need;
        r.current_mib = need;
    }
    let (_, a) = run(&room_ctl(&f, Priority::P1), &f, Event::Window);
    assert!(room_acts(&a).is_empty(), "{a:?}");
}

#[test]
fn no_freeze_without_swap() {
    let mut f = room_facts();
    f.swap_free_mib = 0;
    let (_, a) = run(&room_ctl(&f, Priority::P1), &f, Event::Window);
    assert!(room_acts(&a).is_empty(), "{a:?}");
}

#[test]
fn a_protected_or_near_end_job_is_never_a_candidate() {
    let mut f = room_facts();
    f.running[0].est.protected = true;
    f.running[1].elapsed_s = 590.0;
    f.running[2].priority = Priority::P1;
    let (_, a) = run(&room_ctl(&f, Priority::P1), &f, Event::Window);
    assert!(room_acts(&a).is_empty(), "{a:?}");
}

#[test]
fn priority_never_kills() {
    // present, a stalled user session, and a job frozen for a head past freeze-max: a pressure freeze would end in the
    // one-job kill; a priority freeze thaws
    let mut f = room_facts();
    f.mode = Mode::Present;
    f.next = None;
    f.running = vec![prio_frozen(
        job("a", Priority::P5, 4000, 4000, 4000, 10.0),
        0,
    )];
    f.now_ms = 700_000;
    press(&mut f, Signal::MemSomeUser, 3.0);
    let c = Ctl {
        state: State::Freeze {
            reason: Reason::PriorityRoom { prio: Priority::P1 },
            job: id("a"),
            windows: 3,
        },
        ..room_ctl(&f, Priority::P1)
    };
    let (_, a) = run(&c, &f, Event::Window);
    assert!(
        !a.iter()
            .any(|x| matches!(x, Action::Shed { .. } | Action::KillPresent { .. })),
        "{a:?}"
    );
    assert!(a.contains(&Action::Thaw { job: id("a") }), "{a:?}");
}

#[test]
fn freeze_max_thaws_a_priority_freeze_and_starts_its_cooldown() {
    let mut f = room_facts();
    f.next = None;
    f.running = vec![prio_frozen(
        job("a", Priority::P5, 4000, 4000, 4000, 10.0),
        0,
    )];
    // frozen past freeze-max (600 s), and the memory is short: it thaws all the same, and nothing kills it
    f.now_ms = 700_000;
    f.avail_mib = 3000;
    f.running[0].freezes = 1;
    let (_, a) = run(&ctl_in(&f, State::Fill), &f, Event::Window);
    assert!(a.contains(&Action::Thaw { job: id("a") }), "{a:?}");
    assert!(
        !a.iter()
            .any(|x| matches!(x, Action::Shed { .. } | Action::KillPresent { .. })),
        "{a:?}"
    );
    assert!(cool_of(&a, "a").is_some_and(|t| t > f.now_ms), "{a:?}");
}

/// The cooldown that actions A give job J (`serve` writes it in the job's record).
fn cool_of(a: &[Action], j: &str) -> Option<u64> {
    a.iter().find_map(|x| match x {
        Action::Cool { job, until_ms } if *job == id(j) => Some(*until_ms),
        _ => None,
    })
}

#[test]
fn a_job_end_thaws_in_reverse_rank_while_the_thaw_rule_holds() {
    // the head started and ended; one priority-frozen job fits back, the second does not
    let mut f = room_facts();
    f.next = None;
    f.running = vec![
        prio_frozen(job("a", Priority::P5, 3000, 3000, 3000, 10.0), 99_000),
        prio_frozen(job("b", Priority::P3, 3000, 3000, 3000, 50.0), 99_000),
    ];
    // 4500 MiB available: room for one 3000 MiB job and its cache margin, not for two
    f.avail_mib = 4500;
    let c = Ctl {
        state: State::Freeze {
            reason: Reason::PriorityRoom { prio: Priority::P1 },
            job: id("a"),
            windows: 2,
        },
        ..ctl_in(&f, State::Fill)
    };
    let (_, acts) = run(&c, &f, Event::JobEnded(id("head")));
    let thaws: Vec<&Action> = acts
        .iter()
        .filter(|x| matches!(x, Action::Thaw { .. }))
        .collect();
    // the reverse of the rank (lowest, youngest first): `b` (P3) was frozen last, so it thaws first
    assert_eq!(thaws, vec![&Action::Thaw { job: id("b") }], "{acts:?}");
}

#[test]
fn a_lower_head_or_no_job_thaws() {
    let mut f = room_facts();
    f.avail_mib = 25_000;
    f.running = vec![prio_frozen(
        job("a", Priority::P5, 1000, 1000, 1000, 10.0),
        99_000,
    )];
    let c = Ctl {
        state: State::Freeze {
            reason: Reason::PriorityRoom { prio: Priority::P1 },
            job: id("a"),
            windows: 2,
        },
        ..room_ctl(&f, Priority::P1)
    };
    let (_, a) = run(&c, &f, Event::Window);
    assert!(
        !a.iter().any(|x| matches!(x, Action::Thaw { .. })),
        "the head still waits: {a:?}"
    );
    // the hub's head is now an author job: the room is no longer owed
    let (n, a) = run(&c, &f, Event::Head(head_of(Priority::P3)));
    assert!(a.contains(&Action::Thaw { job: id("a") }), "{a:?}");
    assert_eq!(n.room, None);
    // no head at all (`no-job`): the same
    let (_, a) = run(&c, &f, Event::Head(None));
    assert!(a.contains(&Action::Thaw { job: id("a") }), "{a:?}");
}

#[test]
fn a_serve_restart_keeps_the_frozen_job_and_drops_the_head() {
    let mut f = room_facts();
    f.avail_mib = 25_000;
    f.running = vec![prio_frozen(
        job("a", Priority::P5, 1000, 1000, 1000, 10.0),
        99_000,
    )];
    let c = Ctl::start(&f);
    assert_eq!(c.room_head, None, "the head is not stored");
    assert!(
        matches!(&c.state, State::Freeze { job, .. } if *job == id("a")),
        "{:?}",
        c.state
    );
    // the hub sends the head again after the hello: the job stays frozen
    let (n, a) = run(&c, &f, Event::Head(head_of(Priority::P1)));
    assert!(!a.iter().any(|x| matches!(x, Action::Thaw { .. })), "{a:?}");
    assert_eq!(n.room_head, head_of(Priority::P1));
}

#[test]
fn the_room_ends_when_the_head_fits_and_unslows_its_jobs() {
    let mut f = room_facts();
    let (n, _) = run(&room_ctl(&f, Priority::P1), &f, Event::Window);
    f.running[0].slowed = true;
    // another job ended: the head fits now
    f.avail_mib = 20_000;
    let (n1, a) = run(&n, &f, Event::JobEnded(id("x")));
    assert_eq!(pulls(&a), 1, "{a:?}");
    assert!(a.contains(&Action::Unslow { job: id("a") }), "{a:?}");
    assert_eq!(n1.room, None);
    assert!(n1.slowed.is_empty());
}

/// [D] (the freeze hang of 2026-12-21) The hold of a priority room is its own wait, with the waiting job's priority, not
/// a busy runner's.
#[test]
fn a_priority_rooms_hold_is_its_own_wait_reason() {
    let r = Reason::PriorityRoom { prio: Priority::P1 };
    assert_eq!(
        r.wait_reason(Mode::Away),
        crate::model::WaitReason::PriorityRoom { prio: 1 }
    );
}

/// [D] (audit D9: one store of the freeze count and the cooldown) A restart of `serve` keeps a job's cooldown: it is in
/// the job's record, and the facts carry it, so the controller that starts again does not freeze that job at once.
#[test]
fn a_restart_keeps_a_jobs_cooldown_from_its_record() {
    let mut g = facts(MachineRole::Shared, Mode::Present);
    g.swap_free_mib = SWAP;
    let mut c = job("c", Priority::P5, 500, 500, 600, 10.0);
    c.freezes = 1;
    c.cool_until_ms = 101_000;
    g.running = vec![job("b", Priority::P4, 500, 500, 600, 20.0), c];
    press(&mut g, Signal::MemSomeUser, 3.0);
    let start = ctl_in(&g, State::Fill);
    let (_, a) = run(&start, &g, Event::Window);
    assert!(
        a.iter()
            .any(|x| matches!(x, Action::Freeze { job, .. } if *job == id("b"))),
        "c cools down: {a:?}"
    );
}

/// [D] (audit D9) A thaw tells `serve` the job's cooldown to write in its record, from the record's own freeze count
/// (the facts'): 2 x 2^(2-1) windows after two freezes.
#[test]
fn a_thaw_tells_serve_the_cooldown_to_record() {
    let mut f = facts(MachineRole::Shared, Mode::Present);
    f.swap_free_mib = SWAP;
    let mut c = frozen(job("c", Priority::P5, 500, 100, 600, 30.0), 50_000);
    c.freezes = 2;
    f.running = vec![c];
    let start = ctl_in(
        &f,
        State::Freeze {
            reason: over(Signal::MemSomeUser),
            job: id("c"),
            windows: 3,
        },
    );
    let (_, a) = run(&start, &f, Event::Window);
    assert!(a.contains(&Action::Thaw { job: id("c") }), "{a:?}");
    assert!(
        a.contains(&Action::Cool {
            job: id("c"),
            until_ms: 100_000 + 4 * 2 * 1000,
        }),
        "{a:?}"
    );
}

/// [D] (audit D9) A thaw the platform refused leaves the job frozen: the state names it frozen again, and the same event
/// asks no second thaw.
#[test]
fn a_refused_thaw_names_the_job_frozen_again() {
    let mut f = facts(MachineRole::Shared, Mode::Present);
    f.swap_free_mib = SWAP;
    f.running = vec![frozen(job("c", Priority::P5, 500, 100, 600, 30.0), 50_000)];
    let c = ctl_in(
        &f,
        State::Slow {
            reason: over(Signal::MemSomeUser),
            windows: 0,
        },
    );
    let (n, a) = run(&c, &f, Event::ThawFailed(id("c")));
    assert!(
        matches!(&n.state, State::Freeze { job, .. } if *job == id("c")),
        "{:?}",
        n.state
    );
    assert!(!a.iter().any(|x| matches!(x, Action::Thaw { .. })), "{a:?}");
}

/// [D] (audit D9) A slow that could not be done leaves no slowed job in the controller; an unslow that could not be done
/// keeps the job slowed (its record still says so).
#[test]
fn a_failed_slow_or_unslow_follows_what_was_done() {
    let mut f = facts(MachineRole::Shared, Mode::Present);
    f.running = vec![job("c", Priority::P5, 500, 500, 600, 30.0)];
    let mut c = ctl_in(
        &f,
        State::Slow {
            reason: over(Signal::MemSomeUser),
            windows: 0,
        },
    );
    c.slowed = vec![id("c")];
    let (n, _) = run(&c, &f, Event::SlowFailed(id("c")));
    assert!(n.slowed.is_empty(), "{:?}", n.slowed);
    assert!(!matches!(n.state, State::Slow { .. }), "{:?}", n.state);
    f.running[0].slowed = true;
    let c = ctl_in(&f, State::Hold(over(Signal::MemSomeUser)));
    let c = Ctl {
        slowed: vec![],
        ..c
    };
    let (n, _) = run(&c, &f, Event::UnslowFailed(id("c")));
    assert_eq!(n.slowed, vec![id("c")]);
}

/// [D] (the installed c51, 2026-12-22 09:20Z: 7 jobs, io full 24 % steady, CPU half idle): the IO hold of a dedicated
/// machine, a control loop with a band. Four builds run and io full is over the machine's IO target: the fifth waits with
/// the typed reason. Under the target but inside the band it still waits (no start on every dip); under the band's lower
/// edge it starts. A job of ours that runs is never touched by the IO hold, and with none of ours running the IO is not
/// ours: the start goes in (work-conserving).
#[test]
fn the_io_hold_holds_a_new_job_within_its_band_and_never_an_idle_machine() {
    let t = Targets::default().with_io_pct(Some(20.0));
    let s = SizingSettings::default();
    let band = t
        .dedicated
        .hold_band
        .get(&Signal::IoFullSystem)
        .copied()
        .unwrap_or(0.0);
    assert!(band > 0.0, "the IO hold has a band by default: {band}");
    let mut f = facts(MachineRole::Dedicated, Mode::Away);
    f.avail_mib = 24_000;
    f.running = (0..4)
        .map(|i| job(&format!("b{i}"), Priority::P4, 1000, 1000, 1000, 120.0))
        .collect();
    f.next = Some(Next {
        min_mib: 0,
        job: id("b4"),
        est: est(1000),
    });
    f.waiting = true;
    let c = ctl_in(&f, State::Fill);
    press(&mut f, Signal::IoFullSystem, 24.0);
    let (n, a) = step(&c, &f, &Event::Window, &t, &s);
    assert_eq!(pulls(&a), 0, "io full 24 % over the target 20 %: {a:?}");
    assert!(
        matches!(
            n.state,
            State::Hold(Reason::Over {
                signal: Signal::IoFullSystem,
                ..
            })
        ),
        "{:?}",
        n.state
    );
    assert!(
        !a.iter().any(|x| matches!(
            x,
            Action::Slow { .. } | Action::Shed { .. } | Action::Freeze { .. }
        )),
        "a running job is never slowed by the IO hold: {a:?}"
    );
    // under the target, inside the band: still held, and the reason names the band's lower edge
    press(&mut f, Signal::IoFullSystem, 20.0 - band / 2.0);
    let (n, a) = step(&n, &f, &Event::Window, &t, &s);
    assert_eq!(pulls(&a), 0, "inside the band: {a:?}");
    assert!(
        matches!(n.state, State::Hold(Reason::Over { signal: Signal::IoFullSystem, target, .. }) if target == 20.0 - band),
        "{:?}",
        n.state
    );
    // under the band's lower edge: the fifth build starts
    press(&mut f, Signal::IoFullSystem, 20.0 - band - 1.0);
    let (n, a) = step(&n, &f, &Event::Window, &t, &s);
    assert_eq!(pulls(&a), 1, "under the band: {a:?}");
    assert_eq!(n.state, State::Fill);
    // (desktop, 2026-12-22 10:20Z: `fmt` waited for "io pressure") a light job adds no load to the disk that the hold is
    // for: on a machine no user sits at, it is not held, and the machine still pulls; a heavy job stays held, and so does
    // a light job with no estimate of its memory (the settle that guards it runs in `fill` only)
    press(&mut f, Signal::IoFullSystem, 24.0);
    let (_, a) = step(&ctl_in(&f, State::Fill), &f, &Event::Window, &t, &s);
    let mut fr = sent(&a);
    assert!(
        fr.takes_pulls(),
        "an IO hold still pulls a light job: {fr:?}"
    );
    let p3 = Priority::P3;
    assert_eq!(holds_for(&fr, &id("fmt"), p3, &est(100), false), None);
    assert!(holds_for(&fr, &id("b4"), p3, &est(100), true).is_some());
    assert!(holds_for(&fr, &id("new"), p3, &no_rows(), false).is_some());
    // a present user is protected from a light job's reads too, and no other hold lets one in
    fr.mode = Mode::Present;
    assert!(!fr.takes_pulls());
    assert!(holds_for(&fr, &id("fmt"), p3, &est(100), false).is_some());
    fr.mode = Mode::Away;
    fr.state = State::Hold(Reason::Over {
        signal: Signal::MemSomeSystem,
        pct: 9.0,
        target: 2.0,
    });
    assert!(!fr.takes_pulls());
    assert!(holds_for(&fr, &id("fmt"), p3, &est(100), false).is_some());
    // no job of ours runs: the IO is someone else's, and the hold would only leave the machine idle
    let mut idle = f.clone();
    idle.running.clear();
    press(&mut idle, Signal::IoFullSystem, 60.0);
    let (n, a) = step(&ctl_in(&idle, State::Fill), &idle, &Event::Window, &t, &s);
    assert_eq!(pulls(&a), 1, "an idle machine is never held for IO: {a:?}");
    assert_eq!(n.state, State::Fill);
}

/// The frame of a dedicated machine of CEILING MiB in `fill`, with FREE MiB free, where the jobs hold NEED MiB.
fn room_frame(ceiling: u64, margin: u64, free: i64, need: u64) -> StateFrame {
    StateFrame {
        state: State::Fill,
        free_for_jobs_mib: free,
        mode: Mode::Away,
        role: MachineRole::Dedicated,
        ceiling_mib: ceiling,
        need_mib: need,
        terms: FreeTerms::default(),
        cache_margin_mib: margin,
        backfill: None,
        above: None,
        pause_swap_mib: 0,
        when_empty: None,
    }
}

// [D] the estimate that an `oom` re-run is cut to is the largest that the room formula admits with a whole machine free:
// one MiB more does not fit beside a job, however small that job is
#[test]
fn the_largest_admitted_estimate_fits_a_free_machine_and_one_more_does_not() {
    for (ceiling, margin) in [(2_304_u64, 512_u64), (16_000, 512), (400_000, 512)] {
        let most = largest_admitted(ceiling, margin);
        let frame = room_frame(ceiling, margin, ceiling as i64, 1);
        let room = |m| fits(&est(m), 0, &frame, frame.free_for_jobs_mib);
        assert_eq!(room(most), Ok(()), "{ceiling}: {most}");
        assert!(room(most + 1).is_err(), "{ceiling}: {most}");
    }
}

/// [D] (the desktop, 2026-12-27) One build reached 27,650 MiB, and with its margin the next one asked for 30,415 of the
/// 28,250 MiB that the idle machine has free: no build started any more. A job whose need is over what an empty machine
/// admits starts when it is alone there; it waits while another job holds memory, also one that the frame does not count
/// yet, and while other programs hold what an empty machine has. The memory that a job declares counts whole, and an
/// estimate over the machine's ceiling keeps the job off it.
#[test]
fn a_job_over_the_empty_machine_starts_alone_and_does_not_wait_for_ever() {
    let ceiling = 29_169;
    let room = |mib, min, free, held| {
        admit_room(&est(mib), min, &room_frame(ceiling, 1024, free, held)).is_ok()
    };
    for mib in [26_000, 27_650, 29_169] {
        assert!(room(mib, 0, 28_250, 0), "{mib} MiB, alone");
        assert!(!room(mib, 0, 28_250, 1), "{mib} MiB, beside a job");
        assert!(!room(mib, 0, 20_000, 0), "{mib} MiB, beside other programs");
        let late = room_frame(ceiling, 1024, 28_250, 0).beside_a_job();
        assert!(admit_room(&est(mib), 0, &late).is_err(), "{mib} MiB, late");
    }
    // the limit itself, and an estimate that no cap of this machine lets run
    assert_eq!(largest_admitted(ceiling, 1024), 26_516);
    assert!(!room(27_650, 0, 26_516, 0));
    assert!(room(27_650, 0, 26_517, 0));
    assert!(!room(29_170, 0, 28_250, 0), "over the ceiling");
    assert!(
        !room(15_000, 0, 16_500, 0),
        "a job that fits keeps its margin"
    );
    assert!(room(15_000, 0, 16_501, 0));
    assert!(
        !room(100, 40_000, 28_250, 0),
        "a declared minimum is not cut"
    );
}

/// [D] The controller pulls such a job on the idle machine, so the hub's answer and the runner's own look agree.
#[test]
fn an_idle_machine_pulls_a_job_whose_estimate_is_over_it() {
    let mut f = facts(MachineRole::Dedicated, Mode::Away);
    f.ceiling_mib = 29_169;
    f.next = Some(super::Next {
        job: id("n"),
        est: est(27_650),
        min_mib: 0,
    });
    f.waiting = true;
    let free = free_for_jobs(&f, &SizingSettings::default()).0;
    f.avail_mib = (f.avail_mib as i64 + 28_250 - free) as u64;
    let (_, a) = run(&ctl_in(&f, State::Fill), &f, Event::Window);
    assert_eq!(pulls(&a), 1, "{a:?}");
}

/// Whether an action slows, sheds, freezes or kills a job.
fn acts_on_a_job(a: &[Action]) -> bool {
    a.iter()
        .any(|x| matches!(x, Action::Slow { .. }) || ends_or_freezes(x))
}

fn ends_or_freezes(a: &Action) -> bool {
    matches!(
        a,
        Action::Shed { .. } | Action::Freeze { .. } | Action::KillPresent { .. }
    )
}

/// [D] (the desktop, 2026-12-24: 312 of 318 sheds came while the machine had memory free for jobs) Memory pressure is
/// mostly page cache read again from the disk: while the machine has memory free for jobs it acts on no job, whatever
/// the pressure says and however long it lasts. The job that just started (2 MiB) is the one an act would name.
#[test]
fn memory_pressure_acts_on_no_job_while_memory_is_free() {
    let mut f = facts(MachineRole::Dedicated, Mode::Away);
    f.running = vec![
        job("old", Priority::P3, 5000, 9000, 5000, 100.0),
        job("new", Priority::P3, 2, 2, 5000, 1.0),
    ];
    press(&mut f, Signal::MemFullWork, 30.0);
    press(&mut f, Signal::MemSomeSystem, 60.0);
    f.pressure.per_job_mem_some.insert(id("old"), 60.0);
    let mut c = ctl_in(&f, State::Fill);
    for _ in 0..10 {
        let (n, a) = run(&c, &f, Event::Window);
        assert!(!acts_on_a_job(&a), "{a:?}");
        c = n;
        f.now_ms += WINDOW_MS;
    }
}

/// [D] The other side: free for jobs under the cache margin is a real shortage. The work slice's pressure over the shed
/// target ends one job, the first in the rank, and the next window ends no second one: it waits for the effect.
#[test]
fn a_real_shortage_sheds_one_job_in_one_window() {
    let mut f = facts(MachineRole::Dedicated, Mode::Away);
    f.avail_mib = 900;
    f.running = vec![
        job("old", Priority::P3, 9000, 9000, 9000, 100.0),
        job("young", Priority::P3, 9000, 9000, 9000, 10.0),
        job("mid", Priority::P3, 9000, 9000, 9000, 50.0),
    ];
    for r in &mut f.running {
        r.est.wall_p50_s = Some(600.0);
    }
    press(&mut f, Signal::MemFullWork, 40.0);
    let sheds = |a: &[Action]| -> Vec<Action> {
        a.iter().filter(|x| ends_or_freezes(x)).cloned().collect()
    };
    let (n, a) = run(&ctl_in(&f, State::Fill), &f, Event::Window);
    assert_eq!(sheds(&a), vec![Action::Shed { job: id("young") }], "{a:?}");
    // `serve` marks the job it ended: it is not named again while it ends
    f.running[1].est.protected = true;
    f.now_ms += WINDOW_MS;
    let (_, a) = run(&n, &f, Event::Window);
    assert_eq!(sheds(&a), vec![], "{a:?}");
}

/// [D] A job that holds no memory (admitted, its inputs still on their way) gives none back: at a real shortage the shed
/// names a job that holds memory, and with no such job it names none.
#[test]
fn a_job_that_holds_no_memory_is_never_shed() {
    let mut f = facts(MachineRole::Dedicated, Mode::Away);
    f.avail_mib = 900;
    f.running = vec![
        job("runs", Priority::P3, 9000, 9000, 9000, 10.0),
        job("starts", Priority::P3, 0, 0, 5000, 0.0),
    ];
    press(&mut f, Signal::MemFullWork, 40.0);
    let (_, a) = run(&ctl_in(&f, State::Fill), &f, Event::Window);
    assert!(a.contains(&Action::Shed { job: id("runs") }), "{a:?}");
    f.running.remove(0);
    let (_, a) = run(&ctl_in(&f, State::Fill), &f, Event::Window);
    assert!(!acts_on_a_job(&a), "{a:?}");
}
