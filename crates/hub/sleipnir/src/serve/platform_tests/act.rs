//! test-pattern: pure (D): `serve` against the fake platform on a manual clock; the pressure counters, the swap and the
//! presence are values the test gives. The controller's acts as `serve` does them (allocator design, 5.3.5): slow, shed,
//! freeze and its thaw, the one-job kill, and the `control` record that a restart reads.

use super::*;
use crate::linux::jobexec::{self, Control};
use crate::linux::probe::PressureRead;
use crate::serve::presence::{Seen, Session};
use std::path::PathBuf;
use std::time::Duration;

/// A person at the machine: an active session at a seat.
fn here() -> Seen {
    Seen {
        sessions: vec![Session {
            id: "1".into(),
            seat: Some("seat0".into()),
            active: true,
            ..Default::default()
        }],
    }
}

/// A `serve` of ROLE (PRESENT: a person is at it; SWAP: it has swap) on the manual clock, with attempt `j1` running and
/// the base of the pressure windows read. The attempt's folder comes back with it.
pub(super) fn running_j1(
    b: &saman::Blocking,
    d: &Path,
    role: MachineRole,
    present: bool,
    swap: bool,
) -> (Serve<Out>, Out, Shared<Calls>, Up, PathBuf) {
    let (mut s, out, calls, up) = serve_with(b, d, role, Arc::new(Mutex::new(None)));
    {
        let mut c = saman::lock(&calls);
        c.psi_trigger = true;
        c.swap = swap;
    }
    if present {
        s.presence.apply(&here());
    }
    hello(b, &mut s);
    s.ready(b);
    out.take();
    // a key with history: a key with none counts half the machine's ceiling when a person is at it (the controller's
    // estimate), which the fake's memory does not hold
    s.handle(
        b,
        Frame::Job {
            r: jr(),
            spec: Box::new(crate::serve::tests_spec()),
            priority: forseti::Priority::P3,
            expected: None,
            input_key: String::new(),
            head: None,
            est: forseti::estimate::KeyEstimate {
                mem_p95_mib: Some(1024),
                ..Default::default()
            },
        },
    );
    let answer = out.take();
    assert!(
        answer.iter().any(|f| matches!(f, Frame::Admit { .. })),
        "admitted: {answer:?}"
    );
    s.handle(
        b,
        Frame::Start {
            r: jr(),
            image: Some(TESTS_IMAGE.into()),
            env: vec![],
            net_hosts: vec![],
            net: vec![],
            pins: vec![],
            parser: String::new(),
        },
    );
    let dir = attempts::dir(&d.join("root"), "j1", 1);
    // the fake's job-exec wrote its result at launch; a running attempt has none yet
    eitri::fs::remove_file(b, dir.join(RESULT)).unwrap();
    out.take();
    (s, out, calls, up, dir)
}

/// One 2 s window: the counters grow by GROW, then `serve` looks.
pub(super) fn window(
    b: &saman::Blocking,
    (s, out): (&mut Serve<Out>, &Out),
    clock: &stund::Manual,
    calls: &Shared<Calls>,
    grow: impl Fn(&mut PressureRead),
) -> Vec<Frame> {
    clock.advance(Duration::from_secs(2));
    grow(&mut saman::lock(calls).read);
    s.ready(b);
    out.take()
}

pub(super) fn on_clock() -> stund::Manual {
    let clock = stund::Manual::default();
    clock.advance(Duration::from_secs(3600));
    clock
}

/// [D] (the runner faults of 2026-12-20: a build the controller killed under load ended `infra: killed`, a kill from
/// outside) The controller's kill can stop the attempt's unit before job-exec writes its result: the unit's end is then
/// the controller's reason (`shed`, which the hub requeues), never `killed`.
#[test]
fn a_unit_the_controller_killed_ends_shed_not_killed() {
    saman::entry(|b| {
        let clock = on_clock();
        let _clock = clock.on_this_thread();
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, calls, up, dir) =
            running_j1(b, d.path(), MachineRole::Shared, false, false);
        set_avail(&calls, 900);
        for _ in 0..3 {
            window(b, (&mut s, &out), &clock, &calls, |r| {
                r.mem_full_work_us += 600_000
            });
        }
        assert_eq!(saman::lock(&calls).killed, vec!["j1_1".to_string()]);
        // the unit is gone, and job-exec wrote no result
        saman::lock(&up).clear();
        s.pump(b, true);
        let text = eitri::read_string(b, &dir.join(RESULT), eitri::SMALL_FILE).unwrap();
        let result: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(result["verdict"], "Shed", "{text}");
        assert!(result["infra"].is_null(), "{text}");
    })
    .unwrap();
}

