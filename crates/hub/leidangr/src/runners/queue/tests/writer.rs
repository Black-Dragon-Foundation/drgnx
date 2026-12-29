//! The queue's owner decides from memory and the job store's writer thread commits its batches (hub supervisor design,
//! "S3b-2 stage 2"): nothing the owner does outside leaves before the ack of the batch that holds its transition, the
//! owner never waits for the writer, and a held or failed writer loses no promise.
//!
//! test-pattern: [D] pure: a queue fed by hand (`test_queue`) whose writer the test holds (`Queue::pause_writer`), a
//! runner whose control channel the test reads (`add_heard`).

use super::disk_pins::frames_heard;
use super::*;
use hofr::{AttemptInfo, AttemptState};
use std::future::Future;
use std::task::{Context, Poll};

type Heard = tokio::io::Lines<tokio::io::BufReader<tokio::io::DuplexStream>>;

/// F polled once: its output when it is ready, none when it waits.
pub(super) fn polled<F: Future + Unpin>(f: &mut F) -> Option<F::Output> {
    let mut cx = Context::from_waker(std::task::Waker::noop());
    match std::pin::Pin::new(f).poll(&mut cx) {
        Poll::Ready(v) => Some(v),
        Poll::Pending => None,
    }
}

/// Waits until the owner has ended every message it took. A message answers its asker from inside itself, so the test door
/// (`job_on_owner` and the like) returns while the owner still has that message in hand (`kinds.in_hand()`, `ended()`
/// not yet counted). A test that reads the owner's progress or its message in hand first waits on the end of the owner's
/// batch: the settle's reply is sent after every message of the batch has ended, and it is an event, not a timer.
fn owner_idle(q: &Queue) {
    q.settle_owner(false);
}

/// The time the tests' jobs and machines are at (seconds since the epoch).
const T0: u64 = 100;

/// The test's clock: a `stund::Manual` whose time of day is [`T0`] and moves only when the test advances it. The queue's
/// owner and writer threads inherit it from this thread at their start, so the owner's own ticks are at T0 too.
fn clock() -> (stund::Manual, stund::ThreadClock) {
    let c = stund::Manual::with_wall(std::time::UNIX_EPOCH + std::time::Duration::from_secs(T0));
    let on = c.on_this_thread();
    (c, on)
}

/// F awaited with a bound that only a failure reaches: a lost ack fails the test in seconds, it never hangs it.
pub(super) async fn bounded<F: Future>(what: &str, f: F) -> F::Output {
    match stund::real::timeout(std::time::Duration::from_secs(10), f).await {
        Ok(v) => v,
        Err(_) => panic!("{what} never came"),
    }
}

/// Every frame RUNNER was sent up to now but pings, as JSON: read up to a marker `ping` sent past the gate, so it does
/// not wait for the writer (one session sends in order).
async fn heard_now(q: &Queue, runner: &str, lines: &mut Heard, mark: u64) -> Vec<Value> {
    let name = runner.to_string();
    assert!(q.hand(move |_, _, st| {
        st.runners[&name]
            .session
            .send_now(Frame::Ping { at: mark, ms: 0 })
    }));
    let mut heard = vec![];
    while let Some(line) = lines.next_line().await.unwrap() {
        let Ok(f) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if f["t"] == "ping" && f["at"] == mark {
            return heard;
        }
        // the link's own `machine`, `hello`, `rules`, `pins`, `results` and `named` are not gated: they are no effect of a job
        if ![
            "ping",
            "machine",
            "hello",
            "rules",
            "pins",
            "results",
            "named",
            "job-waiting",
            "no-job",
        ]
        .contains(&f["t"].as_str().unwrap_or_default())
        {
            heard.push(f);
        }
    }
    panic!("the link to {runner} ended");
}

/// A queue whose local slot is busy, so a job goes to runner `r1`, which is heard, ready and idle.
fn one_runner(
    b: &saman::Blocking,
    dir: &std::path::Path,
) -> (TestQueue, Heard, tokio::io::DuplexStream) {
    let (q, _rx) = test_queue(b, dir, None, true);
    let (heard, answer) = add_heard(&q, "r1");
    hello(&q, "r1", true, 100);
    ready(&q, "r1", 8000, &[], &[], 100);
    // the link's check (due at every hello) has passed: its probe and canary are no frames of the job these tests watch
    q.core(|st| st.runners.get_mut("r1").unwrap().next_check = 0);
    (q, heard, answer)
}

// [D] pure (finding 1 of the design review): an effect made in a turn is bound to the batch of that turn, never to the
// batch before it. The writer is held after the batch of the submit was acknowledged; the tick that places the job makes
// its offer in the next turn, and the offer waits for that turn's batch.
#[test]
fn an_effect_made_in_a_turn_waits_for_that_turns_batch() {
    saman::entry(|b2| {
        saman::block_on_current(async move {
            let (_clock, _on) = clock();
            let dir = tempfile::tempdir().unwrap();
            let (q, mut heard, _answer) = one_runner(b2, dir.path());
            q.submit_on_owner(job("xa", Priority::P4, 100), 100);
            let hold = q.pause_writer(b2);
            let acked = q.writer_acked();
            q.tick_soon();
            // a read after the tick: the owner has taken the tick before it answers
            q.job_on_owner("xa");
            assert!(q.writer_seq() > acked, "the tick's batch was sent");
            assert_eq!(q.writer_acked(), acked, "the writer is held");
            assert!(q.held_effects() >= 1, "the offer waits");
            let before = heard_now(&q, "r1", &mut heard, 1).await;
            assert!(before.is_empty(), "no frame before the ack: {before:?}");
            hold.release();
            q.settle(b2);
            let after = bounded("the offer", frames_heard(&q, "r1", &mut heard, 2, "job")).await;
            assert_eq!(after.len(), 1, "the offer goes once, after the ack");
            assert_eq!(q.held_effects(), 0);
        })
    })
    .unwrap();
}

