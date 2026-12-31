//! The virtual clock, each test on a runtime of its own whose threads carry their own clock.

use super::*;
use std::sync::{Arc, Mutex};

fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

type Log = Arc<Mutex<Vec<&'static str>>>;

fn log() -> Log {
    Arc::new(Mutex::new(Vec::new()))
}

fn seen(l: &Log) -> Vec<&'static str> {
    saman::lock(l).clone()
}

#[test]
fn virtual_time_moves_only_on_advance() {
    on_virtual(async {
        let l = log();
        let mine = l.clone();
        spawn("t", async move {
            sleep(ms(50)).await;
            saman::lock(&mine).push("woke");
        });
        // real time passes; the virtual clock stands still
        stund::real::sleep(ms(200)).await;
        assert!(seen(&l).is_empty(), "woke without an advance");
        let a = advance(ms(49)).await;
        assert_eq!((a.now_ms, a.woken), (49, 0));
        assert!(seen(&l).is_empty());
        let a = advance(ms(1)).await;
        assert_eq!((a.now_ms, a.woken, a.unnamed), (50, 1, 0));
        assert!(a.busy.is_empty(), "{a:?}");
        assert_eq!(seen(&l), ["woke"]);
    });
}

/// Two advances at once move the clock by both distances, one mover at a time: the second hands its distance to the
/// running one and returns when the clock has got there, so the sleeper at 50 ms wakes once and the clock stands at 70.
#[test]
fn advances_at_once_add_their_distances_and_one_moves_the_clock() {
    on_virtual(async {
        let l = log();
        let mine = l.clone();
        spawn("t", async move {
            sleep(ms(50)).await;
            saman::lock(&mine).push("woke");
        });
        let (a, b) = (advance(ms(40)), advance(ms(30)));
        let (a, b) = join_both(a, b).await;
        assert_eq!(a.now_ms.max(b.now_ms), 70, "{a:?} {b:?}");
        assert_eq!(a.woken + b.woken, 1, "{a:?} {b:?}");
        assert_eq!(seen(&l), ["woke"]);
        assert_eq!(advance(Duration::ZERO).await.now_ms, 70);
    });
}

/// Both futures polled to their ends, the first one first.
async fn join_both<A, B>(a: A, b: B) -> (A::Output, B::Output)
where
    A: std::future::Future,
    B: std::future::Future,
{
    let (mut a, mut b) = (std::pin::pin!(a), std::pin::pin!(b));
    let (mut ra, mut rb) = (None, None);
    std::future::poll_fn(|cx| {
        if ra.is_none()
            && let std::task::Poll::Ready(v) = a.as_mut().poll(cx)
        {
            ra = Some(v);
        }
        if rb.is_none()
            && let std::task::Poll::Ready(v) = b.as_mut().poll(cx)
        {
            rb = Some(v);
        }
        if ra.is_some() && rb.is_some() {
            std::task::Poll::Ready(())
        } else {
            std::task::Poll::Pending
        }
    })
    .await;
    (ra.unwrap(), rb.unwrap())
}

/// A timer in another crate (draugr's grace, ...) waits through stund: on the virtual clock it ends only when an
/// advance moves it, and is counted among the woken.
#[test]
fn a_timer_through_drgnx_clock_moves_with_the_hubs_clock() {
    on_virtual(async {
        let l = log();
        let mine = l.clone();
        spawn("other-crate", async move {
            stund::sleep(ms(50)).await;
            saman::lock(&mine).push("woke");
        });
        advance(Duration::ZERO).await;
        let a = advance(ms(49)).await;
        assert_eq!((a.now_ms, a.woken), (49, 0));
        assert!(seen(&l).is_empty());
        let a = advance(ms(1)).await;
        assert_eq!((a.now_ms, a.woken), (50, 1), "{a:?}");
        assert_eq!(seen(&l), ["woke"]);
    });
}

#[test]
fn due_sleepers_wake_in_deadline_then_registration_order() {
    on_virtual(async {
        let l = log();
        for (name, after) in [("a", 20), ("c", 10), ("b", 10), ("d", 20)] {
            let mine = l.clone();
            spawn(name, async move {
                sleep(ms(after)).await;
                saman::lock(&mine).push(name);
            });
            // each task has run (and registered) before the next is spawned
            advance(Duration::ZERO).await;
        }
        let a = advance(ms(30)).await;
        assert_eq!((a.now_ms, a.woken), (30, 4));
        assert_eq!(seen(&l), ["c", "b", "a", "d"]);
    });
}

