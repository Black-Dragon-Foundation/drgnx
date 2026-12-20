//! A job that waits for this machine waits for an event: its serve's next `state` or pull (the allocator design, step
//! 8). test-pattern: [D] pure, the queue fed by hand.

use super::*;

// [D] pure: an idle queue reads nothing on the sampler's beat, and an in-place job that this machine refused does not
// turn the beat on: what it waits for (the serve's next frame) is an event
#[test]
fn a_job_that_waits_for_the_machine_reads_nothing() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            // the live admission: an in-place job waits for this machine's serve (a fixed count would start it here, and a
            // job that runs here is read)
            let (q, _rx) = live_queue(b, dir.path());
            assert!(
                !q.core(|st| st.wants_sampling()),
                "an idle queue reads nothing"
            );
            let mut s = job("x1", Priority::P3, 64);
            s.spec.local_only = true;
            q.submit_on_owner(s, 100);
            q.tick(100);
            assert!(
                !q.core(|st| st.wants_sampling()),
                "a waiting job turned the sampler on: {:?}",
                q.row_on_owner("x1").map(|r| r.waiting)
            );
        })
    })
    .unwrap();
}

/// [D] pure (Task 33): a job that started on battery says so in `jobs why`
#[test]
fn a_job_started_on_battery_says_so_in_why() {
    saman::entry(|b| {
        saman::entry(|_| {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, false);
            q.local.note_battery_run("x1");
            let lines = q.wait_lines_on_owner("x1", 100);
            assert!(lines.iter().any(|l| l.contains("on battery")), "{lines:?}");
            assert!(q.wait_lines_on_owner("x2", 100).is_empty());
        })
        .unwrap();
    })
    .unwrap();
}