// [D] pure: the owner does not wait for the writer. With the writer held it takes a submit and answers a read; the
// submit's answer waits for the ack of its own batch and then comes.
#[test]
fn a_held_writer_does_not_hold_the_owner() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let (_clock, _on) = clock();
            let dir = tempfile::tempdir().unwrap();
            let (q, _heard, _answer) = one_runner(b, dir.path());
            let hold = q.pause_writer(b);
            let mut sub = Box::pin(q.submit_owned(job("xb", Priority::P4, 100)));
            assert!(polled(&mut sub).is_none(), "the answer waits for the ack");
            assert!(
                q.job_on_owner("xb").is_some(),
                "the owner answers a read at once and shows the job"
            );
            assert!(q.writer_seq() > q.writer_acked(), "a batch waits");
            assert!(polled(&mut sub).is_none(), "still waiting");
            hold.release();
            let answer = bounded("the submit's answer", sub).await.unwrap();
            assert!(answer.is_ok(), "the submit is answered");
            // the offer that left after the ack makes the job `Started`: one batch more
            q.settle(b);
            assert_eq!(q.writer_acked(), q.writer_seq(), "nothing waits now");
        })
    })
    .unwrap();
}

// [D] pure: the owner is stopped before the ack of the batch that decided an offer. No offer frame left, and a new queue
// over the same file finds the job as it was before the decision.
#[test]
fn a_crash_between_queue_and_ack_sends_no_frame_and_stores_the_old_state() {
    saman::entry(|b2| {
        saman::block_on_current(async move {
            let (_clock, _on) = clock();
            let dir = tempfile::tempdir().unwrap();
            let (q, mut heard, _answer) = one_runner(b2, dir.path());
            q.submit_on_owner(job("xa", Priority::P4, 100), 100);
            let hold = q.pause_writer(b2);
            q.tick_soon();
            q.job_on_owner("xa");
            assert!(q.writer_seq() > q.writer_acked(), "the decision is queued");
            // the process ends here: the held batch is never committed, and the writer ends with it
            let sent = heard_now(&q, "r1", &mut heard, 1).await;
            assert!(sent.is_empty(), "no offer left: {sent:?}");
            hold.crash();
            // the writer's crash stops the queue's owner on its own (owner.rs, `Msg::Acked`: a failed writer stops the
            // queue), at a time the test does not know: no ask goes to the owner after the crash (c51-all2: one that came
            // after the owner's stop found it ended). The end joins the owner in either order and gives the file's end,
            // which the writer gives only once its thread has ended (the next hub's writer opens only then)
            assert!(
                q.end(b2).is_some(),
                "the queue ended and gave its file's end"
            );
            let (again, _rx) = test_queue_unrestored(b2, dir.path(), None, false);
            let job = again.job_on_owner("xa").expect("the job is stored");
            assert!(
                matches!(job.phase, Phase::Ready { .. }),
                "the job is as before the decision: {:?}",
                job.phase
            );
        })
    })
    .unwrap();
}

// [D] pure: each kind of effect waits for its ack: the end of a job told as a cancel frame, the answer of an ask that
// wrote, and what the job layer gets (`Out`).
#[test]
fn no_effect_runs_before_its_ack() {
    saman::entry(|b2| {
        saman::block_on_current(async move {
            let (_clock, _on) = clock();
            let dir = tempfile::tempdir().unwrap();
            let (q, mut heard, _answer) = one_runner(b2, dir.path());
            q.submit_on_owner(job("xa", Priority::P4, 100), 100);
            q.tick(100);
            let a = current(&q, "xa");
            admitted(&q, "r1", &a, 100, 100);
            started(&q, "r1", &a, 100);
            // the `start` of the admission (after the `offer`) is an effect of a batch before the hold: it goes after that
            // batch's ack, which is asynchronous (a marker ping is no job frame and passes the gate), so it is awaited
            // before the hold
            bounded("the start", async {
                while let Some(line) = heard.next_line().await.unwrap() {
                    if serde_json::from_str::<Value>(&line).is_ok_and(|f| f["t"] == "start") {
                        return;
                    }
                }
                panic!("the link to r1 ended");
            })
            .await;
            let hold = q.pause_writer(b2);
            let mut out = q.take_out().expect("the job layer's door");
            // a stop: a cancel frame, and the ask's answer
            let q2 = q.clone();
            let mut stop = Box::pin(async move {
                q2.ask_owner(|b, q, st| q.stop_in(b, st, "xa", "user", 101))
                    .await
            });
            assert!(
                polled(&mut stop).is_none(),
                "the stop's answer waits for the ack"
            );
            q.job_on_owner("xa");
            let early = heard_now(&q, "r1", &mut heard, 2).await;
            assert!(early.is_empty(), "no frame before the ack: {early:?}");
            assert!(
                out.try_recv().is_err(),
                "nothing for the job layer before the ack"
            );
            hold.release();
            assert!(bounded("the stop's answer", stop).await.unwrap().is_ok());
            let after = bounded(
                "the cancel",
                frames_heard(&q, "r1", &mut heard, 3, "cancel"),
            )
            .await;
            assert_eq!(after.len(), 1, "the cancel goes after the ack");
        })
    })
    .unwrap();
}

// [D] pure (findings 3 and 10): the owner panics while a batch it sent waits for the writer, and the panicking turn held
// an ask. The ask of the panicking turn gets an error. The effects of the batch that was sent stay and run after its
// ack: the submit's answer comes. The state is read again from the file, so the job is there.
#[test]
fn a_panic_with_a_pending_ask_keeps_the_sent_batches_effects_and_cancels_the_open_one() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let (_clock, _on) = clock();
            let dir = tempfile::tempdir().unwrap();
            let (q, _heard, _answer) = one_runner(b, dir.path());
            let generation = q.generation();
            let hold = q.pause_writer(b);
            let mut sub = Box::pin(q.submit_owned(job("xb", Priority::P4, 100)));
            assert!(polled(&mut sub).is_none());
            // a turn of its own: the submit's batch is sent before the panic
            q.job_on_owner("xb");
            assert!(q.writer_seq() > q.writer_acked(), "the batch waits");
            let mut boom = Box::pin(q.owner_panics());
            // the owner thread runs the panic while this poll still runs: the poll may already hold the cancelled answer, and
            // a future that answered is never polled again
            let first = polled(&mut boom);
            hold.release();
            let panicked = match first {
                Some(answer) => answer,
                None => bounded("the panicking ask's end", boom).await,
            };
            assert!(panicked.is_err(), "the panicking ask is cancelled");
            let answer = bounded("the sent batch's answer", sub)
                .await
                .expect("the sent batch's answer still comes");
            assert!(answer.is_ok(), "the submit's answer comes");
            // the answer comes while the old state's last thunks run, before the fresh state: a read of the owner is the
            // point after the rebuild
            assert!(
                q.job_on_owner("xb").is_some(),
                "the job is in the store the state was read from"
            );
            assert_eq!(q.generation(), generation + 1, "the state was made again");
        })
    })
    .unwrap();
}

