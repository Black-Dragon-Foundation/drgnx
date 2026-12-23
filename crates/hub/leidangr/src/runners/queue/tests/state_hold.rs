//! A machine's own state (its battery, its switches) is no fault of its runner and no reason to offer a job again and
//! again: a refusal for it parks the job on that machine until the state's event; a canary turned down for it never
//! benches the runner; a bench names its cause in the log; and send mode `heavy` keeps a light job on this machine
//! only while this machine can take jobs now. test-pattern: [D] pure, the queue fed by hand on the virtual clock.

use super::canary_hold::{checking, offers, ready_battery};
use super::*;
use runstav::methods::runners::SwitchParams;

/// Runner NAME benched for REASON: its fitness in jobs.db says so (the runner's state is read from it, never stored).
pub(super) fn bench(q: &Queue, name: &str, reason: &str) {
    let (name, reason) = (name.to_owned(), reason.to_owned());
    q.core(move |st| {
        let f = st.store.fitness(&name).with_bench(&reason);
        st.store.set_fitness(&name, Some(&f)).unwrap();
    });
}

/// Job x1 offered to r1 (on battery), which refuses it with `OnBattery`; each tick after makes no offer.
fn refused_on_battery(q: &Queue) {
    ready_battery(q, "r1", true, 100);
    q.submit_on_owner(job("x1", Priority::P3, 64), 100);
    assert_eq!(placed(q, 100).as_deref(), Some("r1"));
    let r = current(q, "x1");
    frame(
        q,
        "r1",
        Frame::Refuse {
            r,
            why: "OnBattery".into(),
            reason: Some(forseti::WaitReason::OnBattery),
        },
        101,
    );
}

// [D] pure (proof run ipf5: 9029 offers in 3.5 minutes): a refusal for the runner's battery gives no second offer while
// it stays on battery, whatever the ticks and the ready frames say
#[test]
fn a_refusal_for_battery_makes_no_new_offer_until_the_battery_changes() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            add(&q, "r1", 600);
            hello(&q, "r1", true, 100);
            refused_on_battery(&q);
            for now in 101..130 {
                ready_battery(&q, "r1", true, now);
                assert_eq!(placed(&q, now), None, "{now}: an offer on battery");
            }
        })
    })
    .unwrap();
}

// [D] pure: the battery changing is the event that offers the job again
#[test]
fn a_runner_that_leaves_battery_is_offered_the_refused_job_again() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            add(&q, "r1", 600);
            hello(&q, "r1", true, 100);
            refused_on_battery(&q);
            ready_battery(&q, "r1", true, 102);
            assert_eq!(placed(&q, 102), None, "still on battery");
            ready_battery(&q, "r1", false, 103);
            assert_eq!(
                placed(&q, 103).as_deref(),
                Some("r1"),
                "offered again on mains"
            );
        })
    })
    .unwrap();
}

/// Runner NAME's probe answered at NOW (a pass), and its clock read.
fn probe_answered(q: &Queue, name: &str, now: u64) {
    frame(
        q,
        name,
        Frame::ProbeResult {
            facts: Some(sleipnir::proto::Facts {
                disk_free_gb: 100,
                ..Default::default()
            }),
            missing: vec![],
            limits: None,
            features: vec![],
            mem_available_mib: 8192,
        },
        now,
    );
    q.on_link(
        LinkEvent::Clock {
            runner: name.into(),
            skew: health::Skew {
                ms: 0,
                within_ms: 5,
            },
            slow: None,
            watch: None,
        },
        now,
    );
}

// [D] pure (proof run ipf5: `local` benched after two checks whose canary was turned down on battery): a canary
// turned down for battery is no fact about the runner's health. Two checks on battery bench nothing; the check waits
// for the battery and ends with a pass when the runner is on mains
#[test]
fn a_canary_turned_down_on_battery_never_benches_the_runner() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            add(&q, "r1", 600);
            hello(&q, "r1", true, 100);
            ready_battery(&q, "r1", true, 100);
            let mut now = 100;
            for round in 0..2 {
                q.check_now_on_owner("r1");
                q.tick(now);
                if round == 0 {
                    // the check began with this tick: its probe is answered
                    probe_answered(&q, "r1", now);
                }
                offers(&q, now, now + health::CHECK_WAIT_S + 4, true);
                now += health::CHECK_WAIT_S + 6;
                let state = q.runner_on_owner("r1").unwrap().state.text();
                assert!(!state.contains("benched"), "benched on battery: {state}");
            }
            assert!(checking(&q, "r1"), "the check waits for the battery");
            // the runner is on mains: its canary is offered, passes, and the check ends with a pass
            ready_battery(&q, "r1", false, now);
            q.tick(now);
            let canary = canary_of(&q, "r1").expect("a canary once off battery");
            let c = current(&q, &canary);
            admitted(&q, "r1", &c, 256, now);
            started(&q, "r1", &c, now);
            frame(
                &q,
                "r1",
                Frame::Finished {
                    r: c,
                    result: json!({ "verdict": "Pass" }),
                },
                now,
            );
            q.tick(now);
            assert!(!checking(&q, "r1"), "the pass ended the check");
            let state = q.runner_on_owner("r1").unwrap().state.text();
            assert!(!state.contains("benched"), "{state}");
        })
    })
    .unwrap();
}

