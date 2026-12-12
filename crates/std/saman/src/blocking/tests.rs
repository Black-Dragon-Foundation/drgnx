//! The blocking classes' own rules. test-pattern: C (handshake): each test holds a class's threads with blocked closures
//! and reads the class's counts; the only waits are looks at those counts, bounded in real time.

use super::*;
use std::sync::mpsc;
use std::time::Duration;

/// How long a look for a count may go on before the test calls it failed. Never what makes anything pass.
const FAILED_AFTER: Duration = Duration::from_secs(10);

/// `Ok` once F held, looked at again and again (the runtime goes on between looks); `Elapsed` after FAILED_AFTER, which
/// says only that the look stopped.
async fn reached(mut f: impl FnMut() -> bool) -> Result<(), stund::Elapsed> {
    let begun = stund::real::instant();
    while !f() {
        if begun.elapsed() > FAILED_AFTER {
            return Err(stund::Elapsed);
        }
        tokio::task::yield_now().await;
    }
    Ok(())
}

/// A call of CLASS that holds one of its threads until the returned sender is used (or dropped).
fn hold(class: &'static Class) -> (mpsc::Sender<()>, crate::Task<villa::Result<()>>) {
    let (release, wait) = mpsc::channel::<()>();
    let task = crate::spawn("test-hold", async move {
        class
            .run("test-hold", move |_| {
                // ends when the test lets go (a send or the sender's drop) or after FAILED_AFTER
                let _ended = wait.recv_timeout(FAILED_AFTER);
            })
            .await
    });
    (release, task)
}

// a running call is listed with its class, its task and its thread, until it ends: the stacks dump names a thread in the
// disk wait by it
#[test]
fn a_running_call_is_listed_with_its_class_and_task() {
    static LISTED: Class = Class::new("test-listed", 1, 4);
    crate::block_on_current(async move {
        let (release, held) = hold(&LISTED);
        // the count goes up when the call is made, the list when its closure begins on its thread
        assert!(
            reached(|| calls().iter().any(|c| c.class == "test-listed"))
                .await
                .is_ok(),
            "the call holds its thread"
        );
        let mine: Vec<Call> = calls()
            .into_iter()
            .filter(|c| c.class == "test-listed")
            .collect();
        assert_eq!(mine.len(), 1, "{mine:?}");
        assert_eq!(mine[0].task, "test-hold");
        assert!(mine[0].tid > 0, "{mine:?}");
        drop(release);
        assert!(held.await.is_ok());
        assert!(
            calls().into_iter().all(|c| c.class != "test-listed"),
            "an ended call is not listed"
        );
    });
}

// a class whose threads are all held does not slow another class: its call runs at once
#[test]
fn a_full_class_does_not_block_another_class() {
    static HELD: Class = Class::new("test-held", 1, 4);
    static OTHER: Class = Class::new("test-other", 1, 4);
    crate::block_on_current(async move {
        let (release, held) = hold(&HELD);
        assert!(
            reached(|| HELD.now().running == 1).await.is_ok(),
            "the first class holds its thread"
        );
        let other = crate::spawn("test-other", async { OTHER.run("test-other", |_| 7).await });
        assert!(
            reached(|| other.is_finished()).await.is_ok(),
            "the other class answered while the first one is full"
        );
        assert_eq!(other.await.expect("joined").expect("ran"), 7);
        assert_eq!(
            (HELD.now().running, OTHER.now().running),
            (1, 0),
            "each class counts its own"
        );
        drop(release);
        assert!(held.await.is_ok());
    });
}

// a call past the queue bound is refused at once with `Unavailable` naming the class; the callers that wait are not
// touched and run when a thread is free
#[test]
fn a_class_past_its_queue_bound_answers_unavailable() {
    static FULL: Class = Class::new("test-queue-c", 1, 2);
    crate::block_on_current(async move {
        let (release, held) = hold(&FULL);
        assert!(
            reached(|| FULL.now().running == 1).await.is_ok(),
            "the thread is held"
        );
        let waiter = |n: u32| {
            crate::spawn("test-wait", async move {
                FULL.run("test-wait", move |_| n).await
            })
        };
        let (w1, w2) = (waiter(1), waiter(2));
        assert!(
            reached(|| FULL.now().waiting == 2).await.is_ok(),
            "two callers wait: {:?}",
            FULL.now()
        );
        let third = waiter(3);
        assert!(
            reached(|| third.is_finished()).await.is_ok(),
            "the third call is answered at once, not queued"
        );
        let refused = third.await.expect("joined").expect_err("refused");
        assert_eq!(refused.kind(), villa::Kind::Unavailable);
        assert!(
            refused.to_string().contains("test-queue-c"),
            "the answer names the class: {refused}"
        );
        assert_eq!(
            (FULL.now().waiting, FULL.now().refused),
            (2, 1),
            "the waiting callers stay"
        );
        drop(release);
        assert!(held.await.is_ok());
        assert_eq!(w1.await.expect("joined").expect("ran"), 1);
        assert_eq!(w2.await.expect("joined").expect("ran"), 2);
        assert_eq!(FULL.now().waiting, 0);
    });
}