// [D] pure (finding 6): a rev read before the owner started again never matches after it, even when the number is the
// same: the owner's epoch is part of it.
#[test]
fn a_rev_from_before_a_restart_never_matches_after_it() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let (_clock, _on) = clock();
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, false);
            let first = q.owner_epoch();
            assert!(
                q.end(b).is_some(),
                "the queue ended and gave its file's end"
            );
            let (again, _rx) = test_queue_unrestored(b, dir.path(), None, false);
            assert!(
                again.owner_epoch() > first,
                "the epoch is one more at each owner start"
            );
        })
    })
    .unwrap();
}

// [D] pure: a batch that fails to commit is not acknowledged: the ask that wrote it gets `Cancelled`, the owner ends, and a
// new queue over the file finds the state at the last ack.
#[test]
fn a_failed_commit_ends_the_owner_and_the_restart_reads_the_old_state() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let (_clock, _on) = clock();
            let dir = tempfile::tempdir().unwrap();
            let (q, _heard, _answer) = one_runner(b, dir.path());
            q.submit_on_owner(job("xa", Priority::P4, 100), 100);
            q.fail_next_batch();
            let answer = bounded(
                "the cancelled answer",
                q.submit_owned(job("xb", Priority::P4, 100)),
            )
            .await;
            assert!(answer.is_err(), "the ask that wrote the batch is cancelled");
            // the owner ended on the failed commit: its writer is closed, and the stop joins what is left
            assert!(
                q.end(b).is_some(),
                "the queue ended and gave its file's end"
            );
            let (again, _rx) = test_queue_unrestored(b, dir.path(), None, false);
            assert!(again.job_on_owner("xa").is_some(), "the last ack's state");
            assert!(
                again.job_on_owner("xb").is_none(),
                "the failed batch is gone"
            );
        })
    })
    .unwrap();
}

/// Every file of the job store at NAME in DIR moved to the name TO: `NAME`, `NAME-wal`, `NAME-shm`.
pub(super) fn move_store(b: &saman::Blocking, dir: &std::path::Path, name: &str, to: &str) {
    for suffix in ["", "-wal", "-shm"] {
        let from = dir.join(format!("{name}{suffix}"));
        if eitri::fs::present(b, &from) {
            eitri::rename_file(b, &from, &dir.join(format!("{to}{suffix}"))).unwrap();
        }
    }
}

// [D] pure: another file stands at `jobs.db` when a runner's result comes. The result is not on the disk, so the runner
// gets no `done` for it; the queue stops, and says why and what to do, never that the store is slow. The user puts the
// moved file back: the restarted hub still holds the job, and takes the result that the runner sends again, one time.
#[test]
fn a_replaced_jobs_db_stops_the_queue_and_the_result_is_taken_after_the_restart() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let (_clock, _on) = clock();
            let dir = tempfile::tempdir().unwrap();
            let (q, mut heard, _answer) = one_runner(b, dir.path());
            q.submit_on_owner(job("xa", Priority::P4, T0), T0);
            q.tick(T0);
            q.settle(b);
            let r = current(&q, "xa");
            admitted(&q, "r1", &r, 64, T0 + 1);
            started(&q, "r1", &r, T0 + 2);
            q.settle(b);
            let session = q.core(|st| st.runners["r1"].session.clone());
            let link = link_of(&q, "r1");

            let mut other = jb::Store::open_writer(b, &dir.path().join("other.db")).unwrap();
            other.close(b, jb::CLOSE_BOUND);
            move_store(b, dir.path(), "jobs.db", "moved.db");
            move_store(b, dir.path(), "other.db", "jobs.db");
            let result = || Frame::Finished {
                r: r.clone(),
                result: json!({ "verdict": "Pass" }),
            };
            q.send_link(LinkEvent::Frame {
                runner: "r1".into(),
                link,
                frame: result(),
            })
            .await;
            let e = bounded(
                "the end of an ask that writes",
                q.submit_owned(job("xb", Priority::P4, T0)),
            )
            .await
            .map(|_| ())
            .expect_err("nothing is written into another file");
            for word in [
                "jobs.db",
                "replaced",
                "drgnx stop",
                "drgnx ensure",
                "drgnx store restore jobs.db",
            ] {
                assert!(e.message().contains(word), "{word:?} not in {e:?}");
            }
            assert!(!e.message().contains("too slow"), "{e:?}");
            assert!(q.end(b).is_some(), "the queue ended");
            // the session's own order: what the queue had sent the runner comes before this ping
            assert!(session.send_now(Frame::Ping { at: 9, ms: 0 }));
            loop {
                let line = bounded("the ping", heard.next_line()).await.unwrap();
                let f: Value = serde_json::from_str(&line.expect("the link is up")).unwrap();
                assert!(f["t"] != "done", "no `done` for a result not on the disk");
                if f["t"] == "ping" && f["at"] == 9 {
                    break;
                }
            }

            move_store(b, dir.path(), "jobs.db", "other.db");
            move_store(b, dir.path(), "moved.db", "jobs.db");
            let (again, _rx) = test_queue_unrestored(b, dir.path(), None, true);
            let alive = ["xbusy".to_string()].into_iter().collect();
            bounded("the restore", again.restore_owned(Kept::default(), alive))
                .await
                .unwrap();
            let phase = again.job_on_owner("xa").expect("the job is kept").phase;
            assert!(phase.ended().is_none(), "no result was taken: {phase:?}");
            add(&again, "r1", 600);
            frame(
                &again,
                "r1",
                Frame::HelloOk {
                    version: PROTO_VERSION,
                    bundle: String::new(),
                    hub_id: "h".into(),
                    runner_id: String::new(),
                    boot_id: String::new(),
                    linger: true,
                    attempts: vec![AttemptInfo {
                        r: r.clone(),
                        state: AttemptState::Running,
                        log_offset: 0,
                        frozen: None,
                    }],
                    missing: vec![],
                    ceiling_mib: 0,
                },
                T0 + 20,
            );
            let taken = |out: Vec<Outcome>| {
                out.iter()
                    .filter(|o| matches!(o, Outcome::Done { id, .. } if id == "xa"))
                    .count()
            };
            assert_eq!(taken(frame(&again, "r1", result(), T0 + 21)), 1);
            assert_eq!(taken(frame(&again, "r1", result(), T0 + 22)), 0, "one time");
            let phase = again.job_on_owner("xa").expect("the job").phase;
            assert!(phase.ended().is_some(), "{phase:?}");
        })
    })
    .unwrap();
}

