//! test-pattern: pure (D). The pause before the stop (the allocator design, 5.3.5, the second revision of 2026-12-24): a
//! machine that is short of memory freezes the first job of the rank and pushes its memory to swap; a job ends only when
//! no freeze can help; a disk that stays full freezes one job.

use super::*;

/// A dedicated machine that is short of memory (900 MiB available), with swap and three long jobs of one priority: the
/// youngest is `young`. The work slice stalls over the shed target.
fn short() -> Facts {
    let mut f = facts(MachineRole::Dedicated, Mode::Away);
    f.swap_free_mib = SWAP;
    f.running = vec![
        long("old", Priority::P3, 100.0),
        long("young", Priority::P3, 10.0),
        long("mid", Priority::P3, 50.0),
    ];
    press(&mut f, Signal::MemFullWork, 40.0);
    with_free(&mut f, 500);
    f
}

/// A job that is not near its end and that owes no growth.
fn long(name: &str, p: Priority, elapsed: f64) -> Running {
    let mut j = job(name, p, 9000, 9000, 9000, elapsed);
    j.est.wall_p50_s = Some(6000.0);
    j
}

fn free_of(f: &Facts) -> i64 {
    free_for_jobs(f, &SizingSettings::default()).0
}

/// F with FREE MiB free for jobs.
fn with_free(f: &mut Facts, free: i64) {
    let now = free_of(f);
    f.avail_mib = (f.avail_mib as i64 + free - now) as u64;
    assert_eq!(free_of(f), free);
}

/// Job I of F frozen for memory at its time, with SWAPPED MiB of it in swap.
fn pause(f: &mut Facts, i: usize, swapped: u64) {
    let now = f.now_ms;
    let r = &mut f.running[i];
    r.frozen_since_ms = Some(now);
    r.frozen_signal = Some(Signal::MemFullWork);
    r.freezes = 1;
    r.swap_mib = swapped;
    r.need_mib -= swapped;
}

fn paused_state(name: &str) -> State {
    State::Freeze {
        reason: over(Signal::MemFullWork),
        job: id(name),
        windows: 0,
    }
}

/// The controller of F, which looked at a freeze when FREE MiB were free.
fn looked(f: &Facts, name: &str, free: i64) -> Ctl {
    Ctl {
        pause: Some(PauseLook {
            free_mib: free,
            pushing: true,
        }),
        ..ctl_in(f, paused_state(name))
    }
}

fn acts_of(a: &[Action]) -> Vec<Action> {
    a.iter().filter(|x| ends_or_freezes(x)).cloned().collect()
}

fn frozen_job(a: &[Action]) -> Option<String> {
    a.iter().find_map(|x| match x {
        Action::Freeze { job, .. } => Some(job.0.clone()),
        _ => None,
    })
}

fn reclaims(a: &[Action]) -> Vec<(String, u64)> {
    a.iter()
        .filter_map(|x| match x {
            Action::Reclaim { job, mib } => Some((job.0.clone(), *mib)),
            _ => None,
        })
        .collect()
}

fn thaws(a: &[Action]) -> Vec<String> {
    a.iter()
        .filter_map(|x| match x {
            Action::Thaw { job } => Some(job.0.clone()),
            _ => None,
        })
        .collect()
}

fn next_job(p95: u64) -> Option<super::super::Next> {
    Some(super::super::Next {
        min_mib: 0,
        job: id("n"),
        est: est(p95),
    })
}

/// [D] (the desktop, 2026-12-24 14:18:40Z: the hold said memory 74.8 % with 15,387 MiB free for jobs) Memory pressure
/// with memory free is page cache that is read again: it holds no start.
#[test]
fn memory_pressure_holds_no_start_while_memory_is_free() {
    let mut f = facts(MachineRole::Dedicated, Mode::Away);
    f.next = next_job(500);
    f.waiting = true;
    press(&mut f, Signal::MemSomeOutside, 74.8);
    let (n, a) = run(&ctl_in(&f, State::Fill), &f, Event::Window);
    assert_eq!(pulls(&a), 1, "{a:?}");
    assert_eq!(n.state, State::Fill);
}

