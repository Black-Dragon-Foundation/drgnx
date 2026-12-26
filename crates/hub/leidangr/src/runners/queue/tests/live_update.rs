//! A hub's update and a runner's upgrade while jobs run (the user, 2026-12-16: jobs on a runner run on through them).
//!
//! test-pattern: [D] pure: a queue fed by hand (`test_queue`), frames as a runner would send them.

use super::*;

/// Runner RUNNER's `hello-ok` on a new link at NOW, saying that attempt R still runs there (its unit lives: the new
/// `serve` found it in its folder).
fn hello_running(q: &Queue, runner: &str, r: &JobRef, now: u64) {
    hello_listing(q, runner, r, None, now);
}

/// [`hello_running`], the attempt listed FROZEN as the runner holds it.
pub(super) fn hello_listing(
    q: &Queue,
    runner: &str,
    r: &JobRef,
    frozen: Option<hofr::FrozenInfo>,
    now: u64,
) {
    let f = Frame::HelloOk {
        version: PROTO_VERSION,
        bundle: String::new(),
        hub_id: "h".into(),
        runner_id: String::new(),
        boot_id: String::new(),
        linger: true,
        attempts: vec![hofr::AttemptInfo {
            r: r.clone(),
            state: hofr::AttemptState::Running,
            log_offset: 0,
            frozen,
        }],
        missing: vec![],
        ceiling_mib: 0,
    };
    frame(q, runner, f, now);
    settle_room(q, runner, 8000, now);
}

// [D] pure (the user, 2026-12-16: an upgrade never kills a running job): a runner that lingers keeps its attempt in its
// unit through the swap, and the new `serve` takes it back at its `hello` (one owner: the serve lock). So its drain is
// told at once, with the attempt still running, no new job goes there until the swap ends, and the attempt is no
// strike: it comes back `running` from the new link's `hello-ok`, and its `finished` is taken once.
#[test]
fn an_upgrade_drain_of_a_lingering_runner_does_not_wait_and_the_attempt_survives_the_swap() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            add(&q, "r1", 600);
            hello(&q, "r1", true, 100);
            ready(&q, "r1", 8000, &[], &[], 100);
            q.submit_on_owner(job("x1", Priority::P3, 64), 100);
            assert_eq!(placed(&q, 100).as_deref(), Some("r1"));
            let a = current(&q, "x1");
            admitted(&q, "r1", &a, 256, 101);
            started(&q, "r1", &a, 101);
            let mut told = q.upgrade_drain_on_owner("r1");
            q.tick(102);
            assert_eq!(
                told.try_recv(),
                Ok(Ok(())),
                "no wait: its attempt outlives the swap"
            );
            q.submit_on_owner(job("x2", Priority::P3, 64), 102);
            q.tick(102);
            assert_eq!(
                q.row_on_owner("x2").unwrap().machine,
                None,
                "no new job until the swap ends"
            );
            // the swap: the old link ends, the new `serve` says at its hello that the attempt runs
            lost(&q, "r1", 103);
            assert!(
                q.job_on_owner("x1")
                    .is_some_and(|j| matches!(j.phase, jb::Phase::Detached { .. })),
                "the attempt is detached, not ended or requeued"
            );
            hello_running(&q, "r1", &a, 105);
            q.upgrade_done_on_owner("r1");
            assert!(
                q.job_on_owner("x1")
                    .is_some_and(|j| matches!(j.phase, jb::Phase::Running { .. })),
                "the attempt runs again, as the one attempt: {:?}",
                q.job_on_owner("x1").map(|j| j.phase)
            );
            frame(
                &q,
                "r1",
                Frame::Finished {
                    r: a,
                    result: json!({"verdict": "Pass"}),
                },
                106,
            );
            assert!(
                q.job_on_owner("x1")
                    .is_some_and(|j| j.phase.ended().is_some())
            );
        })
    })
    .unwrap();
}