#[test]
fn advance_returns_after_woken_tasks_park() {
    on_virtual(async {
        let l = log();
        let mine = l.clone();
        spawn("parent", async move {
            sleep(ms(10)).await;
            for _ in 0..20 {
                tokio::task::yield_now().await;
            }
            saman::lock(&mine).push("woken");
            let child = mine.clone();
            spawn("child", async move {
                tokio::task::yield_now().await;
                saman::lock(&child).push("child");
            });
            // parked again
            sleep(ms(1000)).await;
            saman::lock(&mine).push("late");
        });
        let a = advance(ms(10)).await;
        assert_eq!((a.woken, a.busy.len()), (1, 0), "{a:?}");
        assert_eq!(seen(&l), ["woken", "child"]);
    });
}

#[test]
fn a_task_that_never_parks_is_named_busy() {
    on_virtual(async {
        spawn("t", async move {
            sleep(ms(10)).await;
            // woken again and again, never by the clock: it never parks
            loop {
                tokio::task::yield_now().await;
            }
        });
        let a = advance(ms(10)).await;
        assert_eq!((a.now_ms, a.woken), (10, 1));
        assert_eq!(a.busy, ["t"]);
    });
}

/// The limit is the hub's own time: a task that runs 6 s of real time is named busy at 5 s, unless the watchdog found
/// the machine holding the hub meanwhile; then the settle waits that much longer and the task parks inside it.
#[test]
fn a_task_held_by_the_machine_is_not_named_busy_for_its_time() {
    on_virtual(async {
        spawn("held", async move {
            sleep(ms(10)).await;
            // the watchdog's word, while the advance waits for this task: the hub was held for 3 s (the task runs 6 s of
            // real time)
            crate::stall::add_machine_held(3000);
            let began = stund::real::instant();
            while began.elapsed() < Duration::from_secs(6) {
                tokio::task::yield_now().await;
            }
        });
        let a = advance(ms(10)).await;
        assert_eq!(a.woken, 1);
        assert!(a.busy.is_empty(), "{a:?}");
    });
}

/// The same, in the order that a loaded host gives: the woken task runs and the watchdog adds the hold before the settle
/// reads its start value (the gate cand17 failed so, 5.014 s). The test makes that order: the hold comes between the wake
/// and the settle, by the clock's hook. The hold counts: it is read before the wake.
#[test]
fn a_hold_that_comes_between_the_wake_and_the_settle_is_counted() {
    on_virtual(async {
        spawn("held", async move {
            sleep(ms(10)).await;
            let began = stund::real::instant();
            while began.elapsed() < Duration::from_secs(6) {
                tokio::task::yield_now().await;
            }
        });
        super::after_next_wake(|| crate::stall::add_machine_held(3000));
        let a = advance(ms(10)).await;
        assert_eq!(a.woken, 1);
        assert!(a.busy.is_empty(), "{a:?}");
    });
}

/// A wait named by an instant ends when an advance passed that instant, wherever in the wait's making the advance came: a
/// time left, read before the advance and turned into a deadline after it, ends one advance late and never.
#[test]
fn a_wait_until_an_instant_that_an_advance_passed_ends_at_once() {
    on_virtual(async {
        let at = now() + ms(1000);
        advance(ms(1000)).await;
        // the wait begins after the advance: the one that counted the time left before it would wait for 1 s more
        let ended = stund::real::timeout(Duration::from_secs(5), sleep_until(at)).await;
        assert!(
            ended.is_ok(),
            "the instant had passed: the wait ends at once"
        );
        // an instant ahead still waits for an advance
        let ahead = now() + ms(500);
        let (tx, rx) = tokio::sync::oneshot::channel();
        spawn("ahead", async move {
            sleep_until(ahead).await;
            annall::done(tx.send(()), "send");
        });
        advance(ms(500)).await;
        let heard = stund::real::timeout(Duration::from_secs(5), rx).await;
        assert!(heard.is_ok(), "the waiter ended with the advance");
    });
}