/// [D] At a real shortage one job is frozen, the first of the rank, and the first step of its reclaim asks only for what
/// is missing to the cache margin and its band (1024 + 256). No job ends.
#[test]
fn a_shortage_freezes_one_job_and_pushes_only_what_is_missing() {
    let f = short();
    let (n, a) = run(&ctl_in(&f, State::Fill), &f, Event::Window);
    assert_eq!(
        acts_of(&a),
        vec![Action::Freeze {
            job: id("young"),
            reclaim_mib: 1280 - 500,
            for_prio: None,
            disk_mbs: None,
        }],
        "{a:?}"
    );
    assert!(
        matches!(&n.state, State::Freeze { reason: Reason::Over { signal: Signal::MemFullWork, .. }, job, .. } if *job == id("young")),
        "{:?}",
        n.state
    );
    // much is missing: one step is 1 GiB
    let mut f = short();
    with_free(&mut f, -4000);
    let (_, a) = run(&ctl_in(&f, State::Fill), &f, Event::Window);
    assert!(
        a.iter().any(|x| matches!(
            x,
            Action::Freeze {
                reclaim_mib: 1024,
                ..
            }
        )),
        "{a:?}"
    );
}

/// [D] (the desktop, 2026-12-25: three builds that started cold ran 700 to 1,000 s, their history had a median of 73 s, and
/// no pressure could name one of them after 66 s.) A job past the p95 of its time is not near its end, so a shortage can
/// pause it. One between the two figures is left alone, also when it is the first of the rank.
#[test]
fn a_job_past_its_longest_usual_time_can_be_paused_and_one_near_its_end_not() {
    let mut f = short();
    // `old`, `young`, `mid`: only `young` is near its end
    for (r, elapsed) in f.running.iter_mut().zip([500.0, 390.0, 437.0]) {
        r.est.wall_p50_s = Some(72.8);
        r.est.wall_p95_s = Some(397.7);
        r.elapsed_s = elapsed;
    }
    with_free(&mut f, 500);
    let (_, a) = run(&ctl_in(&f, State::Fill), &f, Event::Window);
    assert_eq!(
        acts_of(&a),
        vec![Action::Freeze {
            job: id("mid"),
            reclaim_mib: 1280 - 500,
            for_prio: None,
            disk_mbs: None,
        }],
        "{a:?}"
    );
    for r in &mut f.running {
        r.elapsed_s = 390.0;
    }
    with_free(&mut f, 500);
    let (_, a) = run(&ctl_in(&f, State::Fill), &f, Event::Window);
    assert!(acts_of(&a).is_empty(), "each is near its end: {a:?}");
}

/// F with HELD MiB free by what its jobs hold now, whatever they still owe: what a shortage is read from.
fn with_held(f: &mut Facts, held: u64) {
    let (free, terms) = free_for_jobs(f, &SizingSettings::default());
    let now = free + terms.owed_mib as i64;
    f.avail_mib = (f.avail_mib as i64 + held as i64 - now) as u64;
}

/// A short machine (500 MiB free) with two builds of a key that usually needs 13,870 MiB, and 28,487 at most; most of its
/// runs are warm and take 73 s, the longest 985 s. `big` ran 200 s and holds NEED MiB; `other`, the younger one, holds 9000.
fn two_builds(need: u64) -> Facts {
    let mut f = short();
    f.running = [("big", need, 200.0), ("other", 9000, 150.0)]
        .map(|(name, need, elapsed)| Running {
            est: KeyEstimate {
                mem_usual_mib: Some(13_870),
                wall_p50_s: Some(73.0),
                wall_p95_s: Some(985.0),
                ..est(28_487)
            },
            ..job(name, Priority::P3, need, need, 28_487, elapsed)
        })
        .to_vec();
    with_held(&mut f, 500);
    f
}

/// [D] (the replay of 2026-12-28) Starts count with the usual need, so a build that takes more than it was given must be
/// paused when the memory is short, also between the usual time of its key's runs and the longest one: the usual time is the
/// one of warm runs, and a cold one has most of its work left.
#[test]
fn a_job_over_its_usual_need_is_paused_at_a_shortage_whatever_its_time() {
    // the time is what decides: with no times in the history the younger one is paused
    let mut f = two_builds(16_000);
    for r in &mut f.running {
        r.est.wall_p50_s = None;
    }
    let (_, a) = run(&ctl_in(&f, State::Fill), &f, Event::Window);
    assert_eq!(frozen_job(&a).as_deref(), Some("other"), "{a:?}");
    let f = two_builds(16_000);
    let (_, a) = run(&ctl_in(&f, State::Fill), &f, Event::Window);
    assert_eq!(
        acts_of(&a),
        vec![Action::Freeze {
            job: id("big"),
            reclaim_mib: 1280 - 500,
            for_prio: None,
            disk_mbs: None,
        }],
        "{a:?}"
    );
    // with a part of it in swap after a pause it still holds more than it was given
    let mut f = two_builds(9_500);
    f.running[0].swap_mib = 6_500;
    let (_, a) = run(&ctl_in(&f, State::Fill), &f, Event::Window);
    assert_eq!(frozen_job(&a).as_deref(), Some("big"), "in swap: {a:?}");
    // a key with no usual need starts with the careful figure, and the same rule holds
    let mut f = two_builds(16_000);
    for r in &mut f.running {
        (r.est.mem_usual_mib, r.est.mem_p95_mib) = (None, Some(13_870));
    }
    let (_, a) = run(&ctl_in(&f, State::Fill), &f, Event::Window);
    assert_eq!(frozen_job(&a).as_deref(), Some("big"), "careful: {a:?}");
}

