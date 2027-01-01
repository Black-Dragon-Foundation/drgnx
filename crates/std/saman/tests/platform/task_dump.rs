//! The task dump (`saman::stall::dump`): what each named task says, that a worker never waits for the lock of the
//! `backtrace` crate, and that a dump costs a task one poll. Every wait is for an event; a bound only ends a failure.
#![cfg(all(
    tokio_unstable,
    target_os = "linux",
    target_env = "gnu",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]

use saman::stall::Named;
use saman::stall::dump::Bounds;
use saman::{Blocking, Executor, Task};
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};
use std::time::Duration;

/// Ends a failure only.
const WAIT: Duration = Duration::from_secs(20);

/// Every task can answer: the dump waits for all of them. The names are not waited for.
const ALL: Bounds = Bounds {
    tables: WAIT,
    answers: WAIT,
    names: Duration::ZERO,
};

/// A task NAME of EX, polled once and then waiting in one of tokio's waits for ever.
fn parked(ex: &Executor, name: &'static str) -> Task<()> {
    let (tx, rx) = channel();
    let task = ex.spawn(
        name,
        Named::new(name.into(), async move {
            tx.send(()).unwrap_or_default();
            waits_here().await;
        }),
    );
    assert_eq!(rx.recv_timeout(WAIT), Ok(()));
    round(ex);
    task
}

/// The line of the wait in [`waits_here`]: the debug information names an async function by its place only.
const WAITS_AT: u32 = line!() + 2;
async fn waits_here() {
    tokio::sync::Notify::new().notified().await;
}

/// The one worker of EX has polled every task that was woken before this call, and the wakes that tokio held back until the
/// worker had no other work are done too: each `yield_now` is such a wake.
fn round(ex: &Executor) {
    for _ in 0..2 {
        ex.block_on(ex.spawn("round", async {
            for _ in 0..3 {
                tokio::task::yield_now().await;
            }
        }))
        .unwrap();
    }
}

/// The part of TEXT about task NAME.
fn of<'t>(text: &'t str, name: &str) -> &'t str {
    let head = format!("\ntask `{name}`: ");
    let (_, rest) = text
        .split_once(&head)
        .unwrap_or_else(|| panic!("no {name} in: {text}"));
    rest.split("\ntask `").next().unwrap_or_default()
}

/// A thread that holds the lock of the `backtrace` crate until FREED says so (it reads a name, and the reader's callback
/// waits); it says on the answer when it has the lock.
fn holds_the_lock_of_backtrace(freed: Receiver<()>) -> Receiver<()> {
    let (holds, held) = channel();
    saman::spawn_thread("holds-backtrace", move |b: &Blocking| {
        // a return address is after its call, so the reader looks one byte before it
        let start = holds_the_lock_of_backtrace as *const () as usize;
        let at = (start + 1) as *mut std::ffi::c_void;
        let mut told = false;
        backtrace::resolve(at, |_| {
            if !told {
                told = true;
                holds.send(()).unwrap_or_default();
                // freed, or the test ended
                saman::recv(b, &freed).unwrap_or_default();
            }
        });
    })
    .unwrap();
    held
}

/// The cause of the stall of 3 s in `runner:tick`: the walk of the frames waited on a worker for the lock that a reader of
/// names held. With the lock held for the whole dump, every task answers with its waits, and the workers run on.
#[test]
fn a_dump_while_the_lock_of_backtrace_is_held_stops_no_worker() {
    saman::entry(|b| {
        let ex = Executor::new(1).unwrap();
        let _task = parked(&ex, "parked");
        let (free, freed) = channel();
        let held = holds_the_lock_of_backtrace(freed);
        assert_eq!(held.recv_timeout(WAIT), Ok(()));
        let text = ex.handle().task_dump(b, ALL);
        assert!(of(&text, "parked").starts_with("waits: 1\n"), "{text}");
        // the names cannot be read while the lock is held: each frame is a file and an offset
        assert!(of(&text, "parked").contains("(no name)"), "{text}");
        assert_eq!(ex.block_on(ex.spawn("probe", async { 7 })).unwrap(), 7);
        free.send(()).unwrap();
        ex.shutdown_background();
    })
    .unwrap();
}

/// The frames are the task's own: the line of its wait is there, and nothing of the dump or the runtime below its poll.
#[test]
fn a_waiting_task_names_the_line_that_waits() {
    saman::entry(|b| {
        let ex = Executor::new(1).unwrap();
        let _task = parked(&ex, "parked");
        let bounds = Bounds {
            tables: WAIT,
            answers: WAIT,
            names: Duration::from_secs(60),
        };
        let text = ex.handle().task_dump(b, bounds);
        let place = format!("tests/platform/task_dump.rs:{WAITS_AT}\n");
        assert!(of(&text, "parked").contains(&place), "{text}");
        assert!(!text.contains("stall::dump"), "{text}");
        assert!(!text.contains("trace_with"), "{text}");
        assert!(!text.contains("multi_thread::worker"), "{text}");
        ex.shutdown_background();
    })
    .unwrap();
}

