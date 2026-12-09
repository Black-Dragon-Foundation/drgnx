//! The queue's owner decides from memory and the job store's writer thread commits its batches (hub supervisor design,
//! "S3b-2 stage 2"): nothing the owner does outside leaves before the ack of the batch that holds its transition, the
//! owner never waits for the writer, and a held or failed writer loses no promise.
//!
//! test-pattern: [D] pure: a queue fed by hand (`test_queue`) whose writer the test holds (`Queue::pause_writer`), a
//! runner whose control channel the test reads (`add_heard`).

use super::disk_pins::frames_heard;
use super::*;
use std::future::Future;
use std::task::{Context, Poll};

type Heard = tokio::io::Lines<tokio::io::BufReader<tokio::io::DuplexStream>>;

/// F polled once: its output when it is ready, none when it waits.
fn polled<F: Future + Unpin>(f: &mut F) -> Option<F::Output> {
    let mut cx = Context::from_waker(std::task::Waker::noop());
    match std::pin::Pin::new(f).poll(&mut cx) {
        Poll::Ready(v) => Some(v),
        Poll::Pending => None,
    }
}

/// F awaited with a bound that only a failure reaches: a lost ack fails the test in seconds, it never hangs it.
async fn bounded<F: Future>(what: &str, f: F) -> F::Output {
    match stund::real::timeout(std::time::Duration::from_secs(10), f).await {
        Ok(v) => v,
        Err(_) => panic!("{what} never came"),
    }
}