/// [D] The other side: a job near its end is left alone at a shortage while it is in the room that its start was given: the
/// usual need and its cache margin (13,870 + 1,387), so a run that is a little over the usual need too; or the careful
/// figure when its key has no usual need. In the replay a job 18 MiB over its usual need was paused 12 s before its end.
#[test]
fn a_job_near_its_end_in_the_room_of_its_start_is_not_paused() {
    for need in [13_870, 13_888, 15_257] {
        let f = two_builds(need);
        let (_, a) = run(&ctl_in(&f, State::Fill), &f, Event::Window);
        assert!(acts_of(&a).is_empty(), "{need} MiB: {a:?}");
    }
    let f = two_builds(15_258);
    let (_, a) = run(&ctl_in(&f, State::Fill), &f, Event::Window);
    assert_eq!(frozen_job(&a).as_deref(), Some("big"), "{a:?}");
    let mut f = two_builds(16_000);
    for r in &mut f.running {
        r.est.mem_usual_mib = None;
    }
    let (_, a) = run(&ctl_in(&f, State::Fill), &f, Event::Window);
    assert!(acts_of(&a).is_empty(), "no usual need: {a:?}");
}

/// [D] Only a shortage of memory takes the protection of its end from a job that is over its start's need: with memory free,
/// the pressure of the user's session or of the disk leaves it alone, and with no swap to pause it no shed names it.
#[test]
fn a_job_over_its_usual_need_near_its_end_is_left_alone_when_no_pause_gives_memory() {
    let mut f = two_builds(16_000);
    with_held(&mut f, 5000);
    f.pressure.pct.clear();
    press(&mut f, Signal::MemSomeUser, 50.0);
    let mut tg = Targets::default();
    tg.dedicated.shed.insert(Signal::MemSomeUser, 10.0);
    let (_, a) = step(
        &ctl_in(&f, State::Fill),
        &f,
        &Event::Window,
        &tg,
        &SizingSettings::default(),
    );
    assert!(acts_of(&a).is_empty(), "memory is free: {a:?}");
    f.pressure.pct.clear();
    press(&mut f, Signal::IoFullSystem, 90.0);
    let mut c = ctl_in(&f, State::Fill);
    for _ in 0..20 {
        let (n, a) = run(&c, &f, Event::Window);
        assert!(acts_of(&a).is_empty(), "the disk is full: {a:?}");
        c = n;
    }
    let mut f = two_builds(16_000);
    f.swap_free_mib = 0;
    let (_, a) = run(&ctl_in(&f, State::Fill), &f, Event::Window);
    assert!(acts_of(&a).is_empty(), "no swap: {a:?}");
}

/// [D] A freeze helps only a job whose memory can go to swap and that nobody waits for: a keyed job, one that may hold a
/// lock of another and one that the user paused are passed over. With none left the first of the rank is shed.
#[test]
fn a_job_that_a_freeze_cannot_help_is_passed_over_then_shed() {
    type Change = fn(&mut Running);
    let cases: [(&str, Change); 3] = [
        ("keyed", |r| r.may_swap = false),
        ("shares a lock", |r| r.shares_lock = true),
        ("the user paused it", |r| r.held = true),
    ];
    for (what, set) in cases {
        let mut f = short();
        set(&mut f.running[1]);
        let (_, a) = run(&ctl_in(&f, State::Fill), &f, Event::Window);
        assert_eq!(frozen_job(&a).as_deref(), Some("mid"), "{what}: {a:?}");
        f.running.iter_mut().for_each(set);
        let (_, a) = run(&ctl_in(&f, State::Fill), &f, Event::Window);
        assert_eq!(
            acts_of(&a),
            vec![Action::Shed { job: id("young") }],
            "{what}: {a:?}"
        );
    }
}

