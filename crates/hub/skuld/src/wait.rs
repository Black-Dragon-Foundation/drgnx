//! The real-time reads Rust tests may use, in one file that the time check (`tests/real_time_in_tests.rs`) exempts.

use std::future::Future;
use std::time::{Duration, SystemTime};

use stund::real::Instant;

/// Polls `f` every 10 ms until it returns a value, and returns it. Panics naming `what` when `secs` pass first. The
/// deadline only bounds a failure: a passing test never waits on it, so it is never a reason to widen one.
pub fn wait_until<T>(what: &str, secs: u64, mut f: impl FnMut() -> Option<T>) -> T {
    // the window is spent by the time this thread ran: a host that froze the process does not fail the wait
    let step = Duration::from_millis(10);
    let mut budget = stund::Budget::new(Duration::from_secs(secs), step);
    loop {
        if let Some(v) = f() {
            return v;
        }
        if budget.look(stund::real::instant(), true).is_zero() {
            let over = budget.over().map(|o| o.to_string()).unwrap_or_default();
            panic!("skuld::wait_until: {what}: not within {secs} s ({over})");
        }
        stund::real::sleep_blocking(step);
    }
}

/// [`wait_until`] for a look that awaits: `f` makes the future of one look, polled every 10 ms on the tokio runtime.
pub async fn wait_until_async<T, Fut: Future<Output = Option<T>>>(
    what: &str,
    secs: u64,
    f: impl FnMut() -> Fut,
) -> T {
    match looked_within(Duration::from_secs(secs), f).await {
        Ok(v) => v,
        Err(over) => panic!("skuld::wait_until_async: {what}: not within {secs} s ({over})"),
    }
}

/// [`wait_until_async`]'s loop: the first value of F within WINDOW, or why the wait is over.
pub(crate) async fn looked_within<T, Fut: Future<Output = Option<T>>>(
    window: Duration,
    mut f: impl FnMut() -> Fut,
) -> Result<T, String> {
    // the time of the looks counts too, by the rule of `wait_until`: a gap that is longer than the steps is one step of the
    // window, and the wall clock ends the wait at six windows
    let step = Duration::from_millis(10);
    let mut budget = stund::Budget::new(window, step);
    let mut looks = 0;
    loop {
        looks += 1;
        if let Some(v) = f().await {
            return Ok(v);
        }
        if budget.look(stund::real::instant(), true).is_zero() {
            // few looks in a long wait: the look is slow, and not the host
            let over = budget.over().map(|o| o.to_string()).unwrap_or_default();
            return Err(format!("{over}; {looks} looks"));
        }
        stund::real::sleep(step).await;
    }
}

/// A window in which nothing may happen, and `nothing` says what. Nothing marks that nothing did, so the test can only
/// wait: a window that is long enough can make a wrong program pass if it is too short, and can never fail a right
/// one. A test that waits for something to happen uses [`wait_until`], never this.
pub fn window(length: Duration, _nothing: &str) {
    stund::real::sleep_blocking(length);
}

/// An `Instant` to add durations to: the origin of a test's pure time arithmetic (a timer core fed `origin() +
/// 30 s`). Never to wait on, nor to measure with.
pub fn origin() -> Instant {
    stund::real::instant()
}

/// The host's wall clock as a value: for a test that compares a time the OS reports (a process start, a file time) or
/// the code's own clock reading with it. Never to wait on, nor to measure with.
pub fn host_now() -> SystemTime {
    stund::wall()
}
