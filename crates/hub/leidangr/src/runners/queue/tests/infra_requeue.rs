//! An attempt that could not start on a healthy runner (`infra: setup`, the proof run ipf11) goes back to the queue with
//! no strike for the runner; its health check is made due, which proves the runner or benches it. The send count of the
//! job is the store's, and its bound is the setting `jobs.sizing.infra-setup-max`. test-pattern: [D] pure, the queue fed
//! by hand.

use super::*;

/// Job x1 offered to r1, which started it and then reports it ended with VERDICT.
fn ended_with(q: &Queue, verdict: Value, now: u64) {
    let r = current(q, "x1");
    admitted(q, "r1", &r, 256, now);
    started(q, "r1", &r, now);
    frame(
        q,
        "r1",
        Frame::Finished {
            r,
            result: json!({ "verdict": verdict }),
        },
        now,
    );
}

// [D] pure: the first `infra: setup` end of a job is no end and no strike (the job is back in the queue and the runner's
// check is due); the end that follows the last allowed send is the job's end and the runner's strike
#[test]
fn a_setup_end_that_runs_again_is_no_strike_and_the_last_one_is() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            add(&q, "r1", 600);
            hello(&q, "r1", true, 100);
            ready(&q, "r1", 8000, &[], &[], 100);
            q.core(|st| st.runners.get_mut("r1").unwrap().next_check = 0);
            q.submit_on_owner(job("x1", Priority::P3, 64), 100);
            let strikes = |q: &Queue| q.core(|st| st.store.fitness("r1").count());
            let mut now = 100;
            for sent in 1..=forseti::SizingSettings::default().infra_setup_max {
                assert_eq!(placed(&q, now).as_deref(), Some("r1"), "offer {sent}");
                ended_with(&q, json!({"Infra": "setup"}), now + 5);
                assert_eq!(strikes(&q), 0, "send {sent}: no strike");
                assert!(
                    q.job_on_owner("x1")
                        .is_some_and(|j| j.phase.ended().is_none()),
                    "send {sent}: back in the queue, not ended"
                );
                now += 10;
                ready(&q, "r1", 8000, &[], &[], now);
            }
            assert_ne!(
                q.core(|st| st.runners["r1"].next_check),
                0,
                "the runner's check is due: it proves the runner or benches it"
            );
            // the allowed sends are used: the next such end is the job's and counts against the runner
            assert_eq!(placed(&q, now).as_deref(), Some("r1"));
            ended_with(&q, json!({"Infra": "setup"}), now + 5);
            assert_eq!(strikes(&q), 1, "the end that fails the job is a strike");
            assert!(
                q.job_on_owner("x1")
                    .is_none_or(|j| j.phase.ended().is_some()),
                "the job is ended"
            );
        })
    })
    .unwrap();
}

/// How many `infra: setup` ends of job x1 on r1 go back to the queue before one ends it (x1 queued on r1 at 100).
fn sends_before_the_end(q: &Queue) -> u32 {
    let mut now = 100;
    for sent in 0..10 {
        assert_eq!(placed(q, now).as_deref(), Some("r1"), "offer {sent}");
        ended_with(q, json!({"Infra": "setup"}), now + 5);
        if q.job_on_owner("x1")
            .is_none_or(|j| j.phase.ended().is_some())
        {
            return sent;
        }
        now += 10;
        ready(q, "r1", 8000, &[], &[], now);
    }
    panic!("the job never ended");
}

/// A queue with runner r1 (its check not due) whose `jobs.sizing` is TABLE, and job x1 (with the project's table
/// PROJECT).
fn queue_with(
    b: &saman::Blocking,
    dir: &std::path::Path,
    table: Value,
    project: Option<Value>,
) -> TestQueue {
    let (q, _rx) = test_queue(b, dir, None, true);
    add(&q, "r1", 600);
    hello(&q, "r1", true, 100);
    ready(&q, "r1", 8000, &[], &[], 100);
    q.core(|st| st.runners.get_mut("r1").unwrap().next_check = 0);
    q.read_sizing(Arc::new(move || table.clone()));
    let mut s = job("x1", Priority::P3, 64);
    s.place.sizing = project.map(|v| crate::runners::sizing_table::ProjectSizing::of(&v));
    q.submit_on_owner(s, 100);
    q
}

// [D] pure: the send count is the setting `infra-setup-max`: the user's table, the runner's own key over it, and a
// project's table only lower (a higher count is refused)
#[test]
fn a_changed_infra_setup_max_changes_how_many_sends_a_job_gets() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let cases = [
                (json!({}), None, 2),
                (json!({"infra-setup-max": 0}), None, 0),
                (json!({"infra-setup-max": 4}), None, 4),
                (
                    json!({"infra-setup-max": 4, "machine": {"r1": {"infra-setup-max": 1}}}),
                    None,
                    1,
                ),
                (
                    json!({"infra-setup-max": 4}),
                    Some(json!({"infra-setup-max": 1})),
                    1,
                ),
                (
                    json!({"infra-setup-max": 1}),
                    Some(json!({"infra-setup-max": 9})),
                    1,
                ),
            ];
            for (table, project, want) in cases {
                let dir = tempfile::tempdir().unwrap();
                let q = queue_with(b, dir.path(), table.clone(), project.clone());
                assert_eq!(
                    sends_before_the_end(&q),
                    want,
                    "{table} with the project's {project:?}"
                );
            }
        })
    })
    .unwrap();
}
