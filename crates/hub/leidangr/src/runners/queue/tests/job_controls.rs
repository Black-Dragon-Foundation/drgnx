//! The manual controls of a queued job (batch 10, item 4): `jobs move` records who moved it, `jobs start --force` passes
//! the soft holds (a battery, a pressure) and records who forced it, and the hard limits (the
//! architecture) still refuse. test-pattern: [D] pure, the queue fed by hand.

use super::super::place::offer_spec;
use super::canary_hold::ready_battery;
use super::*;

/// An agent's session, as the hub names it in a record.
const AGENT: &str = "agent w1 (session s7)";

/// A `ready` of r1 at NOW that keeps the hold of REASON: on battery. (A pressure is the controller's hold now: a runner
/// that holds pulls no job, forced or not, and refuses none for it.)
fn ready_keeping(q: &Queue, _reason: &forseti::WaitReason, now: u64) {
    ready_battery(q, "r1", true, now);
}

/// Job x1 offered to r1 (on battery), which refuses it for REASON; the ticks after make no offer.
fn refused_for(q: &Queue, reason: &forseti::WaitReason) {
    ready_battery(q, "r1", true, 100);
    q.submit_on_owner(job("x1", Priority::P3, 64), 100);
    assert_eq!(placed(q, 100).as_deref(), Some("r1"));
    let r = current(q, "x1");
    frame(
        q,
        "r1",
        Frame::Refuse {
            r,
            why: "refused".into(),
            reason: Some(reason.clone()),
        },
        101,
    );
    for now in 102..105 {
        ready_keeping(q, reason, now);
        assert_eq!(placed(q, now), None, "{now}: held, no offer");
    }
}

/// The record of job x1's placement.
fn place_of(q: &Queue) -> (Option<String>, Option<String>) {
    q.core(|st| {
        let j = st.job("x1").expect("the job");
        (j.place.moved_by.clone(), j.place.forced_by.clone())
    })
}

// [D] pure (2026-12-22: the light jobs that waited kept the mode of their start): a queued job goes by its project's send
// mode as it is now. A wider mode sends away only a job that is ready to leave (its inputs are frozen and its starter's
// `machines` cell was asked); a narrower one keeps every job here; another project's job is left alone
#[test]
fn a_waiting_job_goes_by_its_projects_send_mode_of_now() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, false);
            let light = |id: &str, project: &str, key: Option<&str>| {
                let mut s = job(id, Priority::P3, 64);
                s.spec.project = forseti::ProjectId::from(project);
                s.place.send = SendMode::Heavy;
                s.inputs = key.map(|k| frozen(k, 1));
                s
            };
            q.submit_on_owner(light("x1", "p1", Some("k1")), 100);
            q.submit_on_owner(light("x2", "p1", None), 100);
            let mut unasked = light("x3", "p1", Some("k3"));
            unasked.place.cell_unasked = true;
            q.submit_on_owner(unasked, 100);
            q.submit_on_owner(light("x4", "p2", Some("k4")), 100);
            let send = |id: &'static str| q.core(move |st| st.job(id).unwrap().place.send);
            let p1 = |m: SendMode| move |p: &str| (p == "p1").then_some(m);

            assert_eq!(q.send_modes_on_owner(p1(SendMode::All)), ["x1"]);
            assert_eq!(send("x1"), SendMode::All);
            assert_eq!(send("x2"), SendMode::Heavy, "it has no inputs for a runner");
            assert_eq!(send("x3"), SendMode::Heavy, "its cell was not asked");
            assert_eq!(send("x4"), SendMode::Heavy, "the settings do not know p2");

            let mut narrowed = q.send_modes_on_owner(p1(SendMode::None));
            narrowed.sort();
            assert_eq!(narrowed, ["x1", "x2", "x3"]);
            assert!(q.send_modes_on_owner(p1(SendMode::None)).is_empty());
        })
    })
    .unwrap();
}

// [D] pure: a move records who did it, an agent's session by name and session id; the job is placed on the machine
#[test]
fn a_move_records_who_did_it() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            q.submit_on_owner(job("x1", Priority::P3, 64), 100);
            q.tick(100);
            two_runners(&q, 101);
            assert_eq!(
                q.move_job_on_owner("x1", Machine::Runner("r2".into()), AGENT),
                Ok(Moved::Requeued)
            );
            assert_eq!(place_of(&q), (Some(AGENT.to_string()), None));
            q.tick(102);
            assert_eq!(q.row_on_owner("x1").unwrap().machine.as_deref(), Some("r2"));
        })
    })
    .unwrap();
}

// [D] pure: a move that a machine refuses (a runner the queue does not know) records nobody
#[test]
fn a_refused_move_records_nobody() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            q.submit_on_owner(job("x1", Priority::P3, 64), 100);
            let e = q
                .move_job_on_owner("x1", Machine::Runner("nope".into()), AGENT)
                .unwrap_err();
            assert!(e.message().contains("no runner nope"), "{e}");
            assert_eq!(place_of(&q), (None, None));
        })
    })
    .unwrap();
}