// [D] pure (the user, 2026-12-16: `ratatoskr update` during a build): the hub restarts while a build runs on a lingering
// runner; the job store's restart story detaches the attempt, the new link's `hello-ok` takes it back, and the build's
// `finished` ends the job once, with its verdict, never requeued. A job still queued stays queued, with a why line that
// says that the jobs service restarted.
#[test]
fn a_build_that_ends_while_the_hub_restarts_is_ended_once_and_a_queued_job_stays_queued() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            add(&q, "r1", 600);
            hello(&q, "r1", true, 100);
            ready(&q, "r1", 8000, &[], &[], 100);
            q.submit_on_owner(job("x1", Priority::P3, 64), 100);
            assert_eq!(placed(&q, 100).as_deref(), Some("r1"));
            let a = current(&q, "x1");
            admitted(&q, "r1", &a, 256, 101);
            started(&q, "r1", &a, 101);
            // a second job is queued, not yet looked at by a place pass
            q.submit_on_owner(job("x2", Priority::P3, 64), 101);
            q.core(|st| {
                for id in ["x1", "x2"] {
                    drop(st.apply(
                        id,
                        jb::Event::HubRestarted {
                            found: jb::Found::Lost(jb::Lost::ProcessGone),
                        },
                        110,
                    ));
                }
            });
            assert!(
                q.job_on_owner("x1")
                    .is_some_and(|j| matches!(j.phase, jb::Phase::Detached { .. })),
                "the build is detached: {:?}",
                q.job_on_owner("x1").map(|j| j.phase)
            );
            let why = q
                .row_on_owner("x2")
                .and_then(|r| r.waiting)
                .unwrap_or_default();
            assert!(
                why.contains("the jobs service restarted"),
                "the queued job says so: {why:?}"
            );
            // the new hub's link: the build ended while the hub was down
            lost(&q, "r1", 111);
            hello_running(&q, "r1", &a, 120);
            frame(
                &q,
                "r1",
                Frame::Finished {
                    r: a.clone(),
                    result: json!({"verdict": "Pass"}),
                },
                121,
            );
            let j = q.job_on_owner("x1").unwrap();
            assert!(
                matches!(
                    j.phase.ended().map(|e| &e.verdict),
                    Some(forseti::Verdict::Pass)
                ),
                "the build's end is taken: {:?}",
                j.phase
            );
            assert_eq!(j.attempt, a.attempt, "no second attempt ran");
        })
    })
    .unwrap();
}

// [D] pure (audit fault 2): a user's pause of a running attempt on a runner survives the link's loss and the new link's hello:
// the runner's list says it holds the attempt frozen, so the job is frozen again, with the time box it had; when the list says
// the attempt goes on (the freeze is gone: a restarted serve let a load freeze go), it runs
#[test]
fn a_frozen_attempt_stays_frozen_through_a_lost_link_by_the_runners_list() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            add(&q, "r1", 600);
            hello(&q, "r1", true, 100);
            ready(&q, "r1", 8000, &[], &[], 100);
            q.submit_on_owner(job("x1", Priority::P3, 64), 100);
            assert_eq!(placed(&q, 100).as_deref(), Some("r1"));
            let a = current(&q, "x1");
            admitted(&q, "r1", &a, 256, 101);
            started(&q, "r1", &a, 101);
            frame(
                &q,
                "r1",
                Frame::Froze {
                    r: a.clone(),
                    need_mib: 0,
                    signal: None,
                    pct: 0,
                    since_ms: 0,
                    box_left_s: 500,
                    by: Some("ana".into()),
                    for_prio: None,
                    disk_mbs: None,
                },
                102,
            );
            let phase = |q: &Queue| q.job_on_owner("x1").map(|j| j.phase);
            assert!(matches!(phase(&q), Some(jb::Phase::Frozen { .. })), "{:?}", phase(&q));
            lost(&q, "r1", 103);
            assert!(
                matches!(phase(&q), Some(jb::Phase::Detached { kept: Some(_), .. })),
                "{:?}",
                phase(&q)
            );
            let by_ana = hofr::FrozenInfo {
                by: Some("ana".into()),
                box_left_s: 400,
                ..Default::default()
            };
            hello_listing(&q, "r1", &a, Some(by_ana), 105);
            assert!(
                matches!(
                    phase(&q),
                    Some(jb::Phase::Frozen { why: jb::phase::FrozenWhy::User { ref by }, deadline: 602, .. }) if by == "ana"
                ),
                "frozen again, its time box as before: {:?}",
                phase(&q)
            );
            lost(&q, "r1", 106);
            hello_running(&q, "r1", &a, 108);
            assert!(
                matches!(phase(&q), Some(jb::Phase::Running { .. })),
                "the list says it goes on: {:?}",
                phase(&q)
            );
        })
    })
    .unwrap();
}

