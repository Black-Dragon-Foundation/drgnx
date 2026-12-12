//! The user's switch that keeps every job off this machine (`runner switch --jobs off`): placement refuses this machine
//! with a typed wait that names the switch, the other machines take the jobs, a job fixed here waits and never starts,
//! and the word survives a hub restart.
//! test-pattern: [D] pure (the queue's links are fed by hand; no clock, no process, no socket).

use super::*;
use runstav::methods::runners::SwitchParams;

/// The switch set to ON (the one writer is the queue's own turn: [`Queue::switches_in`]).
fn jobs(q: &Queue, on: bool, now: u64) -> runstav::methods::runners::Switches {
    q.switches_on_owner(
        SwitchParams {
            jobs: Some(on),
            ..SwitchParams::default()
        },
        now,
    )
}

/// A queue whose machine has room, with its own runner linked and runner `r1` ready.
fn two_machines(b: &saman::Blocking, dir: &std::path::Path) -> TestQueue {
    let (q, _rx) = test_queue(b, dir, None, false);
    local_runner(&q, &[]);
    add(&q, "r1", 600);
    hello(&q, "r1", true, 100);
    ready(&q, "r1", 8000, &[], &[], 100);
    q
}

// [D] pure: with the switch off a light job that may go anywhere is placed on the runner, never started here, though this
// machine has room; the answer of the switch says it is off
#[test]
fn a_light_job_goes_to_the_runner_while_jobs_are_off() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let q = two_machines(b, dir.path());
            assert!(!jobs(&q, false, 100).jobs, "the answer says it is off");
            q.submit_on_owner(job("x1", Priority::P3, 64), 100);
            let t = q.tick(100);
            assert!(t.starts.is_empty(), "started here: {:?}", t.starts);
            assert_eq!(q.row_on_owner("x1").unwrap().machine.as_deref(), Some("r1"));
        })
    })
    .unwrap();
}

// [D] pure (the switch proof run of 2026-12-11: `fmt` and `deny` waited 25 minutes): under the project's default send mode
// (`heavy`) a light stage stays off the runners while this machine takes jobs; with the switch off every job goes to a
// runner (docs/guide/jobs.md), so the light stage goes to r1 at once, and `jobs why` of its placement does not name the
// send mode as what kept a machine off
#[test]
fn a_light_stage_of_a_heavy_send_project_goes_to_the_runner_while_jobs_are_off() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let q = two_machines(b, dir.path());
            let light = |id: &str| {
                let mut s = stage_job(id, Priority::P3, 64);
                s.place.send = SendMode::Heavy;
                s.spec.weight = forseti::Weight::Light;
                s
            };
            // the switch on: the send mode keeps the light stage here, on this machine's own runner
            q.submit_on_owner(light("x0"), 99);
            q.tick(99);
            assert_eq!(
                q.row_on_owner("x0").unwrap().machine.as_deref(),
                Some(LOCAL),
                "the send mode keeps a light stage on this machine while its jobs are on"
            );
            jobs(&q, false, 100);
            q.submit_on_owner(light("x1"), 100);
            q.tick(100);
            let row = q.row_on_owner("x1").unwrap();
            assert_eq!(
                row.machine.as_deref(),
                Some("r1"),
                "waiting: {:?}",
                row.waiting
            );
        })
    })
    .unwrap();
}

// [D] pure: a job fixed to this machine waits with the reason that names the switch and the command that turns it on,
// and never starts; the switch turned on lets it start, at the next try
#[test]
fn a_job_pinned_here_waits_for_the_switch_and_starts_when_it_is_on() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let q = two_machines(b, dir.path());
            jobs(&q, false, 100);
            q.submit_on_owner(here_job("x1", Priority::P3, 64), 100);
            let t = q.tick(100);
            assert!(t.starts.is_empty(), "started here: {:?}", t.starts);
            let waiting = q.row_on_owner("x1").unwrap().waiting.unwrap_or_default();
            assert!(
                waiting.contains("local: this machine's jobs are switched off")
                    && waiting.contains("ratatoskr runner switch --jobs on"),
                "{waiting}"
            );
            assert!(
                q.tick(101).starts.is_empty(),
                "a second try started it here"
            );
            assert!(jobs(&q, true, 102).jobs);
            assert_eq!(
                q.tick(102).starts,
                vec!["x1".to_string()],
                "the switch on did not let it start"
            );
        })
    })
    .unwrap();
}