/// A wait that begins while an advance ends, after its last look for a due sleeper and before the clock stands at the
/// target, ends with that advance: no later advance comes to end it. A task the advance does not wait for (the search
/// engine's owner, spawned untracked) made its idle wait in that window under load, and the idle stop never came (gate
/// c53-all2, `search_engine::an_idle_stop_is_not_a_crash`). The clock's hook makes that order: it runs after the look.
#[test]
fn a_wait_made_while_an_advance_ends_is_not_lost() {
    on_virtual(async {
        type Wait = std::pin::Pin<Box<dyn Future<Output = ()> + Send>>;
        let at = now() + ms(1000);
        let wait: Arc<Mutex<Option<Wait>>> = Arc::default();
        let made = wait.clone();
        super::after_next_wake(move || {
            let mut w: Wait = Box::pin(sleep_until(at));
            let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
            if w.as_mut().poll(&mut cx).is_pending() {
                *saman::lock(&made) = Some(w);
            }
        });
        let a = advance(ms(1000)).await;
        assert_eq!((a.now_ms, a.woken), (1000, 0), "{a:?}");
        let left = saman::lock(&wait).take();
        if let Some(mut w) = left {
            let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
            assert!(
                w.as_mut().poll(&mut cx).is_ready(),
                "the wait until 1000 ms still waits with the clock at 1000 ms: its wake was lost"
            );
        }
        assert_eq!(sleepers(), 0, "no sleeper is left in the queue");
    });
}

#[test]
fn a_task_idle_on_a_channel_after_its_wake_is_parked() {
    // Pattern B: a loop that sleeps, then waits for its next signal on a channel nothing fills (a hub loop between
    // signals) runs nothing and has no wake pending, so the advance goes on at once
    on_virtual(async {
        let l = log();
        let mine = l.clone();
        let (_keep, rx) = tokio::sync::oneshot::channel::<()>();
        spawn("t", async move {
            sleep(ms(10)).await;
            saman::lock(&mine).push("woke");
            annall::done(rx.await, "tests");
        });
        let a = advance(ms(10)).await;
        assert_eq!((a.now_ms, a.woken, a.busy.len()), (10, 1, 0), "{a:?}");
        assert_eq!(seen(&l), ["woke"]);
    });
}

#[test]
fn wall_follows_virtual_time() {
    on_virtual(async {
        let (w0, n0, s0) = (wall(), now(), wall_secs());
        stund::real::sleep(ms(50)).await;
        assert_eq!((wall(), now()), (w0, n0), "real time moved the clock");
        advance(ms(1500)).await;
        assert_eq!(wall().duration_since(w0).unwrap(), ms(1500));
        assert_eq!(now() - n0, ms(1500));
        // seconds as f64 since the epoch: exact to well under a microsecond
        assert!((wall_secs() - s0 - 1.5).abs() < 1e-6);
    });
}

#[test]
fn timeouts_and_intervals_follow_virtual_time() {
    on_virtual(async {
        let l = log();
        let mine = l.clone();
        spawn("timeout", async move {
            let never = std::future::pending::<()>();
            if timeout(ms(100), never).await == Err(Elapsed) {
                saman::lock(&mine).push("elapsed");
            }
            // a ready future registers no sleeper and wins
            assert_eq!(timeout(ms(1), async { 7 }).await, Ok(7));
        });
        let mine = l.clone();
        spawn("interval", async move {
            let mut every = interval(ms(40));
            for _ in 0..3 {
                every.tick().await;
                saman::lock(&mine).push("tick");
            }
        });
        advance(ms(99)).await;
        // the first tick at once, then at 40 and 80
        assert_eq!(seen(&l), ["tick", "tick", "tick"]);
        advance(ms(1)).await;
        assert_eq!(seen(&l), ["tick", "tick", "tick", "elapsed"]);
    });
}

