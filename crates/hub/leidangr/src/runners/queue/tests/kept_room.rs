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
            // a run of the key took 40000 MiB: its estimate is over the ceiling, its declared minimum is not
            let of_key = |id: &str, priority| {
                let mut s = job(id, priority, 64);
                s.spec.command = vec!["make".into(), "huge".into()];
                s
            };
            q.submit_on_owner(of_key("seed", Priority::P2), 100);
            tick_pulling(&q, "r1", 100, 1);
            let r = current(&q, "seed");
            admitted(&q, "r1", &r, 256, 100);
            started(&q, "r1", &r, 100);
            let result = json!({"verdict": "Pass", "wall_s": 60.0, "mem_peak_mib": 40_000});
            frame(&q, "r1", Frame::Finished { r, result }, 100);
            q.submit_on_owner(of_key("huge", Priority::P2), 100);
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

// [D] pure: while a job acts in place here, a job that does not fit the runner's figure for an empty machine keeps the
// room: the hub does not say that another program holds that memory
#[test]
fn a_job_in_place_keeps_no_job_out_of_the_room() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = live_queue(b, dir.path());
            local_runner(&q, &[]);
            say_state(&q, "local", 100, false, None, |s| {
                s.free_mib = 8000;
                s.ceiling_mib = 30_000;
                s.when_empty = Some(WhenEmpty {
                    free_mib: 8000,
                    settled: true,
                });
            });
            q.submit_on_owner(here_job("here", Priority::P3, 100), 100);
            q.tick(100);
            assert!(machine(&q, "here").is_some(), "{}", why(&q, "here"));
            q.submit_on_owner(stage_job("big", Priority::P2, 20_000), 101);
            q.tick(101);
            let words = why(&q, "big");
            assert!(words.contains("Room is kept for it"), "{words}");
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
            // this machine admits by memory, as the real one does (a count asks no room)
            let (q, _rx) = live_queue(b, dir.path());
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

// [D] pure: the job that keeps the room goes first in its priority. A shorter one of that priority is ahead of it in the
// queue's order; each fits now, not both, and the rule of 4.3 alone would let the shorter one start first
#[test]
fn the_kept_job_starts_before_a_shorter_one_of_its_priority() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            add(&q, "r1", 600);
            hello_free(&q, "r1", true, 100, 100);
            room_of(&q, "r1", 12_000, 30_000, 100);
            q.submit_on_owner(job("big", Priority::P2, 20_000), 100);
            q.tick(100);
            let words = why(&q, "big");
            assert!(words.contains("Room is kept for it on r1"), "{words}");
            // submitted in the same second: the queue's order is by the id, so this one is ahead
            q.submit_on_owner(job("a-short", Priority::P2, 8000), 100);
            room_of(&q, "r1", 25_000, 40_000, 101);
            q.tick(101);
            let words = why(&q, "big");
            assert_eq!(machine(&q, "big").as_deref(), Some("r1"), "{words}");
            assert_eq!(machine(&q, "a-short"), None, "it took the memory first");
        })
    })
    .unwrap();
}
