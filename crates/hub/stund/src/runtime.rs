//! The runtime's clock: [`sleep`], [`timeout`], [`now`], [`wall`] and the providers a test installs (feature `runtime`).

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, RwLock};
use std::time::Duration;

/// A time source other than tokio's: `sleep` is its one primitive.
pub trait Provider: Send + Sync + 'static {
    /// A future that is ready once D has passed on this clock.
    fn sleep(&self, d: Duration) -> Pin<Box<dyn Future<Output = ()> + Send>>;
    /// This clock's reading: time since an origin that stays the same for the clock's life (only differences count).
    fn now(&self) -> Duration;
    /// This clock's time of day. The system's unless a clock says otherwise (a virtual one stands still, so a test
    /// that compares times of day can name the instant).
    fn wall(&self) -> std::time::SystemTime {
        std::time::SystemTime::now()
    }
    /// The clock's own state, for the crate that built it to get it back from [`current_provider`] (`Arc::downcast`).
    /// None for a clock that holds nothing a caller needs.
    fn handle(&self) -> Option<Arc<dyn std::any::Any + Send + Sync>> {
        None
    }
}

static PROVIDER: RwLock<Option<Arc<dyn Provider>>> = RwLock::new(None);

tokio::task_local! {
    static LOCAL: Arc<dyn Provider>;
}

thread_local! {
    static THREAD: std::cell::RefCell<Option<Arc<dyn Provider>>> = const { std::cell::RefCell::new(None) };
}

/// The clock of this thread until the guard drops, which gives the thread back the clock it had before (a reused pool
/// thread keeps its own): for a test on a current-thread runtime (`#[tokio::test]`), whose every task, spawned ones too,
/// runs on its thread, and for saman's starters, which carry the caller's [`local_provider`] to the work they start.
pub fn on_this_thread(p: Arc<dyn Provider>) -> ThreadClock {
    ThreadClock(THREAD.with(|t| t.replace(Some(p))))
}

/// P as this thread's clock (None: the process's again), with no guard: for a test runtime's worker threads
/// (`on_thread_start`), which end with the runtime. A thread that outlives its test uses [`on_this_thread`].
pub fn set_thread_clock(p: Option<Arc<dyn Provider>>) {
    THREAD.with(|t| *t.borrow_mut() = p);
}

/// The clock a timer on this thread reads now (the scope's, this thread's, else the installed one), if any.
pub fn current_provider() -> Option<Arc<dyn Provider>> {
    current()
}

/// The caller's own clock, which work it starts carries (saman's thread, blocking and task starters): the scope's,
/// else this thread's. Never the installed one, which every thread reads anyway. None in a release build.
pub fn local_provider() -> Option<Arc<dyn Provider>> {
    LOCAL
        .try_with(Arc::clone)
        .ok()
        .or_else(|| THREAD.with(|t| t.borrow().clone()))
}

/// See [`on_this_thread`]: the clock the thread had before.
pub struct ThreadClock(Option<Arc<dyn Provider>>);

impl Drop for ThreadClock {
    fn drop(&mut self) {
        let before = self.0.take();
        THREAD.with(|t| *t.borrow_mut() = before);
    }
}

/// F with P as its clock: only the timers F itself waits on (not the tasks it spawns: wrap those in `scope` too) read
/// P, so a test's clock reaches no other test of the process.  F is kept once, in place (an async fn would keep its
/// argument and the scope's copy of it).
pub fn scope<F: Future>(p: Arc<dyn Provider>, f: F) -> impl Future<Output = F::Output> {
    LOCAL.scope(p, f)
}

/// Install P as the clock (replacing any); every timer through this crate reads it from now on.
pub fn install(p: Arc<dyn Provider>) {
    *PROVIDER.write().unwrap_or_else(|e| e.into_inner()) = Some(p);
}

/// Back to tokio's clock.
pub fn uninstall() {
    *PROVIDER.write().unwrap_or_else(|e| e.into_inner()) = None;
}

fn current() -> Option<Arc<dyn Provider>> {
    LOCAL
        .try_with(Arc::clone)
        .ok()
        .or_else(|| THREAD.with(|t| t.borrow().clone()))
        .or_else(|| PROVIDER.read().unwrap_or_else(|e| e.into_inner()).clone())
}

/// Wait D on the installed clock, else on tokio's.
pub async fn sleep(d: Duration) {
    match current() {
        Some(p) => p.sleep(d).await,
        None => tokio::time::sleep(d).await,
    }
}

/// The installed clock's reading, else tokio's: only differences between two readings mean anything.
pub fn now() -> Duration {
    match current() {
        Some(p) => p.now(),
        None => {
            static ORIGIN: std::sync::OnceLock<tokio::time::Instant> = std::sync::OnceLock::new();
            tokio::time::Instant::now()
                .saturating_duration_since(*ORIGIN.get_or_init(tokio::time::Instant::now))
        }
    }
}

/// A point on the installed clock (else tokio's), the stand-in for `std::time::Instant` that follows the clock a test installs.
/// Only differences between two of them mean anything; `Instant - Instant` panics when the right side is later, like std's.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Instant(Duration);

