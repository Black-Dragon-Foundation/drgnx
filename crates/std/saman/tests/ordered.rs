//! [`saman::ordered::Ordered`]: one task awaits submitted jobs one at a time; a job that was queued runs to its end when
//! its caller is dropped; the stop lets the running job finish and ends the queued ones with a typed error; an owner
//! that is not started, or that has ended, refuses a job with a typed error and never starts by itself.
//!
//! test-pattern: handshake (C): each job waits on a channel the test controls, never on a clock; the body of a test
//! runs as a task and its result comes through a channel with a bound that fails the test.

use std::future::Future;
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use saman::ordered::Ordered;
use saman::tree::{Mode, Tree};
use saman::{Executor, lock};
use tokio::sync::oneshot;

const WAIT: Duration = Duration::from_secs(10);

/// BODY as a task on a runtime of its own, and its output (a bound fails the test).
fn run<T: Send + 'static>(body: impl Future<Output = T> + Send + 'static) -> T {
    let ex = Executor::new(2).unwrap();
    let (tx, rx) = mpsc::channel();
    ex.spawn("ordered-test", async move {
        saman::delivered(tx.send(body.await), "the test's result");
    })
    .detach("the test waits for its result");
    rx.recv_timeout(WAIT).expect("the test body ended")
}

/// An owner started in a tree of its own, on the runtime the test body runs on.
fn started(name: &'static str) -> (Tree, Ordered) {
    let tree = Tree::new("ordered-test", Mode::InOrder);
    let owner = Ordered::in_tree(&tree, name);
    (tree, owner)
}

#[test]
fn jobs_run_one_at_a_time() {
    let log = run(async {
        let (_tree, owner) = started("order");
        let log = Arc::new(Mutex::new(Vec::new()));
        let mut handles = Vec::new();
        for i in 0..20 {
            let (owner, log) = (owner.clone(), log.clone());
            handles.push(tokio::spawn(async move {
                owner
                    .run(async move {
                        lock(&log).push(format!("start {i}"));
                        tokio::task::yield_now().await;
                        lock(&log).push(format!("end {i}"));
                    })
                    .await
            }));
            tokio::task::yield_now().await;
        }
        for h in handles {
            h.await.unwrap().unwrap();
        }
        lock(&log).clone()
    });
    // never two at once: a start is followed by its own end
    for pair in log.chunks(2) {
        let n: usize = pair[0].strip_prefix("start ").unwrap().parse().unwrap();
        assert_eq!(pair[1], format!("end {n}"), "{log:?}");
    }
    assert_eq!(log.len(), 40, "{log:?}");
}

#[test]
fn a_queued_job_runs_to_its_end_when_its_caller_is_dropped() {
    let done = run(async {
        let (_tree, owner) = started("dropped-caller");
        let (release, released) = oneshot::channel::<()>();
        let (finished, ended) = oneshot::channel::<&'static str>();
        let caller = tokio::spawn({
            let owner = owner.clone();
            async move {
                owner
                    .run(async move {
                        released.await.unwrap();
                        saman::delivered(finished.send("ran to its end"), "the test's job end");
                    })
                    .await
            }
        });
        tokio::task::yield_now().await;
        // the caller is dropped while its job waits
        caller.abort();
        assert!(caller.await.unwrap_err().is_cancelled());
        release.send(()).unwrap();
        ended.await.unwrap()
    });
    assert_eq!(done, "ran to its end");
}

