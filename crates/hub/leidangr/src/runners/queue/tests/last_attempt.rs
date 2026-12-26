//! One machine has one attempt of a job at a time: a runner that was told to stop an attempt gets the job again when it says
//! that the attempt ended, or at the limit of the wait. Any other machine may take the job at once.
//! test-pattern: [D] pure, the queue fed by hand, real files in a temp folder.

use super::attempt_logs::logs;
use super::late_cancel::{runs_on, told, up_heard};
use super::*;
use crate::runners::attempts::{EVICTED, LAST_ATTEMPT_WAIT_S};

/// When the user starts x1 again in [`again_on_r1`], and the end of the longest wait for its first attempt.
const AGAIN: u64 = 110;
const LIMIT: u64 = AGAIN + LAST_ATTEMPT_WAIT_S;

/// Job x1 runs as attempt 1 on r1 and wrote "first"; the user starts it again on r1, which has room for it: attempt 1.
fn again_on_r1(b: &saman::Blocking, q: &Arc<Queue>) -> JobRef {
    q.submit_on_owner(job("x1", Priority::P3, 64), 100);
    let r = runs_on(q, "r1", 100);
    logs(b, q, "r1", &r, "first\n");
    q.restart_on_on_owner("x1", Machine::Runner("r1".into()), "user", AGAIN)
        .expect("the restart");
    q.settle(b);
    settle_room(q, "r1", 8000, AGAIN + 1);
    r
}

/// The queue's pass at NOW, then the attempt of x1 that is open on a machine, if one is.
fn open(q: &Queue, now: u64) -> Option<(u32, String)> {
    q.tick(now);
    q.core(|st| {
        st.attempts
            .current("x1")
            .filter(|(_, a)| a.state.open())
            .map(|(n, a)| (n, a.runner.clone()))
    })
}

/// Why x1 waits for r1.
fn waits_for_r1(q: &Queue) -> Option<WaitReason> {
    match q.core(|st| st.job("x1").map(|j| j.phase)) {
        Some(Phase::Ready {
            why: jb::Why::Machines(each),
            ..
        }) => each
            .into_iter()
            .find(|r| r.machine == "r1")
            .map(|r| r.reason),
        _ => None,
    }
}

/// Job x1 runs as attempt 1 on r1, which is told to stop it at [`AGAIN`]: the job may go to any machine. Attempt 1.
fn sent_away(b: &saman::Blocking, q: &Arc<Queue>) -> JobRef {
    q.submit_on_owner(job("x1", Priority::P3, 64), 100);
    let r = runs_on(q, "r1", 100);
    q.hand(|b, q, st| {
        let ev = AEvent::Move {
            job: "x1".into(),
            reason: EVICTED,
        };
        let effects = st.attempts.step(AGAIN, ev);
        q.apply(b, st, effects, AGAIN, &mut vec![]);
        Queue::put_attempts(st, "x1");
    });
    q.settle(b);
    r
}

// [D] the user starts a job again on the machine that has it: the next attempt waits there for the end of the first, and
// `jobs why` says so. The runner's word that the first ended starts the next
#[test]
fn a_job_waits_for_the_end_of_its_last_attempt_on_the_same_machine() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let (mut heard, _answer) = up_heard(&q, "r1", &[], 100);
            let first = again_on_r1(b, &q);
            assert_eq!(open(&q, AGAIN + 2), None, "beside attempt 1");
            let why = waits_for_r1(&q).expect("a reason for r1");
            assert_eq!(
                why,
                WaitReason::LastAttempt {
                    attempt: 1,
                    until: LIMIT
                }
            );
            let words = wait_text(&why);
            assert!(words.contains("its last attempt has ended"), "{words}");
            let sent = told(b, &q, "r1", &mut heard, 1).await;
            assert_eq!(
                sent.iter().filter(|k| *k == "cancel").count(),
                1,
                "{sent:?}"
            );
            let f = Frame::Finished {
                r: first,
                result: json!({ "verdict": "Cancelled" }),
            };
            let out = frame(&q, "r1", f, AGAIN + 5);
            assert!(
                matches!(&out[..], [Outcome::Late { attempt: 1, .. }]),
                "{out:?}"
            );
            settle_room(&q, "r1", 8000, AGAIN + 6);
            assert_eq!(open(&q, AGAIN + 6), Some((2, "r1".into())));
        })
    })
    .unwrap();
}

// [D] a runner that says nothing about the attempt that it was told to stop holds the job for the limit and no longer: the
// queue names that time as one that it waits for
#[test]
fn a_runner_that_never_answers_holds_the_job_for_the_limit_only() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let (_heard, _answer) = up_heard(&q, "r1", &[], 100);
            again_on_r1(b, &q);
            assert_eq!(open(&q, LIMIT - 1), None);
            let due = q.next_due_on_owner(LIMIT - 1);
            assert!(due.is_some_and(|at| at <= LIMIT), "{due:?}");
            settle_room(&q, "r1", 8000, LIMIT - 1);
            assert_eq!(open(&q, LIMIT), Some((2, "r1".into())));
        })
    })
    .unwrap();
}