// [D] pure (the `Starting` phase, test 4's queue half): a placing on a runner is stored as starting; its offer leaves
// after the ack of that batch, and only then is the job offered. The offer goes once.
#[test]
fn a_job_is_starting_until_its_offer_is_out() {
    saman::entry(|b2| {
        saman::block_on_current(async move {
            let (_clock, _on) = clock();
            let dir = tempfile::tempdir().unwrap();
            let (q, mut heard, _answer) = one_runner(b2, dir.path());
            q.submit_on_owner(job("xo", Priority::P4, T0), T0);
            q.settle(b2);
            let hold = q.pause_writer(b2);
            q.tick_soon();
            // a read after the tick: it is answered once the batch that holds the tick has made its pass
            q.job_on_owner("xo");
            let phase = q.job_on_owner("xo").expect("the job").phase;
            assert!(
                matches!(&phase, Phase::Starting { site: jb::Site::Runner(r), attempt: 1, unit, .. }
                if r == "r1" && unit == "xo.1"),
                "stored starting before the offer: {phase:?}"
            );
            assert!(
                heard_now(&q, "r1", &mut heard, 1).await.is_empty(),
                "no offer before the ack"
            );
            hold.release();
            q.settle(b2);
            let offers = bounded("the offer", frames_heard(&q, "r1", &mut heard, 2, "job")).await;
            assert_eq!(offers.len(), 1, "the offer goes once");
            let phase = q.job_on_owner("xo").expect("the job").phase;
            assert!(
                matches!(&phase, Phase::Offered { runner, attempt: 1 } if runner == "r1"),
                "offered once the offer is out: {phase:?}"
            );
        })
    })
    .unwrap();
}

// [D] pure (test 18, finding 11): file work leaves the owner: it starts on the queue's file thread only after the ack of
// the batch whose turn asked for it, and its result comes back to the owner as a message of its own (`FileDone`).
#[test]
fn a_file_effect_runs_only_after_its_ack() {
    saman::entry(|b2| {
        saman::block_on_current(async move {
            let (_clock, _on) = clock();
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b2, dir.path(), None, false);
            let hold = q.pause_writer(b2);
            let (ran, did) = std::sync::mpsc::channel::<()>();
            let (back, came) = std::sync::mpsc::channel::<u64>();
            q.tell_owner(move |b, q, st| {
                q.submit_in(b, st, job("xe", Priority::P4, T0), T0);
                Queue::file_effect(
                    st,
                    "a test's file work",
                    move |_b| {
                        saman::delivered(ran.send(()), "the file work ran");
                        7u64
                    },
                    Some(Box::new(
                        move |_b: &saman::Blocking, _: &Queue, st: &mut Core, n: u64| {
                            saman::delivered(
                                back.send(n + st.store.seq()),
                                "the file work's result",
                            );
                            vec![]
                        },
                    )),
                );
            });
            q.job_on_owner("xe");
            assert!(q.writer_seq() > q.writer_acked(), "the batch waits");
            assert!(did.try_recv().is_err(), "no file work before the ack");
            hold.release();
            q.settle(b2);
            saman::recv_timeout(b2, &did, std::time::Duration::from_secs(10))
                .expect("the file work after the ack");
            let got = saman::recv_timeout(b2, &came, std::time::Duration::from_secs(10))
                .expect("its result on the owner");
            assert!(got >= 7, "the result came back to the owner: {got}");
        })
    })
    .unwrap();
}

/// The queue's notices, as the user's connections get them.
fn notices(q: &Queue) -> Arc<std::sync::Mutex<Vec<Value>>> {
    let seen: Arc<std::sync::Mutex<Vec<Value>>> = Arc::default();
    let s = seen.clone();
    q.keys.set_tell(move |event, data| {
        if event == "notice" {
            saman::lock(&s).push(data);
        }
    });
    seen
}

/// Job ID entered at T0 on the owner, and its batch sent (a read is the owner's next turn).
fn entered(q: &Queue, id: &str) {
    let i = id.to_string();
    q.tell_owner(move |b, q, st| q.submit_in(b, st, job(&i, Priority::P4, T0), T0));
    q.job_on_owner(id);
}

// [D] pure (M12, test 16): while the writer is behind past its age bound, a tick decides no start: the job waits with
// the typed reason `StoreBehind`. Once the writer catches up, the next tick places it.
#[test]
fn a_store_behind_holds_new_starts_with_its_reason() {
    saman::entry(|b2| {
    saman::block_on_current(async move {
        let (clock, _on) = clock();
        let dir = tempfile::tempdir().unwrap();
        let (q, _rx) = test_queue(b2, dir.path(), None, false);
        let hold = q.pause_writer(b2);
        // the job's write waits for the held writer; once it is older than the bound the store is behind, and the owner's
        // pass for the tick decides no start for it
        entered(&q, "xs");
        clock.advance(std::time::Duration::from_secs(forseti::sizing::StoreBounds::default().age_max_s + 1));
        q.tick_soon();
        // the tick's pass ends the batch that holds it: a read after it is answered once that batch ends
        q.job_on_owner("xs");
        let phase = q.job_on_owner("xs").expect("the job").phase;
        assert!(
            matches!(&phase, Phase::Ready { why: jb::Why::Machines(each), .. }
                if each.iter().any(|r| matches!(r.reason, forseti::WaitReason::StoreBehind { .. }))),
            "the job waits for the store: {phase:?}"
        );
        hold.release();
        q.settle(b2);
        let t = q.tick(T0);
        assert!(t.starts.contains(&"xs".to_string()), "placed once it caught up: {:?}", t.starts);
    })
}).unwrap();
}

