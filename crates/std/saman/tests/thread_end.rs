//! [`saman::owner::ThreadEnd`]: the one end pattern of a thread's owner: asked, ended by the thread's own signal within a
//! bound, joined only after that; a late thread is `Stuck` and left; a drop reports and never joins.
//!
//! test-pattern: thread (T): the owned threads wait on channels a test controls (never a sleep); the only real waits are
//! the bounds of `end`, which are a few milliseconds, and every wait for a result has a bound that fails the test.

use saman::owner::ThreadEnd;
use saman::tree::End;
use std::sync::Mutex;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Duration;

/// The bound a test gives `end` for a thread that must not end (real time, short).
const SHORT: Duration = Duration::from_millis(20);
/// The bound a test gives `end` for a thread that must end: it ends at once, so this is only the fail-safe.
const LONG: Duration = Duration::from_secs(30);
/// How long a test waits for a call that must return at once, before it fails.
const HELPER_BOUND: Duration = Duration::from_secs(3);

/// A thread that ends when its ask comes (`responsive`), or only when the test sends on the returned release sender.
fn thread(name: &str, responsive: bool) -> (ThreadEnd, Sender<()>) {
    let (ask_tx, ask_rx) = channel::<()>();
    let (release, released) = channel::<()>();
    let ask_tx = Mutex::new(ask_tx);
    let t = ThreadEnd::start(
        name,
        move || {
            if responsive {
                // a repeated ask after the thread's end has no receiver: nothing to tell
                saman::delivered(saman::lock(&ask_tx).send(()), "the test thread's ask");
            }
        },
        move |_b| {
            let waits_for = if responsive { ask_rx } else { released };
            saman::delivered(waits_for.recv(), "the thread's wake");
        },
    )
    .expect("a thread");
    (t, release)
}

/// The result of FN on a thread of its own, or the timeout when it does not come in LONG: a hang fails a test, never
/// stalls it.
fn within<T: Send + 'static>(
    f: impl FnOnce() -> T + Send + 'static,
) -> Result<T, std::sync::mpsc::RecvTimeoutError> {
    let (tx, rx): (Sender<T>, Receiver<T>) = channel();
    saman::spawn_thread("thread-end-test-helper", move |_b| {
        saman::delivered(tx.send(f()), "the helper's result");
    })
    .expect("a helper thread");
    rx.recv_timeout(HELPER_BOUND)
}

#[test]
fn a_thread_that_is_asked_ends_stopped_and_a_second_end_is_the_same_answer() {
    let (mut t, _release) = thread("thread-end-asked", true);
    assert!(!t.ended());
    assert_eq!(t.end(LONG), End::Stopped);
    assert!(t.ended());
    assert_eq!(t.end(LONG), End::Stopped, "a second end gives the same end");
    assert!(!saman::live_threads().contains(&"thread-end-asked".to_string()));
}

#[test]
fn a_late_thread_is_stuck_within_its_bound_and_is_not_joined() {
    let (mut t, release) = thread("thread-end-late", false);
    let end = t.end(SHORT);
    assert!(
        matches!(end, End::Stuck { after, .. } if after == SHORT),
        "late is Stuck at its bound: {end:?}"
    );
    assert!(!t.ended());
    assert!(
        saman::live_threads().contains(&"thread-end-late".to_string()),
        "the stuck thread is named"
    );
    // let it go: the owner was dropped without a join, so nothing held the caller
    saman::delivered(release.send(()), "the release");
    drop(t);
}

#[test]
fn a_drop_without_an_end_asks_and_does_not_join() {
    let (t, release) = thread("thread-end-dropped", false);
    // the thread ignores the ask: a drop that joined would never come back
    let dropped = within(move || drop(t));
    saman::delivered(release.send(()), "the release");
    assert!(dropped.is_ok(), "the drop waited for the thread");
}

#[test]
fn a_drop_asks_the_thread_to_end() {
    let (t, _release) = thread("thread-end-drop-asks", true);
    let stopper = t.stopper();
    // a drop that joined without asking would never come back
    let dropped = within(move || drop(t));
    assert!(dropped.is_ok(), "the drop waited for the thread");
    // the ask came from the drop: the thread ends by its own signal
    let ended = within(move || {
        while !stopper.ended() {
            std::thread::yield_now();
        }
    });
    assert!(ended.is_ok(), "the drop did not ask");
}

#[test]
fn an_async_wait_ends_with_the_threads_signal_and_takes_no_pool_thread() {
    let ex = saman::Executor::tuned(1, |b| {
        b.max_blocking_threads(1);
    })
    .expect("a pool");
    // the pool's one blocking thread is held
    let (hold_tx, hold_rx) = channel::<()>();
    let pool = ex.handle();
    let _in_pool = pool.enter();
    let _hold = saman::spawn_blocking("thread-end-test-hold", move |_b| {
        saman::delivered(hold_rx.recv(), "the hold");
    });
    let (mut t, _release) = thread("thread-end-async", true);
    let end = ex.block_on(async move {
        t.ask();
        t.wait_ended().await;
        t.collect()
    });
    saman::delivered(hold_tx.send(()), "the hold's release");
    assert_eq!(end, End::Stopped);
}

/// One step of the property test.
#[derive(Clone, Copy, Debug)]
enum Op {
    Ask,
    End,
    EndAgain,
}

/// The steps SEED stands for (a fixed generator: the same seeds every run, so a failure names its seed).
fn ops_of(seed: u64) -> Vec<Op> {
    let mut x = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    let mut next = move || {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x
    };
    let len = 1 + next() % 6;
    (0..len)
        .map(|_| match next() % 3 {
            0 => Op::Ask,
            1 => Op::End,
            _ => Op::EndAgain,
        })
        .collect()
}

#[test]
fn every_sequence_of_ask_and_end_reaches_an_end_or_stuck_and_the_same_end_again() {
    for seed in 0..60u64 {
        let responsive = seed % 2 == 0;
        let (mut t, release) = thread("thread-end-property", responsive);
        let mut first: Option<End> = None;
        for op in ops_of(seed) {
            match op {
                Op::Ask => t.ask(),
                Op::End | Op::EndAgain => {
                    let end = t.end(if responsive { LONG } else { SHORT });
                    if responsive {
                        assert_eq!(end, End::Stopped, "seed {seed}: a responsive thread ends");
                    } else {
                        assert!(
                            matches!(end, End::Stuck { .. }),
                            "seed {seed}: a thread that never ends is Stuck, typed: {end:?}"
                        );
                    }
                    if let Some(f) = &first {
                        assert_eq!(f, &end, "seed {seed}: a second end is the same answer");
                    }
                    first = Some(end);
                }
            }
        }
        saman::delivered(release.send(()), "the release");
        drop(t);
    }
}