impl Instant {
    /// The clock's origin: a fixed reading, for a pure core's tests that need one point to count from.
    pub const ORIGIN: Instant = Instant(Duration::ZERO);

    /// The installed clock's reading now (see [`now`]).
    pub fn now() -> Instant {
        Instant(now())
    }

    /// The time since this instant on the clock now.
    pub fn elapsed(&self) -> Duration {
        Instant::now().saturating_duration_since(*self)
    }

    /// The time from EARLIER to this instant; zero when EARLIER is later.
    pub fn saturating_duration_since(&self, earlier: Instant) -> Duration {
        self.0.saturating_sub(earlier.0)
    }

    /// The time from EARLIER to this instant, or `None` when EARLIER is later.
    pub fn checked_duration_since(&self, earlier: Instant) -> Option<Duration> {
        self.0.checked_sub(earlier.0)
    }

    /// The time from EARLIER to this instant; zero when EARLIER is later.
    pub fn duration_since(&self, earlier: Instant) -> Duration {
        self.saturating_duration_since(earlier)
    }

    /// This instant moved on by D, or `None` on overflow.
    pub fn checked_add(&self, d: Duration) -> Option<Instant> {
        self.0.checked_add(d).map(Instant)
    }

    /// This instant moved back by D, or `None` before the clock's origin.
    pub fn checked_sub(&self, d: Duration) -> Option<Instant> {
        self.0.checked_sub(d).map(Instant)
    }
}

impl std::ops::Add<Duration> for Instant {
    type Output = Instant;
    fn add(self, d: Duration) -> Instant {
        Instant(self.0 + d)
    }
}

impl std::ops::AddAssign<Duration> for Instant {
    fn add_assign(&mut self, d: Duration) {
        self.0 += d;
    }
}

impl std::ops::Sub<Duration> for Instant {
    type Output = Instant;
    fn sub(self, d: Duration) -> Instant {
        Instant(self.0 - d)
    }
}

impl std::ops::Sub<Instant> for Instant {
    type Output = Duration;
    fn sub(self, earlier: Instant) -> Duration {
        self.0 - earlier.0
    }
}