// [D] pure (M12, test 16): an ask whose batch is not acknowledged within its bound gets `StoreTooSlow`; its transition
// stays: the job is in the store.
#[test]
fn an_ask_past_its_bound_gets_store_too_slow() {
    saman::entry(|b2| {
        saman::block_on_current(async move {
            let (clock, _on) = clock();
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b2, dir.path(), None, false);
            let hold = q.pause_writer(b2);
            let q2 = q.clone();
            let mut ask = Box::pin(async move {
                q2.ask_owner(|b, q, st| q.submit_in(b, st, job("xt", Priority::P4, T0), T0))
                    .await
            });
            assert!(polled(&mut ask).is_none(), "the answer waits for the ack");
            q.job_on_owner("xt");
            // the restore's pass started a disk pass, whose end is a message to the owner at any later time: it is in the
            // mailbox before the owner's end is waited for, so no message comes in the windows
            q.disk_idle(b2);
            owner_idle(&q);
            // the owner ended messages in the first window (the read above): it made progress, so the bound is on the
            // silence of the window after it, with the owner idle and the writer held
            clock.advance(
                forseti::sizing::StoreBounds::default().ask_bound()
                    + std::time::Duration::from_secs(1),
            );
            assert!(polled(&mut ask).is_none(), "the first window had progress");
            clock.advance(
                forseti::sizing::StoreBounds::default().ask_bound()
                    + std::time::Duration::from_secs(1),
            );
            let answer = bounded("the ask's end", ask).await;
            let err = answer.expect_err("past its bound");
            assert_eq!(err.kind(), villa::Kind::Timeout);
            assert!(
                err.message().contains(super::super::owner::STORE_TOO_SLOW),
                "{}",
                err.message()
            );
            assert!(q.job_on_owner("xt").is_some(), "its transition stays");
            hold.release();
            q.settle(b2);
        })
    })
    .unwrap();
}

// [D] pure: the ask's bound is on the owner's SILENCE, not on the whole wait: an owner that ends a message in each window
// (busy, but working through its messages) keeps the ask waiting past many bounds, and the ask is answered once the
// writer acks
#[test]
fn an_ask_waits_on_an_owner_that_makes_progress() {
    saman::entry(|b2| {
        saman::block_on_current(async move {
            let (clock, _on) = clock();
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b2, dir.path(), None, false);
            let hold = q.pause_writer(b2);
            let q2 = q.clone();
            let mut ask = Box::pin(async move {
                q2.ask_owner(|b, q, st| q.submit_in(b, st, job("xp", Priority::P4, T0), T0))
                    .await
            });
            assert!(polled(&mut ask).is_none(), "the answer waits for the ack");
            q.job_on_owner("xp");
            for _ in 0..5 {
                // the owner ends a message, then a window of 20 s passes: the bound is 30 s of silence
                q.kinds.end("tick", std::time::Duration::from_millis(1));
                clock.advance(std::time::Duration::from_secs(20));
                assert!(
                    polled(&mut ask).is_none(),
                    "a working owner keeps the ask waiting"
                );
            }
            hold.release();
            q.settle(b2);
            let answer = bounded("the ask's end", ask).await;
            assert!(
                answer.is_ok(),
                "{:?}",
                answer.err().map(|e| e.message().to_string())
            );
        })
    })
    .unwrap();
}

// [D] pure: an owner that stays in ONE message for the whole bound made no progress: the ask fails, and its error names
// the message the owner is in (not the store)
#[test]
fn an_ask_past_its_bound_names_the_message_the_owner_is_in() {
    saman::entry(|b2| {
        saman::block_on_current(async move {
            let (clock, _on) = clock();
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b2, dir.path(), None, false);
            let hold = q.pause_writer(b2);
            let q2 = q.clone();
            let mut ask = Box::pin(async move {
                q2.ask_owner(|b, q, st| q.submit_in(b, st, job("xb", Priority::P4, T0), T0))
                    .await
            });
            assert!(polled(&mut ask).is_none(), "the answer waits for the ack");
            q.job_on_owner("xb");
            // the owner must have ended the read's message and the end of the restore's disk pass, or the end of either
            // would clear the `finished` below
            q.disk_idle(b2);
            owner_idle(&q);
            // the owner is in a `finished` message and stays there
            q.kinds.begin("finished");
            // the messages the owner ended before this (the reads above) count as progress of the first window
            clock.advance(
                forseti::sizing::StoreBounds::default().ask_bound()
                    + std::time::Duration::from_secs(1),
            );
            assert!(polled(&mut ask).is_none(), "the first window had progress");
            clock.advance(
                forseti::sizing::StoreBounds::default().ask_bound()
                    + std::time::Duration::from_secs(1),
            );
            let err = bounded("the ask's end", ask)
                .await
                .expect_err("no progress");
            assert_eq!(err.kind(), villa::Kind::Timeout);
            assert!(err.message().contains("finished"), "{}", err.message());
            assert!(
                !err.message().contains(super::super::owner::STORE_TOO_SLOW),
                "{}",
                err.message()
            );
            q.kinds.end("finished", std::time::Duration::from_secs(31));
            hold.release();
            q.settle(b2);
        })
    })
    .unwrap();
}