// [D] pure (proof run ipf5: a bench with no WARN): a bench by a failed health check says so in the log at WARN, with
// its typed reason, as a bench by a job's strike does; `runner list` shows the same reason
#[test]
fn a_bench_by_the_health_check_warns_with_its_reason() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            add(&q, "r1", 600);
            let log = q.core(|_| annall::daily::capture());
            hello(&q, "r1", true, 100);
            q.tick(100);
            check_answered(&q, "r1", "Red", 101);
            q.check_now_on_owner("r1");
            q.tick(300);
            check_answered(&q, "r1", "Red", 301);
            let state = q.runner_on_owner("r1").unwrap().state.text();
            assert!(state.contains("benched"), "{state}");
            let text = String::from_utf8_lossy(&saman::lock(&log)).to_string();
            let warn = text
                .lines()
                .find(|l| l.contains("r1 is benched") && l.contains("WARN"))
                .unwrap_or_else(|| panic!("no WARN line for the bench: {text}"));
            assert!(warn.contains("the canary"), "{warn}");
        })
    })
    .unwrap();
}

/// A queue with this machine's own runner and runner r1 ready, a light stage of a `heavy` send project submitted as
/// x1 at 100 (the switch is on, the runner `Ready`).
fn light_stage(q: &Queue) {
    let mut s = stage_job("x1", Priority::P3, 64);
    s.place.send = SendMode::Heavy;
    s.spec.weight = forseti::Weight::Light;
    q.submit_on_owner(s, 100);
}

/// This machine's own runner and runner r1, ready, on mains.
fn two_machines(b: &saman::Blocking, dir: &std::path::Path) -> TestQueue {
    let (q, _rx) = test_queue(b, dir, None, false);
    local_runner(&q, &[]);
    add(&q, "r1", 600);
    hello(&q, "r1", true, 100);
    ready(&q, "r1", 8000, &[], &[], 100);
    q
}

// [D] pure (the manager's decision, 2026-12-15): send mode `heavy` keeps a light stage on this machine only while this
// machine can take jobs; with its runner benched the stage goes to r1
#[test]
fn a_light_stage_goes_to_the_runner_while_this_machines_runner_is_benched() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let q = two_machines(b, dir.path());
            bench(&q, LOCAL, "a test");
            light_stage(&q);
            q.tick(100);
            let row = q.row_on_owner("x1").unwrap();
            assert_eq!(row.machine.as_deref(), Some("r1"), "{:?}", row.waiting);
        })
    })
    .unwrap();
}

// [D] pure: the same with this machine on battery and its pause set (`--battery-ok off`); by default this machine takes
// jobs on battery, so the light stage stays here
#[test]
fn a_light_stage_goes_to_the_runner_while_this_machine_pauses_on_battery() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let pause = |on: bool| SwitchParams {
                battery_ok: Some(!on),
                ..SwitchParams::default()
            };
            let q = two_machines(b, dir.path());
            q.switches_on_owner(pause(true), 100);
            ready_battery(&q, LOCAL, true, 100);
            light_stage(&q);
            q.tick(100);
            let row = q.row_on_owner("x1").unwrap();
            assert_eq!(row.machine.as_deref(), Some("r1"), "{:?}", row.waiting);
            // a job for this machine only waits, and its reason names the battery
            let mut here = stage_job("x3", Priority::P3, 64);
            here.place.machine = Machine::Local;
            q.submit_on_owner(here, 100);
            q.tick(100);
            let why = q.row_on_owner("x3").unwrap().waiting.unwrap_or_default();
            assert!(why.contains("battery"), "{why}");

            let dir = tempfile::tempdir().unwrap();
            let q = two_machines(b, dir.path());
            ready_battery(&q, LOCAL, true, 101);
            let mut s = stage_job("x2", Priority::P3, 64);
            s.place.send = SendMode::Heavy;
            s.spec.weight = forseti::Weight::Light;
            q.submit_on_owner(s, 101);
            q.tick(101);
            let row = q.row_on_owner("x2").unwrap();
            assert_eq!(row.machine.as_deref(), Some(LOCAL), "{:?}", row.waiting);
        })
    })
    .unwrap();
}

// [D] pure: with this machine benched and the only runner away, no machine takes the job: it waits, and its reason
// names each machine with its cause
#[test]
fn a_job_no_machine_can_take_names_each_machines_cause() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, false);
            local_runner(&q, &[]);
            // r1 never linked: away
            add(&q, "r1", 600);
            bench(&q, LOCAL, "a test");
            light_stage(&q);
            q.tick(100);
            let waiting = q.row_on_owner("x1").unwrap().waiting.unwrap_or_default();
            assert!(
                waiting.contains("local") && waiting.contains("benched") && waiting.contains("r1"),
                "{waiting}"
            );
        })
    })
    .unwrap();
}
