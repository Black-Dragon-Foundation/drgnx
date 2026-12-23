//! A clock a test moves by hand.

use crate::Provider;
use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::{Context, Poll, Waker};
use std::time::Duration;

#[derive(Default)]
struct State {
    /// The time of day when the clock was made: none, the system's time of day is the clock's ([`Manual::with_wall`]).
    wall: Option<std::time::SystemTime>,
    elapsed: Duration,
    next: u64,
    /// (due, seq) of each waiting sleeper
    sleepers: BTreeMap<(Duration, u64), Waker>,
    /// the ones an advance has fired
    fired: std::collections::BTreeSet<u64>,
    /// something read this clock or waited on it
    used: bool,
}

impl Drop for State {
    /// A clock that was moved and that nobody used: the code under test has another clock, so the test proves nothing about
    /// time (and may wait in real time). It fails here, unless it fails already.
    fn drop(&mut self) {
        if !self.elapsed.is_zero() && !self.used && !std::thread::panicking() {
            panic!(
                "this clock was moved by {:?} and nothing read it or waited on it: the code under test has another clock \
                 (run it inside `Manual::scope` or under `on_this_thread`)",
                self.elapsed
            );
        }
    }
}

/// A virtual clock: it stands still until [`Manual::advance`] moves it, and a sleeper is ready once it has.  A test runs
/// the code under test inside [`Manual::scope`]; no other test of the process sees this clock. A clock that was moved
/// and that nothing read or waited on panics at its end.
#[derive(Clone, Default)]
pub struct Manual(Arc<Mutex<State>>);

impl Manual {
    /// A clock whose time of day starts at WALL and moves only with [`Manual::advance`]: for code under test that reads
    /// the time of day ([`crate::wall`]) as well as the clock. A plain [`Manual`] gives the system's time of day.
    pub fn with_wall(wall: std::time::SystemTime) -> Manual {
        let m = Manual::default();
        m.state().wall = Some(wall);
        m
    }

    /// This clock as the clock of the current thread until the guard drops: for a `#[tokio::test]` (current-thread
    /// runtime), where every task the test spawns runs on its thread.
    pub fn on_this_thread(&self) -> crate::ThreadClock {
        crate::on_this_thread(Arc::new(self.clone()))
    }

    /// F with this clock as the clock of its timers.
    pub fn scope<F: Future>(&self, f: F) -> impl Future<Output = F::Output> + use<F> {
        crate::scope(Arc::new(self.clone()), f)
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Virtual time since the clock was made.
    pub fn elapsed(&self) -> Duration {
        let mut st = self.state();
        st.used = true;
        st.elapsed
    }

    /// How many timers wait on this clock now: a test waits for the one it expects (`skuld::wait_until`) before it
    /// advances, so no sleep is a guess at when a task got there.
    pub fn sleepers(&self) -> usize {
        self.state().sleepers.len()
    }

    /// How long until the earliest waiting timer is due (zero when it is overdue), or `None` with no timer waiting: a
    /// test that drives a runtime to its end advances by this whenever every task is idle.
    pub fn next_due(&self) -> Option<Duration> {
        let st = self.state();
        st.sleepers
            .keys()
            .next()
            .map(|(due, _)| due.saturating_sub(st.elapsed))
    }

    /// Move the clock by D: every sleeper due by then is woken, in order of its deadline.
    pub fn advance(&self, d: Duration) {
        let woken: Vec<Waker> = {
            let mut st = self.state();
            st.elapsed += d;
            let now = st.elapsed;
            let due: Vec<(Duration, u64)> = st
                .sleepers
                .range(..=(now, u64::MAX))
                .map(|(k, _)| *k)
                .collect();
            let mut out = Vec::new();
            for k in due {
                if let Some(w) = st.sleepers.remove(&k) {
                    st.fired.insert(k.1);
                    out.push(w);
                }
            }
            out
        };
        for w in woken {
            w.wake();
        }
    }

    /// Moves the time of day by DELTA_MS (a negative value moves it back) and not the clock: a suspend or an NTP step, as
    /// a test of a deadline on the time of day needs it. No sleeper wakes. A plain [`Manual`] takes the system's time of
    /// day now as its own first.
    pub fn jump_wall(&self, delta_ms: i64) {
        let mut st = self.state();
        let elapsed = st.elapsed;
        // the time of day the clock was made at, so that `wall` (made at + elapsed) moves by DELTA_MS
        let made = st.wall.unwrap_or_else(|| {
            std::time::SystemTime::now()
                .checked_sub(elapsed)
                .unwrap_or(std::time::UNIX_EPOCH)
        });
        let d = Duration::from_millis(delta_ms.unsigned_abs());
        let moved = if delta_ms >= 0 {
            made.checked_add(d)
        } else {
            made.checked_sub(d)
        };
        st.wall = Some(moved.unwrap_or(std::time::UNIX_EPOCH));
    }
}

struct Sleep {
    clock: Manual,
    due: Duration,
    seq: Option<u64>,
}

impl Future for Sleep {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        let this = &mut *self;
        let mut st = this.clock.state();
        match this.seq {
            Some(seq) => {
                if st.fired.remove(&seq) {
                    this.seq = None;
                    return Poll::Ready(());
                }
                st.sleepers.insert((this.due, seq), cx.waker().clone());
                Poll::Pending
            }
            None => {
                if this.due <= st.elapsed {
                    return Poll::Ready(());
                }
                let seq = st.next;
                st.next += 1;
                st.sleepers.insert((this.due, seq), cx.waker().clone());
                this.seq = Some(seq);
                Poll::Pending
            }
        }
    }
}