// [D] pure: the owner was idle for the whole bound and the writer is held; a message that the owner took only as the bound
// ends is not the reason of the silence, so the ask's error names the store. The message is a real one, held on the owner's
// thread (in the hub: the end of a disk pass, a runner's frame).
#[test]
fn an_ask_past_its_bound_names_the_store_when_a_message_has_just_begun() {
    saman::entry(|b2| {
        saman::block_on_current(async move {
            let (clock, _on) = clock();
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b2, dir.path(), None, false);
            let hold = q.pause_writer(b2);
            let q2 = q.clone();
            let mut ask = Box::pin(async move {
                q2.ask_owner(|b, q, st| q.submit_in(b, st, job("xn", Priority::P4, T0), T0))
                    .await
            });
            assert!(polled(&mut ask).is_none(), "the answer waits for the ack");
            q.job_on_owner("xn");
            // the end of the disk pass that the restore started is a message too: it comes before the windows
            q.disk_idle(b2);
            owner_idle(&q);
            let past = forseti::sizing::StoreBounds::default().ask_bound()
                + std::time::Duration::from_secs(1);
            clock.advance(past);
            assert!(polled(&mut ask).is_none(), "the first window had progress");
            // the second window is silent to its end; then the owner takes a message, and is in it when the ask looks
            clock.advance(past);
            let (reached, here) = std::sync::mpsc::channel::<()>();
            let (go, wait) = std::sync::mpsc::channel::<()>();
            q.tell_owner(move |b, _, _| {
                saman::delivered(reached.send(()), "the owner is in the message");
                // held until the test drops its sender: the wait's error is the release
                if saman::recv(b, &wait).is_ok() {
                    tracing::debug!("the message was released by a word");
                }
            });
            saman::recv_timeout(b2, &here, std::time::Duration::from_secs(10))
                .expect("the owner took the message");
            let err = bounded("the ask's end", ask)
                .await
                .expect_err("past its bound");
            drop(go);
            hold.release();
            q.settle(b2);
            assert_eq!(err.kind(), villa::Kind::Timeout);
            assert!(
                err.message().contains(super::super::owner::STORE_TOO_SLOW),
                "{}",
                err.message()
            );
        })
    })
    .unwrap();
}

// [D] pure (M12, test 16): a blocking setup ask (the hub's start and the hand-fed tests ask from a thread with no
// runtime) whose batch is not acknowledged within the same bound gets the same `StoreTooSlow`, on the asker's clock and
// with no tokio timer; its transition stays.
#[test]
fn a_blocking_ask_past_its_bound_gets_store_too_slow() {
    saman::entry(|b2| {
        saman::block_on_current(async move {
            let (clock, _on) = clock();
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b2, dir.path(), None, false);
            let hold = q.pause_writer(b2);
            // the asker's clock moves a second each few real milliseconds while it waits
            let (stop, stopped) = std::sync::mpsc::channel::<()>();
            let mover = clock.clone();
            let moving = saman::spawn_thread("test-clock", move |b| {
                while let Err(std::sync::mpsc::RecvTimeoutError::Timeout) =
                    saman::recv_timeout(b, &stopped, std::time::Duration::from_millis(5))
                {
                    mover.advance(std::time::Duration::from_secs(1));
                }
            })
            .unwrap();
            let err = q
                .setup_ask_blocking(|b, q, st| q.submit_in(b, st, job("xu", Priority::P4, T0), T0))
                .expect_err("past its bound");
            drop(stop);
            assert!(saman::join(b2, moving).is_ok());
            assert_eq!(err.kind(), villa::Kind::Timeout);
            assert!(
                err.message().contains(super::super::owner::STORE_TOO_SLOW),
                "{}",
                err.message()
            );
            assert!(q.job_on_owner("xu").is_some(), "its transition stays");
            hold.release();
            q.settle(b2);
        })
    })
    .unwrap();
}

/// A thread that moves CLOCK a second each few real milliseconds, until the returned sender is dropped: a wait on the
/// owner's clock reaches its bound in real milliseconds.
fn moving_clock(
    clock: &stund::Manual,
) -> (std::sync::mpsc::Sender<()>, std::thread::JoinHandle<()>) {
    let (stop, stopped) = std::sync::mpsc::channel::<()>();
    let mover = clock.clone();
    let moving = saman::spawn_thread("test-clock", move |b| {
        while let Err(std::sync::mpsc::RecvTimeoutError::Timeout) =
            saman::recv_timeout(b, &stopped, std::time::Duration::from_millis(5))
        {
            mover.advance(std::time::Duration::from_secs(1));
        }
    })
    .unwrap();
    (stop, moving)
}

/// The queue's forced end, as a test's: each state it is asked for with comes on the returned receiver.
fn forced_end_heard(q: &Queue) -> std::sync::mpsc::Receiver<urdr::StoreState> {
    let (tx, rx) = std::sync::mpsc::channel();
    q.set_forced_end(Arc::new(move |s: &urdr::StoreState| {
        saman::delivered(tx.send(s.clone()), "the test's forced end");
    }));
    rx
}

// [D] pure: the queue's stop with the job store's writer stuck past the close's bound takes the forced end, with the
// writer's state (`Stuck`, its call). The owner does not end before its writer (the hub's stop joins it before it lets the
// hub's lock go): no second writer opens while it lives, and the next one opens once it ended, with the job written.
#[test]
fn a_stop_with_a_stuck_writer_takes_the_forced_end() {
    saman::entry(|b| {
        let (clock, _on) = clock();
        let dir = tempfile::tempdir().unwrap();
        let (q, _rx) = test_queue(b, dir.path(), None, false);
        let forced = forced_end_heard(&q);
        q.submit_on_owner(job("xs", Priority::P4, T0), T0);
        let hold = q.pause_writer(b);
        let (stop, moving) = moving_clock(&clock);
        let (tx, done) = std::sync::mpsc::channel::<()>();
        let stopper = saman::spawn_thread("test-stop", move |b| {
            drop(q.end(b));
            saman::delivered(tx.send(()), "test stop");
        })
        .unwrap();
        let state = saman::recv_timeout(b, &forced, std::time::Duration::from_secs(10))
            .expect("the forced end is asked for");
        assert!(matches!(state, urdr::StoreState::Stuck { .. }), "{state:?}");
        assert!(done.try_recv().is_err(), "the owner waits for its writer");
        assert!(
            jb::Store::open_writer(b, &dir.path().join("jobs.db")).is_err(),
            "no second writer while the stuck one lives"
        );
        hold.release();
        saman::recv_timeout(b, &done, std::time::Duration::from_secs(10))
            .expect("the owner ends once its writer ended");
        drop(stop);
        assert!(saman::join(b, moving).is_ok() && saman::join(b, stopper).is_ok());
        let next =
            jb::Store::open_writer(b, &dir.path().join("jobs.db")).expect("the next writer opens");
        assert!(next.get("xs").is_some(), "the job is on the file");
    })
    .unwrap();
}