/// [D] (5.3.5) A job that grows on an away machine with no swap until the work slice stalls on memory is shed by the controller
/// before the kernel's OOM kill: the kill reason `evicted` is written first, then the job is killed.
#[test]
fn a_slow_grower_away_is_shed_before_a_kernel_oom() {
    saman::entry(|b| {
        let clock = on_clock();
        let _clock = clock.on_this_thread();
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, calls, _, dir) =
            running_j1(b, d.path(), MachineRole::Shared, false, false);
        // the memory is short, and 30 % of each window the work slice stalls on it: over the away shed target (10 %)
        set_avail(&calls, 900);
        for _ in 0..3 {
            window(b, (&mut s, &out), &clock, &calls, |r| {
                r.mem_full_work_us += 600_000
            });
        }
        assert_eq!(saman::lock(&calls).killed, vec!["j1_1".to_string()]);
        assert_eq!(
            jobexec::read_kill_reason(b, &dir).as_deref(),
            Some(jobexec::EVICTED)
        );
        assert!(saman::lock(&calls).paused.is_empty(), "no swap: no freeze");
    })
    .unwrap();
}

/// [D] (5.3.5, Task 16b) With the memory short, memory some outside the work slice over the slow target slows the job (its
/// record says so). Then only the system's own file stalls: that never moves on to a shed or a freeze, however long it
/// lasts, and the slow is undone. (Others that stay over the slow target for four windows of slow do escalate, 5.3.1: the
/// controller's tests.)
#[test]
fn the_systems_own_file_never_escalates_a_slow() {
    saman::entry(|b| {
        let clock = on_clock();
        let _clock = clock.on_this_thread();
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, calls, _, dir) =
            running_j1(b, d.path(), MachineRole::Shared, false, false);
        set_avail(&calls, 900);
        // 10 % of a window outside the work slice (`system.slice`): over the away slow target (5 %)
        window(b, (&mut s, &out), &clock, &calls, |r| {
            r.mem_some_system_slice_us += 200_000;
            r.mem_some_system_us += 200_000;
        });
        assert!(
            Control::read(b, &dir).slowed,
            "slowed: {:?}",
            Control::read(b, &dir)
        );
        assert!(s.slowed("j1"));
        // the system's file at 40 %, nothing outside the work slice and no job
        for _ in 0..10 {
            window(b, (&mut s, &out), &clock, &calls, |r| {
                r.mem_some_system_us += 800_000;
            });
        }
        let c = saman::lock(&calls);
        assert!(c.killed.is_empty(), "never shed: {:?}", c.killed);
        assert!(c.paused.is_empty(), "never frozen: {:?}", c.paused);
        drop(c);
        assert!(!s.slowed("j1"), "the slow is undone");
    })
    .unwrap();
}

/// [D] (5.3.5) A machine with a person at it never sheds: over the present freeze target, with swap, the controller
/// freezes the job (the freezer, then `memory.reclaim` of its need), writes its record and tells the hub in a `froze`.
#[test]
fn present_never_sheds() {
    saman::entry(|b| {
        let clock = on_clock();
        let _clock = clock.on_this_thread();
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, calls, _, dir) = running_j1(b, d.path(), MachineRole::Shared, true, true);
        let mut told = vec![];
        // 5 % of each window the user's session stalls on memory: over the present freeze target (2 %)
        for _ in 0..3 {
            told.extend(window(b, (&mut s, &out), &clock, &calls, |r| {
                r.mem_some_user_us[0] += 100_000
            }));
        }
        {
            let c = saman::lock(&calls);
            assert_eq!(c.paused, vec!["j1_1".to_string()]);
            assert_eq!(c.reclaimed, vec![("j1_1".to_string(), 10)]);
            assert!(c.killed.is_empty(), "never shed: {:?}", c.killed);
        }
        assert_eq!(jobexec::read_kill_reason(b, &dir), None);
        let rec = Control::read(b, &dir);
        assert!(rec.frozen_since_ms.is_some() && rec.freezes == 1, "{rec:?}");
        assert!(
            told.iter().any(|f| matches!(
                f,
                Frame::Froze { r, by: None, signal: Some(forseti::control::Signal::MemSomeUser), .. } if *r == jr()
            )),
            "{told:?}"
        );
    })
    .unwrap();
}