#[test]
fn a_real_wait_is_waited_for_and_one_that_lasts_is_named() {
    on_virtual(async {
        let l = log();
        let (go, rx) = tokio::sync::oneshot::channel::<()>();
        let mine = l.clone();
        // a job's watcher: the child's end, under the clock's time box
        spawn("job:watch", async move {
            annall::done(timeout(ms(5000), real_long(rx)).await, "timeout");
            saman::lock(&mine).push("after");
        });
        // an advance counts it parked: the advance may be what ends it
        let a = advance(Duration::ZERO).await;
        assert!(a.busy.is_empty(), "{a:?}");
        assert_eq!(waiting(ms(100), &[]).await, ["job:watch"]);
        // an allowed origin is not waited for (the bound would fail the test's own), and is still named
        let allowed = stund::real::timeout(
            Duration::from_secs(10),
            waiting(Duration::from_secs(60), &["job:watch".into()]),
        )
        .await;
        assert_eq!(allowed.as_deref(), Ok(&["job:watch".to_string()][..]));
        // the wait ends: the settle returns once the poll that left it is done
        go.send(()).unwrap();
        assert!(waiting(Duration::from_secs(30), &[]).await.is_empty());
        assert_eq!(seen(&l), ["after"]);
    });
}

/// What a barrier's settle names `waiting`.
async fn waiting(within: Duration, ok: &[String]) -> Vec<String> {
    settle_real(within, ok).await.waiting
}

#[test]
fn a_blocking_call_is_a_real_wait() {
    // Pattern C: the blocking thread is held by the test: the task that awaits it is inside a real wait from the call
    // on; once the thread returns, the settle returns after what the task did with it
    on_virtual(async {
        let (hold, held) = std::sync::mpsc::channel::<()>();
        let l = log();
        let mine = l.clone();
        spawn("work:edits", async move {
            annall::done(blocking(move |b| saman::recv(b, &held)).await, "blocking");
            saman::lock(&mine).push("done");
        });
        advance(Duration::ZERO).await;
        assert_eq!(waiting(ms(100), &[]).await, ["work:edits"]);
        hold.send(()).unwrap();
        assert!(waiting(Duration::from_secs(30), &[]).await.is_empty());
        assert_eq!(seen(&l), ["done"]);
    });
}

/// A blocking thread of saman's (`saman::spawn_blocking`, as norn's project door runs git on) is a real wait too: a
/// barrier that did not count it settled while the predictor's project lookup still ran its git, and the clash card
/// it was to write came after the row read the cards (huddle/clean-merge-opens-none under a full run's load).
#[test]
fn a_saman_blocking_task_is_a_real_wait() {
    on_virtual(async {
        let (hold, held) = std::sync::mpsc::channel::<()>();
        let l = log();
        let mine = l.clone();
        spawn("predict:edited", async move {
            annall::done(
                saman::spawn_blocking("project-observe", move |b| saman::recv(b, &held)).await,
                "spawn_blocking",
            );
            saman::lock(&mine).push("done");
        });
        advance(Duration::ZERO).await;
        assert_eq!(waiting(ms(100), &[]).await, ["predict:edited"]);
        hold.send(()).unwrap();
        assert!(waiting(Duration::from_secs(30), &[]).await.is_empty());
        assert_eq!(seen(&l), ["done"]);
    });
}

#[test]
fn a_real_wait_left_at_the_settle_names_its_line_and_its_time() {
    // a red at a barrier names the wait, not only its task: the line of the blocking or real call (a store wait: the
    // urdr line that waits) and how long it has lasted, so a rare red points at its cause
    on_virtual(async {
        let (hold, held) = std::sync::mpsc::channel::<()>();
        let (go, rx) = tokio::sync::oneshot::channel::<()>();
        spawn("work:edits", async move {
            annall::done(blocking(move |b| saman::recv(b, &held)).await, "blocking");
        });
        let at_blocking = line!() - 2;
        spawn("job:watch", async move {
            annall::done(real(rx).await, "real");
        });
        let at_real = line!() - 2;
        advance(Duration::ZERO).await;
        let s = settle_real(ms(100), &[]).await;
        assert_eq!(s.waiting, ["job:watch", "work:edits"]);
        let want = [
            format!("job:watch at {}:{at_real} for ", file!()),
            format!("work:edits at {}:{at_blocking} for ", file!()),
        ];
        assert_eq!(s.sites.len(), 2, "{:?}", s.sites);
        for (site, want) in s.sites.iter().zip(&want) {
            assert!(
                site.starts_with(want.as_str()) && site.ends_with(" ms"),
                "{site:?} is not {want}… ms"
            );
            let ms: u64 = site[want.len()..site.len() - 3].parse().unwrap();
            assert!(ms >= 100, "{site}: it waited the settle's 100 ms at least");
        }
        hold.send(()).unwrap();
        go.send(()).unwrap();
        assert_eq!(
            settle_real(Duration::from_secs(30), &[]).await,
            Settled::default()
        );
    });
}