// [D] pure: a panic in a message with the job store's writer stuck past the close's bound: no rebuild in this process.
// The rebuild takes the forced end, the owner rebuilds nothing (its generation stays), and once the writer ended every
// ask is refused: the next start rebuilds from the store.
#[test]
fn a_rebuild_with_a_stuck_writer_takes_the_forced_end() {
    saman::entry(|b| {
        saman::entry(|_| {
            let (clock, _on) = clock();
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, false);
            let forced = forced_end_heard(&q);
            let generation = q.generation();
            let hold = q.pause_writer(b);
            let (stop, moving) = moving_clock(&clock);
            let asked = saman::block_on_current(q.ask_owner(|_, _, _| -> u64 {
                panic!("a test's panic in a message");
            }));
            assert!(asked.is_err(), "the panic's asker gets an error");
            let state = saman::recv_timeout(b, &forced, std::time::Duration::from_secs(10))
                .expect("the forced end is asked for");
            assert!(matches!(state, urdr::StoreState::Stuck { .. }), "{state:?}");
            hold.release();
            drop(stop);
            assert!(saman::join(b, moving).is_ok());
            assert!(
                saman::block_on_current(q.ask_owner(|_, _, st| st.store.seq())).is_err(),
                "no rebuilt state answers"
            );
            assert_eq!(q.generation(), generation, "nothing was rebuilt");
        })
        .unwrap();
    })
    .unwrap();
}

// [D] pure (M12): a writer with no ack past the stall bound while a batch waits is reported once per episode, with a
// notice, and the owner's report names how far it is behind; the ack clears the notice.
#[test]
fn a_stalled_writer_is_reported_once_with_a_notice() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let (clock, _on) = clock();
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, false);
            let seen = notices(&q);
            let hold = q.pause_writer(b);
            entered(&q, "xw");
            clock.advance(jb::WRITER_ACK_BOUND + std::time::Duration::from_millis(500));
            q.job_on_owner("xw");
            q.job_on_owner("xw");
            let report = q.owner_report();
            assert!(report.behind_depth >= 1, "batches wait: {report:?}");
            assert!(
                u128::from(report.behind_age_ms) > jb::WRITER_ACK_BOUND.as_millis(),
                "the oldest's age is past the stall bound: {report:?}"
            );
            let stalls = |level: &str| {
                saman::lock(&seen)
                    .iter()
                    .filter(|n| {
                        n["key"] == super::super::owner::WRITER_NOTICE && n["level"] == level
                    })
                    .count()
            };
            assert_eq!(stalls("warning"), 1, "one report for the episode");
            hold.release();
            q.settle(b);
            q.job_on_owner("xw");
            assert_eq!(stalls("info"), 1, "the ack clears it");
            assert_eq!(q.owner_report().behind_depth, 0);
        })
    })
    .unwrap();
}

// [D] pure: the store's queue is full, so the batch of a turn is not taken and stays open. What the turn made waits for the
// number that this batch gets later. Catches: an answer bound to the batch before it, which says "written" for a write that
// is on no file yet.
#[test]
fn an_answer_waits_for_a_batch_that_a_full_store_queue_did_not_take() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let (_clock, _on) = clock();
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, false);
            let hold = q.pause_writer(b);
            q.tell_owner(|_, _, st| {
                for i in 0..=2 * urdr::QUEUE {
                    Queue::persist(
                        st,
                        Box::new(move |c| urdr::set_meta(c, "n", &i.to_string())),
                    );
                    st.store.seal();
                    if st.store.batch_open() {
                        return;
                    }
                }
                panic!("the store's queue took every batch");
            });
            let mut write = Box::pin(q.flush());
            assert!(polled(&mut write).is_none());
            owner_idle(&q);
            let (open, sent, waits_for) =
                q.hand(|_, _, st| (st.store.batch_open(), st.store.seq(), st.gate.last_bound()));
            assert!(open, "the queue is full still");
            assert_eq!(waits_for, Some(sent + 1), "the number that it gets");
            hold.release();
            bounded("the flush", write).await;
            assert!(q.writer_acked() > sent, "the kept batch is on the file");
        })
    })
    .unwrap();
}

// [D] pure (test 17, finding 10): with every permit of the mailbox taken, the writer's ack still reaches the owner (a
// tell needs no permit), and what waited for it runs.
#[test]
fn the_ack_reaches_a_full_mailbox() {
    saman::entry(|b2| {
        saman::block_on_current(async move {
            let (_clock, _on) = clock();
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b2, dir.path(), None, false);
            let hold = q.pause_writer(b2);
            let q2 = q.clone();
            let mut sub = Box::pin(async move {
                q2.ask_owner(|b, q, st| q.submit_in(b, st, job("xf", Priority::P4, T0), T0))
                    .await
            });
            assert!(polled(&mut sub).is_none());
            q.job_on_owner("xf");
            // the owner is held in a turn of its own while the mailbox fills
            let (go, wait) = std::sync::mpsc::channel::<()>();
            let (inside, entered_turn) = std::sync::mpsc::channel::<()>();
            q.tell_owner(move |bt, _, _| {
                saman::delivered(inside.send(()), "the held turn");
                assert!(
                    saman::recv(bt, &wait).is_ok(),
                    "the test lets the held turn go"
                );
            });
            saman::recv_timeout(b2, &entered_turn, std::time::Duration::from_secs(10))
                .expect("the owner took the held turn");
            // unconstrained: tokio's per-task budget would make a free permit read as pending after a hundred polls
            for _ in 0..MAILBOX {
                let mut send = Box::pin(tokio::task::unconstrained(
                    q.mail.send(Msg::Ask(Box::new(|_, _, _| {}))),
                ));
                assert!(polled(&mut send).is_some(), "a permit is free");
            }
            let mut extra = Box::pin(q.mail.send(Msg::Ask(Box::new(|_, _, _| {}))));
            assert!(polled(&mut extra).is_none(), "every permit is taken");
            let full = q.owner_report().depth;
            hold.release();
            bounded("the ack in the mailbox", async {
                while q.owner_report().depth <= full {
                    tokio::task::yield_now().await;
                }
            })
            .await;
            drop(go);
            assert!(bounded("the extra send", extra).await.is_ok());
            assert!(bounded("the submit's answer", sub).await.is_ok());
            q.settle(b2);
            assert_eq!(q.writer_acked(), q.writer_seq());
        })
    })
    .unwrap();
}

