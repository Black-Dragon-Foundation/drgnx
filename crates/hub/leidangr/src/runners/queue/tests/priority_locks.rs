//! A job that holds a state path takes the priority of the jobs that wait for it (the concurrency audit, C12).
//! test-pattern: [D] pure, the queue fed by hand.

use super::*;

/// The effective priority of job ID now.
fn effective(q: &Queue, id: &str) -> Priority {
    let id = id.to_string();
    q.core(move |st| {
        let all: Vec<Job> = st
            .store
            .live_arcs()
            .iter()
            .map(|j| Queue::forseti_job(j))
            .collect();
        Queue::effective_in(st, &all)[&JobId(id)]
    })
}

// [D] pure: a P1 job waits for a path that a P5 job holds: the holder runs with the waiter's priority, so a stream of jobs
// of middle priority never keeps it back (nor the P1 job that waits for it)
#[test]
fn the_holder_of_a_state_path_takes_the_priority_of_its_waiter() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            add(&q, "r1", 600);
            hello(&q, "r1", true, 100);
            ready(&q, "r1", 8000, &[], &[], 100);
            let mut holder = job("x2", Priority::P5, 64);
            holder.spec.state = vec!["/p".into()];
            q.submit_on_owner(holder, 100);
            q.tick(100);
            assert_eq!(
                effective(&q, "x2"),
                Priority::P5,
                "nothing waits for it yet"
            );
            let mut waiter = job("x1", Priority::P1, 64);
            waiter.spec.state = vec!["/p".into()];
            q.submit_on_owner(waiter, 101);
            q.tick(101);
            assert!(
                matches!(
                    q.job_on_owner("x1").map(|j| j.phase),
                    Some(Phase::Held(Held::StatePath { .. }))
                ),
                "{:?}",
                q.job_on_owner("x1").map(|j| j.phase)
            );
            assert_eq!(
                effective(&q, "x2"),
                Priority::P1,
                "the holder takes its waiter's priority"
            );
        })
    })
    .unwrap();
}