#[test]
fn what_is_in_flight_outside_is_waited_for() {
    // Pattern C: something outside the tasks (the gateway's answered requests) counts one in flight: a settle names
    // it after its limit; at zero it returns at once
    on_virtual(async {
        let n = Arc::new(std::sync::atomic::AtomicUsize::new(1));
        let probe = n.clone();
        outside("gateway:requests", move || {
            probe.load(std::sync::atomic::Ordering::SeqCst)
        });
        assert_eq!(
            settle_real(ms(50), &[]).await,
            Settled {
                waiting: vec!["gateway:requests".into()],
                busy: vec![],
                sites: vec![]
            }
        );
        n.store(0, std::sync::atomic::Ordering::SeqCst);
        assert_eq!(
            stund::real::timeout(
                Duration::from_secs(10),
                settle_real(Duration::from_secs(60), &[])
            )
            .await,
            Ok(Settled::default())
        );
    });
}

/// A task spawned but not yet run when the settle ends is busy: a loaded host's worker had not run it, and the
/// settle once found every task parked and every worker quiet and answered `Settled::default()`.
#[test]
fn a_task_spawned_but_not_yet_run_is_named_busy_when_the_settle_ends() {
    on_virtual(async {
        spawn_unrun("t");
        assert_eq!(
            settle_real(ms(50), &[]).await,
            Settled {
                waiting: vec![],
                busy: vec!["t".into()],
                sites: vec![]
            }
        );
    });
}

#[test]
fn a_task_still_running_after_the_settle_is_named_busy() {
    on_virtual(async {
        spawn("t", async move {
            loop {
                tokio::task::yield_now().await;
            }
        });
        assert_eq!(
            settle_real(ms(100), &[]).await,
            Settled {
                waiting: vec![],
                busy: vec!["t".into()],
                sites: vec![]
            }
        );
    });
}

/// A worker held by a blocking call. Its task says it began first, so what the test spawns after it goes to the other
/// worker (a worker takes the runtime's queue in batches: spawned together, both could land on the blocked one).
async fn block_a_worker() -> (std::sync::mpsc::Sender<()>, Spawned<()>) {
    let (hold, held) = std::sync::mpsc::channel::<()>();
    let (began, begun) = tokio::sync::oneshot::channel::<()>();
    let blocker = spawn_untracked("test:blocker", async move {
        annall::done(began.send(()), "send");
        // the worker is held in sync work on purpose: what the watchdog's tests need
        annall::done(saman::recv_held(&held), "recv");
    });
    begun.await.unwrap();
    (hold, blocker)
}

/// F as a task named NAME, and when it was first polled, counted from BEGAN: a red then says whether the task ran at
/// all. It is spawned from the test's thread, so it goes to the runtime's queue, which the free worker takes from, and
/// not to the blocked one.
fn spawn_noted<F>(
    name: &'static str,
    began: stund::real::Instant,
    f: F,
) -> (Arc<std::sync::OnceLock<Duration>>, Spawned<F::Output>)
where
    F: std::future::Future + Send + 'static,
    F::Output: Send + 'static,
{
    let polled = Arc::new(std::sync::OnceLock::new());
    let mine = polled.clone();
    let task = spawn_untracked(name, async move {
        annall::done(
            mine.set(stund::real::instant().saturating_duration_since(began)),
            "set",
        );
        f.await
    });
    (polled, task)
}

/// A worker held by a blocking call in a task the clock does not track never parks, and the worker that runs the
/// settle parks between its looks, which wakes the settle each time (and, through the runtime, the other worker). That
/// worker polled no tracked task, so it holds no wake of one: the settle ends at once, nothing named busy (it held the
/// settle to its limit, then to the 12 s a barrier saw in a full run).
#[test]
fn a_settle_ends_at_once_while_an_untracked_task_holds_a_worker() {
    saman::entry(|_b| {
        on_virtual(async {
            let (hold, _blocker) = block_a_worker().await;
            let began = stund::real::instant();
            let (polled, settle) = spawn_noted(
                "test:settle",
                began,
                settle_real(Duration::from_secs(2), &[]),
            );
            let out = real_timeout(Duration::from_secs(4), settle).await;
            hold.send(()).unwrap();
            let settled = out
                .unwrap_or_else(|e| {
                    panic!("the settle ends: {e:?}, first polled {:?}", polled.get())
                })
                .unwrap();
            assert!(settled.busy.is_empty(), "{settled:?}");
            assert!(
                stund::real::instant().saturating_duration_since(began) < Duration::from_secs(1),
                "the settle waited for a worker that holds no tracked wake"
            );
        });
    })
    .unwrap();
}

