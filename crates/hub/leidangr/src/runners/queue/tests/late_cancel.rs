//! Which attempts the hub stops when their runner is heard from again: only one that is `requeued` in the attempt's own
//! record, whose rows the next attempt reruns. An attempt number that a refused offer used is used again by the next
//! offer, so nothing beside the record may say it. test-pattern: [D] pure, the queue fed by hand on a manual clock.

use super::*;
use sleipnir::proto::{AttemptInfo, AttemptState};

type Heard = tokio::io::Lines<tokio::io::BufReader<tokio::io::DuplexStream>>;

/// The test's time 100 for the owner's own ticks and for each file step that comes back to it.
fn at_100() -> stund::ThreadClock {
    stund::Manual::with_wall(std::time::UNIX_EPOCH + std::time::Duration::from_secs(100))
        .on_this_thread()
}

/// Job x1 of three listed rows, whose command takes the rows still to run.
fn rows_job() -> Submit {
    let mut s = job("x1", Priority::P3, 64);
    s.spec.command = vec!["run".into(), ROWS.into()];
    s.place.suite = Some(Suite {
        parser: "tap".into(),
        dialect: Some("args:{name}".into()),
        listed: ["t1", "t2", "t3"].map(String::from).to_vec(),
        classes: Default::default(),
    });
    s
}

/// Runner NAME up at NOW, its hello listing ATTEMPTS as running: the frames it is sent, and the end it would answer on.
fn up_heard(
    q: &Arc<Queue>,
    name: &str,
    attempts: &[&JobRef],
    now: u64,
) -> (Heard, tokio::io::DuplexStream) {
    let link = add_heard(q, name);
    frame(
        q,
        name,
        Frame::HelloOk {
            version: PROTO_VERSION,
            bundle: String::new(),
            hub_id: "h".into(),
            runner_id: String::new(),
            boot_id: String::new(),
            linger: true,
            attempts: attempts
                .iter()
                .map(|r| AttemptInfo {
                    r: (*r).clone(),
                    state: AttemptState::Running,
                    log_offset: 0,
                    frozen: None,
                })
                .collect(),
            missing: vec![],
            ceiling_mib: 0,
        },
        now,
    );
    settle_room(q, name, 8000, now);
    link
}

/// RUNNER refuses R at NOW, as its output folder waits for a merge; the hub has read the attempt's log after it.
fn refused(b: &saman::Blocking, q: &Queue, runner: &str, r: &JobRef, now: u64) -> Vec<Outcome> {
    let mut outs = q.take_out().expect("the queue's output");
    let reason = forseti::WaitReason::MergeWaiting {
        output: "target".into(),
        folders: vec!["output:p/private/author/t/target/o1".into()],
    };
    let mut out = frame(
        q,
        runner,
        Frame::Refuse {
            r: r.clone(),
            why: format!("{reason:?}"),
            reason: Some(reason),
        },
        now,
    );
    q.settle(b);
    while let Ok(o) = outs.try_recv() {
        out.extend(o.fx.outcomes);
    }
    out
}

/// Job x1's attempt on RUNNER, placed, admitted and started at NOW.
fn runs_on(q: &Queue, runner: &str, now: u64) -> JobRef {
    assert_eq!(
        placed(q, now).as_deref(),
        Some(runner),
        "x1's place at {now}"
    );
    let r = current(q, "x1");
    admitted(q, runner, &r, 64, now);
    started(q, runner, &r, now);
    r
}

/// The attempts the `cancel` frames on LINES name, up to a mark sent now.
async fn cancelled(q: &Queue, runner: &str, lines: &mut Heard, mark: u64) -> Vec<u64> {
    super::disk_pins::frames_heard(q, runner, lines, mark, "cancel")
        .await
        .iter()
        .map(|f| f["r"]["attempt"].as_u64().expect("the attempt of a cancel"))
        .collect()
}

// [D] (the two test runs of 2026-12-23, ended by a signal 9 at the first hello after the laptop slept): a job is refused
// for a merge, offered again with the same attempt number, and runs; its link is lost and comes back in its grace. The
// attempt runs on: no `cancel`, and the job ends with its own result
#[test]
fn a_refused_offer_marks_no_stop_for_the_attempt_that_takes_its_number() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let _clock = at_100();
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let (_heard, _answer) = up_heard(&q, "r1", &[], 100);
            q.submit_on_owner(rows_job(), 100);
            assert_eq!(placed(&q, 100).as_deref(), Some("r1"));
            let first = current(&q, "x1");
            refused(b, &q, "r1", &first, 101);
            frame(
                &q,
                "r1",
                Frame::OutputsFree {
                    folders: vec!["output:p/private/author/t/target/o1".into()],
                },
                102,
            );
            ready(&q, "r1", 8000, &[], &[], 102);
            let r = runs_on(&q, "r1", 103);
            assert_eq!(r.attempt, first.attempt, "a refused offer was no start");
            assert_ne!(r.nonce, first.nonce, "another offer");
            lost(&q, "r1", 110);
            let (mut heard, _answer) = up_heard(&q, "r1", &[&r], 120);
            assert_eq!(
                cancelled(&q, "r1", &mut heard, 1).await,
                Vec::<u64>::new(),
                "the running attempt was told to stop"
            );
            let out = frame(
                &q,
                "r1",
                Frame::Finished {
                    r,
                    result: json!({ "verdict": "Pass" }),
                },
                130,
            );
            assert!(
                matches!(&out[..], [Outcome::Done { id, result, .. }] if id == "x1" && result["verdict"] == "Pass"),
                "{out:?}"
            );
        })
    })
    .unwrap();
}