/// [D] (the desktop, 2026-12-28: two jobs that were paused for a P1 job went on beside it) The cooldown chooses only between
/// jobs of one priority. The job that is not in its cooldown is paused first; a less important job in its cooldown is paused
/// before a more important one that is in none; and with all of them in their cooldown one is paused and none is ended.
#[test]
fn the_cooldown_chooses_only_between_jobs_of_one_priority_and_ends_none() {
    let mut f = short();
    f.running[1].cool_until_ms = f.now_ms + 600_000;
    let (_, a) = run(&ctl_in(&f, State::Fill), &f, Event::Window);
    assert_eq!(frozen_job(&a).as_deref(), Some("mid"), "equals: {a:?}");

    f.running[2].cool_until_ms = f.now_ms + 600_000;
    f.running[0].priority = Priority::P1;
    let (_, a) = run(&ctl_in(&f, State::Fill), &f, Event::Window);
    assert_eq!(
        acts_of(&a),
        vec![Action::Freeze {
            job: id("young"),
            reclaim_mib: 1280 - 500,
            for_prio: None,
            disk_mbs: None,
        }],
        "the P1 job does not carry the shortage: {a:?}"
    );

    f.running[0].priority = Priority::P3;
    f.running[0].cool_until_ms = f.now_ms + 600_000;
    let (_, a) = run(&ctl_in(&f, State::Fill), &f, Event::Window);
    assert_eq!(frozen_job(&a).as_deref(), Some("young"), "all: {a:?}");
    assert_eq!(acts_of(&a).len(), 1, "{a:?}");
}

/// [D] The other side: the last end stays possible. A job whose pause the platform refused gives no memory, so it is not
/// asked again in the cooldown of that refusal; when each one was refused, one job ends. After it the job is asked again.
#[test]
fn a_shortage_that_no_pause_can_help_still_ends_a_job() {
    let mut f = short();
    let mut c = ctl_in(&f, State::Fill);
    for (i, name) in [(1, "young"), (2, "mid"), (0, "old")] {
        let (n, a) = run(&c, &f, Event::Window);
        assert_eq!(frozen_job(&a).as_deref(), Some(name), "{a:?}");
        let (n, a) = run(&n, &f, Event::FreezeFailed(id(name)));
        assert!(cool_of(&a, name).is_some(), "{a:?}");
        f.running[i].cool_until_ms = f.now_ms + 4000;
        c = n;
    }
    let (_, a) = run(&c, &f, Event::Window);
    assert_eq!(acts_of(&a), vec![Action::Shed { job: id("young") }]);
    f.now_ms += 4000;
    let (_, a) = run(&c, &f, Event::Window);
    assert_eq!(frozen_job(&a).as_deref(), Some("young"), "{a:?}");
}

/// [D] The free swap must hold what is missing: with less the job is shed, and with enough for it (not for the job's
/// whole memory) it is frozen.
#[test]
fn the_free_swap_must_hold_what_is_missing() {
    let mut f = short();
    f.swap_free_mib = 700;
    let (_, a) = run(&ctl_in(&f, State::Fill), &f, Event::Window);
    assert_eq!(acts_of(&a), vec![Action::Shed { job: id("young") }]);
    f.swap_free_mib = 800;
    let (_, a) = run(&ctl_in(&f, State::Fill), &f, Event::Window);
    assert_eq!(frozen_job(&a).as_deref(), Some("young"), "{a:?}");
}

/// [D] The look after a freeze: while free for jobs rises the reclaim works, and no other job is acted on; when it does
/// not rise, the next job of the rank is frozen.
#[test]
fn the_look_after_a_freeze_waits_while_free_memory_rises() {
    let mut f = short();
    pause(&mut f, 1, 200);
    with_free(&mut f, 700);
    let (n, a) = run(&looked(&f, "young", 500), &f, Event::Window);
    assert!(acts_of(&a).is_empty(), "it rose by 200: {a:?}");
    assert!(matches!(n.state, State::Freeze { .. }), "{:?}", n.state);
    // the next window compares with this one
    let (_, a) = run(&n, &f, Event::Window);
    assert_eq!(frozen_job(&a).as_deref(), Some("mid"), "it stands: {a:?}");
}

/// [D] No freeze is left that helps: a job ends, and it is the first of the rank, the paused one, which still holds
/// memory; not the more important job that runs.
#[test]
fn the_shed_takes_the_paused_job_before_a_more_important_one() {
    let mut f = short();
    f.running.remove(2);
    f.running[0].priority = Priority::P2;
    pause(&mut f, 1, 200);
    f.running[1].push = Push::Dry;
    let (_, a) = run(&looked(&f, "young", 500), &f, Event::Window);
    assert_eq!(
        acts_of(&a),
        vec![Action::Shed { job: id("young") }],
        "{a:?}"
    );
    // all of it is in swap: its end gives nothing back
    f.running[1].need_mib = 0;
    let (_, a) = run(&looked(&f, "young", 500), &f, Event::Window);
    assert_eq!(acts_of(&a), vec![Action::Shed { job: id("old") }], "{a:?}");
}

