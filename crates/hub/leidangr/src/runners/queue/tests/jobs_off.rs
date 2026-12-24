//! The user's pause of a runner (`runner pause NAME`; for this machine also `runner switch --jobs off`): placement refuses
//! the runner with a typed wait that names the pause, the other machines take the jobs, a job fixed there waits and never
//! starts, and its health check waits. The registry's record keeps the word across a hub restart (its own tests).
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
                waiting.contains("local: paused by user")
                    && waiting.contains("ratatoskr runner resume local"),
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
            assert!(waiting.contains("local: paused by user"), "{waiting}");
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

// [D] pure (runner faults, item 4: one store for what the user set on a runner): the switches are the registry's record's
// (`registry/tests/pause.rs`), and the queue holds only the copy it is given: a queue opened again over the same job store
// has the defaults, whatever the old one was given
#[test]
fn the_job_store_keeps_no_switch() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            {
                let (q, _rx) = test_queue(b, dir.path(), None, false);
                assert!(q.local.jobs_on(), "on by default");
                jobs(&q, false, 100);
                q.switches_on_owner(
                    SwitchParams {
                        battery_ok: Some(false),
                        heavy_for_min: Some(60),
                        ..SwitchParams::default()
                    },
                    100,
                );
                q.flush().await;
                assert!(q.end(b).is_some(), "the old queue ended");
            }
            let (again, _rx) = test_queue(b, dir.path(), None, false);
            assert!(again.local.jobs_on(), "the defaults after the restart");
            assert_eq!(again.local.switches(), (true, None));
        })
    })
    .unwrap();
}

// [D] pure (the user, 2026-12-20: "runner pause NAME"): a paused runner is offered no job: a stage fixed to it waits with
// the reason that names the pause and the command that ends it; its health check waits too; resume offers it the stage
// and makes its check due
#[test]
fn a_paused_runner_gets_no_job_and_no_health_check_until_it_resumes() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let q = two_machines(b, dir.path());
            q.set_paused_on_owner("r1", true);
            assert!(q.paused_on_owner("r1"));
            let mut s = stage_job("x1", Priority::P3, 64);
            s.place.machine = Machine::Runner("r1".into());
            q.submit_on_owner(s, 100);
            q.tick(100);
            assert!(
                q.core(|st| st.attempts.current("x1").is_none()),
                "offered to the paused runner"
            );
            let waiting = q.row_on_owner("x1").unwrap().waiting.unwrap_or_default();
            assert!(
                waiting.contains("r1: paused by user")
                    && waiting.contains("ratatoskr runner resume r1"),
                "{waiting}"
            );
            q.check_now_on_owner("r1");
            q.tick(101);
            assert!(
                q.core(|st| st.runners.get("r1").is_some_and(|r| r.check.is_none())),
                "a paused runner's health check waits"
            );
            q.set_paused_on_owner("r1", false);
            q.tick(102);
            assert!(
                q.core(|st| st.runners.get("r1").is_some_and(|r| r.check.is_some())),
                "resume makes its check due"
            );
            assert_eq!(q.row_on_owner("x1").unwrap().machine.as_deref(), Some("r1"));
        })
    })
    .unwrap();
}

/// What became of stage `x1`, which needs the feature `gpu-x` and may go to ON only, on [`two_machines`] and a runner
/// `r2`, when only HAS has the feature and PAUSED is paused: the refusals it ended with, or none while it waits.
fn ended_with(
    b: &saman::Blocking,
    on: Machine,
    has: &str,
    paused: &str,
) -> (tempfile::TempDir, TestQueue, Option<Vec<Refusal>>) {
    let dir = tempfile::tempdir().unwrap();
    let q = two_machines(b, dir.path());
    add(&q, "r2", 600);
    hello(&q, "r2", true, 100);
    ready(&q, "r2", 8000, &[], &[], 100);
    // both runners' probes answered: what they do not offer is lacking there
    for r in ["r1", "r2"] {
        q.set_features_on_owner(r, vec![]);
    }
    q.set_features_on_owner(has, vec!["gpu-x".into()]);
    q.set_paused_on_owner(paused, true);
    let mut s = stage_job("x1", Priority::P3, 64);
    s.spec.features = vec!["gpu-x".into()];
    s.place.machine = on;
    q.submit_on_owner(s, 100);
    q.tick(100);
    let end = match q.job_on_owner("x1").unwrap().phase {
        Phase::Ended(End {
            how: jb::How::NoMachine(each),
            ..
        }) => Some(each),
        Phase::Ready { .. } => None,
        p => panic!("{p:?}"),
    };
    (dir, q, end)
}

// [D] pure (the fleet's image job of 2026-12-23, which waited for ever): a machine that the job may not go to refuses it for
// good, paused or not. A stage fixed to r1, which refuses it until the user acts, ends with r1's reason though this
// machine, or another runner, is paused: no resume of theirs could start it
#[test]
fn a_pause_of_a_machine_the_job_may_not_go_to_holds_no_job() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            for paused in [LOCAL, "r2"] {
                let (_dir, _q, end) = ended_with(b, Machine::Runner("r1".into()), paused, paused);
                let each = end.unwrap_or_else(|| panic!("{paused} paused: it waits for ever"));
                let of = |m: &str| each.iter().find(|r| r.machine == m).unwrap();
                assert!(
                    matches!(of("r1").reason, WaitReason::Features(_)),
                    "{each:?}"
                );
                assert_eq!(
                    (&of(paused).reason, &of(paused).class),
                    (&WaitReason::Pinned("r1".into()), &Class::Never),
                    "{each:?}"
                );
            }
        })
    })
    .unwrap();
}

// [D] pure: a paused machine that the job may go to is waited for, whether the job is fixed to it or free, and the resume
// starts the job there
#[test]
fn a_job_waits_for_the_resume_of_a_machine_it_may_go_to() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            for paused in [LOCAL, "r2"] {
                for on in [Machine::Auto, Machine::Runner(paused.into())] {
                    let (_dir, q, end) = ended_with(b, on.clone(), paused, paused);
                    assert!(end.is_none(), "{paused} paused, on {on:?}: {end:?}");
                    let waiting = q.row_on_owner("x1").unwrap().waiting.unwrap_or_default();
                    assert!(
                        waiting.contains(&format!("{paused}: paused by user")),
                        "{waiting}"
                    );
                    q.set_paused_on_owner(paused, false);
                    q.tick(101);
                    assert_eq!(
                        q.row_on_owner("x1").unwrap().machine.as_deref(),
                        Some(paused),
                        "on {on:?}"
                    );
                }
            }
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