/// [D] (the freeze hang of 2026-12-21) A freeze the platform refuses is undone: the job's record says it runs, the hub
/// hears no `froze`, and the controller's state names no frozen job, so nothing waits for a freeze that never was.
#[test]
fn a_freeze_the_platform_refuses_is_undone() {
    saman::entry(|b| {
        let clock = on_clock();
        let _clock = clock.on_this_thread();
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, calls, _, dir) = running_j1(b, d.path(), MachineRole::Shared, true, true);
        saman::lock(&calls).pause_fails = true;
        let mut told = vec![];
        for _ in 0..3 {
            told.extend(window(b, (&mut s, &out), &clock, &calls, |r| {
                r.mem_some_user_us[0] += 100_000
            }));
        }
        assert!(
            saman::lock(&calls).paused.contains(&"j1_1".to_string()),
            "the freeze was asked"
        );
        let rec = Control::read(b, &dir);
        assert!(rec.frozen_since_ms.is_none(), "{rec:?}");
        assert!(
            !told.iter().any(|f| matches!(f, Frame::Froze { .. })),
            "{told:?}"
        );
        let state = s.link.ctl.as_ref().map(|c| c.state.clone());
        assert!(
            !matches!(
                state,
                Some(forseti::control::State::Freeze { ref job, .. }) if job.0 == "j1"
            ),
            "{state:?}"
        );
    })
    .unwrap();
}

/// [D] (audit D9: act, check, then record) A refused freeze counts no freeze and no act: the record counts only the acts
/// that took (the slow before it, the shed after it).
#[test]
fn a_refused_freeze_counts_no_freeze() {
    saman::entry(|b| {
        let clock = on_clock();
        let _clock = clock.on_this_thread();
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, calls, _, dir) = running_j1(b, d.path(), MachineRole::Shared, true, true);
        saman::lock(&calls).pause_fails = true;
        for _ in 0..3 {
            window(b, (&mut s, &out), &clock, &calls, |r| {
                r.mem_some_user_us[0] += 100_000
            });
        }
        assert!(saman::lock(&calls).paused.contains(&"j1_1".to_string()));
        let rec = Control::read(b, &dir);
        // the ladder goes on past the refused freeze (its slow before, its shed after): those acts count, the freeze not
        let others = u32::from(rec.slowed) + u32::from(rec.killed);
        assert!(rec.freezes == 0 && rec.acted == others, "{rec:?}");
    })
    .unwrap();
}

/// [D] (audit D9) A thaw the platform refuses leaves the job frozen in its record (job-exec keeps the frozen time out of
/// its run time) and tells the hub nothing: no `thawed` for a job that is still frozen.
#[test]
fn a_refused_thaw_sends_no_thawed_and_keeps_the_record_frozen() {
    saman::entry(|b| {
        let clock = on_clock();
        let _clock = clock.on_this_thread();
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, calls, _, dir) = running_j1(b, d.path(), MachineRole::Shared, true, true);
        for _ in 0..3 {
            window(b, (&mut s, &out), &clock, &calls, |r| {
                r.mem_some_user_us[0] += 100_000
            });
        }
        assert_eq!(saman::lock(&calls).paused, vec!["j1_1".to_string()]);
        saman::lock(&calls).unpause_fails = true;
        let mut told = vec![];
        for _ in 0..3 {
            told.extend(window(b, (&mut s, &out), &clock, &calls, |_| {}));
        }
        assert!(
            saman::lock(&calls).unpaused.contains(&"j1_1".to_string()),
            "the thaw was asked"
        );
        let rec = Control::read(b, &dir);
        assert!(rec.frozen_since_ms.is_some(), "{rec:?}");
        assert!(
            !told.iter().any(|f| matches!(f, Frame::Thawed { .. })),
            "{told:?}"
        );
    })
    .unwrap();
}