/// The same for an advance: it ends at once, nothing named busy.
#[test]
fn an_advance_ends_at_once_while_an_untracked_task_holds_a_worker() {
    saman::entry(|_b| {
        on_virtual(async {
            let (hold, _blocker) = block_a_worker().await;
            let began = stund::real::instant();
            let (polled, moved) = spawn_noted("test:advance", began, advance(Duration::ZERO));
            let out = real_timeout(BUSY_AFTER * 2, moved).await;
            hold.send(()).unwrap();
            let advanced = out
                .unwrap_or_else(|e| {
                    panic!("the advance ends: {e:?}, first polled {:?}", polled.get())
                })
                .unwrap();
            assert!(advanced.busy.is_empty(), "{advanced:?}");
            assert!(
                stund::real::instant().saturating_duration_since(began) < BUSY_AFTER,
                "the advance waited for a worker that holds no tracked wake"
            );
        });
    })
    .unwrap();
}

/// A tracked task's `block_in_place` hands its worker's core to a new thread while it blocks, so its old thread may
/// never run as a worker again: a settle after it ends at once, its old thread not named.
#[test]
fn a_settle_after_a_block_in_place_hand_off_ends_at_once() {
    on_virtual(async {
        let (hold, held) = std::sync::mpsc::channel::<()>();
        let (began, begun) = tokio::sync::oneshot::channel::<()>();
        let blocked = spawn("test:in-place", async move {
            saman::block_in_place(|b| {
                annall::done(began.send(()), "send");
                annall::done(saman::recv(b, &held), "recv");
            });
        });
        begun.await.unwrap();
        // the core goes to a new thread while the closure blocks
        stund::real::sleep(ms(100)).await;
        hold.send(()).unwrap();
        blocked.await.unwrap();
        let began = stund::real::instant();
        let settled = settle_real(Duration::from_secs(2), &[]).await;
        assert!(settled.busy.is_empty(), "{settled:?}");
        assert!(
            stund::real::instant().saturating_duration_since(began) < Duration::from_secs(1),
            "the settle waited for a thread that is no worker now"
        );
    });
}

#[test]
fn a_task_woken_by_another_tasks_real_wait_is_waited_for() {
    // Pattern B: a job's watcher leaves its real wait and tells a subscriber over a channel (a job's end waking its
    // session); the settle returns only once the subscriber has run too, every one of 100 runs
    on_virtual(async {
        let mut missed = 0;
        for _ in 0..100 {
            let l = log();
            let (go, rx) = tokio::sync::oneshot::channel::<()>();
            let (tell, heard) = tokio::sync::oneshot::channel::<()>();
            spawn("job:watch", async move {
                annall::done(real(rx).await, "real");
                annall::done(tell.send(()), "tell send");
            });
            let mine = l.clone();
            spawn("wake:run", async move {
                annall::done(heard.await, "tests");
                for _ in 0..20 {
                    tokio::task::yield_now().await;
                }
                saman::lock(&mine).push("woke");
            });
            advance(Duration::ZERO).await;
            go.send(()).unwrap();
            assert!(waiting(Duration::from_secs(30), &[]).await.is_empty());
            if seen(&l) != ["woke"] {
                missed += 1;
            }
        }
        assert_eq!(
            missed, 0,
            "{missed} of 100 settles returned before the woken task ran"
        );
    });
}

static TABLE_T: urdr::Schema = urdr::Schema::once("a.db", || "create table t(x);".into());