// [D] pure (test 14, finding 7): the writer is held and the same `(actor, req)` comes twice: neither answer comes
// before the ack of the original's batch, and both are the same outcome.
#[test]
fn a_duplicate_answers_only_after_the_originals_ack() {
    saman::entry(|b2| {
        saman::block_on_current(async move {
            let (_clock, _on) = clock();
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b2, dir.path(), None, false);
            entered(&q, "xd");
            q.settle(b2);
            let hold = q.pause_writer(b2);
            let stop = |q: &Arc<Queue>| {
                let q = q.clone();
                Box::pin(async move {
                    q.ask_owner(|_, _, st| {
                        let ctx = st.ctx_local(T0);
                        let stop = jb::Stop {
                            by: "you".into(),
                            at: T0,
                        };
                        st.store.apply_as(
                            &jb::Cmd {
                                actor: "t",
                                req: "1",
                            },
                            "xd",
                            None,
                            jb::Event::Stop(stop),
                            &ctx,
                        )
                    })
                    .await
                })
            };
            let mut first = stop(&q);
            assert!(polled(&mut first).is_none());
            q.job_on_owner("xd");
            let mut again = stop(&q);
            assert!(polled(&mut again).is_none());
            q.job_on_owner("xd");
            assert!(
                polled(&mut first).is_none(),
                "the original waits for its ack"
            );
            assert!(
                polled(&mut again).is_none(),
                "the duplicate waits for the original's ack"
            );
            hold.release();
            let a = bounded("the original", first).await.unwrap().unwrap();
            let b = bounded("the duplicate", again).await.unwrap().unwrap();
            assert_eq!(a, b, "the same outcome");
        })
    })
    .unwrap();
}

// [D] pure (finding 11): what leaves the owner for the job layer (starts, ends) waits for the ack, so the job layer's file
// work (renames, the end record, the attempt files) never runs on a state the disk does not hold.
#[test]
fn what_the_job_layer_gets_waits_for_the_ack() {
    saman::entry(|b2| {
        saman::block_on_current(async move {
            let (_clock, _on) = clock();
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b2, dir.path(), None, false);
            let mut out = q.take_out().expect("the job layer's door");
            let hold = q.pause_writer(b2);
            // the tick is the owner's own message: a tick an ask runs by hand gives its starts to nobody
            // the tick is asked for after the job entered: a tick that came first would find nothing to start
            // the owner's own tick reads the test's clock: the job and the machine are at its time
            q.tell_owner(move |b, q, st| {
                q.submit_in(b, st, job("xl", Priority::P4, T0), T0);
                q.tick_soon();
            });
            q.job_on_owner("xl");
            assert!(q.writer_seq() > q.writer_acked(), "the batch waits");
            assert!(out.try_recv().is_err(), "no start before the ack");
            hold.release();
            // an output with no start may come first (an outcome of the submit): the start is in one of them
            let mut starts: Vec<String> = vec![];
            while !starts.iter().any(|s| s == "xl") {
                let got = bounded("the batch's output", out.recv())
                    .await
                    .expect("the job layer's door stays open");
                starts.extend(got.fx.starts);
            }
        })
    })
    .unwrap();
}

// [D] pure (audit M3: a slow commit of jobs.db holds only the frames that carry a transition): with the writer held and
// the batch of a placing waiting (a commit that takes its time), the runner's ping is answered at once and its next pull
// is taken at once; only the offer waits for the ack
#[test]
fn a_held_writer_holds_no_ping_and_no_pull() {
    saman::entry(|b2| {
        saman::block_on_current(async move {
            use tokio::io::AsyncWriteExt;
            let (_clock, _on) = clock();
            let dir = tempfile::tempdir().unwrap();
            let (q, mut heard, mut answer) = one_runner(b2, dir.path());
            let hold = q.pause_writer(b2);
            // r1's standing pull takes the job: its offer waits for the batch. The submit is the owner's own message: an
            // ask that writes answers after the ack, which the held writer never gives (on the test's clock no bound ends
            // that wait: the c46 gate's 300 s hang)
            q.tell_owner(move |b, q, st| {
                q.submit_in(b, st, job("xp", Priority::P4, T0), T0);
                q.tick_soon();
            });
            q.job_on_owner("xp");
            assert!(q.writer_seq() > q.writer_acked(), "a batch waits");
            assert!(q.held_effects() >= 1, "the offer waits");
            answer
                .write_all(b"{\"t\":\"ping\",\"at\":77,\"ms\":0}\n")
                .await
                .unwrap();
            let mut gated = vec![];
            let pong = bounded("the pong", async {
                loop {
                    let line = heard.next_line().await.unwrap().expect("the link ended");
                    let f: Value = serde_json::from_str(&line).unwrap_or_default();
                    if f["t"] == "pong" && f["at"] == 77 {
                        return f;
                    }
                    if f["t"] == "job" {
                        gated.push(f);
                    }
                }
            })
            .await;
            assert_eq!(pong["at"], 77);
            assert!(gated.is_empty(), "no offer before the ack: {gated:?}");
            // the runner admitted nothing yet and pulls again: the owner takes it with the batch still waiting
            q.core(|st| st.runners.get_mut("r1").unwrap().pull = None);
            pull_now(&q, "r1", T0);
            assert!(
                q.core(|st| st.runners["r1"].pull.is_some()),
                "the pull is taken"
            );
            assert!(q.writer_seq() > q.writer_acked(), "the batch still waits");
            hold.release();
            q.settle(b2);
        })
    })
    .unwrap();
}
