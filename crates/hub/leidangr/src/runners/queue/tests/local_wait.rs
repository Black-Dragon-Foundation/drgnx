//! A job that this machine's own admission refuses waits for an event that only a reading of the machine can give (the
//! concurrency audit, C11). test-pattern: [D] pure, the queue fed by hand.

use super::*;

// [D] pure: while a job waits for this machine's admission, the machine is read on the sampler's beat even when no job of
// ours runs here: the user's programs may free the memory or the pressure, and no event says so. With no such wait and
// no job here, nothing is read.
#[test]
fn a_job_that_waits_for_the_machine_keeps_the_sampler_on() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, false);
            assert!(
                !q.core(|st| st.wants_sampling()),
                "an idle queue reads nothing"
            );
            q.core(|st| st.local_wait = true);
            assert!(
                q.core(|st| st.wants_sampling()),
                "a job waits for this machine's admission"
            );
        })
    })
    .unwrap();
}

// [D] pure: this machine's admission that refuses an in-place job sets the wait (here: its one slot is held), and the
// placement that finds no refusal clears it
#[test]
fn a_local_refusal_sets_the_wait_and_a_placement_without_one_clears_it() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let mut s = job("x1", Priority::P3, 64);
            s.spec.local_only = true;
            q.submit_on_owner(s, 100);
            q.tick(100);
            assert!(
                q.core(|st| st.local_wait),
                "the busy machine refused it: {:?}",
                q.row_on_owner("x1").map(|r| r.waiting)
            );
            q.stop_on_owner("x1", "the user", 101).unwrap();
            q.tick(101);
            assert!(
                !q.core(|st| st.local_wait),
                "no job waits for the machine now"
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
            let m = forseti::MachineState {
                name: "local".into(),
                profile: forseti::Profile::Workstation,
                now: 100,
                boot_id: "b".into(),
                mem_total_mib: 32768,
                mem_available_mib: 20000,
                psi: Default::default(),
                disk_free_gb: 500,
                disk_total_gb: 1000,
                disk_unused_gib: 0,
                disk_health: Default::default(),
                on_ac: false,
                last_start: None,
                last_start_small: false,
                running: vec![],
                features: vec![],
                reachable: true,
                others: vec![],
                island: None,
            };
            let limits = super::super::super::local::local_limits(32768, 16).with_battery_ok(true);
            q.local.note_start("x1", &limits, &m);
            let lines = q.wait_lines_on_owner("x1", 100);
            assert!(lines.iter().any(|l| l.contains("on battery")), "{lines:?}");
            assert!(q.wait_lines_on_owner("x2", 100).is_empty());
        })
        .unwrap();
    })
    .unwrap();
}
