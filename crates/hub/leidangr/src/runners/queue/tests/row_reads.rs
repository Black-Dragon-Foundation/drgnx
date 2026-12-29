//! A job that gives rows and lost its runner waits for the read of its log, and for no more than that: the rows of whole
//! lines count, the job is given out only after the read, a read that does not end holds no job, a stop holds, and a hub
//! that starts again reads what the last one did not.
//! test-pattern: [D] pure, the queue fed by hand, real files in a temp folder; the test holds the queue's file thread.

use super::super::row_reads::READ_WAIT_S;
use super::attempt_logs::logs;
use super::late_cancel::{rows_job, runs_on, up_heard};
use super::*;

/// The end of the grace of a runner that was lost at 110.
const GRACE: u64 = 710;

/// The queue's file thread waits from now until the answer is sent.
fn hold_files(q: &Queue) -> std::sync::mpsc::Sender<()> {
    let (go, wait) = std::sync::mpsc::channel::<()>();
    q.files.run(Box::new(move |b| {
        saman::recv_timeout(b, &wait, std::time::Duration::from_secs(20))
            .expect("the test's word to the file thread");
    }));
    go
}

/// The owner's pass at NOW. [`Queue::tick`] waits for the file thread too, which these tests hold.
fn pass(q: &Queue, now: u64) -> Vec<Outcome> {
    q.sync_clock(now);
    q.hand(move |b, q, st| q.tick_in(b, st, now, true).outcomes)
}

/// Job x1 may run again (or not: RESTARTABLE), ran as attempt 1 on r1, wrote LOG and lost its runner at 110.
fn lost_with(b: &saman::Blocking, q: &Arc<Queue>, restartable: bool, log: &str) -> JobRef {
    let (_h1, _a1) = up_heard(q, "r1", &[], 100);
    let mut s = rows_job();
    s.spec.restartable = restartable;
    q.submit_on_owner(s, 100);
    let r = runs_on(q, "r1", 100);
    logs(b, q, "r1", &r, log);
    lost(q, "r1", 110);
    r
}

fn phase(q: &Queue) -> Phase {
    q.core(|st| st.job("x1").map(|j| j.phase))
        .expect("x1 is in the store")
}

/// The phase of x1, also when it has ended and only the file holds it.
async fn kept_phase(q: &Queue) -> Phase {
    q.job("x1")
        .await
        .expect("the store reads")
        .expect("x1 is in the store")
        .phase
}

/// The rows of x1 that count, each with the attempt that gave it.
fn rows(q: &Queue) -> Vec<(String, u32)> {
    q.core(|st| st.rows.get("x1").map(|r| r.union()).unwrap_or_default())
        .into_iter()
        .map(|(row, r)| (row, r.attempt))
        .collect()
}

// [D] while the log is read the job stays on its runner, so no second attempt starts beside a read, also when the runner
// comes back meanwhile (its attempt is told to stop). After the read the next attempt runs the rest: the line that the
// loss cut is no row
#[test]
fn a_job_is_given_out_only_after_the_rows_of_its_lost_attempt_are_read() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let first = lost_with(b, &q, true, "ok 1 - t1\nok 2 - t2");
            let (_h2, _a2) = up_heard(&q, "r2", &[], GRACE - 5);
            let go = hold_files(&q);
            pass(&q, GRACE);
            let (mut heard, _answer) = add_heard(&q, "r1");
            let hello = Frame::HelloOk {
                version: PROTO_VERSION,
                bundle: String::new(),
                hub_id: "h".into(),
                runner_id: String::new(),
                boot_id: String::new(),
                linger: true,
                attempts: vec![hofr::AttemptInfo {
                    r: first.clone(),
                    state: hofr::AttemptState::Running,
                    log_offset: 0,
                    frozen: None,
                }],
                missing: vec![],
                ceiling_mib: 0,
            };
            let link = link_of(&q, "r1");
            q.sync_clock(GRACE + 1);
            q.mail.tell(Msg::Link(Box::new(LinkEvent::Frame {
                runner: "r1".into(),
                link,
                frame: hello,
            })));
            pass(&q, GRACE + 2);
            let during = phase(&q);
            go.send(()).unwrap();
            assert!(
                matches!(&during, Phase::Detached { runner, attempt: 1, .. } if runner == "r1"),
                "x1 while its log is read: {during:?}"
            );
            q.settle(b);
            assert_eq!(rows(&q), [("t1".to_string(), 1)]);
            let stops: Vec<Value> =
                super::disk_pins::frames_heard(&q, "r1", &mut heard, 1, "cancel").await;
            assert_eq!(stops.len(), 1, "the late attempt on r1: {stops:?}");
            assert_eq!(placed(&q, GRACE + 3).as_deref(), Some("r2"));
            assert_eq!(current(&q, "x1").attempt, first.attempt + 1);
        })
    })
    .unwrap();
}