/// HOOK is asked with the call's name before each blocking wait of this crate ([`sleep_blocking`],
/// [`real::sleep_blocking`]): the control plane's check (`saman::plane`), which stund cannot name (saman depends on
/// stund). The first hook stays.
pub fn on_blocking_wait(hook: fn(&'static str)) {
    // the first stays: a second install (each mark of a thread asks) is no change
    let _first = BLOCKING_HOOK.set(hook).is_ok();
}

/// The hook of [`on_blocking_wait`].
static BLOCKING_HOOK: std::sync::OnceLock<fn(&'static str)> = std::sync::OnceLock::new();

/// The hook asked with WHAT, if one is installed.
fn blocking_wait(what: &'static str) {
    if let Some(hook) = BLOCKING_HOOK.get() {
        hook(what);
    }
}

/// Wait D with the calling thread blocked, on the installed clock, else for real: for code that has no executor (a
/// thread of the UI crates' tests, a polling loop). A virtual clock decides when it returns, like [`sleep`].
pub fn sleep_blocking(d: Duration) {
    blocking_wait("stund::sleep_blocking");
    match current() {
        None => std::thread::sleep(d),
        Some(p) => {
            struct Unpark(std::thread::Thread);
            impl std::task::Wake for Unpark {
                fn wake(self: Arc<Self>) {
                    self.0.unpark();
                }
            }
            let waker = std::task::Waker::from(Arc::new(Unpark(std::thread::current())));
            let mut cx = std::task::Context::from_waker(&waker);
            let mut s = p.sleep(d);
            while s.as_mut().poll(&mut cx).is_pending() {
                std::thread::park();
            }
        }
    }
}

/// The time of day on the installed clock, else the system's: for a stamp written to a file or compared with a time
/// the OS reports (a file's mtime, a process's start). Never to wait on nor to measure with: [`now`] and [`Instant`]
/// do that.
pub fn wall() -> std::time::SystemTime {
    match current() {
        Some(p) => p.wall(),
        None => std::time::SystemTime::now(),
    }
}

/// Real time, whatever clock is installed: for the one thing that must not follow a virtual clock, a test's wait for
/// something outside it (`skuld::wait_until`, whose deadline only bounds a failure), and the origin of a pure core's
/// std instants. A timer in code under test never uses these: it waits through [`sleep`] and [`timeout`].
pub mod real {
    use std::time::Duration;

    /// A reading of the system's monotonic clock, whatever clock is installed: the only way a crate holds the system's
    /// time (`std::time::Instant` is named here and nowhere else). Only differences between two of them mean anything.
    #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
    pub struct Instant(std::time::Instant);

    impl Instant {
        /// The system's monotonic clock now.
        pub fn now() -> Instant {
            Instant(std::time::Instant::now())
        }

        /// The time since this reading.
        pub fn elapsed(&self) -> Duration {
            self.0.elapsed()
        }

        /// The time from EARLIER to this reading; zero when EARLIER is later.
        pub fn saturating_duration_since(&self, earlier: Instant) -> Duration {
            self.0.saturating_duration_since(earlier.0)
        }

        /// The time from EARLIER to this reading; zero when EARLIER is later.
        pub fn duration_since(&self, earlier: Instant) -> Duration {
            self.saturating_duration_since(earlier)
        }

        /// The time from EARLIER to this reading, or `None` when EARLIER is later.
        pub fn checked_duration_since(&self, earlier: Instant) -> Option<Duration> {
            self.0.checked_duration_since(earlier.0)
        }

        /// This reading moved on by D, or `None` on overflow.
        pub fn checked_add(&self, d: Duration) -> Option<Instant> {
            self.0.checked_add(d).map(Instant)
        }
    }

    impl std::ops::Add<Duration> for Instant {
        type Output = Instant;
        fn add(self, d: Duration) -> Instant {
            Instant(self.0 + d)
        }
    }

    impl std::ops::AddAssign<Duration> for Instant {
        fn add_assign(&mut self, d: Duration) {
            self.0 += d;
        }
    }

    impl std::ops::Sub<Duration> for Instant {
        type Output = Instant;
        fn sub(self, d: Duration) -> Instant {
            Instant(self.0 - d)
        }
    }

    impl std::ops::Sub<Instant> for Instant {
        type Output = Duration;
        fn sub(self, earlier: Instant) -> Duration {
            self.0 - earlier.0
        }
    }

    /// The system's monotonic clock now.
    pub fn instant() -> Instant {
        Instant::now()
    }

    /// The CPU time the calling thread has used so far: for a budget of CPU work (a Luau formula's), which a thread
    /// that waits for a core on a loaded machine must not use up. Only differences between two readings on one thread
    /// mean anything.
    pub fn thread_cpu() -> Duration {
        let t = rustix::time::clock_gettime(rustix::time::ClockId::ThreadCPUTime);
        Duration::new(
            u64::try_from(t.tv_sec).unwrap_or(0),
            u32::try_from(t.tv_nsec).unwrap_or(0),
        )
    }

    /// F, or [`super::Elapsed`] once D has passed on tokio's clock (the system's, or the paused one inside a test that
    /// paused tokio's time), whatever clock is installed: for a limit on something outside the process.  F is kept
    /// once, on the heap (see [`super::timeout`]).
    pub fn timeout<F: std::future::Future>(
        d: Duration,
        f: F,
    ) -> impl std::future::Future<Output = Result<F::Output, super::Elapsed>> {
        let f = Box::pin(f);
        async move { tokio::time::timeout(d, f).await.map_err(|_| super::Elapsed) }
    }

    /// Ticks every PERIOD of tokio's clock, the first at once; a late tick moves the next ones.
    pub fn interval(period: Duration) -> Interval {
        let mut t = tokio::time::interval(period);
        t.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        Interval(t)
    }

    /// See [`interval`].
    pub struct Interval(tokio::time::Interval);

    impl Interval {
        /// Waits for the next tick.
        pub async fn tick(&mut self) {
            self.0.tick().await;
        }
    }

    /// The system's time of day, whatever clock is installed: for the base a virtual clock itself starts from.
    pub fn wall() -> std::time::SystemTime {
        std::time::SystemTime::now()
    }

    /// Wait D with the calling thread blocked, for real.
    pub fn sleep_blocking(d: Duration) {
        super::blocking_wait("stund::real::sleep_blocking");
        std::thread::sleep(d);
    }

    /// Wait D on tokio's clock, for real.
    pub async fn sleep(d: Duration) {
        tokio::time::sleep(d).await;
    }
}

/// A [`timeout`] that ran out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Elapsed;

impl std::fmt::Display for Elapsed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("deadline has elapsed")
    }
}

impl std::error::Error for Elapsed {}

/// F, or [`Elapsed`] once D has passed on the installed clock, else tokio's.  F is kept once, on the heap: an async
/// fn would keep its argument and then each branch's copy of it, and a debug build gives every copy room again in each
/// caller's frame (a 24 KB future under the hub's timeout once overflowed the stack a request is served on).
pub fn timeout<F: Future>(d: Duration, f: F) -> impl Future<Output = Result<F::Output, Elapsed>> {
    let mut f = Box::pin(f);
    async move {
        match current() {
            None => tokio::time::timeout(d, f).await.map_err(|_| Elapsed),
            Some(p) => {
                let mut s = p.sleep(d);
                std::future::poll_fn(|cx| {
                    if let std::task::Poll::Ready(v) = f.as_mut().poll(cx) {
                        return std::task::Poll::Ready(Ok(v));
                    }
                    match s.as_mut().poll(cx) {
                        std::task::Poll::Ready(()) => std::task::Poll::Ready(Err(Elapsed)),
                        std::task::Poll::Pending => std::task::Poll::Pending,
                    }
                })
                .await
            }
        }
    }
}
