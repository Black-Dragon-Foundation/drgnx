//! The room that the hub keeps for a waiting job: a lower job does not take it, on the pull path and on the path of a job
//! that acts in place, and the job starts at the first moment with room. test-pattern: [D] pure, the queue fed by hand on
//! the virtual clock.

use forseti::control::WhenEmpty;

use super::*;

fn machine(q: &Queue, id: &str) -> Option<String> {
    q.row_on_owner(id).unwrap().machine
}

/// What `jobs why` says of the queued job ID.
fn why(q: &Queue, id: &'static str) -> String {
    q.core(move |st| Queue::wait_words(st, &st.job(id).expect("a live job")))
}

/// Runner RUNNER says FREE_MIB free for jobs at NOW, of EMPTY_MIB with none of ours there.
fn room_of(q: &Queue, runner: &str, free_mib: i64, empty_mib: i64, now: u64) {
    say_state(q, runner, now, false, None, |s| {
        s.free_mib = free_mib;
        s.ceiling_mib = 30_000;
        s.when_empty = Some(WhenEmpty {
            free_mib: empty_mib,
            settled: false,
        });
    });
}

// [D] pure: a large job is not passed by jobs behind it, at once and without a wait of `head-wait`; it starts at the
// first moment with room
#[test]
fn a_large_job_starts_at_the_first_empty_moment_with_enough_memory() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            add(&q, "r1", 600);
            hello_free(&q, "r1", true, 100, 100);
            room_of(&q, "r1", 12_000, 30_000, 100);
            q.submit_on_owner(job("big", Priority::P2, 20_000), 100);
            q.submit_on_owner(job("small", Priority::P3, 10_000), 100);
            q.tick(100);
            assert_eq!(machine(&q, "small"), None, "it takes the room of big");
            assert_eq!(machine(&q, "big"), None, "20 GiB is not free yet");
            let words = why(&q, "big");
            assert!(
                words.contains(
                    "MiB of memory; 12000 MiB is free for jobs. Room is kept for it on r1 since "
                ),
                "{words}"
            );
            let words = why(&q, "small");
            assert!(words.contains("room is kept for job big"), "{words}");
            room_of(&q, "r1", 25_000, 30_000, 101);
            q.tick(101);
            assert_eq!(machine(&q, "big").as_deref(), Some("r1"));
        })
    })
    .unwrap();
}

// [D] pure: a job over the ceiling keeps no room, and `jobs why` says what is lacking
#[test]
fn a_job_over_the_ceiling_says_so_and_keeps_no_room() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            add(&q, "r1", 600);
            hello_free(&q, "r1", true, 100, 100);
            room_of(&q, "r1", 25_000, 30_000, 100);
            q.submit_on_owner(job("huge", Priority::P2, 40_000), 100);
            q.submit_on_owner(job("small", Priority::P3, 10_000), 100);
            q.tick(100);
            assert_eq!(machine(&q, "small").as_deref(), Some("r1"));
            let words = why(&q, "huge");
            assert!(
                words.contains("the ceiling for one job on r1 is 30000 MiB. Other jobs go on."),
                "{words}"
            );
        })
    })
    .unwrap();
}

// [D] pure: the job that acts in place asks the same rule as a pull, so it does not take the kept room; a job that fits
// the empty runner beside the kept one starts
#[test]
fn a_job_that_acts_in_place_does_not_take_the_kept_room() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            local_runner(&q, &[]);
            room_of(&q, "local", 12_000, 30_000, 100);
            q.submit_on_owner(stage_job("big", Priority::P2, 20_000), 100);
            q.tick(100);
            q.submit_on_owner(here_job("here", Priority::P3, 10_000), 101);
            q.submit_on_owner(here_job("tiny", Priority::P3, 1000), 101);
            q.tick(101);
            assert_eq!(machine(&q, "here"), None, "it takes the room of big");
            assert!(
                machine(&q, "tiny").is_some(),
                "it takes nothing of big's room"
            );
        })
    })
    .unwrap();
}