// [D] a refused offer that goes to another runner with the same number: the first runner's hello stops nothing, also
// when it still lists the offer it refused
#[test]
fn the_hello_of_a_runner_that_refused_stops_no_attempt_on_another() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let _clock = at_100();
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let (_h1, _a1) = up_heard(&q, "r1", &[], 100);
            q.submit_on_owner(rows_job(), 100);
            assert_eq!(placed(&q, 100).as_deref(), Some("r1"));
            let first = current(&q, "x1");
            refused(b, &q, "r1", &first, 101);
            let (mut h2, _a2) = up_heard(&q, "r2", &[], 102);
            let r = runs_on(&q, "r2", 103);
            assert_eq!(r.attempt, first.attempt);
            lost(&q, "r1", 110);
            let (mut h1, _a1) = up_heard(&q, "r1", &[&first], 120);
            assert_eq!(cancelled(&q, "r1", &mut h1, 1).await, Vec::<u64>::new());
            assert_eq!(cancelled(&q, "r2", &mut h2, 2).await, Vec::<u64>::new());
            // r2's own link comes back too: its attempt runs on
            lost(&q, "r2", 121);
            let (mut h2, _a2) = up_heard(&q, "r2", &[&r], 122);
            assert_eq!(
                cancelled(&q, "r2", &mut h2, 3).await,
                Vec::<u64>::new(),
                "the running attempt was told to stop"
            );
        })
    })
    .unwrap();
}

/// Job x1 runs as attempt 1 on r1, whose link is lost past its grace: the job is back in the queue. Attempt 1.
async fn lost_past_grace(b: &saman::Blocking, q: &TestQueue) -> JobRef {
    let (_heard, _answer) = up_heard(q, "r1", &[], 100);
    q.submit_on_owner(rows_job(), 100);
    let r = runs_on(q, "r1", 100);
    lost(q, "r1", 110);
    q.tick(711);
    q.settle(b);
    r
}

// [D] an attempt that is really late (its job went back to the queue, and the next attempt reruns its rows) is stopped
// when its runner is heard from again, and at each hello that still lists it
#[test]
fn a_late_attempt_is_stopped_at_each_hello_that_lists_it() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let _clock = at_100();
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let r = lost_past_grace(b, &q).await;
            for (at, mark) in [(720, 1), (740, 2)] {
                let (mut heard, _answer) = up_heard(&q, "r1", &[&r], at);
                assert_eq!(
                    cancelled(&q, "r1", &mut heard, mark).await,
                    [u64::from(r.attempt)],
                    "at {at}"
                );
                lost(&q, "r1", at + 5);
            }
        })
    })
    .unwrap();
}

// [D] the same with a restart of the hub between the requeue and the hello: the record in the store says it
#[test]
fn a_late_attempt_is_stopped_after_a_restart_of_the_hub() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let _clock = at_100();
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let r = lost_past_grace(b, &q).await;
            assert!(q.end(b).is_some(), "the queue gave its file's end");
            let (q, _rx) = test_queue_unrestored(b, dir.path(), None, true);
            let alive = ["xbusy".to_string()].into_iter().collect();
            assert!(super::super::hand::block(q.restore_owned(Kept::default(), alive)).is_ok());
            let (mut heard, _answer) = up_heard(&q, "r1", &[&r], 720);
            assert_eq!(
                cancelled(&q, "r1", &mut heard, 1).await,
                [u64::from(r.attempt)]
            );
        })
    })
    .unwrap();
}

// [D] a refused offer of a job whose rows are all done by then: attempt 1 is late on r1 and gives its last row while
// attempt 2 is offered to r2, which refuses. The job ends from the rows, each with the machine that ran it
#[test]
fn a_refusal_after_the_late_attempts_last_row_ends_the_job_from_the_rows() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let _clock = at_100();
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let r = lost_past_grace(b, &q).await;
            let (_h2, _a2) = up_heard(&q, "r2", &[], 712);
            assert_eq!(placed(&q, 713).as_deref(), Some("r2"));
            let second = current(&q, "x1");
            assert_eq!(second.attempt, r.attempt + 1);
            let (_h1, _a1) = up_heard(&q, "r1", &[&r], 714);
            for t in ["t1", "t2", "t3"] {
                frame(
                    &q,
                    "r1",
                    Frame::Row {
                        r: r.clone(),
                        name: t.into(),
                        verdict: "pass".into(),
                    },
                    715,
                );
            }
            let out = refused(b, &q, "r2", &second, 716);
            let [Outcome::Done { result, .. }] = &out[..] else {
                panic!("the job did not end from its rows: {out:?}");
            };
            assert_eq!(result["verdict"], "Pass", "{result}");
            let ran_on: Vec<_> = result["rows"]
                .as_array()
                .expect("the rows")
                .iter()
                .map(|x| x["machine"].as_str().unwrap_or_default().to_string())
                .collect();
            assert_eq!(ran_on, ["r1", "r1", "r1"], "{result}");
        })
    })
    .unwrap();
}
