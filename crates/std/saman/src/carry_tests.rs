//! Every starter carries the caller's own clock (a `stund::Manual` on its thread or in its scope) to the work it starts,
//! and gives a reused thread back its own clock after; [`crate::apart`] runs a token step's async work under any caller.

use std::time::Duration;

/// A clock a test moves, at a reading no real clock of the run shows (a year in).
fn year_in() -> stund::Manual {
    let c = stund::Manual::default();
    c.advance(Duration::from_secs(365 * 24 * 3600));
    c
}

// a thread started under a clock reads it: the same reading as its starter, and after an advance the moved one
#[test]
fn a_started_thread_reads_its_starters_clock() {
    let clock = year_in();
    let _on = clock.on_this_thread();
    let (to_thread, at_thread) = std::sync::mpsc::channel::<()>();
    let (from_thread, read) = std::sync::mpsc::channel();
    let t = crate::spawn_thread("carried", move |_b| {
        annall::done(from_thread.send(stund::now()), "carry test");
        annall::done(at_thread.recv(), "carry test");
        annall::done(from_thread.send(stund::now()), "carry test");
    })
    .unwrap();
    assert_eq!(read.recv().unwrap(), stund::now(), "the starter's reading");
    clock.advance(Duration::from_secs(5));
    to_thread.send(()).unwrap();
    assert_eq!(read.recv().unwrap(), stund::now(), "the moved reading");
    t.join().unwrap();
}

// a blocking class's thread reads the caller's clock while it runs the caller's work, and gets its own clock back
// after (a pool thread's, from `on_thread_start`): the next call, from a caller with no clock of its own, reads the
// thread's own, neither the last caller's nor none
#[test]
fn a_blocking_call_reads_the_callers_clock_and_gives_the_thread_its_own_back() {
    let (callers, threads) = (year_in(), stund::Manual::default());
    let own = threads.clone();
    let pool = crate::Executor::tuned(1, move |b| {
        let own = own.clone();
        b.on_thread_start(move || {
            stund::set_thread_clock(Some(std::sync::Arc::new(own.clone())));
        });
    })
    .unwrap();
    let read =
        || crate::blocking::FS.run("carry test", |_b| stund::local_provider().map(|p| p.now()));
    // the caller is the test's thread (no clock of its own): only the scope gives it one
    let (inside, after) = pool.block_on(async {
        let inside = callers.scope(async { read().await.unwrap() }).await;
        // the runtime's idle blocking thread is reused for the next call
        let after = read().await.unwrap();
        (inside, after)
    });
    assert_eq!(inside, Some(callers.elapsed()), "the caller's clock");
    assert_eq!(
        after,
        Some(threads.elapsed()),
        "the thread's own clock again"
    );
}

// a task spawned from a task under a clock reads that clock
#[test]
fn a_spawned_task_reads_its_spawners_clock() {
    let clock = year_in();
    let pool = crate::Executor::new(2).unwrap();
    let read = pool.block_on(clock.scope(async {
        crate::spawn("carry test", async { stund::now() })
            .await
            .unwrap()
    }));
    assert_eq!(read, clock.elapsed());
}

// a token step's async work runs to its end under a caller that is inside a `block_on`, on the caller's clock: where a
// runtime of its own on the caller's thread would panic
#[test]
fn apart_runs_under_a_block_on_on_the_callers_clock() {
    let clock = year_in();
    let got = crate::entry(|b| {
        let pool = crate::Executor::new(2).unwrap();
        let _on = clock.on_this_thread();
        pool.block_on(async {
            let mover = clock.clone();
            crate::apart(b, "apart test", async move {
                let task = crate::spawn("apart task", async { 3 });
                let slept = stund::sleep(Duration::from_secs(1));
                let mut slept = std::pin::pin!(slept);
                // the sleep waits on the carried clock: it is ready once that clock has moved
                assert!(futures_poll_once(slept.as_mut()).is_pending());
                mover.advance(Duration::from_secs(1));
                slept.await;
                task.await.unwrap() + 4
            })
            .unwrap()
        })
    })
    .unwrap();
    assert_eq!(got, 7);
}

/// A log that keeps its text, for the log-scope tests.
#[derive(Clone, Default)]
struct Kept(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

impl Kept {
    fn text(&self) -> String {
        String::from_utf8_lossy(&crate::lock(&self.0)).into_owned()
    }

    fn dispatch(&self) -> tracing::Dispatch {
        let to = self.clone();
        annall::daily::subscriber_to(move || to.clone(), false)
    }
}

impl std::io::Write for Kept {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        crate::lock(&self.0).extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

// a log scope reaches a thread and a pool task started under it, with the clock; with no scope, a started thread and
// task log where the process logs (the global dispatcher), and a default that the starter set by hand is not carried
#[test]
fn a_log_scope_reaches_a_started_thread_and_a_pool_task_and_no_scope_carries_nothing() {
    let (scoped, by_hand) = (Kept::default(), Kept::default());
    let pool = crate::Executor::new(2).unwrap();
    {
        let _scope = crate::log_scope(scoped.dispatch());
        crate::spawn_thread("scoped thread", |_b| {
            tracing::warn!("from the scoped thread");
        })
        .unwrap()
        .join()
        .unwrap();
        let task = pool.spawn("scoped task", async {
            // a worker of the pool, not the test's thread
            tracing::warn!("from the scoped task");
            std::thread::current().name().map(str::to_string)
        });
        let worker = pool.block_on(task).unwrap();
        assert_eq!(worker.as_deref(), Some("saman-worker"));
    }
    let text = scoped.text();
    assert!(text.contains("from the scoped thread"), "{text}");
    assert!(text.contains("from the scoped task"), "{text}");

    let _by_hand = tracing::dispatcher::set_default(&by_hand.dispatch());
    let thread_scope = crate::spawn_thread("unscoped thread", |_b| {
        tracing::warn!("from the unscoped thread");
        crate::log_scope::current().is_some()
    })
    .unwrap()
    .join()
    .unwrap();
    let task_scope = pool
        .block_on(pool.spawn("unscoped task", async {
            tracing::warn!("from the unscoped task");
            crate::log_scope::current().is_some()
        }))
        .unwrap();
    assert!(!thread_scope && !task_scope, "no scope was set");
    for kept in [scoped.text(), by_hand.text()] {
        assert!(!kept.contains("unscoped"), "{kept}");
    }
}

/// One poll of FUT with a waker that does nothing.
fn futures_poll_once<F: std::future::Future>(
    fut: std::pin::Pin<&mut F>,
) -> std::task::Poll<F::Output> {
    fut.poll(&mut std::task::Context::from_waker(std::task::Waker::noop()))
}