/// [D] The reclaim goes on, one step at a time, on every event, until free for jobs is over the cache margin and a
/// quarter of it; a step that runs, or a dry job, gets no other.
#[test]
fn the_reclaim_goes_on_until_memory_is_not_short() {
    let mut f = short();
    pause(&mut f, 1, 200);
    let c = looked(&f, "young", 500);
    let step = |f: &Facts| reclaims(&run(&c, f, Event::JobEnded(id("x"))).1);
    with_free(&mut f, -3000);
    assert_eq!(step(&f), vec![("young".to_string(), 1024)]);
    with_free(&mut f, 1100);
    assert_eq!(
        step(&f),
        vec![("young".to_string(), 180)],
        "over the margin and under its band: the reclaim that began goes on"
    );
    f.running[1].push = Push::Runs;
    assert!(step(&f).is_empty(), "a step runs");
    f.running[1].push = Push::Dry;
    assert!(step(&f).is_empty(), "the last step moved nothing");
    f.running[1].push = Push::Can;
    with_free(&mut f, 1280);
    let (n, a) = run(&c, &f, Event::Window);
    assert!(reclaims(&a).is_empty(), "{a:?}");
    // it ended: it starts again only at a shortage
    with_free(&mut f, 1100);
    let (n, a) = run(&n, &f, Event::Window);
    assert!(reclaims(&a).is_empty(), "{a:?}");
    with_free(&mut f, 1000);
    let (_, a) = run(&n, &f, Event::Window);
    assert_eq!(reclaims(&a), vec![("young".to_string(), 280)], "{a:?}");
}

/// [D] A thaw asks for what went to swap, the growth that the job may still have, and the cache margin: not for the
/// memory that the job still holds.
#[test]
fn a_thaw_asks_only_for_swap_and_growth() {
    let mut f = short();
    f.pressure = Pressure::default();
    pause(&mut f, 1, 2000);
    f.running[1].est.mem_p95_mib = Some(9500);
    with_free(&mut f, 2000 + 500 + 1024);
    let c = looked(&f, "young", 500);
    let (_, a) = run(&c, &f, Event::Window);
    assert!(thaws(&a).is_empty(), "one MiB short: {a:?}");
    with_free(&mut f, 2000 + 500 + 1025);
    let (n, a) = run(&c, &f, Event::Window);
    assert_eq!(thaws(&a), vec!["young"], "{a:?}");
    assert!(cool_of(&a, "young").is_some_and(|t| t > f.now_ms), "{a:?}");
    assert!(!matches!(n.state, State::Freeze { .. }), "{:?}", n.state);
    assert_eq!(pulls(&a), 0, "no start in the step of a thaw: {a:?}");
}

/// [D] A job that is frozen for memory cannot grow, so it owes nothing; after its thaw it owes what it still has in
/// swap.
#[test]
fn a_paused_job_owes_no_growth_and_a_thawed_one_its_swap() {
    let s = SizingSettings::default();
    let mut f = facts(MachineRole::Dedicated, Mode::Away);
    f.running = vec![job("a", Priority::P3, 3000, 3000, 9000, 10.0)];
    assert_eq!(owed(&f, &s), 6000);
    pause(&mut f, 0, 1000);
    assert_eq!(owed(&f, &s), 0, "frozen");
    f.running[0].frozen_since_ms = None;
    f.running[0].frozen_signal = None;
    assert_eq!(owed(&f, &s), 6000 + 1000, "its growth and its swap");
}

/// [D] (the user, 2026-12-24: builds and code checks before test jobs) In one priority a job that is no test job is taken
/// first, whatever its age; a lower priority still goes before.
#[test]
fn a_test_job_is_taken_after_a_build_of_its_priority() {
    let mut f = short();
    f.running[1].test_job = true;
    f.running[2].test_job = true;
    let (_, a) = run(&ctl_in(&f, State::Fill), &f, Event::Window);
    assert_eq!(frozen_job(&a).as_deref(), Some("old"), "{a:?}");
    f.running[2].priority = Priority::P4;
    let (_, a) = run(&ctl_in(&f, State::Fill), &f, Event::Window);
    assert_eq!(frozen_job(&a).as_deref(), Some("mid"), "{a:?}");
}

