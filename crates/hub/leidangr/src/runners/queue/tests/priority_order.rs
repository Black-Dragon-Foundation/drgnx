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
            let now = crate::clock::wall_secs() as u64;
            q.submit_on_owner(job("xa", Priority::P5, 100), now);
            q.submit_on_owner(job("xb", Priority::P3, 200), now + 1);
            q.submit_on_owner(job("xc", Priority::P2, 300), now + 2);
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
                // the head was not looked at by any machine yet: it has no room figure, and the line names none
                assert_eq!(l.head_need_mib, None, "{l:?}");
            }
        })
    })
    .unwrap();
}

/// Job ID waits for room on MACHINE: its NoRoom refusal there, with NEED and FREE, as the placement writes it.
fn waits_for_room(q: &Queue, id: &'static str, machine: &'static str, need: u64, free: i64) {
    q.hand(move |b, q, st| {
        let why = Why::Machines(vec![refusal(
            machine,
            WaitReason::NoRoom {
                need_mib: need,
                free_mib: free,
            },
            Class::Transient,
            None,
        )]);
        let fx = st.apply(id, jb::Event::Waits(why), 100);
        let mut out = vec![];
        q.carry(b, st, fx, None, 100, &mut out);
    });
}

// [D] pure (desktop, 2026-12-22: the queue line said "the head is x1a29a3e811510, it needs 512 MiB" while `jobs why`
// said "needs 9620 MiB" for the same job): the head's need on every line is the head's own room figure, the need of its
// NoRoom refusal (the one room formula's answer on that machine), never its declared minimum
#[test]
fn the_head_need_is_the_heads_own_room_figure() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let now = crate::clock::wall_secs() as u64;
            q.submit_on_owner(job("xa", Priority::P3, 512), now);
            q.submit_on_owner(job("xb", Priority::P5, 512), now + 1);
            waits_for_room(&q, "xa", "desktop", 9620, -3580);
            let lines = q.hand(|_, q, st| q.waiter_lines_in(st));
            for l in &lines {
                assert_eq!(l.head.as_deref(), Some("xa"), "{l:?}");
                assert_eq!(l.head_need_mib, Some(9620), "{l:?}");
            }
        })
    })
    .unwrap();
}

// [D] pure: "shortest first" reads each job's expected time on the machine it waits for (its NoRoom refusal), not on
// the hub's own machine: xa is short here and long on the desktop, xb the other way round; both wait for the desktop,
// so xb goes first, in the tick's order and in the lines (one order function for both)
#[test]
fn shortest_first_reads_the_expected_time_of_the_machine_the_job_waits_for() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let now = crate::clock::wall_secs() as u64;
            q.submit_on_owner(job("xa", Priority::P3, 512), now);
            q.submit_on_owner(job("xb", Priority::P3, 512), now);
            for (id, here_s, desktop_s) in [("xa", 10.0, 600.0), ("xb", 1000.0, 60.0)] {
                let spec = q.spec_on_owner(id).unwrap();
                for (machine, wall) in [(LOCAL, here_s), ("desktop", desktop_s)] {
                    let ran = json!({"verdict": "Pass", "wall_s": wall, "cpu_s": wall, "mem_peak_mib": 100, "jobs": 1});
                    let s = spec.clone();
                    q.hand(move |_, q, st| q.record_run(st, &s, machine, &ran, 50));
                }
                waits_for_room(&q, id, "desktop", 9000, 0);
            }
            let lines = q.hand(|_, q, st| q.waiter_lines_in(st));
            let order: Vec<&str> = lines.iter().map(|l| l.job.as_str()).collect();
            assert_eq!(order, ["xb", "xa"], "{lines:?}");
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

// [D] pure: a check that joins a job another check has in flight lifts it to its own priority when that is higher, and
// never lowers it
#[test]
fn a_joined_job_goes_with_the_higher_priority_and_never_a_lower_one() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let mut s = job("xa", Priority::P4, 100);
            s.place.pack = Some(crate::runners::check::PackJob {
                identity: "same-work".into(),
                ..Default::default()
            });
            q.submit_on_owner(s, 100);
            let own = |q: &Queue| q.core(|st| st.job("xa").map(|j| j.own));
            let find = |q: &Queue, p: Priority| {
                q.hand(move |_, q, st| q.find_live_in(st, "same-work", forseti::Role::Author, p))
            };
            assert_eq!(own(&q), Some(Priority::P4));
            assert!(find(&q, Priority::P5).is_some());
            assert_eq!(own(&q), Some(Priority::P4), "a lower one lowers nothing");
            assert!(find(&q, Priority::P2).is_some());
            assert_eq!(own(&q), Some(Priority::P2));
            assert!(find(&q, Priority::P3).is_some());
            assert_eq!(own(&q), Some(Priority::P2));
        })
    })
    .unwrap();
}