/// A task whose worker is held is in the list by its name. The dump takes its question back: the task's next poll is a poll
/// like any other, and the next dump gets its answer.
#[test]
fn a_task_that_is_not_polled_gave_no_answer() {
    saman::entry(|b| {
        let ex = Executor::new(1).unwrap();
        let _task = parked(&ex, "parked");
        let (says, said) = channel();
        let (free, freed) = channel::<()>();
        let holder = ex.spawn(
            "holder",
            Named::new("holder".into(), async move {
                says.send(()).unwrap_or_default();
                // sync work on the one worker, until the test frees it
                freed.recv().unwrap_or_default();
            }),
        );
        assert_eq!(said.recv_timeout(WAIT), Ok(()));
        let none = Bounds {
            tables: WAIT,
            answers: Duration::ZERO,
            names: Duration::ZERO,
        };
        let text = ex.handle().task_dump(b, none);
        for name in ["parked", "holder"] {
            assert!(of(&text, name).starts_with("gave no answer"), "{text}");
        }
        free.send(()).unwrap();
        ex.block_on(holder).unwrap();
        let text = ex.handle().task_dump(b, ALL);
        assert!(of(&text, "parked").starts_with("waits: 1\n"), "{text}");
        assert!(!text.contains("holder"), "a task that ended: {text}");
        ex.shutdown_background();
    })
    .unwrap();
}

/// FUT, its polls by the runtime counted.
struct Counted<F> {
    fut: Pin<Box<F>>,
    polls: Arc<AtomicUsize>,
}

impl<F: Future> Future for Counted<F> {
    type Output = F::Output;
    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<F::Output> {
        self.polls.fetch_add(1, Ordering::SeqCst);
        self.fut.as_mut().poll(cx)
    }
}

/// With no dump a waiting task is not polled, and each dump costs it exactly one poll.
#[test]
fn a_dump_costs_a_task_one_poll_and_no_dump_costs_none() {
    saman::entry(|b| {
        let ex = Executor::new(1).unwrap();
        let polls = Arc::new(AtomicUsize::new(0));
        let _task = ex.spawn(
            "counted",
            Counted {
                fut: Box::pin(Named::new("counted".into(), waits_here())),
                polls: polls.clone(),
            },
        );
        round(&ex);
        round(&ex);
        assert_eq!(polls.load(Ordering::SeqCst), 1, "polled with no dump");
        for dump in 1..=2 {
            let text = ex.handle().task_dump(b, ALL);
            assert!(of(&text, "counted").starts_with("waits: 1\n"), "{text}");
            round(&ex);
            assert_eq!(polls.load(Ordering::SeqCst), 1 + dump, "after dump {dump}");
        }
        ex.shutdown_background();
    })
    .unwrap();
}

/// A future that is not tokio's keeps the waker of its last poll. After a dump that is the task's, not the one of the traced
/// run, which wakes nobody: the task still ends when its future is woken.
#[test]
fn a_dump_loses_no_wake() {
    saman::entry(|b| {
        let ex = Executor::new(1).unwrap();
        let ready = Arc::new(AtomicBool::new(false));
        let kept: Arc<Mutex<Option<Waker>>> = Arc::default();
        let (of_task, in_task) = (ready.clone(), kept.clone());
        let (ended, end) = channel();
        let _task = ex.spawn(
            "by-hand",
            Named::new("by-hand".into(), async move {
                std::future::poll_fn(|cx| {
                    *saman::lock(&in_task) = Some(cx.waker().clone());
                    if of_task.load(Ordering::SeqCst) {
                        Poll::Ready(())
                    } else {
                        Poll::Pending
                    }
                })
                .await;
                ended.send(()).unwrap_or_default();
            }),
        );
        round(&ex);
        let text = ex.handle().task_dump(b, ALL);
        assert!(of(&text, "by-hand").starts_with("no frames"), "{text}");
        round(&ex);
        ready.store(true, Ordering::SeqCst);
        let waker = saman::lock(&kept).take().expect("a waker");
        waker.wake();
        assert_eq!(end.recv_timeout(WAIT), Ok(()));
        ex.shutdown_background();
    })
    .unwrap();
}

/// The list says how many tasks it does not show. A named task inside another answers for itself too.
#[test]
fn the_tasks_without_a_name_are_counted() {
    saman::entry(|b| {
        let ex = Executor::new(1).unwrap();
        let _named = parked(&ex, "parked");
        let _outer = ex.spawn(
            "outer",
            Named::new("outer".into(), Named::new("inner".into(), waits_here())),
        );
        let _unnamed: Vec<_> = (0..3)
            .map(|_| ex.spawn("unnamed", std::future::pending::<()>()))
            .collect();
        round(&ex);
        let text = ex.handle().task_dump(b, ALL);
        assert!(
            text.starts_with("named tasks: 3; tasks without a name: 3 "),
            "{text}"
        );
        for name in ["outer", "inner"] {
            assert!(of(&text, name).starts_with("waits: 1\n"), "{text}");
        }
        ex.shutdown_background();
    })
    .unwrap();
}