/// [D] (audit D9) A thaw writes the job's cooldown in its record (the one store of it), so a `serve` that starts again
/// does not freeze the job again at once.
#[test]
fn a_thaw_records_the_cooldown() {
    saman::entry(|b| {
        let clock = on_clock();
        let _clock = clock.on_this_thread();
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, calls, _, dir) = running_j1(b, d.path(), MachineRole::Shared, true, true);
        for _ in 0..3 {
            window(b, (&mut s, &out), &clock, &calls, |r| {
                r.mem_some_user_us[0] += 100_000
            });
        }
        for _ in 0..3 {
            window(b, (&mut s, &out), &clock, &calls, |_| {});
        }
        assert_eq!(saman::lock(&calls).unpaused, vec!["j1_1".to_string()]);
        let rec = Control::read(b, &dir);
        assert!(
            rec.frozen_since_ms.is_none() && rec.cool_until_ms > 0,
            "{rec:?}"
        );
    })
    .unwrap();
}

/// [D] (audit D9) A slow that cannot be done (the job's slice is not found) leaves the record unslowed, and the
/// controller holds no slowed job: the record never says what the kernel did not do.
#[test]
fn a_slow_that_cannot_be_done_leaves_the_record_unslowed() {
    saman::entry(|b| {
        let clock = on_clock();
        let _clock = clock.on_this_thread();
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, calls, _, dir) =
            running_j1(b, d.path(), MachineRole::Shared, false, false);
        set_avail(&calls, 900);
        saman::lock(&calls).slow_fails = true;
        window(b, (&mut s, &out), &clock, &calls, |r| {
            r.mem_some_system_slice_us += 200_000;
            r.mem_some_system_us += 200_000;
        });
        let rec = Control::read(b, &dir);
        assert!(!rec.slowed && rec.acted == 0, "{rec:?}");
        assert!(!s.slowed("j1"));
        let slowed = s.link.ctl.as_ref().map(|c| c.slowed.clone());
        assert_eq!(slowed, Some(vec![]), "the controller's list");
    })
    .unwrap();
}

/// [D] (5.3.5) With a person at the machine and no swap a freeze would hold the memory: the controller kills one job,
/// the lowest and youngest, with the reason `evicted`; it freezes nothing.
#[test]
fn present_without_swap_kills_one_lowest_youngest() {
    saman::entry(|b| {
        let clock = on_clock();
        let _clock = clock.on_this_thread();
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, calls, _, dir) = running_j1(b, d.path(), MachineRole::Shared, true, false);
        for _ in 0..3 {
            window(b, (&mut s, &out), &clock, &calls, |r| {
                r.mem_some_user_us[0] += 100_000
            });
        }
        let c = saman::lock(&calls);
        assert_eq!(c.killed, vec!["j1_1".to_string()]);
        assert!(c.paused.is_empty(), "no swap: no freeze");
        drop(c);
        assert_eq!(
            jobexec::read_kill_reason(b, &dir).as_deref(),
            Some(jobexec::EVICTED)
        );
    })
    .unwrap();
}

/// [D] (5.3.5) The runner thaws its own freeze: once every pressure is under its hold target and the memory has room
/// for the job's need, the job goes on, its record keeps the frozen time and the hub gets `thawed`.
#[test]
fn a_frozen_job_thaws_itself_when_the_pressure_falls() {
    saman::entry(|b| {
        let clock = on_clock();
        let _clock = clock.on_this_thread();
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, calls, _, dir) = running_j1(b, d.path(), MachineRole::Shared, true, true);
        for _ in 0..3 {
            window(b, (&mut s, &out), &clock, &calls, |r| {
                r.mem_some_user_us[0] += 100_000
            });
        }
        assert_eq!(saman::lock(&calls).paused, vec!["j1_1".to_string()]);
        // the pressure falls: the counters stop growing
        let mut told = vec![];
        for _ in 0..3 {
            told.extend(window(b, (&mut s, &out), &clock, &calls, |_| {}));
        }
        assert_eq!(saman::lock(&calls).unpaused, vec!["j1_1".to_string()]);
        let rec = Control::read(b, &dir);
        assert!(
            rec.frozen_since_ms.is_none() && rec.frozen_ms > 0,
            "{rec:?}"
        );
        assert!(
            told.iter().any(|f| matches!(
                f,
                Frame::Thawed { r, frozen_ms } if *r == jr() && *frozen_ms == rec.frozen_ms
            )),
            "{told:?}"
        );
    })
    .unwrap();
}

