//! test-pattern: pure (D): a job placed and launched on this machine (its process is a fact the test gives), then stopped.
//! The store's stop of a job here is a kill of its unit ([`jb::Effect::Kill`]): the queue hands it to the job layer as an
//! outcome ([`Outcome::Kill`]), whoever asked for the stop, and again when a restarted hub finds the unit alive (audit
//! finding 5: the effect was carried out as nothing).

use super::*;

/// Job `x1` placed on this machine and launched there (its process started at 100).
fn x1_running_here(q: &Queue) {
    q.submit_on_owner(job("x1", Priority::P3, 64), 100);
    let t = q.tick(100);
    assert!(t.starts.iter().any(|s| s == "x1"), "{:?}", t.starts);
    q.launched_on_owner(
        "x1",
        crate::runners::job::Proc {
            pid: 1,
            start_time: 1,
            pgid: 1,
            boot_id: String::new(),
            unit: None,
            relay: None,
            keyed: false,
            entity: None,
            at: 100.0,
        },
    )
    .unwrap();
}

// [D] pure: a stop of a job here (the user's, or the hub's for a copy no job wants) gives the job layer a kill of its unit
#[test]
fn a_stop_of_a_job_here_gives_the_job_layer_its_kill() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, false);
            x1_running_here(&q);
            let stopped = q.stop_on_owner("x1", "user", 150).unwrap();
            assert!(
                matches!(
                    stopped,
                    Phase::Stopping {
                        site: Site::Local,
                        ..
                    }
                ),
                "{stopped:?}"
            );
            let t = q.tick(151);
            assert!(
                t.outcomes.contains(&Outcome::Kill { id: "x1".into() }),
                "{:?}",
                t.outcomes
            );
        })
    })
    .unwrap();
}

// [D] pure: a hub that starts again and finds the unit of a stopping job alive asks the job layer for the kill again, and
// the job stays stopping, with a time at which the queue looks again
#[test]
fn a_restart_that_finds_a_stopping_job_alive_gives_the_job_layer_its_kill() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, false);
            x1_running_here(&q);
            q.stop_on_owner("x1", "user", 150).unwrap();
            let out = q.restart_on_owner(["x1".to_string()].into(), 200);
            assert!(out.contains(&Outcome::Kill { id: "x1".into() }), "{out:?}");
            assert!(
                matches!(
                    q.job_on_owner("x1").unwrap().phase,
                    Phase::Stopping {
                        site: Site::Local,
                        ..
                    }
                ),
                "{:?}",
                q.job_on_owner("x1").unwrap().phase
            );
            assert!(
                q.next_due_on_owner(200)
                    .is_some_and(|d| d <= 150 + jb::STOP_WAIT_S),
                "the wait of the stop is a time the queue looks at"
            );
        })
    })
    .unwrap();
}