// [D] the wait is for one machine: a job that was sent away from r1 starts on r2 at once
#[test]
fn another_machine_takes_the_job_at_once() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let (_h1, _a1) = up_heard(&q, "r1", &[], 100);
            sent_away(b, &q);
            settle_room(&q, "r1", 8000, AGAIN + 1);
            assert_eq!(open(&q, AGAIN + 1), None, "r1 has attempt 1 still");
            let (_h2, _a2) = up_heard(&q, "r2", &[], AGAIN + 2);
            assert_eq!(open(&q, AGAIN + 2), Some((2, "r2".into())));
        })
    })
    .unwrap();
}

// [D] the hub starts again in the wait: the limit is the one of before. The runner that lists the attempt still is told
// again to stop it, and one that does not list it gets the job at once
#[test]
fn a_restart_of_the_hub_waits_only_for_what_is_left() {
    for listed in [true, false] {
        saman::entry(|b| {
            saman::block_on_current(async move {
                let dir = tempfile::tempdir().unwrap();
                let (q, _rx) = test_queue(b, dir.path(), None, true);
                let (_heard, _answer) = up_heard(&q, "r1", &[], 100);
                let first = sent_away(b, &q);
                assert!(q.end(b).is_some(), "the queue gave its file's end");
                let (q, _rx) = test_queue_unrestored(b, dir.path(), None, true);
                let alive = ["xbusy".to_string()].into_iter().collect();
                assert!(super::super::hand::block(q.restore_owned(Kept::default(), alive)).is_ok());
                let holds: Vec<&JobRef> = listed.then_some(&first).into_iter().collect();
                let (mut heard, _answer) = up_heard(&q, "r1", &holds, AGAIN + 40);
                let sent = told(b, &q, "r1", &mut heard, 1).await;
                assert_eq!(sent.contains(&"cancel".to_string()), listed, "{sent:?}");
                let at = open(&q, AGAIN + 41);
                let left = q.core(|st| st.attempts.stopping_on("x1", "r1"));
                if listed {
                    assert_eq!((at, left), (None, Some((1, LIMIT))));
                } else {
                    assert_eq!((at, left), (Some((2, "r1".into())), None));
                }
            })
        })
        .unwrap();
    }
}

// [D] a job with no rows went back to the queue when r1's grace ended, and r1 comes back with the attempt still running: it
// is told to stop it, and it waits for that end before it gets the job again. Another machine takes the job at once
#[test]
fn a_runner_that_comes_back_after_its_grace_ends_the_old_attempt_first() {
    const BACK: u64 = 720;
    for other in [false, true] {
        saman::entry(|b| {
            saman::block_on_current(async move {
                let dir = tempfile::tempdir().unwrap();
                let (q, _rx) = test_queue(b, dir.path(), None, true);
                let (_heard, _answer) = up_heard(&q, "r1", &[], 100);
                q.submit_on_owner(job("x1", Priority::P3, 64), 100);
                let first = runs_on(&q, "r1", 100);
                lost(&q, "r1", 110);
                q.tick(710);
                q.settle(b);
                let (mut heard, _answer) = up_heard(&q, "r1", &[&first], BACK);
                let _r2 = other.then(|| up_heard(&q, "r2", &[], BACK));
                let at = open(&q, BACK + 1);
                if other {
                    assert_eq!(at, Some((2, "r2".into())));
                    return;
                }
                assert_eq!(at, None, "beside attempt 1");
                assert_eq!(
                    waits_for_r1(&q),
                    Some(WaitReason::LastAttempt {
                        attempt: 1,
                        until: BACK + LAST_ATTEMPT_WAIT_S
                    })
                );
                let sent = told(b, &q, "r1", &mut heard, 1).await;
                assert!(sent.contains(&"cancel".to_string()), "{sent:?}");
                let f = Frame::Finished {
                    r: first,
                    result: json!({ "verdict": "Cancelled" }),
                };
                frame(&q, "r1", f, BACK + 5);
                settle_room(&q, "r1", 8000, BACK + 6);
                assert_eq!(open(&q, BACK + 6), Some((2, "r1".into())));
            })
        })
        .unwrap();
    }
}

// [D] what the runner still sends of the stopped attempt's log goes to that attempt's own file: the next attempt's log
// begins with its own bytes
#[test]
fn the_log_of_a_stopped_attempt_never_begins_the_next_ones() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let (_heard, _answer) = up_heard(&q, "r1", &[], 100);
            let first = again_on_r1(b, &q);
            let wrote = q.route().write_log(b, "r1", &first, 6, 2, b"more\n");
            assert!(matches!(wrote, Some(Ok(_))), "{wrote:?}");
            let at = dir.path().join("x1");
            let kept = eitri::fs::read_to_string(b, at.join("log.1")).ok();
            assert_eq!(kept.as_deref(), Some("first\nmore\n"));
            assert!(
                !eitri::fs::present(b, at.join("log")),
                "a log of no attempt"
            );
        })
    })
    .unwrap();
}