impl Drop for Sleep {
    fn drop(&mut self) {
        if let Some(seq) = self.seq {
            let mut st = self.clock.state();
            st.fired.remove(&seq);
            st.sleepers.remove(&(self.due, seq));
        }
    }
}

impl Provider for Manual {
    fn now(&self) -> Duration {
        self.elapsed()
    }

    fn wall(&self) -> std::time::SystemTime {
        let mut st = self.state();
        match st.wall {
            Some(w) => {
                st.used = true;
                w + st.elapsed
            }
            None => std::time::SystemTime::now(),
        }
    }

    fn sleep(&self, d: Duration) -> Pin<Box<dyn Future<Output = ()> + Send>> {
        let due = self.elapsed() + d;
        Box::pin(Sleep {
            clock: self.clone(),
            due,
            seq: None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    /// A sleeper is ready only once the clock was moved past its deadline, and not before.
    #[tokio::test]
    async fn a_sleep_ends_only_when_the_clock_moves_past_it() {
        let c = Manual::default();
        let done = Arc::new(AtomicBool::new(false));
        let sleeper = c.scope({
            let done = done.clone();
            async move {
                crate::sleep(Duration::from_secs(5)).await;
                done.store(true, Ordering::SeqCst);
            }
        });
        let driver = async {
            skuld::wait_until_async("the sleeper waits", 10, || async {
                (c.sleepers() == 1).then_some(())
            })
            .await;
            c.advance(Duration::from_millis(4999));
            tokio::task::yield_now().await;
            assert!(!done.load(Ordering::SeqCst), "ended 1 ms early");
            c.advance(Duration::from_millis(1));
        };
        tokio::join!(sleeper, driver);
        assert!(done.load(Ordering::SeqCst));
        assert_eq!(c.elapsed(), Duration::from_secs(5));
    }

    /// A clock made with a time of day gives it on its thread, and that time moves only with an advance.
    #[test]
    fn a_clock_with_a_wall_moves_its_wall_only_with_an_advance() {
        let base = std::time::UNIX_EPOCH + Duration::from_secs(100);
        let c = Manual::with_wall(base);
        let _on = c.on_this_thread();
        assert_eq!(crate::wall(), base, "the time of day it was made with");
        c.advance(Duration::from_secs(3));
        assert_eq!(crate::wall(), base + Duration::from_secs(3));
    }

    /// [D] a jump of the time of day (a suspend, an NTP step) moves the wall, forward or back, and not the clock: no
    /// sleeper wakes and `elapsed` stays
    #[test]
    fn a_wall_jump_moves_the_time_of_day_and_not_the_clock() {
        let base = std::time::UNIX_EPOCH + Duration::from_secs(1000);
        let c = Manual::with_wall(base);
        let _on = c.on_this_thread();
        let mut sleeper = c.sleep(Duration::from_secs(5));
        assert!(futures_poll_once(&mut sleeper).is_pending());
        c.jump_wall(600_000);
        assert_eq!(crate::wall(), base + Duration::from_secs(600));
        assert_eq!(c.elapsed(), Duration::ZERO, "the clock stands");
        assert_eq!(c.sleepers(), 1, "no sleeper woke");
        assert!(futures_poll_once(&mut sleeper).is_pending());
        c.jump_wall(-900_000);
        assert_eq!(crate::wall(), base - Duration::from_secs(300));
        c.advance(Duration::from_secs(2));
        assert_eq!(crate::wall(), base - Duration::from_secs(298));
    }

    /// [D] a test that moves a clock which nothing reads or waits on tests nothing: the code under test has another clock
    /// (the machine's), and the test waits in real time. The clock's end says so.
    #[test]
    #[should_panic(expected = "was moved by 5s and nothing read it")]
    fn a_clock_that_was_moved_for_nobody_panics_at_its_end() {
        let c = Manual::default();
        let _on = c.on_this_thread();
        c.advance(Duration::from_secs(5));
    }

    /// [D] the same for a clock whose time of day is the machine's: a read of it is no read of the clock
    #[test]
    #[should_panic(expected = "was moved by 5s and nothing read it")]
    fn a_read_of_the_machines_time_of_day_is_no_read_of_the_clock() {
        let c = Manual::default();
        let _on = c.on_this_thread();
        c.advance(Duration::from_secs(5));
        std::hint::black_box(crate::wall());
    }

    /// [D] a clock that never moved, one that was read, one with a time of day that was read, and one that a timer waited on
    /// end with no word
    #[test]
    fn a_clock_that_someone_used_ends_quietly() {
        drop(Manual::default());
        let read = Manual::default();
        read.advance(Duration::from_secs(1));
        assert_eq!(Provider::now(&read), Duration::from_secs(1));
        drop(read);
        let day = Manual::with_wall(std::time::UNIX_EPOCH);
        day.advance(Duration::from_secs(1));
        assert_eq!(
            Provider::wall(&day),
            std::time::UNIX_EPOCH + Duration::from_secs(1)
        );
        drop(day);
        let slept = Manual::default();
        let mut sleeper = slept.sleep(Duration::from_secs(1));
        assert!(futures_poll_once(&mut sleeper).is_pending());
        slept.advance(Duration::from_secs(1));
        drop((sleeper, slept));
    }

    /// F polled once with a waker that does nothing.
    fn futures_poll_once<F: Future + Unpin>(f: &mut F) -> Poll<F::Output> {
        let mut cx = Context::from_waker(Waker::noop());
        Pin::new(f).poll(&mut cx)
    }

    /// `timeout` gives the future its answer when it comes first, and `Elapsed` when the clock reaches the deadline first.
    #[tokio::test]
    async fn a_timeout_follows_the_scoped_clock() {
        let c = Manual::default();
        let (tx, rx) = tokio::sync::oneshot::channel::<u8>();
        let waiting = c.scope(crate::timeout(Duration::from_secs(10), rx));
        let driver = async {
            skuld::wait_until_async("the deadline is set", 10, || async {
                (c.sleepers() == 1).then_some(())
            })
            .await;
            tx.send(7).unwrap();
        };
        let (answer, ()) = tokio::join!(waiting, driver);
        assert_eq!(answer.unwrap().unwrap(), 7);
        assert_eq!(c.sleepers(), 0, "the finished timeout left its timer");

        let never = c.scope(crate::timeout(
            Duration::from_secs(10),
            std::future::pending::<()>(),
        ));
        let driver = async {
            skuld::wait_until_async("the deadline is set", 10, || async {
                (c.sleepers() == 1).then_some(())
            })
            .await;
            c.advance(Duration::from_secs(10));
        };
        let (out, ()) = tokio::join!(never, driver);
        assert_eq!(out, Err(crate::Elapsed));
    }

    /// On a current-thread test the thread's clock reaches its sleepers, and a second thread's clock reads are real.
    #[tokio::test]
    async fn the_thread_clock_reaches_this_thread_and_no_other_thread() {
        let c = Manual::default();
        let _on = c.on_this_thread();
        let sleeper = crate::sleep(Duration::from_secs(3600));
        let driver = async {
            skuld::wait_until_async("the sleeper waits", 10, || async {
                (c.sleepers() == 1).then_some(())
            })
            .await;
            let other = std::thread::scope(|s| {
                s.spawn(crate::now)
                    .join()
                    .expect("the other thread reads the clock")
            });
            assert_eq!(c.sleepers(), 1);
            c.advance(Duration::from_secs(3600));
            assert!(
                crate::now() >= Duration::from_secs(3600),
                "this thread reads the manual clock"
            );
            assert!(
                other < Duration::from_secs(3600),
                "the other thread read the manual clock: {other:?}"
            );
        };
        tokio::join!(sleeper, driver);
    }

    /// A thread clock's guard gives back the clock the thread had before it (a reused pool thread keeps its own), and
    /// the caller's local clock is the scope's, else the thread's, never the installed one.
    #[test]
    fn a_thread_clock_gives_back_the_one_before_it_and_the_local_clock_is_the_callers() {
        let (first, second) = (Manual::default(), Manual::default());
        first.advance(Duration::from_secs(1));
        second.advance(Duration::from_secs(2));
        assert!(crate::local_provider().is_none(), "no clock of its own");
        let _first = first.on_this_thread();
        {
            let _second = second.on_this_thread();
            assert_eq!(crate::now(), Duration::from_secs(2));
        }
        assert_eq!(
            crate::now(),
            Duration::from_secs(1),
            "the first clock again"
        );
        assert_eq!(
            crate::local_provider().map(|p| p.now()),
            Some(Duration::from_secs(1))
        );
        let in_scope =
            saman_free_block_on(second.scope(async { crate::local_provider().map(|p| p.now()) }));
        assert_eq!(
            in_scope,
            Some(Duration::from_secs(2)),
            "the scope's clock first"
        );
    }

    /// FUT to its end on this thread (stund cannot use saman, a cycle): a future that never waits on a timer.
    fn saman_free_block_on<F: Future>(fut: F) -> F::Output {
        let mut fut = std::pin::pin!(fut);
        let waker = Waker::noop();
        let mut cx = Context::from_waker(waker);
        loop {
            if let Poll::Ready(v) = fut.as_mut().poll(&mut cx) {
                return v;
            }
        }
    }

    /// A future with a 16 KiB state: the pad lives across its await.
    async fn big() -> usize {
        let pad = [0u8; 16 * 1024];
        std::future::ready(()).await;
        std::hint::black_box(&pad).len()
    }

    /// A timeout and a scope keep their future once, on the heap or in place: their own state never holds it twice.  A
    /// debug build held it three times in the hub's nested timeout (the async fn's argument, then each branch's
    /// timeout), and a request's dispatcher overflowed a small stack.
    #[test]
    fn a_timeout_or_a_scope_keeps_its_future_once() {
        let big_size = std::mem::size_of_val(&big());
        assert!(big_size >= 16 * 1024, "{big_size}");
        let d = Duration::from_secs(1);
        let timeout = std::mem::size_of_val(&crate::timeout(d, big()));
        let real = std::mem::size_of_val(&crate::real::timeout(d, big()));
        let scope = std::mem::size_of_val(&crate::scope(Arc::new(Manual::default()), big()));
        assert!(timeout < big_size, "timeout: {timeout} for {big_size}");
        assert!(real < big_size, "real::timeout: {real} for {big_size}");
        assert!(scope < 2 * big_size, "scope: {scope} for {big_size}");
    }

    /// Outside the scope a timer is tokio's: another test's clock never reaches it.
    #[tokio::test]
    async fn a_timer_outside_the_scope_does_not_see_the_clock() {
        let c = Manual::default();
        let inside = c.scope(crate::sleep(Duration::from_secs(3600)));
        let driver = async {
            skuld::wait_until_async("the scoped sleeper waits", 10, || async {
                (c.sleepers() == 1).then_some(())
            })
            .await;
            crate::sleep(Duration::ZERO).await;
            assert_eq!(c.sleepers(), 1);
        };
        tokio::select! {
            () = inside => panic!("the scoped sleeper ended on its own"),
            () = driver => {}
        }
    }
}