/// [D] (5.3.5) A restart of `serve` keeps the controller's freeze: the end lets nothing go, and the new `serve` reads the
/// attempt's `control` record: it lists the job frozen with the controller's figures in its hello and does not unpause it.
#[test]
fn a_serve_restart_keeps_a_frozen_job_frozen() {
    saman::entry(|b| {
        let clock = on_clock();
        let _clock = clock.on_this_thread();
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, calls, up, _dir) =
            running_j1(b, d.path(), MachineRole::Shared, true, true);
        for _ in 0..3 {
            window(b, (&mut s, &out), &clock, &calls, |r| {
                r.mem_some_user_us[0] += 100_000
            });
        }
        assert_eq!(saman::lock(&calls).paused, vec!["j1_1".to_string()]);
        s.end(b);
        assert!(saman::lock(&calls).unpaused.is_empty(), "the end lets nothing go");
        let (mut s2, out2, calls2, _) = serve_up(
            b,
            d.path(),
            MachineRole::Shared,
            Arc::new(Mutex::new(None)),
            None,
            None,
            up,
        );
        {
            // the job has more in swap than the memory has room for: the new controller's own rule keeps it frozen too
            let mut c = saman::lock(&calls2);
            c.psi_trigger = true;
            c.swap = true;
            c.job_reads.insert(
                "j1_1".into(),
                crate::linux::probe::JobRead {
                    swap_mib: 20_000,
                    ..Default::default()
                },
            );
        }
        s2.presence.apply(&here());
        hello(b, &mut s2);
        let listed: Vec<_> = out2
            .take()
            .into_iter()
            .filter_map(|f| match f {
                Frame::HelloOk { attempts, .. } => Some(attempts),
                _ => None,
            })
            .flatten()
            .collect();
        assert!(
            matches!(listed.as_slice(), [a] if a.r == jr() && a.frozen.as_ref().is_some_and(|z| z.by.is_none() && z.signal == Some(forseti::control::Signal::MemSomeUser))),
            "{listed:?}"
        );
        assert!(
            saman::lock(&calls2).unpaused.is_empty(),
            "the start leaves the controller's freeze"
        );
    })
    .unwrap();
}

/// [D] (5.3.5) A job the controller shed is not acted on again while it ends: its record's `killed` makes it protected,
/// so a pressure that stays over the shed target kills it once, and its record counts one act.
#[test]
fn a_shed_job_is_never_shed_again_while_it_ends() {
    saman::entry(|b| {
        let clock = on_clock();
        let _clock = clock.on_this_thread();
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, calls, _, dir) =
            running_j1(b, d.path(), MachineRole::Shared, false, false);
        // the memory is short and the work slice stalls on it over the away shed target, and goes on stalling while the
        // killed job ends
        set_avail(&calls, 900);
        for _ in 0..8 {
            window(b, (&mut s, &out), &clock, &calls, |r| {
                r.mem_full_work_us += 600_000
            });
        }
        assert_eq!(saman::lock(&calls).killed, vec!["j1_1".to_string()]);
        let rec = Control::read(b, &dir);
        assert!(rec.killed && rec.acted == 1, "{rec:?}");
    })
    .unwrap();
}

/// The value of each `MemoryHigh` that `serve` wrote on a job's slice.
fn memory_highs(calls: &Shared<Calls>) -> Vec<String> {
    saman::lock(calls)
        .props
        .iter()
        .filter(|(unit, _)| unit.contains("job"))
        .flat_map(|(_, p)| p.iter())
        .filter(|(k, _)| k == "MemoryHigh")
        .map(|(_, v)| v.clone())
        .collect()
}

/// [D] (the desktop, 2026-12-24: a slow at the job's use made the kernel take its page cache back again and again, which
/// was the pressure that slowed the next job) A slow lowers the job's CPU weight and sets no memory limit on it.
#[test]
fn a_slow_sets_the_cpu_weight_and_no_memory_limit() {
    saman::entry(|b| {
        let clock = on_clock();
        let _clock = clock.on_this_thread();
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, calls, _, dir) =
            running_j1(b, d.path(), MachineRole::Shared, false, false);
        saman::lock(&calls).used_mib = Some(4000);
        set_avail(&calls, 900);
        saman::lock(&calls).props.clear();
        window(b, (&mut s, &out), &clock, &calls, |r| {
            r.mem_some_system_slice_us += 200_000;
        });
        assert!(Control::read(b, &dir).slowed, "slowed");
        assert!(
            saman::lock(&calls)
                .props
                .iter()
                .any(|(_, p)| p.iter().any(|(k, v)| k == "CPUWeight" && v == "1")),
            "its CPU weight is 1"
        );
        assert!(
            memory_highs(&calls).iter().all(|v| v == "infinity"),
            "no memory limit: {:?}",
            memory_highs(&calls)
        );
    })
    .unwrap();
}