/// Every frame RUNNER was sent up to now but pings, as JSON: read up to a marker `ping` sent past the gate, so it does
/// not wait for the writer (one session sends in order).
async fn heard_now(q: &Queue, runner: &str, lines: &mut Heard, mark: u64) -> Vec<Value> {
    let name = runner.to_string();
    assert!(q.hand(move |_, st| {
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
        // the link's own `hello` and `pins` are not gated: they are no effect of a job
        if !["ping", "hello", "pins"].contains(&f["t"].as_str().unwrap_or_default()) {
            heard.push(f);
        }
    }
    panic!("the link to {runner} ended");
}

/// A queue whose local slot is busy, so a job goes to runner `r1`, which is heard, ready and idle.
fn one_runner(dir: &std::path::Path) -> (Arc<Queue>, Heard, tokio::io::DuplexStream) {
    let (q, _rx) = test_queue(dir, None, true);
    let (heard, answer) = add_heard(&q, "r1");
    hello(&q, "r1", true, 100);
    ready(&q, "r1", 8000, &[], &[], 100);
    (q, heard, answer)
}

// [D] pure (finding 1 of the design review): an effect made in a turn is bound to the batch of that turn, never to the
// batch before it. The writer is held after the batch of the submit was acknowledged; the tick that places the job makes
// its offer in the next turn, and the offer waits for that turn's batch.
#[test]
fn an_effect_made_in_a_turn_waits_for_that_turns_batch() {
    saman::block_on_current(async move {
        let dir = tempfile::tempdir().unwrap();
        let (q, mut heard, _answer) = one_runner(dir.path());
        q.submit_on_owner(job("xa", Priority::P4, 100), 100);
        let hold = q.pause_writer();
        let acked = q.writer_acked();
        q.tell_owner(|q, st| {
            st.handle(q, Msg::Tick, 100);
        });
        // a read after the tick: the owner has taken the tick before it answers
        q.job_on_owner("xa");
        assert!(q.writer_seq() > acked, "the tick's batch was sent");
        assert_eq!(q.writer_acked(), acked, "the writer is held");
        assert!(q.held_effects() >= 1, "the offer waits");
        let before = heard_now(&q, "r1", &mut heard, 1).await;
        assert!(before.is_empty(), "no frame before the ack: {before:?}");
        hold.release();
        q.settle();
        let after = bounded("the offer", frames_heard(&q, "r1", &mut heard, 2, "offer")).await;
        assert_eq!(after.len(), 1, "the offer goes once, after the ack");
        assert_eq!(q.held_effects(), 0);
    })
}

// [D] pure: the owner does not wait for the writer. With the writer held it takes a submit and answers a read; the
// submit's answer waits for the ack of its own batch and then comes.
#[test]
fn a_held_writer_does_not_hold_the_owner() {
    saman::block_on_current(async move {
        let dir = tempfile::tempdir().unwrap();
        let (q, _heard, _answer) = one_runner(dir.path());
        let hold = q.pause_writer();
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
        assert_eq!(q.writer_acked(), q.writer_seq(), "nothing waits now");
    })
}

// [D] pure: the owner is stopped before the ack of the batch that decided an offer. No offer frame left, and a new queue
// over the same file finds the job as it was before the decision.
#[test]
fn a_crash_between_queue_and_ack_sends_no_frame_and_stores_the_old_state() {
    saman::block_on_current(async move {
        let dir = tempfile::tempdir().unwrap();
        let (q, mut heard, _answer) = one_runner(dir.path());
        q.submit_on_owner(job("xa", Priority::P4, 100), 100);
        let hold = q.pause_writer();
        q.tell_owner(|q, st| {
            st.handle(q, Msg::Tick, 100);
        });
        q.job_on_owner("xa");
        assert!(q.writer_seq() > q.writer_acked(), "the decision is queued");
        // the process ends here: the held batch is never committed
        let sent = heard_now(&q, "r1", &mut heard, 1).await;
        assert!(sent.is_empty(), "no offer left: {sent:?}");
        std::mem::forget(hold);
        drop(q);
        let (again, _rx) = test_queue_unrestored(dir.path(), None, false);
        let job = again.job_on_owner("xa").expect("the job is stored");
        assert!(
            matches!(job.phase, Phase::Ready { .. }),
            "the job is as before the decision: {:?}",
            job.phase
        );
    })
}

// [D] pure: each kind of effect waits for its ack: the end of a job told as a cancel frame, the answer of an ask that
// wrote, and what the job layer gets (`Out`).
#[test]
fn no_effect_runs_before_its_ack() {
    saman::block_on_current(async move {
        let dir = tempfile::tempdir().unwrap();
        let (q, mut heard, _answer) = one_runner(dir.path());
        q.submit_on_owner(job("xa", Priority::P4, 100), 100);
        q.tick(100);
        let a = current(&q, "xa");
        admitted(&q, "r1", &a, 100, 100);
        started(&q, "r1", &a, 100);
        frames_heard(&q, "r1", &mut heard, 1, "offer").await;
        let hold = q.pause_writer();
        let mut out = q.take_out().expect("the job layer's door");
        // a stop: a cancel frame, and the ask's answer
        let q2 = q.clone();
        let mut stop =
            Box::pin(async move { q2.ask_owner(|q, st| q.stop_in(st, "xa", "user", 101)).await });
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
}

// [D] pure (findings 3 and 10): the owner panics while a batch it sent waits for the writer, and the panicking turn held
// an ask. The ask of the panicking turn gets an error. The effects of the batch that was sent stay and run after its
// ack: the submit's answer comes. The state is read again from the file, so the job is there.
#[test]
fn a_panic_with_a_pending_ask_keeps_the_sent_batches_effects_and_cancels_the_open_one() {
    saman::block_on_current(async move {
        let dir = tempfile::tempdir().unwrap();
        let (q, _heard, _answer) = one_runner(dir.path());
        let generation = q.generation();
        let hold = q.pause_writer();
        let mut sub = Box::pin(q.submit_owned(job("xb", Priority::P4, 100)));
        assert!(polled(&mut sub).is_none());
        // a turn of its own: the submit's batch is sent before the panic
        q.job_on_owner("xb");
        assert!(q.writer_seq() > q.writer_acked(), "the batch waits");
        let mut boom = Box::pin(q.owner_panics());
        drop(polled(&mut boom));
        hold.release();
        assert!(
            bounded("the panicking ask's end", boom).await.is_err(),
            "the panicking ask is cancelled"
        );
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
}

// [D] pure (finding 6): a rev read before the owner started again never matches after it, even when the number is the
// same: the owner's epoch is part of it.
#[test]
fn a_rev_from_before_a_restart_never_matches_after_it() {
    saman::block_on_current(async move {
        let dir = tempfile::tempdir().unwrap();
        let (q, _rx) = test_queue(dir.path(), None, false);
        let first = q.owner_epoch();
        drop(q);
        let (again, _rx) = test_queue_unrestored(dir.path(), None, false);
        assert!(
            again.owner_epoch() > first,
            "the epoch is one more at each owner start"
        );
    })
}

// [D] pure: a batch that fails to commit is not acknowledged: the ask that wrote it gets `Cancelled`, the owner ends, and a
// new queue over the file finds the state at the last ack.
#[test]
fn a_failed_commit_ends_the_owner_and_the_restart_reads_the_old_state() {
    saman::block_on_current(async move {
        let dir = tempfile::tempdir().unwrap();
        let (q, _heard, _answer) = one_runner(dir.path());
        q.submit_on_owner(job("xa", Priority::P4, 100), 100);
        q.fail_next_batch();
        let answer = bounded(
            "the cancelled answer",
            q.submit_owned(job("xb", Priority::P4, 100)),
        )
        .await;
        assert!(answer.is_err(), "the ask that wrote the batch is cancelled");
        drop(q);
        let (again, _rx) = test_queue_unrestored(dir.path(), None, false);
        assert!(again.job_on_owner("xa").is_some(), "the last ack's state");
        assert!(
            again.job_on_owner("xb").is_none(),
            "the failed batch is gone"
        );
    })
}

// [D] pure (finding 11): what leaves the owner for the job layer (starts, ends) waits for the ack, so the job layer's file
// work (renames, the end record, the attempt files) never runs on a state the disk does not hold.
#[test]
fn what_the_job_layer_gets_waits_for_the_ack() {
    saman::block_on_current(async move {
        let dir = tempfile::tempdir().unwrap();
        let (q, _rx) = test_queue(dir.path(), None, false);
        let mut out = q.take_out().expect("the job layer's door");
        let hold = q.pause_writer();
        // the tick is the owner's own message: a tick an ask runs by hand gives its starts to nobody
        // the tick is asked for after the job entered: a tick that came first would find nothing to start
        // the owner's own tick reads the real clock: the job and the machine are at that time
        let t0 = crate::clock::wall_secs() as u64;
        q.tell_owner(move |q, st| {
            q.submit_in(st, job("xl", Priority::P4, t0), t0);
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
}