#[test]
fn the_stop_ends_queued_jobs_with_a_typed_error_and_lets_the_running_one_finish() {
    let (first, second, third) = run(async {
        let (_tree, owner) = started("stop");
        let (release, released) = oneshot::channel::<()>();
        let (running, running_rx) = oneshot::channel::<()>();
        let first = tokio::spawn({
            let owner = owner.clone();
            async move {
                owner
                    .run(async move {
                        saman::delivered(running.send(()), "the test's start");
                        released.await.unwrap();
                        1
                    })
                    .await
            }
        });
        running_rx.await.unwrap();
        let second = tokio::spawn({
            let owner = owner.clone();
            async move { owner.run(async { 2 }).await }
        });
        tokio::task::yield_now().await;
        owner.stop();
        release.send(()).unwrap();
        let third = owner.run(async { 3 }).await;
        (first.await.unwrap(), second.await.unwrap(), third)
    });
    assert_eq!(first.unwrap(), 1);
    assert_eq!(second.unwrap_err().kind(), villa::Kind::Cancelled);
    assert_eq!(third.unwrap_err().kind(), villa::Kind::Cancelled);
}

#[test]
fn an_owner_that_is_not_started_refuses_a_job_and_waits_for_none() {
    let (before, after) = run(async {
        let owner = Ordered::new("not-started");
        let before = owner.run(async { 1 }).await;
        let tree = Tree::new("ordered-test", Mode::InOrder);
        assert!(owner.start(&tree));
        assert!(!owner.start(&tree), "started once");
        (before, owner.run(async { 2 }).await)
    });
    assert_eq!(before.unwrap_err().kind(), villa::Kind::Unavailable);
    assert_eq!(after.unwrap(), 2);
}

#[test]
fn an_owner_whose_runtime_ended_stays_ended() {
    let tree = Tree::new("ordered-test", Mode::InOrder);
    let owner = {
        let tree = tree.clone();
        run(async move { Ordered::in_tree(&tree, "ended") })
    };
    // the first runtime ended with `run`: the owner's task went with it, and no job starts it again
    let after = {
        let owner = owner.clone();
        run(async move { owner.run(async { 2 }).await })
    };
    assert_eq!(after.unwrap_err().kind(), villa::Kind::Cancelled);
}

#[test]
fn a_strict_tree_dropped_with_an_owner_that_was_asked_is_no_leak() {
    // the part's drop only asks: no panic; an owner that was never asked is still a leak
    let asked = run(async {
        let tree = Tree::strict("ordered-strict", Mode::InOrder);
        let owner = Ordered::in_tree(&tree, "asked");
        assert_eq!(owner.run(async { 1 }).await.unwrap(), 1);
        owner.stop();
        drop(tree);
        owner.running()
    });
    assert!(!asked);
    let leaked = std::panic::catch_unwind(|| {
        run(async {
            let tree = Tree::strict("ordered-strict", Mode::InOrder);
            let _owner = Ordered::in_tree(&tree, "never-asked");
            drop(tree);
        })
    });
    assert!(
        leaked.is_err(),
        "a strict tree dropped with a live owner panics"
    );
}

#[test]
fn the_jobs_of_every_owner_are_counted_while_they_are_queued_or_run() {
    let during = run(async {
        let (_tree, owner) = started("counted");
        let (release, released) = oneshot::channel::<()>();
        let (running, running_rx) = oneshot::channel::<()>();
        let job = tokio::spawn({
            let owner = owner.clone();
            async move {
                owner
                    .run(async move {
                        saman::delivered(running.send(()), "the test's start");
                        released.await.unwrap();
                    })
                    .await
            }
        });
        running_rx.await.unwrap();
        let during = saman::ordered::pending();
        release.send(()).unwrap();
        job.await.unwrap().unwrap();
        during
    });
    // other tests of this process may count too: the job is in it while it runs
    assert!(during >= 1, "{during}");
}

#[test]
fn the_trees_stop_ends_its_owner_as_stopped() {
    let (stopped, refused) = run(async {
        let (tree, owner) = started("ordered-in-tree");
        assert_eq!(owner.run(async { 7 }).await.unwrap(), 7);
        let ends = tree.stop(&saman::Cancel::new()).await;
        let stopped = ends.len() == 1 && ends[0].1.is_clean();
        (stopped, owner.run(async { 8 }).await.is_err())
    });
    assert!(stopped);
    assert!(refused);
}