#[test]
fn a_store_threads_answer_is_a_real_wait() {
    saman::entry(|_b2| {
        // Pattern C: a task waits on the store thread, which the test holds: the task is inside a real wait (named after
        // the settle's limit); once the thread answers, the settle returns after what the task did with it
        let dir = tempfile::tempdir().unwrap();
        let (_store, db) = saman::entry(|b| {
            urdr::Store::spawn(
                b,
                urdr::StoreSpec {
                    path: dir.path().join("a.db"),
                    mode: urdr::Mode::ReadWrite { file_mode: 0o600 },
                    must_exist: false,
                    schema: Some(&TABLE_T),
                },
            )
        })
        .unwrap()
        .unwrap();
        on_virtual(async move {
            let (hold, held) = std::sync::mpsc::channel::<()>();
            let l = log();
            let mine = l.clone();
            spawn("records:follow", async move {
                annall::done(
                    db.read(move |_| {
                        // the store thread is no runtime's: it takes its own token
                        annall::done(
                            saman::entry(|b| saman::recv(b, &held))
                                .expect("the store thread takes the token"),
                            "tests",
                        );
                        Ok(())
                    })
                    .await,
                    "tests",
                );
                saman::lock(&mine).push("read");
            });
            advance(Duration::ZERO).await;
            assert_eq!(waiting(ms(100), &[]).await, ["records:follow"]);
            hold.send(()).unwrap();
            assert!(waiting(Duration::from_secs(30), &[]).await.is_empty());
            assert_eq!(seen(&l), ["read"]);
        });
    })
    .unwrap();
}

#[test]
fn an_advance_waits_for_a_real_wait_inside_a_clock_timeout() {
    // Pattern B: a task an advance woke goes into a real wait under the clock's timeout (a download under its stall
    // limit); its end comes from outside a little later, and the advance answers only after it, every one of 100 runs
    on_virtual(async {
        let mut missed = 0;
        for _ in 0..100 {
            let l = log();
            let mine = l.clone();
            let (go, rx) = tokio::sync::oneshot::channel::<()>();
            spawn("search:download", async move {
                sleep(ms(10)).await;
                annall::done(timeout(ms(5000), real(rx)).await, "timeout");
                saman::lock(&mine).push("after");
            });
            advance(Duration::ZERO).await;
            crate::clock::spawn_untracked(module_path!(), async move {
                for _ in 0..20 {
                    tokio::task::yield_now().await;
                }
                annall::done(go.send(()), "go send");
            });
            let a = advance(ms(10)).await;
            assert!(a.busy.is_empty(), "{a:?}");
            if seen(&l) != ["after"] {
                missed += 1;
            }
        }
        assert_eq!(
            missed, 0,
            "{missed} of 100 advances answered inside the real wait"
        );
    });
}

#[test]
fn a_barrier_waits_for_a_store_answer_that_takes_longer_than_busy_after() {
    // Pattern C: the store thread answers after more than BUSY_AFTER of real time (a commit on a loaded disk; batch
    // 34's red: a graph write at the barrier "for 5010 ms"); a store wait ends by itself, so the barrier waits for
    // it, and for what the task does with the answer, and names nothing
    let dir = tempfile::tempdir().unwrap();
    let (_store, db) = saman::entry(|b| {
        urdr::Store::spawn(
            b,
            urdr::StoreSpec {
                path: dir.path().join("a.db"),
                mode: urdr::Mode::ReadWrite { file_mode: 0o600 },
                must_exist: false,
                schema: Some(&TABLE_T),
            },
        )
    })
    .unwrap()
    .unwrap();
    on_virtual(async move {
        let l = log();
        let mine = l.clone();
        spawn("session:steps", async move {
            annall::done(
                db.read(|_| {
                    stund::real::sleep_blocking(BUSY_AFTER + Duration::from_secs(1));
                    Ok(())
                })
                .await,
                "tests",
            );
            saman::lock(&mine).push("written");
        });
        advance(Duration::ZERO).await;
        assert_eq!(barrier().await, Vec::<String>::new());
        assert_eq!(seen(&l), ["written"]);
    });
}

#[test]
fn a_real_wait_that_never_ends_holds_the_barrier_until_the_callers_deadline() {
    // the barrier has no limit of its own on a real wait: one that never ends (a hang) is a red through the deadline
    // of whoever asked for the barrier (a test's gate), never a barrier that answers as if the hub had settled
    on_virtual(async {
        spawn("hung", async move {
            real(std::future::pending::<()>()).await;
        });
        advance(Duration::ZERO).await;
        let r =
            stund::real::timeout(BUSY_AFTER + Duration::from_secs(2), settle_barrier(&[])).await;
        assert!(r.is_err(), "the barrier answered {r:?}");
    });
}