/// [D] (the manager's change, 2026-12-24) While a job is frozen for memory, a job of a strictly higher priority starts by
/// the usual rules; one of an equal or a lower priority waits for the frozen job, by its name.
#[test]
fn only_a_more_important_job_starts_beside_a_paused_one() {
    let mut f = short();
    f.pressure = Pressure::default();
    pause(&mut f, 1, 6000);
    with_free(&mut f, 5000);
    f.waiting = true;
    f.next = next_job(500);
    let head = |prio| {
        Some(RoomHead {
            prio,
            need_mib: 500,
        })
    };
    let c = looked(&f, "young", 5000);
    let (n, a) = run(&c, &f, Event::Head(head(Priority::P2)));
    assert_eq!(pulls(&a), 1, "a gate's job fits beside the P3 job: {a:?}");
    let fr = sent(&a);
    assert_eq!(fr.above, Some(Priority::P3));
    assert!(fr.takes_pulls(), "{fr:?}");
    let held = |p| holds_for(&fr, &id("n"), p, &est(500), true);
    assert_eq!(held(Priority::P2), None);
    for p in [Priority::P3, Priority::P4] {
        assert_eq!(
            held(p),
            Some(Reason::PausedFirst { job: id("young") }),
            "{p:?}"
        );
    }
    assert!(
        matches!(&n.state, State::Freeze { job, .. } if *job == id("young")),
        "{:?}",
        n.state
    );
    let (_, a) = run(&c, &f, Event::Head(head(Priority::P3)));
    assert_eq!(pulls(&a), 0, "an equal priority waits: {a:?}");
    // a hold target over holds the more important job too
    press(&mut f, Signal::IoFullSystem, 30.0);
    let (_, a) = run(&c, &f, Event::Head(head(Priority::P2)));
    assert_eq!(pulls(&a), 0, "{a:?}");
    assert_eq!(sent(&a).above, None);
}

/// [D] An urgent head that lacks room beside a paused job gets it by the priority room, and the paused job does not take
/// that room back.
#[test]
fn an_urgent_head_makes_its_room_beside_a_paused_job() {
    let mut f = short();
    f.pressure = Pressure::default();
    pause(&mut f, 1, 1000);
    with_free(&mut f, 2100);
    f.running[1].push = Push::Dry;
    f.waiting = true;
    f.next = next_job(9000);
    let head = Event::Head(Some(RoomHead {
        prio: Priority::P1,
        need_mib: 9000,
    }));
    let (n, a) = run(&looked(&f, "young", 2000), &f, head);
    assert_eq!(room_acts(&a), vec![&Action::Slow { job: id("mid") }]);
    assert!(n.room.is_some());
}

/// The machine of [`short`] with memory free, and a disk that is full of work at PCT.
fn full_disk(pct: f64) -> Facts {
    let mut f = short();
    f.pressure = Pressure::default();
    with_free(&mut f, 12_000);
    press(&mut f, Signal::IoFullSystem, pct);
    f
}

/// [D] The disk at 70 % for 15 windows in a row freezes one job and pushes nothing out: the first of the rank, where no
/// job's disk work can be measured; one window under the target starts the count again, and so does a machine with one job.
#[test]
fn a_disk_that_stays_full_freezes_one_job() {
    let mut f = full_disk(70.0);
    let mut c = ctl_in(&f, State::Fill);
    let mut at = |f: &Facts, windows: u32| {
        let mut last = vec![];
        for i in 0..windows {
            assert!(acts_of(&last).is_empty(), "window {i}: {last:?}");
            let (n, a) = run(&c, f, Event::Window);
            (c, last) = (n, a);
        }
        acts_of(&last)
    };
    assert!(at(&f, 14).is_empty());
    press(&mut f, Signal::IoFullSystem, 69.0);
    assert!(at(&f, 1).is_empty());
    press(&mut f, Signal::IoFullSystem, 70.0);
    assert!(at(&f, 14).is_empty());
    assert_eq!(
        at(&f, 1),
        vec![Action::Freeze {
            job: id("young"),
            reclaim_mib: 0,
            for_prio: None,
            disk_mbs: None,
        }]
    );
    f.running.truncate(1);
    let mut c = ctl_in(&f, State::Fill);
    for _ in 0..20 {
        let (n, a) = run(&c, &f, Event::Window);
        assert!(acts_of(&a).is_empty(), "the only job: {a:?}");
        c = n;
    }
}

