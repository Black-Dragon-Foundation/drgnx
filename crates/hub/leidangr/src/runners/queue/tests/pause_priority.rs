//! `jobs pause`, `jobs resume` and `jobs priority` on the queue (the user's controls of a job): a paused job is never
//! placed, a resumed one is, and a new priority is the job's rank at the next tick. test-pattern: [D] pure, the queue fed
//! by hand.

use super::*;

// [D] pure: a queued job that is paused is not offered while a machine has room; resumed, it is offered
#[test]
fn a_paused_job_is_not_placed_until_it_is_resumed() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            add(&q, "r1", 600);
            hello(&q, "r1", true, 100);
            q.submit_on_owner(job("x1", Priority::P3, 64), 100);
            let p = q.pause_on_owner("x1", "you", 100).unwrap();
            assert!(matches!(p, Phase::Held(Held::Paused { .. })), "{p:?}");
            for now in 101..104 {
                assert_eq!(placed(&q, now), None, "{now}: held");
            }
            let p = q.resume_on_owner("x1", 104).unwrap();
            assert!(matches!(p, Phase::Ready { .. }), "{p:?}");
            assert_eq!(placed(&q, 105).as_deref(), Some("r1"));
        })
    })
    .unwrap();
}

// [D] pure (the c42 gate, 2026-12-20: its fmt job waited 40 min while `jobs` named a paused build of priority gate as
// the head): a paused job is never the head and has no place in the order; the next queued job is the head
#[test]
fn a_paused_job_is_never_the_head_and_the_next_one_is() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let now = crate::clock::wall_secs() as u64;
            q.submit_on_owner(job("xp", Priority::P1, 8000), now);
            q.submit_on_owner(job("xf", Priority::P3, 512), now);
            q.pause_on_owner("xp", "you", now).unwrap();
            let lines = q.hand(|_, q, st| q.waiter_lines_in(st));
            let seen: Vec<(&str, u32, Option<&str>, Option<u64>)> = lines
                .iter()
                .map(|l| (l.job.as_str(), l.total, l.head.as_deref(), l.head_need_mib))
                .collect();
            // no machine refused xf for room, so the head has no room figure of its own
            assert_eq!(seen, [("xf", 1, Some("xf"), None)], "{lines:?}");
        })
    })
    .unwrap();
}

// [D] pure: a new priority changes the job's rank; an ended or unknown id changes nothing
#[test]
fn a_new_priority_is_the_jobs_rank_and_an_unknown_id_changes_nothing() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            q.submit_on_owner(job("x1", Priority::P3, 64), 100);
            let changed = q.reprioritize_on_owner(&["x1", "nope"], 5);
            assert_eq!(changed, vec!["x1".to_string()]);
            let own = q.core(|st| st.job("x1").map(|j| j.own));
            assert_eq!(own, Some(Priority::P5));
        })
    })
    .unwrap();
}

// [D] pure: a bump and a new priority, in either order, leave the job one live priority (`own`, the last one set); the
// check's first request is kept as it was asked, never rewritten as a second copy
#[test]
fn a_bump_and_a_new_priority_in_either_order_leave_one_live_priority() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            q.submit_on_owner(job("x1", Priority::P3, 64), 100);
            q.submit_on_owner(job("x2", Priority::P3, 64), 100);
            let state = |id: &str| {
                let id = id.to_string();
                q.core(move |st| st.job(&id).map(|j| (j.own, j.place.asked_priority)))
            };
            assert!(q.bump_on_owner("x1"));
            assert_eq!(q.reprioritize_on_owner(&["x1"], 5), vec!["x1".to_string()]);
            assert_eq!(
                state("x1"),
                Some((Priority::P5, None)),
                "bump, then priority 5"
            );
            assert_eq!(q.reprioritize_on_owner(&["x2"], 4), vec!["x2".to_string()]);
            assert!(q.bump_on_owner("x2"));
            assert_eq!(
                state("x2"),
                Some((Priority::P1, None)),
                "priority 4, then bump"
            );
        })
    })
    .unwrap();
}

// [D] pure: --force of a held job is refused, naming what it waits for (it passes soft holds only)
#[test]
fn force_of_a_held_job_says_what_it_waits_for() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            q.submit_on_owner(job("x1", Priority::P3, 64), 100);
            q.pause_on_owner("x1", "you", 100).unwrap();
            let e = q.force_job_on_owner("x1", "user").unwrap_err();
            assert!(e.message().contains("paused by you"), "{}", e.message());
        })
    })
    .unwrap();
}