#[test]
#[should_panic(expected = "hung at ")]
fn a_test_s_own_barrier_ends_and_names_the_real_wait_that_never_ends() {
    // a unit test has no gate with a deadline of its own: its barrier ends the test and says who waits, and where
    on_virtual(async {
        spawn("hung", async move {
            real(std::future::pending::<()>()).await;
        });
        advance(Duration::ZERO).await;
        let left = stund::real::timeout(Duration::from_secs(5), barrier_within(ms(200))).await;
        assert!(left.is_ok(), "the barrier did not end");
    });
}

/// A seeded sequence (xorshift): the same seed, the same run.
struct Rng(u64);

impl Rng {
    fn below(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % n
    }
}

/// Pattern D over random tasks and random advances: whatever the sleeps and the steps, a sleeper wakes exactly when
/// the clock reaches its deadline (no wake lost, none early), an advance that moves nothing wakes nothing, and every
/// tracked task ends once the clock has passed the last deadline.
#[test]
fn random_sleepers_and_advances_lose_no_wake_and_every_task_ends() {
    const SEEDS: u64 = 40;
    for seed in 1..=SEEDS {
        on_virtual(async move {
            let mut rng = Rng(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
            let tasks = 2 + rng.below(6);
            // (deadline of each of its sleeps, in ms since the start), the times it woke at
            let woke: Arc<Mutex<Vec<(u64, u64)>>> = Arc::default();
            let mut last = 0;
            let mut deadlines = Vec::new();
            for t in 0..tasks {
                let mut at = 0;
                let steps: Vec<u64> = (0..1 + rng.below(3)).map(|_| 1 + rng.below(100)).collect();
                for s in &steps {
                    at += s;
                    deadlines.push((t, at));
                }
                last = last.max(at);
                let mine = woke.clone();
                spawn("sleeper", async move {
                    let mut due = 0;
                    for s in steps {
                        due += s;
                        sleep(ms(s)).await;
                        saman::lock(&mine).push((due, virtual_ms()));
                    }
                });
                // it has run, and registered its first sleep, before the next is spawned
                advance(Duration::ZERO).await;
            }
            let mut now = 0;
            while now < last + 10 {
                let step = rng.below(40);
                let a = advance(ms(step)).await;
                now += step;
                assert_eq!(a.now_ms, now, "seed {seed}");
                assert!(a.busy.is_empty(), "seed {seed}: {a:?}");
                // no lost wake and none early: every sleep due by now has woken, at its deadline
                let seen = saman::lock(&woke).clone();
                let due = deadlines.iter().filter(|(_, d)| *d <= now).count();
                assert_eq!(seen.len(), due, "seed {seed} at {now} ms: {seen:?}");
                for (deadline, at) in &seen {
                    assert_eq!(deadline, at, "seed {seed}: woke off its deadline");
                }
                // an advance by nothing is idempotent
                let again = advance(Duration::ZERO).await;
                assert_eq!((again.now_ms, again.woken), (now, 0), "seed {seed}");
            }
            assert_eq!(saman::lock(&woke).len(), deadlines.len(), "seed {seed}");
            assert_eq!(sleepers(), 0, "seed {seed}: a task still sleeps");
        });
    }
}

/// A future with a 16 KiB state: the pad lives across its await.
async fn big() -> usize {
    let pad = [0u8; 16 * 1024];
    std::future::ready(()).await;
    std::hint::black_box(&pad).len()
}

/// The hub's timeout keeps its future once: its state never holds it again for each clock it may run on.  A debug build
/// held a 24 KB future three times (the argument, the virtual branch, the real branch), and `browser/check` overflowed
/// the small stack a request is served on.
#[test]
fn a_timeout_keeps_its_future_once() {
    let big_size = std::mem::size_of_val(&big());
    assert!(big_size >= 16 * 1024, "{big_size}");
    let timeout = std::mem::size_of_val(&timeout(ms(1), big()));
    assert!(timeout < big_size, "timeout: {timeout} for {big_size}");
}
