//! The place a waiting job is told it has (runners repair batch 1): the order the scheduler reads (the priority first,
//! then the shortest expected job), never "oldest first", with the priority that order reads and the head named.
//! test-pattern: [D] pure, the queue fed by hand.

use super::*;

// [D] pure: three queued jobs, the newest the highest priority: it is first, the head, and every line names it and the
// priority its place is read at; a job's own wait lifts nothing here (they are minutes old)
#[test]
fn the_places_follow_the_priority_and_name_the_head() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            q.submit_on_owner(job("xa", Priority::P5, 100), 100);
            q.submit_on_owner(job("xb", Priority::P3, 200), 101);
            q.submit_on_owner(job("xc", Priority::P2, 300), 102);
            let lines = q.hand(|_, q, st| q.waiter_lines_in(st));
            let seen: Vec<(&str, u32, u8)> = lines
                .iter()
                .map(|l| (l.job.as_str(), l.place, l.priority))
                .collect();
            assert_eq!(
                seen,
                [("xc", 1, 2), ("xb", 2, 3), ("xa", 3, 5)],
                "{lines:?}"
            );
            for l in &lines {
                assert_eq!(l.total, 3);
                assert_eq!(l.head.as_deref(), Some("xc"), "{l:?}");
                assert_eq!(l.head_need_mib, Some(300), "{l:?}");
            }
        })
    })
    .unwrap();
}

// [D] pure: a stage's job keeps the worktree and the tag of its check in the store (the `jobs --once` row reads them)
#[test]
fn a_jobs_place_keeps_its_worktree_and_its_tag() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let mut s = job("xa", Priority::P2, 100);
            s.place.worktree = Some("/w/runners2".into());
            s.place.tag = Some("ad-gate".into());
            q.submit_on_owner(s, 100);
            let place = q.core(|st| st.job("xa").map(|j| (j.place.worktree, j.place.tag, j.own)));
            assert_eq!(
                place,
                Some((
                    Some("/w/runners2".to_string()),
                    Some("ad-gate".to_string()),
                    Priority::P2
                ))
            );
        })
    })
    .unwrap();
}