/// [D] What the recording gets of a window says how the rule judged it and changes no decision: whatever stands there from the
/// step before, the next state and the acts are the same.
#[test]
fn what_a_window_was_is_told_and_never_read() {
    let mut f = full_disk(70.0);
    let mut c = ctl_in(&f, State::Fill);
    for i in 0..20 {
        // calm at window 3, and a job is paused from window 18 on
        let pct = if i == 3 { 69.0 } else { 70.0 };
        press(&mut f, Signal::IoFullSystem, pct);
        if i == 18 {
            f.running[1].frozen_since_ms = Some(1);
        }
        let next = run(&c, &f, Event::Window);
        for before in [DiskWindow::Full, DiskWindow::Calm, DiskWindow::Paused] {
            let marked = Ctl {
                disk_window: Some(before),
                ..c.clone()
            };
            assert_eq!(run(&marked, &f, Event::Window), next, "window {i}");
        }
        let want = match i {
            3 => DiskWindow::Calm,
            18.. => DiskWindow::Paused,
            _ => DiskWindow::Full,
        };
        assert_eq!(next.0.disk_window, Some(want), "window {i}");
        let counts = next.0.disk_windows > 0;
        assert_eq!(counts, want == DiskWindow::Full, "window {i}");
        assert_eq!(run(&c, &f, Event::JobWaiting).0.disk_window, None);
        c = next.0;
    }
    f.running[1].frozen_since_ms = None;
    f.running.truncate(1);
    let alone = run(&c, &f, Event::Window).0;
    assert_eq!(alone.disk_window, Some(DiskWindow::Calm), "one job");
}

/// The jobs `old`, `young` and `mid` of F did this disk work in the last window, MB/s.
fn disk_work(f: &mut Facts, mbs: [f64; 3]) {
    f.pressure.per_job_disk = ["old", "young", "mid"]
        .map(id)
        .into_iter()
        .zip(mbs)
        .collect();
}

/// The acts of the 15 windows of WORK, each on F with that window's disk work.
fn after_windows(f: &mut Facts, work: impl Fn(u32) -> [f64; 3]) -> Vec<Action> {
    let mut c = ctl_in(f, State::Fill);
    let mut out = vec![];
    for i in 0..15 {
        disk_work(f, work(i));
        let (n, a) = run(&c, f, Event::Window);
        c = n;
        out.extend(acts_of(&a));
    }
    out
}

fn disk_freeze(name: &str, mbs: u64) -> Vec<Action> {
    vec![Action::Freeze {
        job: id(name),
        reclaim_mib: 0,
        for_prio: None,
        disk_mbs: Some(mbs),
    }]
}

/// [D] (the desktop, 2026-12-26: a full disk froze a check of 52 MiB two times, beside a build that wrote seven times as
/// much) A full disk freezes the job that works the disk most over all the windows of the count, not the youngest and not
/// the one of the last window; a job of a higher priority is left alone, whatever it writes.
#[test]
fn a_full_disk_freezes_the_job_that_works_it_most() {
    let mut f = full_disk(90.0);
    let a = after_windows(&mut f, |_| [20.0, 1.0, 180.0]);
    assert_eq!(a, disk_freeze("mid", 180));
    // a burst in the last window is not the most work
    let mut f = full_disk(90.0);
    let a = after_windows(&mut f, |i| [if i == 14 { 300.0 } else { 0.0 }, 1.0, 180.0]);
    assert_eq!(a, disk_freeze("mid", 180));
    let mut f = full_disk(90.0);
    f.running[2].priority = Priority::P2;
    let a = after_windows(&mut f, |_| [20.0, 5.0, 180.0]);
    assert_eq!(a, disk_freeze("old", 20));
}

/// [D] A disk that another program fills: no job of ours does work on it, so a freeze would help nothing.
#[test]
fn a_disk_that_no_job_of_ours_works_freezes_none() {
    let mut f = full_disk(90.0);
    let a = after_windows(&mut f, |_| [0.0, 0.2, 0.0]);
    assert!(a.is_empty(), "{a:?}");
}

/// F with `young` frozen for the disk, for WINDOWS windows, when the disk was at 80 %; its controller.
fn disk_paused(f: &mut Facts, windows: u64) -> Ctl {
    let since = f.now_ms - windows * WINDOW_MS;
    let r = &mut f.running[1];
    r.frozen_since_ms = Some(since);
    r.frozen_signal = Some(Signal::IoFullSystem);
    r.freezes = 1;
    ctl_in(
        f,
        State::Freeze {
            reason: Reason::Over {
                signal: Signal::IoFullSystem,
                pct: 80.0,
                target: 70.0,
            },
            job: id("young"),
            windows: windows as u32,
        },
    )
}