// [D] pure: a job held off r1 for its battery is offered there at once when it is forced, though r1 stays on battery;
// the record names who forced it
#[test]
fn a_forced_job_is_offered_past_a_battery_hold() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            add(&q, "r1", 600);
            hello(&q, "r1", true, 100);
            refused_for(&q, &forseti::WaitReason::OnBattery);
            assert_eq!(q.force_job_on_owner("x1", AGENT), Ok(()));
            ready_battery(&q, "r1", true, 105);
            pull_now(&q, "r1", 105);
            assert_eq!(placed(&q, 105).as_deref(), Some("r1"));
            assert_eq!(place_of(&q), (None, Some(AGENT.to_string())));
        })
    })
    .unwrap();
}

// [D] pure: a hard limit holds whatever is forced: a job for another architecture is never offered to a runner of
// this one, and its record still names who forced it
#[test]
fn a_forced_job_still_meets_the_hard_limits() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            add(&q, "r1", 600);
            hello(&q, "r1", true, 100);
            ready(&q, "r1", 8000, &[], &[], 100);
            let mut s = job("x1", Priority::P3, 64);
            s.place.arch = Some("aarch64".into());
            q.submit_on_owner(s, 100);
            assert_eq!(placed(&q, 100), None);
            assert_eq!(q.force_job_on_owner("x1", "user"), Ok(()));
            assert_eq!(placed(&q, 101), None, "r1 is x86_64: forced or not");
        })
    })
    .unwrap();
}

// [D] pure: a job that is not queued (it runs) is not forced: the command says so and records nothing
#[test]
fn a_running_job_is_not_forced() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            add(&q, "r1", 600);
            hello(&q, "r1", true, 100);
            ready(&q, "r1", 8000, &[], &[], 100);
            q.submit_on_owner(job("x1", Priority::P3, 64), 100);
            assert_eq!(placed(&q, 100).as_deref(), Some("r1"));
            let e = q.force_job_on_owner("x1", "user").unwrap_err();
            assert!(e.message().contains("not queued"), "{e}");
            assert_eq!(place_of(&q), (None, None));
            let e = q.force_job_on_owner("nope", "user").unwrap_err();
            assert!(e.message().contains("no job nope"), "{e}");
        })
    })
    .unwrap();
}

// [D] pure (batch 10 follow-up, item 2): `jobs move --restart` of a job that runs on r1 ends its attempt there, queues it
// again on r2, and the record notes who asked, when, the attempt that was ended and the machine it ran on
#[test]
fn a_restart_records_who_when_and_the_attempt_it_ended() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            two_runners(&q, 100);
            q.submit_on_owner(job("x1", Priority::P3, 64), 100);
            q.tick(100);
            let r = current(&q, "x1");
            started(&q, "r1", &r, 101);
            assert_eq!(
                q.move_job_on_owner("x1", Machine::Runner("r2".into()), AGENT),
                Ok(Moved::Running("r1".into()))
            );
            q.restart_on_on_owner("x1", Machine::Runner("r2".into()), AGENT, 102)
                .unwrap();
            assert_eq!(
                q.core(|st| st.attempts.attempt("x1", 1).map(|a| a.state)),
                Some(attempts::AttemptState::Requeued)
            );
            q.tick(103);
            assert_eq!(q.row_on_owner("x1").unwrap().machine.as_deref(), Some("r2"));
            let notes = q.core(|st| st.job("x1").unwrap().place.restarts.clone());
            assert_eq!(
                notes,
                vec![RestartNote {
                    by: AGENT.into(),
                    at: 102,
                    attempt: 1,
                    from: "r1".into(),
                }]
            );
        })
    })
    .unwrap();
}

// [D] pure (batch 10 follow-up, item 3): the spec an offer carries says a job was started past its soft holds only when
// it was (`derived.forced`, which the runner's admission reads), and it carries the CPU limit of the job's history
#[test]
fn an_offer_carries_the_forced_flag_only_for_a_forced_job() {
    let s = job("x1", Priority::P3, 64);
    let mut place = s.place.clone();
    let limit = forseti::history::CpuLimit {
        limit_s: 7,
        runs: 11,
    };
    let plain = offer_spec(&s.spec, &place, None, Some(limit));
    assert!(!plain.derived.forced);
    assert_eq!(
        (plain.derived.cpu_s, plain.derived.cpu_runs),
        (Some(7), 11),
        "the limit and the runs it came from"
    );
    place.forced_by = Some(AGENT.into());
    let forced = offer_spec(&s.spec, &place, None, None);
    assert!(forced.derived.forced);
    assert_eq!(forced.derived.cpu_s, None);
}