/// [D] A `serve` that starts beside a job whose record says that an older one slowed it (with a memory limit on its slice)
/// takes that limit off at once, before any look, and the record says that the job is not slowed.
#[test]
fn a_start_takes_an_older_slow_off() {
    saman::entry(|b| {
        let clock = on_clock();
        let _clock = clock.on_this_thread();
        let d = tempfile::tempdir().unwrap();
        let (s, _out, _, up, dir) = running_j1(b, d.path(), MachineRole::Shared, false, false);
        s.end(b);
        Control {
            slowed: true,
            acted: 1,
            ..Control::default()
        }
        .write(b, &dir)
        .unwrap();
        let (_s2, _, calls2, _) = serve_up(
            b,
            d.path(),
            MachineRole::Shared,
            Arc::new(Mutex::new(None)),
            None,
            None,
            up,
        );
        assert_eq!(memory_highs(&calls2), vec!["infinity".to_string()]);
        assert!(!Control::read(b, &dir).slowed, "its record");
    })
    .unwrap();
}

/// [D] (the desktop, 2026-12-24: one attempt was shed 45 times and the attempt that held the memory never) The hub gave
/// up on attempt 1 and sent attempt 2 of the job, and attempt 1 has not ended here. The controller's act is for the job's
/// newest live attempt: that one is killed, once, and its record says so; the older one is not touched.
#[test]
fn an_act_goes_to_the_newest_live_attempt_of_a_job() {
    saman::entry(|b| {
        let clock = on_clock();
        let _clock = clock.on_this_thread();
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, calls, _, first) =
            running_j1(b, d.path(), MachineRole::Shared, false, false);
        let second = JobRef { attempt: 2, ..jr() };
        s.handle(
            b,
            Frame::Job {
                r: second.clone(),
                spec: Box::new(crate::serve::tests_spec()),
                priority: forseti::Priority::P3,
                expected: None,
                input_key: String::new(),
                head: None,
                est: crate::serve::warm_est(1024),
            },
        );
        let answer = out.take();
        assert!(
            answer.iter().any(|f| matches!(f, Frame::Admit { .. })),
            "admitted: {answer:?}"
        );
        s.handle(
            b,
            Frame::Start {
                r: second,
                image: Some(TESTS_IMAGE.into()),
                env: vec![],
                net_hosts: vec![],
                net: vec![],
                pins: vec![],
                parser: String::new(),
            },
        );
        let dir = attempts::dir(&d.path().join("root"), "j1", 2);
        eitri::fs::remove_file(b, dir.join(RESULT)).unwrap();
        out.take();
        saman::lock(&calls).used_mib = Some(4000);
        set_avail(&calls, 900);
        for _ in 0..8 {
            window(b, (&mut s, &out), &clock, &calls, |r| {
                r.mem_full_work_us += 600_000
            });
        }
        assert_eq!(saman::lock(&calls).killed, vec!["j1_2".to_string()]);
        let rec = Control::read(b, &dir);
        assert!(rec.killed && rec.acted == 1, "{rec:?}");
        assert!(!Control::read(b, &first).killed, "the older attempt");
    })
    .unwrap();
}

/// [D] The sampler's free for jobs is the controller's one figure: each push tells the telemetry thread the last `state`
/// frame's `free_for_jobs_mib`, the figure the hub shows.
#[test]
fn the_telemetry_free_for_jobs_is_the_sent_frames() {
    saman::entry(|b| {
        let clock = on_clock();
        let _clock = clock.on_this_thread();
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, calls, _, _dir) =
            running_j1(b, d.path(), MachineRole::Shared, false, false);
        window(b, (&mut s, &out), &clock, &calls, |_| {});
        let sent = s.link.sent_frame().expect("a state frame was sent");
        let (tx, rx) = std::sync::mpsc::channel();
        s.telemetry = Some(tx);
        s.telemetry_pushed = None;
        s.telemetry_push();
        let free: Vec<Option<i64>> = rx
            .try_iter()
            .filter_map(|c| match c {
                super::super::telemetry::Cmd::Targets(_, free) => Some(free),
                _ => None,
            })
            .collect();
        assert_eq!(free, vec![Some(sent.free_for_jobs_mib)]);
    })
    .unwrap();
}