/// [D] A job frozen for the disk goes on when the disk is calm (under 40 %), when the freeze did not help (less than 10
/// points in 5 windows), and when no other job runs; it is never killed.
#[test]
fn a_disk_pause_ends_when_the_disk_is_calm_or_it_did_not_help() {
    for (pct, windows, goes_on) in [
        (39.0, 1, true),
        (41.0, 1, false),
        (80.0, 4, false),
        (71.0, 5, true),
        (69.0, 5, false),
        (69.0, 300, true),
    ] {
        let mut f = full_disk(pct);
        f.now_ms = 10_000_000;
        let c = disk_paused(&mut f, windows);
        let (_, a) = run(&c, &f, Event::Window);
        assert_eq!(
            !thaws(&a).is_empty(),
            goes_on,
            "{pct} % after {windows} windows: {a:?}"
        );
        assert!(acts_of(&a).is_empty(), "{a:?}");
        f.running.retain(|r| r.job == id("young"));
        let (_, a) = run(&c, &f, Event::JobEnded(id("old")));
        assert_eq!(thaws(&a), vec!["young"], "no other job runs: {a:?}");
    }
}

/// [D] (the manager's answer 1) Past `freeze-max` a job of a machine with no user goes on, whatever the memory, and is
/// not frozen again for `freeze-max`; it is never killed.
#[test]
fn an_away_job_goes_on_after_freeze_max() {
    let mut f = short();
    f.now_ms = 10_000_000;
    pause(&mut f, 1, 200);
    f.running[1].frozen_since_ms = Some(f.now_ms - 600_000);
    f.running[1].push = Push::Dry;
    f.pressure = Pressure::default();
    let (_, a) = run(&looked(&f, "young", 500), &f, Event::Window);
    assert_eq!(thaws(&a), vec!["young"], "{a:?}");
    assert_eq!(cool_of(&a, "young"), Some(f.now_ms + 600_000));
    assert!(acts_of(&a).is_empty(), "{a:?}");
}

/// [D] No circle of waits: the last job that runs is never frozen; a frozen job with no other that runs goes on at once,
/// whatever the memory, the more important one first; and so does one that another can wait for.
#[test]
fn a_paused_job_that_others_need_or_that_is_alone_goes_on() {
    let mut f = short();
    f.running.truncate(2);
    f.running[0].held = true;
    let (_, a) = run(&ctl_in(&f, State::Fill), &f, Event::Window);
    assert_eq!(frozen_job(&a), None, "the last that runs: {a:?}");

    let mut f = short();
    f.running.truncate(2);
    f.running[0].priority = Priority::P2;
    pause(&mut f, 0, 200);
    pause(&mut f, 1, 200);
    let (_, a) = run(&looked(&f, "young", 500), &f, Event::JobEnded(id("x")));
    assert_eq!(thaws(&a), vec!["old"], "{a:?}");

    let mut f = short();
    pause(&mut f, 1, 200);
    f.running[1].shares_lock = true;
    let (_, a) = run(&looked(&f, "young", 500), &f, Event::JobEnded(id("x")));
    assert_eq!(
        thaws(&a),
        vec!["young"],
        "another waits for its lock: {a:?}"
    );
}

/// [D] A `serve` that starts again in the middle of a reclaim takes the freeze up from the record: at a shortage it orders
/// the next step, and with memory free it orders none and thaws by the thaw rule.
#[test]
fn a_restart_in_a_reclaim_takes_the_freeze_up() {
    let mut f = short();
    pause(&mut f, 1, 1024);
    f.pressure = Pressure::default();
    let (n, a) = run(&Ctl::start(&f), &f, Event::Window);
    assert_eq!(reclaims(&a), vec![("young".to_string(), 780)], "{a:?}");
    assert!(matches!(n.state, State::Freeze { .. }), "{:?}", n.state);
    with_free(&mut f, 1500);
    let (_, a) = run(&Ctl::start(&f), &f, Event::Window);
    assert!(reclaims(&a).is_empty() && thaws(&a).is_empty(), "{a:?}");
    with_free(&mut f, 2100);
    let (_, a) = run(&Ctl::start(&f), &f, Event::Window);
    assert_eq!(thaws(&a), vec!["young"], "{a:?}");
}

/// [D] While a job is paused the controller looks again after each window, also with no job that waits.
#[test]
fn a_paused_job_keeps_the_re_read_armed() {
    let mut f = short();
    f.pressure = Pressure::default();
    pause(&mut f, 1, 200);
    let (_, a) = run(&looked(&f, "young", 500), &f, Event::Window);
    assert!(
        a.iter().any(|x| matches!(x, Action::ArmReRead { .. })),
        "{a:?}"
    );
}