// [D] pure (the c45 install, 2026-12-21: `runner upgrade desktop` lost the link three times in its restart, and the hub
// benched the runner): a link lost while the hub restarts the runner's `serve` on purpose (an upgrade, the update's
// bundle copy, a changed flag) is no strike and no loss of the day, however often; a loss after the restart is over
// counts again
#[test]
fn a_link_lost_in_a_planned_restart_is_no_strike() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            add(&q, "r1", 600);
            hello(&q, "r1", true, 100);
            ready(&q, "r1", 8000, &[], &[], 100);
            q.submit_on_owner(job("x1", Priority::P3, 64), 100);
            assert_eq!(placed(&q, 100).as_deref(), Some("r1"));
            let a = current(&q, "x1");
            admitted(&q, "r1", &a, 256, 101);
            started(&q, "r1", &a, 101);
            // the day's first loss with a job running: no strike yet
            lost(&q, "r1", 105);
            q.restart_planned_on_owner("r1");
            lost(&q, "r1", 110);
            lost(&q, "r1", 111);
            lost(&q, "r1", 116);
            let r1 = q.runner_on_owner("r1").unwrap();
            assert_eq!(
                (r1.strikes, r1.state.text().starts_with("benched")),
                (0, false),
                "a planned restart is no strike: {r1:?}"
            );
            q.restart_done_on_owner("r1");
            hello_running(&q, "r1", &a, 118);
            // the day's second loss outside a restart is a strike again
            lost(&q, "r1", 120);
            let r1 = q.runner_on_owner("r1").unwrap();
            assert_eq!(r1.strikes, 1, "a loss after the restart counts: {r1:?}");
        })
    })
    .unwrap();
}

// [D] pure (desktop, 2026-12-22: the runner's loop stood still, its link was lost, and the next dial's link ended with no
// `hello-ok` because the old `serve` still held the runner folder; the hub counted both and benched the runner): one
// outage is one loss, however many links are dialled and end before a `hello-ok`; a link that said it counts again
#[test]
fn a_link_that_never_said_hello_is_no_new_loss() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            add(&q, "r1", 600);
            hello(&q, "r1", true, 100);
            ready(&q, "r1", 8000, &[], &[], 100);
            q.submit_on_owner(job("x1", Priority::P3, 64), 100);
            assert_eq!(placed(&q, 100).as_deref(), Some("r1"));
            let a = current(&q, "x1");
            admitted(&q, "r1", &a, 256, 101);
            started(&q, "r1", &a, 101);
            // the outage, then two dials that end before their `hello-ok`
            lost(&q, "r1", 105);
            lost(&q, "r1", 150);
            lost(&q, "r1", 155);
            let r1 = q.runner_on_owner("r1").unwrap();
            assert_eq!(r1.strikes, 0, "one outage is one loss: {r1:?}");
            // the runner is back, then lost again with the job there: the day's second loss
            hello_running(&q, "r1", &a, 160);
            lost(&q, "r1", 170);
            let r1 = q.runner_on_owner("r1").unwrap();
            assert_eq!(r1.strikes, 1, "a second outage counts: {r1:?}");
        })
    })
    .unwrap();
}