// [D] a read that does not end holds the job for READ_WAIT_S and no longer: the queue names that time as its next one, the
// job goes back with no rows, and the rows of a read that ends later are dropped, because they all run again
#[test]
fn a_read_that_does_not_end_holds_no_job() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            lost_with(b, &q, true, "ok 1 - t1\n");
            let go = hold_files(&q);
            pass(&q, GRACE);
            let due = q.next_due_on_owner(GRACE);
            pass(&q, GRACE + READ_WAIT_S - 1);
            let before = phase(&q);
            pass(&q, GRACE + READ_WAIT_S);
            let after = (phase(&q), rows(&q));
            go.send(()).unwrap();
            assert!(
                due.is_some_and(|at| at <= GRACE + READ_WAIT_S),
                "the next time that the queue waits for: {due:?}"
            );
            assert!(matches!(before, Phase::Detached { .. }), "{before:?}");
            assert!(after.0.queued(), "after the read's time: {:?}", after.0);
            assert_eq!(after.1, []);
            q.settle(b);
            assert_eq!(rows(&q), [], "the late read's rows");
            assert!(phase(&q).queued(), "{:?}", phase(&q));
        })
    })
    .unwrap();
}

/// The text of FILE in x1's folder.
fn text(b: &saman::Blocking, dir: &std::path::Path, file: &str) -> Option<String> {
    eitri::fs::read_to_string(b, dir.join("x1").join(file)).ok()
}

/// The queue over the store in DIR as a hub that starts again at NOW has it, with the end that its links tell.
async fn started_again(
    b: &saman::Blocking,
    dir: &std::path::Path,
    now: u64,
) -> (TestQueue, mpsc::UnboundedReceiver<LinkEvent>) {
    let (q, rx) = test_queue_unrestored(b, dir, None, true);
    q.sync_clock(now);
    let alive = ["xbusy".to_string()].into_iter().collect();
    q.restore_owned(Kept::default(), alive)
        .await
        .expect("the restore");
    q.settle(b);
    (q, rx)
}

// [D] the read of attempt 1's log does not end in its time, so the work that puts that log aside waits behind it: no byte
// of attempt 2 comes into attempt 1's log. The job waits in the queue with its reason, and starts when the log is aside
#[test]
fn the_next_attempt_never_writes_into_the_log_that_is_not_aside_yet() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            lost_with(b, &q, true, "ok 1 - t1\n");
            let (_h2, _a2) = up_heard(&q, "r2", &[], GRACE - 5);
            let open = |q: &Queue| {
                q.core(|st| {
                    st.attempts
                        .current("x1")
                        .is_some_and(|(n, a)| n == 2 && a.state.open())
                })
            };
            let go = hold_files(&q);
            pass(&q, GRACE);
            pass(&q, GRACE + READ_WAIT_S);
            pass(&q, GRACE + READ_WAIT_S + 1);
            let (early, waits) = (open(&q), phase(&q));
            if early {
                logs(b, &q, "r2", &current(&q, "x1"), "second\n");
            }
            go.send(()).unwrap();
            q.settle(b);
            if !early {
                // no clock and no runner drives this pass: the end of the file work asked for it
                q.settle_owner(true);
                assert!(open(&q), "after the log is aside: {:?}", phase(&q));
                logs(b, &q, "r2", &current(&q, "x1"), "second\n");
            }
            let logs = ["log.1", "log"].map(|f| text(b, dir.path(), f));
            assert_eq!(
                logs.each_ref().map(Option::as_deref),
                [Some("ok 1 - t1\n"), Some("second\n")]
            );
            let Phase::Ready {
                why: jb::Why::Machines(each),
                ..
            } = &waits
            else {
                panic!("x1 while the log is not aside: {waits:?}");
            };
            let said: Vec<String> = each.iter().map(|r| wait_text(&r.reason)).collect();
            assert!(
                said.iter()
                    .any(|w| w.contains("the log of its last attempt")),
                "{said:?}"
            );
        })
    })
    .unwrap();
}

// [D] the hub was killed between the write that sent the job back and the file work that puts the log aside: the next hub
// does that work before it gives the job out
#[test]
fn a_restart_puts_the_log_aside_that_the_last_hub_did_not() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            {
                let (q, _rx) = test_queue(b, dir.path(), None, true);
                lost_with(b, &q, true, "ok 1 - t1\n");
                q.tick(GRACE);
                q.settle(b);
                assert!(phase(&q).queued(), "{:?}", phase(&q));
                assert!(q.end(b).is_some(), "the queue gave its file's end");
            }
            let at = dir.path().join("x1");
            eitri::fs::rename(b, at.join("log.1"), at.join("log")).unwrap();
            let (q, _rx) = started_again(b, dir.path(), GRACE + 1).await;
            let (_h2, _a2) = up_heard(&q, "r2", &[], GRACE + 2);
            let second = runs_on(&q, "r2", GRACE + 3);
            assert_eq!(second.attempt, 2);
            logs(b, &q, "r2", &second, "second\n");
            let logs = ["log.1", "log"].map(|f| text(b, dir.path(), f));
            assert_eq!(
                logs.each_ref().map(Option::as_deref),
                [Some("ok 1 - t1\n"), Some("second\n")]
            );
        })
    })
    .unwrap();
}