// [D] pure: a runner job (a stage) that may only go to this machine's own runner waits the same way and is offered
// nothing; the switch on offers it there
#[test]
fn a_stage_pinned_to_this_machines_runner_waits_while_jobs_are_off() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let q = two_machines(b, dir.path());
            jobs(&q, false, 100);
            let mut s = stage_job("x1", Priority::P3, 64);
            s.place.machine = Machine::Runner(LOCAL.into());
            q.submit_on_owner(s, 100);
            q.tick(100);
            assert!(
                q.core(|st| st.attempts.current("x1").is_none()),
                "offered to this machine's runner"
            );
            let waiting = q.row_on_owner("x1").unwrap().waiting.unwrap_or_default();
            assert!(
                waiting.contains("local: this machine's jobs are switched off"),
                "{waiting}"
            );
            jobs(&q, true, 101);
            q.tick(101);
            assert_eq!(
                q.row_on_owner("x1").unwrap().machine.as_deref(),
                Some(LOCAL)
            );
        })
    })
    .unwrap();
}

// [D] pure: the word is kept in the job store: a queue opened again over the same file, its machine new, has the switch
// off, and the switch turned on again is kept the same way
#[test]
fn the_switch_survives_a_hub_restart() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            {
                let (q, _rx) = test_queue(b, dir.path(), None, false);
                assert!(q.local.jobs_on(), "on by default");
                jobs(&q, false, 100);
                q.flush().await;
                assert!(q.end(b).is_some(), "the old queue ended");
            }
            let (again, _rx) = test_queue(b, dir.path(), None, false);
            assert!(!again.local.jobs_on(), "off after the restart");
            jobs(&again, true, 200);
            again.flush().await;
            assert!(again.end(b).is_some(), "the second queue ended");
            let (third, _rx) = test_queue(b, dir.path(), None, false);
            assert!(third.local.jobs_on(), "on after the second restart");
        })
    })
    .unwrap();
}

// [D] pure: the laptop's three switches are kept in the job store as `jobs` is: a queue opened again over the same file has
// them as set (a laptop-only mode that has run out is not on), and switches put back to their defaults leave nothing to
// restore
#[test]
fn the_laptop_switches_survive_a_hub_restart() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            {
                let (q, _rx) = test_queue(b, dir.path(), None, false);
                assert_eq!(q.local.switches(), (false, None, None), "defaults");
                let s = q.switches_on_owner(
                    SwitchParams {
                        battery_ok: Some(true),
                        heavy_for_min: Some(90),
                        max_job_mib: Some(4096),
                        ..SwitchParams::default()
                    },
                    1000,
                );
                assert_eq!(s.heavy_until, Some(1000 + 90 * 60));
                q.flush().await;
                assert!(q.end(b).is_some(), "the old queue ended");
            }
            let (again, _rx) = test_queue(b, dir.path(), None, false);
            assert_eq!(
                again.local.switches(),
                (true, Some(1000 + 90 * 60), Some(4096)),
                "as set, after the restart"
            );
            assert!(
                again.local.heavy_mode_at(2000),
                "the mode is on in its time"
            );
            assert!(
                !again.local.heavy_mode_at(1000 + 90 * 60 + 1),
                "and over after it"
            );
            again.switches_on_owner(
                SwitchParams {
                    battery_ok: Some(false),
                    heavy_for_min: Some(0),
                    max_job_mib: Some(0),
                    ..SwitchParams::default()
                },
                3000,
            );
            again.flush().await;
            assert!(again.end(b).is_some(), "the second queue ended");
            let (third, _rx) = test_queue(b, dir.path(), None, false);
            assert_eq!(
                third.local.switches(),
                (false, None, None),
                "defaults again after the second restart"
            );
        })
    })
    .unwrap();
}

// [D] pure: status and the machine line say the switch, typed: a `jobs-off` part of `status.degraded` and the machine
// line's `jobs_off`
#[test]
fn status_and_the_machine_line_say_jobs_off() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let q = two_machines(b, dir.path());
            assert!(q.local_degraded().is_empty());
            assert!(!q.machine_block_on_owner(100).iter().any(|m| m.jobs_off));
            jobs(&q, false, 100);
            let kinds: Vec<String> = q.local_degraded().into_iter().map(|d| d.kind).collect();
            assert_eq!(kinds, vec!["jobs-off".to_string()]);
            let lines = q.machine_block_on_owner(100);
            let local = lines.iter().find(|m| m.name == LOCAL).unwrap();
            assert!(local.jobs_off, "{local:?}");
            assert!(lines.iter().filter(|m| m.jobs_off).count() == 1);
        })
    })
    .unwrap();
}