// [D] the hub stopped after a stop of the user that came while the log was read: the store has the job stopping and its
// attempt `requeued`. The next hub never gives the job out again: it ends cancelled when the wait of the stop is over, and
// a runner that still has the attempt is told to stop it
#[test]
fn a_restart_after_a_stop_while_the_log_is_read_ends_the_job_cancelled() {
    for listed in [true, false] {
        saman::entry(|b| {
            saman::block_on_current(async move {
                let dir = tempfile::tempdir().unwrap();
                let first = {
                    let (q, _rx) = test_queue(b, dir.path(), None, true);
                    let first = lost_with(b, &q, true, "ok 1 - t1\n");
                    let stopped = q.stop_on_owner("x1", "you", GRACE - 1);
                    assert!(stopped.is_ok(), "{stopped:?}");
                    q.settle(b);
                    assert!(q.end(b).is_some(), "the queue gave its file's end");
                    first
                };
                {
                    let c = urdr::open_scratch(&dir.path().join("jobs.db")).unwrap();
                    let changed = c.execute(
                        "update attempt set body = json_set(body, '$.state', json_object('state', 'requeued')) \
                         where job = 'x1'",
                        [],
                    );
                    assert_eq!(changed.unwrap(), 1, "the attempt's row");
                }
                let (q, _rx) = started_again(b, dir.path(), GRACE + 1).await;
                let holds: Vec<&JobRef> = listed.then_some(&first).into_iter().collect();
                let (mut heard, _answer) = up_heard(&q, "r1", &holds, GRACE + 2);
                // the frame waits for the store's writer, and the mark that the read ends at does not
                q.settle(b);
                let stops: Vec<Value> =
                    super::disk_pins::frames_heard(&q, "r1", &mut heard, 1, "cancel").await;
                assert_eq!(stops.len(), usize::from(listed), "{stops:?}");
                q.tick(GRACE + jb::STOP_WAIT_S + 2);
                q.settle(b);
                let end = kept_phase(&q).await;
                assert!(
                    end.ended()
                        .is_some_and(|e| e.verdict == forseti::Verdict::Cancelled),
                    "listed {listed}: {end:?}"
                );
            })
        })
        .unwrap();
    }
}

// [D] a stop of the user while the log is read: the job ends cancelled and is not given out again
#[test]
fn a_stop_while_the_log_is_read_holds() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            lost_with(b, &q, true, "ok 1 - t1\n");
            let go = hold_files(&q);
            pass(&q, GRACE);
            let stopped = q.stop_on_owner("x1", "you", GRACE + 1);
            go.send(()).unwrap();
            assert!(stopped.is_ok(), "{stopped:?}");
            q.settle(b);
            q.tick(GRACE + 2);
            let end = kept_phase(&q).await;
            assert!(
                end.ended()
                    .is_some_and(|e| e.verdict == forseti::Verdict::Cancelled),
                "{end:?}"
            );
        })
    })
    .unwrap();
}

// [D] the hub stopped with the job detached in its store and with an attempt that nothing will end: its row was not
// written yet, or it says `requeued`, `lost` or `finished`. The next hub ends the wait at its start, from the store and the
// log: the job goes back with its rows if it may run again (or if its attempt was `requeued`: that was decided), else it ends
#[test]
fn a_restart_ends_the_wait_of_a_job_whose_attempt_is_not_open() {
    let mut wrong = vec![];
    for restartable in [true, false] {
        for state in [None, Some("requeued"), Some("lost"), Some("finished")] {
            saman::entry(|b| {
                saman::block_on_current(async {
                    let dir = tempfile::tempdir().unwrap();
                    {
                        let (q, _rx) = test_queue(b, dir.path(), None, true);
                        lost_with(b, &q, restartable, "ok 1 - t1\n");
                        q.settle(b);
                        assert!(q.end(b).is_some(), "the queue gave its file's end");
                    }
                    {
                        let c = urdr::open_scratch(&dir.path().join("jobs.db")).unwrap();
                        let changed = match state {
                            None => c.execute("delete from attempt where job = 'x1'", []),
                            Some(word) => c.execute(
                                "update attempt set body = json_set(body, '$.state', json_object('state', ?1)) \
                                 where job = 'x1'",
                                [word],
                            ),
                        };
                        assert_eq!(changed.unwrap(), 1, "the attempt's row");
                    }
                    let (q, _rx) = test_queue_unrestored(b, dir.path(), None, true);
                    let alive = ["xbusy".to_string()].into_iter().collect();
                    q.restore_owned(Kept::default(), alive)
                        .await
                        .expect("the restore");
                    q.settle(b);
                    let (now, kept) = (kept_phase(&q).await, rows(&q));
                    let back = restartable || state == Some("requeued");
                    let right = if back {
                        now.queued() && kept == [("t1".to_string(), 1)]
                    } else {
                        now.ended().is_some()
                    };
                    if !right {
                        wrong.push(format!(
                            "restartable {restartable}, attempt {state:?}: {now:?}, rows {kept:?}"
                        ));
                    }
                })
            })
            .unwrap();
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}
