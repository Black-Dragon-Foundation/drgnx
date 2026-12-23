//! The hub's clock: its timers and its readings of the time go through here (docs/develop/hub.md, "Test hooks").
//!
//! A release build is tokio's and std's clock, every function inlined over them.  With the `test-hooks` feature,
//! `serve --test-clock` installs a **virtual clock** before any task starts: it stands still until
//! `__test_advance {ms}` ([`advance`]) moves it, so a test chooses when each timer fires.  tokio's own clock is never
//! paused: the runtime stays multi-thread, and a paused tokio clock jumps ahead whenever the runtime is idle.
//!
//! Its reach is this crate and every crate whose timers wait through `stund` (installed here as the provider): a
//! timer a crate has not moved onto it (hermod's ACP timeouts, bifrost's, urdr's) still runs on real time, and a path
//! through one is not decided by the test's advances.

use std::borrow::Cow;
use std::future::Future;
use std::time::{Duration, SystemTime};

/// The name of a task [`spawn`] started (`"module:what"`).  With the `test-hooks` feature it is held task-local, and
/// an advance names a task by it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Origin(Cow<'static, str>);

impl Origin {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl From<&'static str> for Origin {
    fn from(s: &'static str) -> Origin {
        Origin(Cow::Borrowed(s))
    }
}

impl From<String> for Origin {
    fn from(s: String) -> Origin {
        Origin(Cow::Owned(s))
    }
}

/// A task [`spawn`]ed here, what tokio's `JoinHandle` was to its callers: dropping it lets the task run on (the hub's
/// tasks do not end with their handles), [`Spawned::abort`] ends it, and awaiting it gives its output, or a villa error
/// when it was aborted or panicked.
pub struct Spawned<T> {
    task: std::sync::Mutex<Option<saman::Task<T>>>,
}

impl<T> Spawned<T> {
    fn new(task: saman::Task<T>) -> Spawned<T> {
        Spawned {
            task: std::sync::Mutex::new(Some(task)),
        }
    }

    /// End the task now (its output is gone). It only asks: the task's future is dropped a moment later, on the
    /// runtime; [`Spawned::stop`] waits for that.
    pub fn abort(&self) {
        drop(saman::lock(&self.task).take());
    }

    /// End the task and return once it is gone: its future dropped, and with it everything it held (a session's
    /// channels, a permit). Its output, or the cancelled error; one aborted before is answered as cancelled at once.
    pub async fn stop(&self) -> villa::Result<T> {
        let task = saman::lock(&self.task).take();
        match task {
            Some(t) => {
                t.abort();
                t.await
            }
            None => Err(villa::Error::cancelled("The task was aborted.")),
        }
    }

    /// Whether the task has ended (finished, panicked or been aborted).
    pub fn is_finished(&self) -> bool {
        saman::lock(&self.task)
            .as_ref()
            .is_none_or(saman::Task::is_finished)
    }
}

impl<T> Drop for Spawned<T> {
    fn drop(&mut self) {
        if let Some(t) = saman::lock(&self.task).take() {
            t.detach("a clock::spawn task runs on when its handle is dropped (the contract of tokio's JoinHandle)");
        }
    }
}

impl<T> Future for Spawned<T> {
    type Output = villa::Result<T>;

    fn poll(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Self::Output> {
        let mut slot = saman::lock(&self.task);
        match slot.as_mut() {
            Some(t) => std::pin::Pin::new(t).poll(cx),
            None => std::task::Poll::Ready(Err(villa::Error::cancelled("The task was aborted."))),
        }
    }
}

/// FUT as a task NAME on the hub's clock, owned by TREE: the tree's stop ends it (its future dropped, and with it all it
/// holds) and waits for that, in the tree's order. A task that ended before is `Finished`.
pub fn spawn_in<F>(tree: &saman::tree::Tree, name: &'static str, fut: F)
where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
{
    let task = spawn(name, async move {
        drop(fut.await);
    });
    tree.add(
        saman::tree::Spec::new(name, saman::tree::Kind::Task),
        move || Box::pin(async move { saman::tree::End::of_task(task.stop().await) }),
    );
}

/// The one-shot tasks of a kind (a write queued off the caller's thread, a backup copy): one owner of a tree for all of
/// them, so the tree holds no entry for each. The stop ends every one still running; a task asked for after the stop is
/// refused (its future is dropped), so nothing queues a write behind a store's stop.
#[derive(Clone)]
pub struct Shots {
    open: std::sync::Arc<Set>,
}

/// The tasks a [`Shots`] holds, none once it has been stopped. The last handle's drop ends what is left (the set owns
/// its tasks: they never run on, detached, after it).
struct Set(std::sync::Mutex<Option<Vec<Spawned<()>>>>);

impl Drop for Set {
    fn drop(&mut self) {
        for t in self
            .0
            .get_mut()
            .unwrap_or_else(|p| p.into_inner())
            .iter()
            .flatten()
        {
            t.abort();
        }
    }
}

impl Shots {
    /// The owner NAME of TREE for the one-shot tasks started through the returned handle.
    pub fn new(tree: &saman::tree::Tree, name: &'static str) -> Shots {
        let shots = Shots::unowned();
        let held = shots.clone();
        tree.add(
            saman::tree::Spec::new(name, saman::tree::Kind::Task),
            move || {
                // refused from the moment the tree asks, not when its future is first polled
                let tasks = held.take();
                Box::pin(Shots::end_all(tasks))
            },
        );
        shots
    }

    fn take(&self) -> Vec<Spawned<()>> {
        saman::lock(&self.open.0).take().unwrap_or_default()
    }

    async fn end_all(tasks: Vec<Spawned<()>>) -> saman::tree::End {
        let mut end = saman::tree::End::Stopped;
        for t in &tasks {
            match t.stop().await {
                Ok(()) => {}
                Err(e) if e.kind() == villa::Kind::Cancelled => {}
                Err(e) => end = saman::tree::End::of_error(&e),
            }
        }
        end
    }

    /// Returns once every task asked for so far has ended on its own (none is aborted): the event that a caller who
    /// needs its own write done waits on, instead of yielding and hoping the scheduler ran it. Tasks asked for after the
    /// call began are not waited for. A caller that drops this future leaves the tasks it held to run on, detached.
    pub async fn drained(&self) {
        let tasks = saman::lock(&self.open.0)
            .as_mut()
            .map(std::mem::take)
            .unwrap_or_default();
        for t in tasks {
            drop(t.await);
        }
    }

    /// A set of tasks with no tree of its own: its holder (an owner that is itself an owner of a tree) calls
    /// [`Shots::stop`] as part of its own stop.
    pub fn unowned() -> Shots {
        Shots {
            open: std::sync::Arc::new(Set(std::sync::Mutex::new(Some(Vec::<Spawned<()>>::new())))),
        }
    }

    /// Every task still running ended (its future dropped, and with it all it holds), and none starts after it: a task
    /// asked for later is refused. A second stop finds nothing to do.
    pub async fn stop(&self) -> saman::tree::End {
        Shots::end_all(self.take()).await
    }

    /// FUT as a task NAME; false (the future dropped) when the tree's stop has begun.
    pub fn spawn<F>(&self, name: &'static str, fut: F) -> bool
    where
        F: Future + Send + 'static,
        F::Output: Send + 'static,
    {
        let mut open = saman::lock(&self.open.0);
        let Some(tasks) = open.as_mut() else {
            tracing::warn!(
                task = name,
                "a one-shot task after its tree's stop: not started"
            );
            return false;
        };
        tasks.retain(|t| !t.is_finished());
        tasks.push(spawn(name, async move {
            drop(fut.await);
        }));
        true
    }
}

/// A [`timeout`] that ran out: `stund`'s, the one type of "we stopped waiting" (docs/develop/standards/time.md).
pub use stund::Elapsed;

/// The hub's instants (`stund`'s, which the virtual clock is installed behind) and the system's own ([`real_now`]).
pub use stund::real::Instant as RealInstant;
pub use stund::{Deadline, Instant, Pace};

/// The hub's monotonic time: `stund`'s clock, which the virtual clock is installed behind.
#[inline]
pub fn now() -> stund::Instant {
    stund::Instant::now()
}

/// The hub's time of day: the clock this thread reads (`stund`'s; the hub's virtual clock, or a unit test's
/// `stund::Manual` made with a time of day, which an owner thread inherits from its maker), else the system's.
#[inline]
pub fn wall() -> SystemTime {
    #[cfg(feature = "test-hooks")]
    if let Some(v) = virt::current() {
        return v.wall();
    }
    stund::wall()
}

/// The hub's time of day, in seconds since the epoch.
#[inline]
pub fn wall_secs() -> f64 {
    wall()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64())
}

/// The hub's clock as the crates that wait through `stund` read it (the provider installed below is this clock): for the
/// instants a gateway tap hands over, which are `stund`'s.
#[inline]
pub fn tap_now() -> stund::Instant {
    stund::Instant::now()
}

/// Real time, whatever clock the hub runs on: only for a limit on a blocking thread's wait for something outside the
/// hub (a podman pull), which a virtual clock, standing still, would never end.
#[inline]
pub fn real_now() -> stund::real::Instant {
    stund::real::instant()
}

/// Ticks every PERIOD of real time, whatever clock the hub runs on: only for watching something outside the hub (a
/// parent process), which no test advance decides and which a woken virtual sleeper outside a task would muddle.
pub fn real_interval(period: Duration) -> stund::real::Interval {
    stund::real::interval(period)
}

/// Wait D on the hub's clock.
#[inline]
pub async fn sleep(d: Duration) {
    #[cfg(feature = "test-hooks")]
    if let Some(v) = virt::current() {
        return virt::Sleep::new(&v, d).await;
    }
    stund::real::sleep(d).await
}

/// Wait until AT on the hub's clock. A wait whose end was worked out from an instant (a last use plus an idle time) names
/// that instant, not the time left: a left time read before an advance and turned into a deadline after it ends one
/// advance late, and no later advance comes to end it.
#[inline]
pub async fn sleep_until(at: stund::Instant) {
    #[cfg(feature = "test-hooks")]
    if let Some(v) = virt::current() {
        return virt::Sleep::until(&v, at.saturating_duration_since(stund::Instant::ORIGIN)).await;
    }
    stund::real::sleep(at.saturating_duration_since(now())).await
}

/// F, or [`Elapsed`] once D has passed on the hub's clock.  F is kept once, on the heap: an async fn would keep its
/// argument and then each clock's copy of it (three copies of `browser/check`'s 24 KB future overflowed the stack a
/// request is served on).
#[inline]
pub fn timeout<F: Future>(d: Duration, f: F) -> impl Future<Output = Result<F::Output, Elapsed>> {
    let f = Box::pin(f);
    async move {
        #[cfg(feature = "test-hooks")]
        if let Some(v) = virt::current() {
            return virt::timeout(&v, d, f).await;
        }
        stund::real::timeout(d, f).await
    }
}

/// Ticks every PERIOD on the hub's clock, the first at once; a late tick moves the next ones (tokio's
/// `MissedTickBehavior::Delay`).
pub fn interval(period: Duration) -> Interval {
    assert!(!period.is_zero(), "an interval's period is above zero");
    #[cfg(feature = "test-hooks")]
    if let Some(v) = virt::current() {
        let next = v.elapsed();
        return Interval(Ticks::Virtual {
            clock: v,
            period,
            next,
        });
    }
    Interval(Ticks::Real(stund::real::interval(period)))
}

/// See [`interval`].
pub struct Interval(Ticks);

enum Ticks {
    Real(stund::real::Interval),
    #[cfg(feature = "test-hooks")]
    Virtual {
        clock: std::sync::Arc<virt::Virtual>,
        period: Duration,
        next: Duration,
    },
}

impl Interval {
    /// The next tick: waits for it, and returns when it was due.
    pub async fn tick(&mut self) -> stund::Instant {
        match &mut self.0 {
            Ticks::Real(t) => {
                t.tick().await;
                stund::Instant::now()
            }
            #[cfg(feature = "test-hooks")]
            Ticks::Virtual {
                clock,
                period,
                next,
            } => {
                virt::Sleep::until(clock, *next).await;
                let at = clock.elapsed().max(*next);
                *next = at + *period;
                stund::Instant::now()
            }
        }
    }
}

/// F as a task named ORIGIN on the runtime the caller runs in.  With the `test-hooks` feature the name is held
/// task-local, and on the virtual clock the task is tracked: an advance waits for it ([`advance`]).
#[cfg(not(feature = "test-hooks"))]
#[inline]
pub fn spawn<F>(origin: impl Into<Origin>, f: F) -> Spawned<F::Output>
where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
{
    // the stall watchdog's names ([`crate::stall`]), when it runs
    if crate::stall::on() {
        return Spawned::new(saman::spawn(
            "clock:task",
            crate::stall::Named::new(origin.into().0, f),
        ));
    }
    Spawned::new(saman::spawn("clock:task", f))
}

/// F as a task named ORIGIN on the runtime the caller runs in.  With the `test-hooks` feature the name is held
/// task-local, and on the virtual clock the task is tracked: an advance waits for it ([`advance`]).
#[cfg(feature = "test-hooks")]
pub fn spawn<F>(origin: impl Into<Origin>, f: F) -> Spawned<F::Output>
where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
{
    let origin = origin.into();
    // the stall watchdog's names ([`crate::stall`]), when it runs (never on the virtual clock)
    if crate::stall::on() {
        let named = crate::stall::Named::new(origin.0.clone(), f);
        return Spawned::new(virt::spawn(origin, named));
    }
    Spawned::new(virt::spawn(origin, f))
}

/// F as a task named NAME on the runtime the caller runs in, outside the virtual clock's tracking: what a bare
/// `tokio::spawn` was (an advance does not wait for it).
#[inline]
pub fn spawn_untracked<F>(name: &'static str, f: F) -> Spawned<F::Output>
where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
{
    Spawned::new(saman::spawn(name, f))
}

/// What an advance did: the virtual time now, how many sleepers it woke, the tasks still running after
/// [`BUSY_AFTER`] of real time (by origin), and how many of the woken sleepers were in a task without an origin (not
/// [`spawn`]ed here: not waited for).
#[cfg(feature = "test-hooks")]
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Advanced {
    pub now_ms: u64,
    pub woken: u32,
    /// The origins of the tasks the advance woke, each once, sorted.
    pub origins: Vec<String>,
    pub busy: Vec<String>,
    pub unnamed: u32,
}

/// How long an advance waits, in real time, for a task to wait on the clock again before naming it busy.
#[cfg(feature = "test-hooks")]
pub const BUSY_AFTER: Duration = Duration::from_secs(5);

/// How often a settle that still runs says in the hub's log (debug) which of its conditions holds it.
#[cfg(feature = "test-hooks")]
const SLOW_SETTLE: Duration = Duration::from_millis(500);

/// The name a settle or an advance gives in `busy` when its limit passed while a runtime worker never parked (a
/// blocking call on a worker, a task outside the clock that keeps one running): no task of the clock is the cause.
#[cfg(feature = "test-hooks")]
pub const WORKERS_BUSY: &str = "runtime workers that do not park";

/// The virtual clock, from now on, for the whole process (`serve --test-clock`, before any task starts).  Once.
#[cfg(feature = "test-hooks")]
pub fn install_virtual() {
    virt::install();
}

/// The runtime's `on_thread_park` hook (test-hooks): a worker parks only with no task to run and no wake it holds
/// back (a `yield_now`'s, a spent budget's), so an advance or a barrier that saw every task parked trusts it once the
/// workers are parked too.
#[cfg(feature = "test-hooks")]
pub fn worker_parks() {
    virt::worker(true);
}

/// The runtime's `on_thread_unpark` hook (test-hooks): see [`worker_parks`].
#[cfg(feature = "test-hooks")]
pub fn worker_unparks() {
    virt::worker(false);
}

/// Does the hub run on the virtual clock?
#[cfg(feature = "test-hooks")]
pub fn is_virtual() -> bool {
    virt::current().is_some()
}

/// Move the virtual clock by D.  Time moves to each due deadline in order; sleepers due at one instant wake in the order
/// they began to wait, one at a time.  After each wake the advance waits until the woken task, and every task it
/// spawned, is parked (between polls, no wake pending, whatever it waits on) or has ended; a task spawned before the
/// advance, until it was first run.  A task still running after [`BUSY_AFTER`] of real time is named in `busy`, and
/// the advance goes on.  Advances run one at a time.  Panics on the real clock.
#[cfg(feature = "test-hooks")]
pub async fn advance(d: Duration) -> Advanced {
    let v = virt::current().expect("the hub runs on the real clock");
    v.advance(d).await
}

/// The hub's barrier (`__test_barrier`'s), for a test that runs the hub's tasks in its own process: waits until every
/// [`spawn`]ed task is parked and outside any real wait ([`settle_barrier`]; the rest at most [`BUSY_AFTER`] of real
/// time), then advances by no time.  The origins still inside a real wait or running after that, sorted, once each: none
/// when it held.  Such a test has no gate with a deadline, so real waits that have not ended after [`HELD_AFTER`] end it
/// here: a panic that names each task and the line of its wait.  Panics on the real clock (test-hooks).
#[cfg(feature = "test-hooks")]
pub async fn barrier() -> Vec<String> {
    barrier_within(HELD_AFTER).await
}

/// How long [`barrier`] waits, in real time, for real waits to end.
#[cfg(feature = "test-hooks")]
const HELD_AFTER: Duration = Duration::from_secs(20);

/// [`barrier`], its real waits given LIMIT.
#[cfg(feature = "test-hooks")]
async fn barrier_within(limit: Duration) -> Vec<String> {
    let v = virt::current().expect("the hub runs on the real clock");
    let settled = match stund::real::timeout(limit, settle_barrier(&[])).await {
        Ok(settled) => settled,
        Err(stund::Elapsed) => {
            let left = v.settle_real(Duration::ZERO, &[], false).await;
            assert!(
                left.sites.is_empty(),
                "a barrier waited {limit:?} of real time for a wait that did not end: {}",
                left.sites.join("; ")
            );
            left
        }
    };
    let Settled {
        mut waiting, busy, ..
    } = settled;
    waiting.extend(busy);
    waiting.extend(advance(Duration::ZERO).await.busy);
    waiting.sort();
    waiting.dedup();
    waiting
}

/// The origin of the task running now (test-hooks): its [`spawn`] name and the task's spawn ordinal (one count across
/// every task this process spawned), none outside such a task.
#[cfg(feature = "test-hooks")]
pub fn origin() -> Option<(String, u64)> {
    virt::origin()
}

/// F, a wait on something outside the hub's clock that ends by itself, soon (a blocking thread, another process's
/// answer, a download).  With the `test-hooks` feature, on the virtual clock, a [`spawn`]ed task inside one is not
/// parked: an advance that woke it waits for it, and so does a barrier, which names it `waiting` when it stays inside
/// ([`settle_real`]).  A store thread's answer is one too, marked by urdr itself (`urdr::wait`).
#[inline]
#[track_caller]
pub fn real<F: Future>(f: F) -> impl Future<Output = F::Output> {
    #[cfg(feature = "test-hooks")]
    let f = virt::real(f, false, std::panic::Location::caller());
    f
}

/// F, a wait outside the hub's clock that may last until the clock ends it (a job's child, under its time box): a
/// barrier waits for it as for a [`real`] wait, but an advance counts the task parked on it, since the advance may be
/// what ends it (test-hooks).
#[inline]
#[track_caller]
pub fn real_long<F: Future>(f: F) -> impl Future<Output = F::Output> {
    #[cfg(feature = "test-hooks")]
    let f = virt::real(f, true, std::panic::Location::caller());
    f
}

/// `tokio::task::spawn_blocking` of F, the task that awaits it inside a [`real`] wait from now until it has the
/// result (test-hooks: saman's wait hook, which the virtual clock installs, marks every `saman::spawn_blocking`).
/// Every blocking call of the hub's tasks goes through here (`tests/hub_reads_its_clock.rs`). F gets saman's
/// [`saman::Blocking`] token: the thread may block.
#[inline]
#[track_caller]
pub fn blocking<F, R>(f: F) -> Blocking<R>
where
    F: FnOnce(&saman::Blocking) -> R + Send + 'static,
    R: Send + 'static,
{
    Blocking {
        join: saman::spawn_blocking("clock:blocking", f),
    }
}

/// See [`blocking`]: the blocking task, awaited.
pub struct Blocking<R> {
    join: saman::Task<R>,
}

impl<R> Future for Blocking<R> {
    type Output = villa::Result<R>;

    fn poll(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Self::Output> {
        std::pin::Pin::new(&mut self.join).poll(cx)
    }
}

/// Something outside the hub's tasks that a barrier waits for, by NAME: PENDING says how much of it is still in flight
/// (the gateway's requests whose events are not sent yet).  Once per name, on the virtual clock only (test-hooks).
#[cfg(feature = "test-hooks")]
pub fn outside(name: &'static str, pending: impl Fn() -> usize + Send + Sync + 'static) {
    if let Some(v) = virt::current() {
        v.outside(name, Box::new(pending));
    }
}

/// What a settle left: the origins (and outside names) still inside a real wait, and the tasks still running.
#[cfg(feature = "test-hooks")]
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Settled {
    pub waiting: Vec<String>,
    pub busy: Vec<String>,
    /// Each real wait still open, by task: "ORIGIN at FILE:LINE for N ms" (the line that began it), in `waiting`'s order.
    pub sites: Vec<String>,
}

/// Wait, at most WITHIN of real time, until every [`spawn`]ed task whose origin OK does not list is parked and outside
/// any real wait ([`real`], [`real_long`], a store thread's answer), and nothing [`outside`] is in flight; then what is
/// left (sorted, once each): in `waiting` the origins of the tasks still inside a real wait (those OK lists, and after
/// WITHIN the others) and the outside names still in flight, in `busy` the other tasks still running after WITHIN.
/// Empty on the real clock (test-hooks; the hub's barriers use [`settle_barrier`]).
#[cfg(all(any(test, feature = "test-support"), feature = "test-hooks"))]
pub async fn settle_real(within: Duration, ok: &[String]) -> Settled {
    match virt::current() {
        Some(v) => v.settle_real(within, ok, false).await,
        None => Settled::default(),
    }
}

/// A barrier's settle: [`settle_real`] within [`BUSY_AFTER`], except that a task inside a [`real`] wait (a blocking
/// call, a store thread's answer: a wait that ends by itself) is waited for with no limit, and the limit counts again
/// from its end.  A real wait that never ends is a red through the deadline of whoever asked for the barrier; a
/// [`real_long`] wait, what is in flight [`outside`] and a task still running are named after [`BUSY_AFTER`] as before.
#[cfg(feature = "test-hooks")]
pub async fn settle_barrier(ok: &[String]) -> Settled {
    match virt::current() {
        Some(v) => v.settle_real(BUSY_AFTER, ok, true).await,
        None => Settled::default(),
    }
}

/// F, or [`Elapsed`] once D of real time has passed, whatever clock the hub runs on: only for a limit on a wait a
/// standing virtual clock would never end (the hub's end: the sequencer's, the connections', the store threads').  F is
/// kept once, on the heap (see [`timeout`]).
#[inline]
pub fn real_timeout<F: Future>(
    d: Duration,
    f: F,
) -> impl Future<Output = Result<F::Output, Elapsed>> {
    let t = stund::real::timeout(d, f);
    async move { t.await.map_err(|_| Elapsed) }
}

/// The virtual clock's time since it was installed, in ms; 0 on the real clock (test-hooks).
#[cfg(feature = "test-hooks")]
pub fn virtual_ms() -> u64 {
    virt::current().map_or(0, |v| {
        u64::try_from(v.elapsed().as_millis()).unwrap_or(u64::MAX)
    })
}

/// F on a two-worker runtime whose threads (and this one) read a fresh virtual clock (unit tests).
#[cfg(all(any(test, feature = "test-support"), feature = "test-hooks"))]
pub fn on_virtual<F: Future>(f: F) -> F::Output {
    urdr::wait::set(virt::store_wait);
    saman::wait::set(virt::store_wait);
    saman::wait::set_leave(virt::leaves_worker);
    let clock = virt::provider(std::sync::Arc::new(virt::Virtual::new()));
    let theirs = clock.clone();
    let rt = saman::Executor::tuned(2, |b| {
        b.on_thread_start(move || stund::set_thread_clock(Some(theirs.clone())))
            .on_thread_park(worker_parks)
            .on_thread_unpark(worker_unparks);
    })
    .unwrap();
    let on = stund::on_this_thread(clock);
    let out = rt.block_on(f);
    drop(on);
    rt.shutdown_background();
    out
}

/// A task counted as spawned that no worker has run yet (unit tests).
#[cfg(all(any(test, feature = "test-support"), feature = "test-hooks"))]
pub fn spawn_unrun(origin: impl Into<Origin>) {
    virt::spawn_unrun(origin.into());
}

/// How many sleepers wait on the virtual clock now; 0 on the real clock (unit tests).
#[cfg(all(any(test, feature = "test-support"), feature = "test-hooks"))]
pub fn sleepers() -> usize {
    virt::current().map_or(0, |v| v.sleepers())
}

/// F runs once on the virtual clock, after the next advance's next look for a due sleeper: after it woke a task and
/// before it waits for it, or, when none was due, after the clock moved to the target and before the advance ends (unit
/// tests).
#[cfg(all(any(test, feature = "test-support"), feature = "test-hooks"))]
pub fn after_next_wake(f: impl FnOnce() + Send + 'static) {
    if let Some(v) = virt::current() {
        v.set_after_wake(Box::new(f));
    }
}

#[cfg(feature = "test-hooks")]
mod virt {
    use super::{Advanced, BUSY_AFTER, Elapsed, Origin};
    use std::cell::Cell;
    use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
    use std::future::Future;
    use std::panic::Location;
    use std::pin::Pin;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Arc, Mutex, MutexGuard};
    use std::task::{Context, Poll, Wake, Waker};
    use std::thread::ThreadId;
    use std::time::{Duration, SystemTime};
    use stund::real::instant as real_instant;
    use tokio::sync::Notify;
    use tokio::task::futures::TaskLocalFuture;

    tokio::task_local! {
        static TASK: Arc<Task>;
    }

    pub(super) fn install() {
        // the lib's tests share one process under libtest (macOS's job runs the binary as it is): the process's clock
        // would stand still under every other test's timeouts. A unit test takes its own (`on_virtual`)
        if cfg!(test) {
            panic!(
                "a unit test runs on its own virtual clock (clock::on_virtual), never the process's"
            );
        }
        if current().is_some() {
            tracing::error!("the virtual clock is installed once per process");
            return;
        }
        urdr::wait::set(store_wait);
        // a saman blocking thread's answer too (norn's project door runs git on one): a barrier waits for it
        saman::wait::set(store_wait);
        saman::wait::set_leave(leaves_worker);
        stund::install(provider(Arc::new(Virtual::new())));
    }

    /// V as the clock the other crates' timers (`stund`, which holds it: the process's, or a thread's) read.
    pub(super) fn provider(v: Arc<Virtual>) -> Arc<dyn stund::Provider> {
        struct Hub(Arc<Virtual>);
        impl stund::Provider for Hub {
            fn sleep(&self, d: Duration) -> Pin<Box<dyn Future<Output = ()> + Send>> {
                Box::pin(Sleep::new(&self.0, d))
            }
            fn now(&self) -> Duration {
                self.0.elapsed()
            }
            fn wall(&self) -> SystemTime {
                self.0.wall()
            }
            fn handle(&self) -> Option<Arc<dyn std::any::Any + Send + Sync>> {
                Some(self.0.clone())
            }
        }
        Arc::new(Hub(v))
    }

    /// urdr's and saman's hook: the task that waits for a store thread's or a blocking thread's answer is inside a real
    /// wait until it has it (AT: the line that waits).
    pub(super) fn store_wait(at: &'static Location<'static>) -> Box<dyn std::any::Any + Send> {
        match enter(false, at) {
            Some(inside) => Box::new(inside),
            None => Box::new(()),
        }
    }

    pub(super) fn origin() -> Option<(String, u64)> {
        TASK.try_with(|t| (t.origin.as_str().to_string(), t.ordinal))
            .ok()
    }

    /// The next task's spawn ordinal.
    static ORDINALS: AtomicU64 = AtomicU64::new(0);

    /// The virtual clock timers on this thread read now: `stund` holds it (a unit test's own on its threads, else the
    /// process's); none on the real clock.
    pub(super) fn current() -> Option<Arc<Virtual>> {
        stund::current_provider()?
            .handle()?
            .downcast::<Virtual>()
            .ok()
    }

    fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
        saman::lock(m)
    }

    /// A task [`super::spawn`] started.  Lock order: the clock's state, then a task's flags.
    pub(super) struct Task {
        origin: Origin,
        /// Its place in the order the process spawned tasks in: one origin's tasks are told apart by it.
        ordinal: u64,
        flags: Mutex<Flags>,
    }

    #[derive(Default)]
    struct Flags {
        /// Inside a poll now.
        polling: bool,
        polls: u64,
        ended: bool,
        /// Woken (by the clock or by anything else: a channel, a socket, a thread) since its last poll began.
        woken: bool,
        /// Wakes the clock gave it, and the count its last finished poll began after.
        fired: u64,
        seen: u64,
        /// The [`super::real`] waits it is inside (a store thread's answer, a blocking thread).
        real: u32,
        /// The [`super::real_long`] waits it is inside (a job's child).
        long: u32,
        /// Each wait of `real` and `long`: its number, the line that began it and when (real ms since the clock was
        /// made), for a barrier's report of what it waited on.
        sites: Vec<(u64, &'static Location<'static>, u64)>,
    }

    impl Flags {
        /// Runs nothing now: ended, or between polls with no wake pending (every wake it was given seen by a poll).
        /// A wake the runtime holds back (a `yield_now`'s, a spent budget's) is not seen here: the workers' look
        /// ([`Virtual::workers_quiet`]) covers it.
        fn idle(&self) -> bool {
            self.ended || (!self.polling && !self.woken && self.seen == self.fired)
        }

        /// Runs nothing and will not until something wakes it: idle and outside a [`super::real`] wait.  What else it
        /// waits on (the clock, a channel nothing fills) does not matter.
        fn parked(&self) -> bool {
            self.idle() && (self.ended || self.real == 0)
        }
    }

    impl Task {
        fn flags(&self) -> MutexGuard<'_, Flags> {
            lock(&self.flags)
        }

        /// See [`Flags::parked`]: what an advance waits for.
        fn parked(&self) -> bool {
            self.flags().parked()
        }

        /// Parked and outside a [`super::real_long`] wait too: what a barrier waits for.
        fn settled(&self) -> bool {
            let f = self.flags();
            f.parked() && (f.ended || f.long == 0)
        }

        /// Run once (its first sleeper, if any, registered at the time it was spawned).
        fn started(&self) -> bool {
            let f = self.flags();
            f.ended || (!f.polling && f.polls > 0)
        }
    }

    struct Entry {
        waker: Waker,
        task: Option<Arc<Task>>,
    }

    struct State {
        elapsed: Duration,
        next_seq: u64,
        /// The sleepers, by deadline, then the order they registered in.
        queue: BTreeMap<(Duration, u64), Entry>,
        /// Sleepers woken whose future has not seen it yet.
        fired: HashSet<u64>,
        /// Tasks spawned outside an advance, until they have run once.
        fresh: Vec<Arc<Task>>,
        /// During an advance: the tasks the woken ones spawned.
        born: Vec<Arc<Task>>,
        /// The advance that moves the clock now is its one owner. While it runs, `target` is where it moves the clock to:
        /// an advance that comes meanwhile adds its distance to it (and waits for the clock to get there), so no two
        /// advances ever move the clock at once and none waits on a lock.
        advancing: bool,
        target: Duration,
        /// Every task spawned, until a settle or a spawn sees it ended.
        live: Vec<Arc<Task>>,
        /// What a barrier waits for outside the tasks ([`super::outside`]): a name and how much is in flight.
        outside: Vec<(&'static str, Pending)>,
        /// The runtime's workers, from their first park on ([`worker`]).
        workers: HashMap<ThreadId, Worker>,
    }

    type Pending = Box<dyn Fn() -> usize + Send + Sync>;

    /// A runtime worker: it polled a tracked task since it last parked (a deferred wake of that task may be held in
    /// its list until it parks), and how many runs polled one.
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    struct Worker {
        dirty: bool,
        runs: u64,
    }

    thread_local! {
        /// This thread polled a tracked task since it last parked: a wake that task's poll handed to the runtime
        /// (deferred until the worker runs out of work) may still be held.
        static DIRTY: Cell<bool> = const { Cell::new(false) };
    }

    /// The tasks of LIVE running now, or polled since POLLS (each task's poll count at the last look) was taken; POLLS
    /// now holds this look's.  A task that yields again and again is seen here even between its polls.
    fn moving(live: &[Arc<Task>], polls: &mut HashMap<usize, u64>) -> Vec<Arc<Task>> {
        let mut now = HashMap::with_capacity(live.len());
        let mut out = Vec::new();
        for t in live {
            let f = t.flags();
            let key = Arc::as_ptr(t) as usize;
            let polled = polls.get(&key).is_some_and(|p| *p != f.polls);
            now.insert(key, f.polls);
            if !f.idle() || polled {
                out.push(t.clone());
            }
        }
        *polls = now;
        out
    }

    /// The runtime's park hooks (PARKS: about to park; else just unparked), on the worker's own thread.  A worker
    /// parks only once it holds no deferred wake and no task to run: it is clean from then on.
    pub(super) fn worker(parks: bool) {
        if !parks {
            return;
        }
        DIRTY.with(|d| d.set(false));
        let Some(v) = current() else { return };
        let was = {
            let mut st = v.state();
            st.workers
                .get_mut(&std::thread::current().id())
                .is_some_and(|w| std::mem::replace(&mut w.dirty, false))
        };
        if was {
            v.changed.notify_waiters();
        }
    }

    /// [`saman::wait`]'s leave hook: this thread is about to block in place, and the runtime may give its core to a new
    /// thread, so it may never park as a worker again.  It leaves the map (a thread that is a worker after it comes back
    /// at its next tracked poll); the rest of the poll it blocks in is that task's, seen in the task's own flags.
    pub(super) fn leaves_worker() {
        DIRTY.with(|d| d.set(false));
        let Some(v) = current() else { return };
        let gone = v.state().workers.remove(&std::thread::current().id());
        if gone.is_some() {
            v.changed.notify_waiters();
        }
    }

    pub(crate) struct Virtual {
        base_wall: SystemTime,
        /// When the clock was made, in real time: the origin of the real waits' [`Flags::sites`].
        real_began: stund::real::Instant,
        state: Mutex<State>,
        /// A task polled, registered, ended or dropped a sleeper.
        changed: Notify,
        /// What a test runs once, between the wake of a task and the settle that waits for it (the order that a loaded
        /// host gives by itself: the woken task runs first).
        after_wake: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    }

    /// The running advance's claim on `advancing`: ended with it, or with its future when it is dropped, so the next
    /// advance never waits on one that is gone.
    struct Advancing<'a>(&'a Virtual);

    impl Drop for Advancing<'_> {
        fn drop(&mut self) {
            let mut st = self.0.state();
            st.advancing = false;
            st.born.clear();
            drop(st);
            self.0.changed.notify_waiters();
        }
    }

    impl Virtual {
        pub(super) fn new() -> Virtual {
            Virtual {
                base_wall: stund::real::wall(),
                real_began: stund::real::instant(),
                state: Mutex::new(State {
                    elapsed: Duration::ZERO,
                    next_seq: 0,
                    queue: BTreeMap::new(),
                    fired: HashSet::new(),
                    fresh: Vec::new(),
                    born: Vec::new(),
                    advancing: false,
                    target: Duration::ZERO,
                    live: Vec::new(),
                    outside: Vec::new(),
                    workers: HashMap::new(),
                }),
                changed: Notify::new(),
                after_wake: Mutex::new(None),
            }
        }

        /// Real milliseconds since the clock was made.
        fn real_ms(&self) -> u64 {
            u64::try_from(self.real_began.elapsed().as_millis()).unwrap_or(u64::MAX)
        }

        fn state(&self) -> MutexGuard<'_, State> {
            lock(&self.state)
        }

        pub(super) fn elapsed(&self) -> Duration {
            self.state().elapsed
        }

        #[cfg(any(test, feature = "test-support"))]
        pub(super) fn sleepers(&self) -> usize {
            self.state().queue.len()
        }

        pub(super) fn wall(&self) -> SystemTime {
            self.base_wall + self.elapsed()
        }

        /// The clock moves by D, and the answer says what woke. One advance moves it at a time (`advancing`, the clock's
        /// own state): one that comes while another runs hands its distance to the running one, which moves the clock
        /// that much further, and returns when the clock has got there (the answer then holds the clock's time only). If
        /// the running advance is dropped first, the next one takes over at the target the handed distance made
        /// ([`Advancing`]).
        pub(super) async fn advance(&self, d: Duration) -> Advanced {
            let mut handed: Option<Duration> = None;
            loop {
                let note = self.changed.notified();
                let mut note = std::pin::pin!(note);
                note.as_mut().enable();
                {
                    let mut st = self.state();
                    if !st.advancing {
                        st.advancing = true;
                        st.target = handed.unwrap_or(st.elapsed + d).max(st.elapsed);
                        break;
                    }
                    match handed {
                        None => {
                            st.target += d;
                            handed = Some(st.target);
                        }
                        Some(to) if st.elapsed >= to => {
                            return Advanced {
                                now_ms: u64::try_from(st.elapsed.as_millis()).unwrap_or(u64::MAX),
                                ..Advanced::default()
                            };
                        }
                        Some(_) => {}
                    }
                }
                note.await;
            }
            let _running = Advancing(self);
            let mut out = Advanced::default();
            let mut busy = BTreeSet::new();
            let mut origins = BTreeSet::new();
            self.settle(None, crate::stall::machine_held(), &mut busy)
                .await;
            // the target is read each round: an advance that came meanwhile has moved it
            while let Some((task, held_before)) = {
                let target = self.state().target;
                // the machine's hold is read before the wake: a woken task may run, and the watchdog may add to it,
                // before the settle starts, and that time is the settle's to count
                let held_before = crate::stall::machine_held();
                let fired = self.fire_next(target);
                self.after_wake();
                fired.map(|t| (t, held_before))
            } {
                out.woken += 1;
                match &task {
                    Some(t) => {
                        origins.insert(t.origin.as_str().to_string());
                    }
                    None => out.unnamed += 1,
                }
                self.settle(task, held_before, &mut busy).await;
            }
            // the last look moved the clock to the target it read; a target an advance raised after that look is that
            // advance's to reach (it takes over when this one ends): a jump to it here would pass its sleepers unfired
            let now = self.elapsed();
            out.now_ms = u64::try_from(now.as_millis()).unwrap_or(u64::MAX);
            out.busy = busy.into_iter().collect();
            out.origins = origins.into_iter().collect();
            out
        }

        /// F is the hook of the next wake ([`Virtual::after_wake`]).
        #[cfg(any(test, feature = "test-support"))]
        pub(super) fn set_after_wake(&self, f: Box<dyn FnOnce() + Send>) {
            *saman::lock(&self.after_wake) = Some(f);
        }

        /// The hook of a test, once ([`Virtual::after_wake`]).
        fn after_wake(&self) {
            let hook = saman::lock(&self.after_wake).take();
            if let Some(f) = hook {
                f();
            }
        }

        /// The first sleeper due by TARGET woken, the clock at its deadline: Some(its task), or None when none is due.
        #[allow(clippy::option_option)]
        fn fire_next(&self, target: Duration) -> Option<Option<Arc<Task>>> {
            let entry = {
                let mut st = self.state();
                let due = st
                    .queue
                    .first_key_value()
                    .map(|(&k, _)| k)
                    .filter(|&(at, _)| at <= target);
                let Some((at, seq)) = due else {
                    // none is due: the clock stands at the target in the same hold of its lock as that look. A wait
                    // made after the look then sees its deadline passed; one made before it is in the queue and fired.
                    // A move under a later hold left a gap where a wait registered with the clock short of its
                    // deadline, and no advance came to fire it (a lost wake: the search engine's idle stop, c53-all2)
                    st.elapsed = st.elapsed.max(target);
                    return None;
                };
                let e = st.queue.remove(&(at, seq)).expect("the first entry");
                st.elapsed = st.elapsed.max(at);
                st.fired.insert(seq);
                if let Some(t) = &e.task {
                    t.flags().fired += 1;
                }
                e
            };
            entry.waker.wake();
            Some(entry.task)
        }

        /// Wait until WOKEN and the tasks it spawned are parked, every task spawned before has run once, and no task
        /// runs or holds a deferred wake; at most [`BUSY_AFTER`] of real time, after which those still running are
        /// named in BUSY and not waited for again.
        ///
        /// The limit is the hub's own time: what the stall watchdog found the machine holding the hub meanwhile
        /// ([`crate::stall::machine_held`]) is added to it, so a task that waits on a page of the disk is not named busy
        /// for the machine's slowness. A task that runs for [`BUSY_AFTER`] with no such hold is named as before.
        /// HELD_SEEN is the hold as the caller read it before it woke the task: a hold that came between that read and
        /// this settle's first look (the woken task ran first) is counted too.
        async fn settle(
            &self,
            woken: Option<Arc<Task>>,
            held_seen: Duration,
            busy: &mut BTreeSet<String>,
        ) {
            let mut give_up = real_instant() + BUSY_AFTER;
            let mut held_seen = held_seen;
            // the tasks last seen running: named if the limit passes while a deferred wake hides them
            let mut last: Vec<Arc<Task>> = woken.iter().cloned().collect();
            let mut polls = HashMap::new();
            loop {
                let note = self.changed.notified();
                let mut note = std::pin::pin!(note);
                note.as_mut().enable();
                let before = self.workers_quiet();
                let mut running: Vec<Arc<Task>> = Vec::new();
                let (idle, moving) = {
                    let mut st = self.state();
                    st.fresh.retain(|t| !t.started());
                    st.born.retain(|t| !t.parked());
                    running.extend(st.fresh.iter().cloned());
                    running.extend(st.born.iter().cloned());
                    st.live.retain(|t| !t.flags().ended);
                    let idle = st.live.iter().all(|t| t.flags().idle());
                    (idle, moving(&st.live, &mut polls))
                };
                if let Some(w) = &woken
                    && !w.parked()
                {
                    running.push(w.clone());
                }
                if running.is_empty() && idle && before.is_some() && self.workers_quiet() == before
                {
                    return;
                }
                if !running.is_empty() || !moving.is_empty() {
                    last = running.iter().chain(&moving).cloned().collect();
                }
                // the limit after every look, however the last wait ended: wakes that never stop (a worker that
                // parks between this settle's looks) never hold it past the limit
                let held = crate::stall::machine_held();
                give_up += held.saturating_sub(held_seen);
                held_seen = held;
                if real_instant() >= give_up {
                    self.gave_up(&last, busy, before.is_none());
                    return;
                }
                // a deferred wake tells nobody: looked at again each millisecond until a worker parks
                let next = if running.is_empty() {
                    give_up.min(real_instant() + Duration::from_millis(1))
                } else {
                    give_up
                };
                // the wait's end only wakes this loop; the settle ends at its own limit, read on the real clock
                match stund::real::timeout(next.saturating_duration_since(real_instant()), note)
                    .await
                {
                    Ok(_) => {}
                    Err(stund::Elapsed) => {
                        let held = crate::stall::machine_held();
                        give_up += held.saturating_sub(held_seen);
                        held_seen = held;
                        if real_instant() >= give_up {
                            self.gave_up(&last, busy, before.is_none());
                            return;
                        }
                    }
                }
            }
        }

        /// A settle's end at its limit: LAST (the tasks last seen running) named in BUSY and not waited for again; with
        /// no task to name while a runtime worker did not park (WORKERS), [`super::WORKERS_BUSY`].
        fn gave_up(&self, last: &[Arc<Task>], busy: &mut BTreeSet<String>, workers: bool) {
            for t in last {
                busy.insert(t.origin.as_str().to_string());
            }
            if last.is_empty() && workers {
                busy.insert(super::WORKERS_BUSY.to_string());
            }
            let mut st = self.state();
            st.fresh.retain(|t| !last.iter().any(|r| Arc::ptr_eq(r, t)));
            st.born.retain(|t| !last.iter().any(|r| Arc::ptr_eq(r, t)));
        }

        /// Each worker's count of runs that polled a tracked task, when no thread has polled one since it last parked:
        /// no wake of a tracked task is held back in a worker's deferred list (a tracked task's other wakes mark its
        /// flags at once, [`TaskWaker`]).  A worker that polls only untracked tasks, or is blocked in one, holds none,
        /// and one that never polled a tracked task is not in the map.  A look after the tasks' flags that gives the
        /// same counts shows no tracked poll began in between.  Parks and unparks do not count: the worker that runs a
        /// settle parks between its looks, and its wakes unpark the others (they held a barrier for 12 s).
        fn workers_quiet(&self) -> Option<HashMap<ThreadId, u64>> {
            if DIRTY.with(Cell::get) {
                return None;
            }
            let me = std::thread::current().id();
            let st = self.state();
            if st.workers.iter().any(|(id, w)| *id != me && w.dirty) {
                return None;
            }
            Some(st.workers.iter().map(|(id, w)| (*id, w.runs)).collect())
        }

        /// This thread is about to poll a tracked task: the first such poll since it last parked marks its entry
        /// dirty and counts a run.
        fn polls_tracked(&self) {
            if DIRTY.with(|d| d.replace(true)) {
                return;
            }
            let mut st = self.state();
            let w = st.workers.entry(std::thread::current().id()).or_default();
            w.dirty = true;
            w.runs += 1;
        }
    }

    /// A wait on the virtual clock until a deadline (time since the clock was installed).  It registers at its first
    /// poll, and is ready only once an advance woke it (or when its deadline had passed already).
    pub(super) struct Sleep {
        clock: Arc<Virtual>,
        deadline: Duration,
        seq: Option<u64>,
    }

    impl Sleep {
        pub(super) fn new(clock: &Arc<Virtual>, d: Duration) -> Sleep {
            Sleep::until(clock, clock.elapsed() + d)
        }

        pub(super) fn until(clock: &Arc<Virtual>, deadline: Duration) -> Sleep {
            Sleep {
                clock: clock.clone(),
                deadline,
                seq: None,
            }
        }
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
                    if let Some(e) = st.queue.get_mut(&(this.deadline, seq)) {
                        e.waker.clone_from(cx.waker());
                    }
                    Poll::Pending
                }
                None => {
                    if this.deadline <= st.elapsed {
                        return Poll::Ready(());
                    }
                    let seq = st.next_seq;
                    st.next_seq += 1;
                    let task = TASK.try_with(Arc::clone).ok();
                    st.queue.insert(
                        (this.deadline, seq),
                        Entry {
                            waker: cx.waker().clone(),
                            task,
                        },
                    );
                    this.seq = Some(seq);
                    Poll::Pending
                }
            }
        }
    }

    impl Drop for Sleep {
        fn drop(&mut self) {
            let Some(seq) = self.seq else { return };
            let mut st = self.clock.state();
            st.fired.remove(&seq);
            if let Some(e) = st.queue.remove(&(self.deadline, seq))
                && e.task.is_some()
            {
                drop(st);
                self.clock.changed.notify_waiters();
            }
        }
    }

    pub(super) async fn timeout<F: Future>(
        clock: &Arc<Virtual>,
        d: Duration,
        f: F,
    ) -> Result<F::Output, Elapsed> {
        let mut f = std::pin::pin!(f);
        let mut sleep = Sleep::new(clock, d);
        // the future first: one that is ready registers no sleeper
        std::future::poll_fn(|cx| {
            if let Poll::Ready(v) = f.as_mut().poll(cx) {
                return Poll::Ready(Ok(v));
            }
            Pin::new(&mut sleep).poll(cx).map(|()| Err(Elapsed))
        })
        .await
    }

    /// Inside a [`super::real`] (or [`super::real_long`]) wait: counted in its task's flags while it lasts.
    pub(crate) struct InReal {
        clock: Arc<Virtual>,
        task: Arc<Task>,
        long: bool,
        /// Its entry in the task's `sites`.
        site: u64,
    }

    /// The numbers of the real waits' sites (one count for the process).
    static SITES: AtomicU64 = AtomicU64::new(0);

    impl Drop for InReal {
        fn drop(&mut self) {
            {
                let mut f = self.task.flags();
                if self.long {
                    f.long -= 1;
                } else {
                    f.real -= 1;
                }
                f.sites.retain(|(n, ..)| *n != self.site);
            }
            self.clock.changed.notify_waiters();
        }
    }

    /// The task running now inside a real wait (LONG: a [`super::real_long`] one) until what this returns is dropped;
    /// none outside a [`super::spawn`]ed task or on the real clock.
    /// AT: the line that begins the wait.
    pub(super) fn enter(long: bool, at: &'static Location<'static>) -> Option<InReal> {
        let (Some(clock), Ok(task)) = (current(), TASK.try_with(Arc::clone)) else {
            return None;
        };
        let site = SITES.fetch_add(1, Ordering::Relaxed);
        {
            let mut f = task.flags();
            if long {
                f.long += 1;
            } else {
                f.real += 1;
            }
            f.sites.push((site, at, clock.real_ms()));
        }
        Some(InReal {
            clock,
            task,
            long,
            site,
        })
    }

    /// F inside a real wait; F is kept once, on the heap (see [`super::timeout`]).
    pub(super) fn real<F: Future>(
        f: F,
        long: bool,
        at: &'static Location<'static>,
    ) -> impl Future<Output = F::Output> {
        let f = Box::pin(f);
        async move {
            let _inside = enter(long, at);
            f.await
        }
    }

    impl Virtual {
        pub(super) fn outside(&self, name: &'static str, pending: Pending) {
            let mut st = self.state();
            if !st.outside.iter().any(|(n, _)| *n == name) {
                st.outside.push((name, pending));
            }
        }

        /// HOLD (a barrier's): a task OK does not list inside a [`super::real`] wait holds the settle past WITHIN, and
        /// WITHIN counts again from the moment it is seen out of it ([`super::settle_barrier`]).
        pub(super) async fn settle_real(
            &self,
            within: Duration,
            ok: &[String],
            hold: bool,
        ) -> super::Settled {
            let mut give_up = real_instant() + within;
            // the origins last seen running: named if the limit passes while a deferred wake hides them
            let mut last: Vec<String> = Vec::new();
            let mut polls = HashMap::new();
            // in the hub's log, every SLOW_SETTLE while a settle runs: which of its conditions holds it
            let begun = real_instant();
            let mut told = begun;
            loop {
                let note = self.changed.notified();
                let mut note = std::pin::pin!(note);
                note.as_mut().enable();
                let before = self.workers_quiet();
                let slow = real_instant().saturating_duration_since(told) >= super::SLOW_SETTLE;
                let (outside, waited, held) = {
                    let mut st = self.state();
                    // what is in flight outside first: what it sends wakes a task, which the look below then sees
                    // (the jobs of every ordered owner are in flight outside the tasks too: no owner hides its work)
                    let outside = saman::ordered::pending() > 0
                        || st.outside.iter().any(|(_, pending)| pending() > 0);
                    st.live.retain(|t| !t.flags().ended);
                    let mine = |t: &&Arc<Task>| !ok.iter().any(|o| o == t.origin.as_str());
                    // a task spawned that no worker has run yet looks parked (it holds no flag) while its worker is
                    // still on its way to it: waited for, and named once the limit passes
                    st.fresh.retain(|t| !t.started());
                    let unrun: Vec<String> = st
                        .fresh
                        .iter()
                        .filter(mine)
                        .map(|t| t.origin.as_str().to_string())
                        .collect();
                    let waited =
                        !unrun.is_empty() || st.live.iter().filter(mine).any(|t| !t.settled());
                    let held = hold && st.live.iter().filter(mine).any(|t| t.flags().real > 0);
                    let running: Vec<String> = moving(&st.live, &mut polls)
                        .iter()
                        .filter(mine)
                        .map(|t| t.origin.as_str().to_string())
                        .collect();
                    if slow {
                        let outside_now: Vec<&str> = st
                            .outside
                            .iter()
                            .filter(|(_, pending)| pending() > 0)
                            .map(|(n, _)| *n)
                            .collect();
                        let unsettled: Vec<&str> = st
                            .live
                            .iter()
                            .filter(mine)
                            .filter(|t| !t.settled())
                            .map(|t| t.origin.as_str())
                            .collect();
                        tracing::debug!(
                            ms = real_instant().saturating_duration_since(begun).as_millis(),
                            outside = ?outside_now,
                            unrun = ?unrun,
                            unsettled = ?unsettled,
                            running = ?running,
                            real_waits = held,
                            workers_quiet = before.is_some(),
                            "a settle still runs"
                        );
                    }
                    if !running.is_empty() || !unrun.is_empty() {
                        last = running.into_iter().chain(unrun).collect();
                    }
                    (outside, waited, held)
                };
                let after = self.workers_quiet();
                if !outside && !waited && before.is_some() && after == before {
                    return self.left(ok, None);
                }
                if slow {
                    let dirty_others = {
                        let me = std::thread::current().id();
                        let st = self.state();
                        st.workers
                            .iter()
                            .filter(|(id, w)| **id != me && w.dirty)
                            .count()
                    };
                    tracing::debug!(
                        quiet_before = before.is_some(),
                        quiet_after = after.is_some(),
                        same = before == after,
                        dirty_here = DIRTY.with(Cell::get),
                        dirty_others,
                        "a settle still runs: the runtime's workers"
                    );
                    told = real_instant();
                }
                // past the limit inside a real wait: its end (an exit from it notifies) is waited for, and the limit
                // counts again from there for what the task then does
                if held && real_instant() >= give_up {
                    // in the hub's log: a barrier that never answers names the real waits that hold it
                    let left = self.left(ok, None);
                    tracing::warn!(
                        waiting = ?left.waiting,
                        sites = ?left.sites,
                        "a barrier waits past {} ms for real waits to end",
                        within.as_millis()
                    );
                    note.await;
                    give_up = real_instant() + within;
                    continue;
                }
                // the limit after every look, however the last wait ended: wakes that never stop (a worker that
                // parks between this settle's looks) never hold it past the limit
                if real_instant() >= give_up && !held {
                    return self.gave_up_real(ok, &last, before.is_none());
                }
                // nothing outside, and no deferred wake, tells the clock it is done: looked at again each
                // millisecond while one may be what is left
                let next = if outside || !waited {
                    give_up.min(real_instant() + Duration::from_millis(1))
                } else {
                    give_up
                };
                // the wait's end only wakes this loop; the settle ends at its own limit, read on the real clock
                match stund::real::timeout(next.saturating_duration_since(real_instant()), note)
                    .await
                {
                    Ok(_) => {}
                    Err(stund::Elapsed) => {
                        if real_instant() >= give_up && !held {
                            return self.gave_up_real(ok, &last, before.is_none());
                        }
                    }
                }
            }
        }

        /// A settle's end at its limit ([`Virtual::left`] after LAST, the origins last seen running); with no task to
        /// name busy while a runtime worker did not park (WORKERS), [`super::WORKERS_BUSY`].
        fn gave_up_real(&self, ok: &[String], last: &[String], workers: bool) -> super::Settled {
            let mut out = self.left(ok, Some(last));
            if out.busy.is_empty() && workers {
                out.busy.push(super::WORKERS_BUSY.to_string());
            }
            out
        }

        /// What a settle leaves: the tasks inside a real wait and what is in flight outside; after its limit (LATE:
        /// the origins last seen running), the other tasks OK does not list that still run.
        fn left(&self, ok: &[String], late: Option<&[String]>) -> super::Settled {
            let st = self.state();
            let mut out = super::Settled::default();
            for (name, pending) in &st.outside {
                if pending() > 0 {
                    out.waiting.push((*name).to_string());
                }
            }
            for t in &st.live {
                let f = t.flags();
                if f.ended {
                    continue;
                }
                let origin = t.origin.as_str().to_string();
                if f.real > 0 || f.long > 0 {
                    for (_, at, since) in &f.sites {
                        out.sites.push(format!(
                            "{origin} at {}:{} for {} ms",
                            at.file(),
                            at.line(),
                            self.real_ms().saturating_sub(*since)
                        ));
                    }
                    out.waiting.push(origin);
                } else if late.is_some_and(|l| l.contains(&origin)) && !ok.contains(&origin) {
                    out.busy.push(origin);
                }
            }
            for v in [&mut out.waiting, &mut out.busy] {
                v.sort();
                v.dedup();
            }
            out.sites.sort();
            out
        }
    }

    /// A task registered as spawned that no worker has run yet (what a loaded host's starved worker leaves for a
    /// moment): its future is never given to the runtime.
    #[cfg(any(test, feature = "test-support"))]
    pub(super) fn spawn_unrun(origin: Origin) {
        let Some(clock) = current() else { return };
        let task = Arc::new(Task {
            origin,
            ordinal: ORDINALS.fetch_add(1, Ordering::SeqCst),
            flags: Mutex::default(),
        });
        let mut st = clock.state();
        st.fresh.push(task.clone());
        st.live.push(task);
    }

    pub(super) fn spawn<F>(origin: Origin, f: F) -> saman::Task<F::Output>
    where
        F: Future + Send + 'static,
        F::Output: Send + 'static,
    {
        let task = Arc::new(Task {
            origin,
            ordinal: ORDINALS.fetch_add(1, Ordering::SeqCst),
            flags: Mutex::default(),
        });
        let scoped = TASK.scope(task.clone(), f);
        let Some(clock) = current() else {
            return saman::spawn("clock:task", scoped);
        };
        {
            let mut st = clock.state();
            // spawned by a task an advance woke (or by one of its own): waited for until it parks
            if st.advancing && TASK.try_with(|_| ()).is_ok() {
                st.born.push(task.clone());
            } else {
                st.fresh.retain(|t| !t.started());
                st.fresh.push(task.clone());
            }
            st.live.retain(|t| !t.flags().ended);
            st.live.push(task.clone());
        }
        let wake = Arc::new(TaskWaker {
            task: task.clone(),
            clock: clock.clone(),
            runtime: Mutex::new(Waker::noop().clone()),
        });
        saman::spawn(
            "clock:task",
            Tracked {
                fut: Box::pin(scoped),
                task,
                clock,
                waker: Waker::from(wake.clone()),
                wake,
            },
        )
    }

    /// The waker a tracked task's future is polled with: any wake (the clock's, a channel's, a socket's) marks the
    /// task woken until its next poll begins, then wakes it on the runtime.
    struct TaskWaker {
        task: Arc<Task>,
        clock: Arc<Virtual>,
        /// The runtime's waker of the task, from its last poll.
        runtime: Mutex<Waker>,
    }

    impl Wake for TaskWaker {
        fn wake(self: Arc<Self>) {
            self.wake_by_ref();
        }

        fn wake_by_ref(self: &Arc<Self>) {
            self.task.flags().woken = true;
            lock(&self.runtime).wake_by_ref();
            self.clock.changed.notify_waiters();
        }
    }

    /// A spawned task on the virtual clock: each poll and each wake is recorded in its flags.
    struct Tracked<F: Future> {
        fut: Pin<Box<TaskLocalFuture<Arc<Task>, F>>>,
        task: Arc<Task>,
        clock: Arc<Virtual>,
        wake: Arc<TaskWaker>,
        /// `wake` as a waker, made once: the future's resources see one waker across polls.
        waker: Waker,
    }

    impl<F: Future> Future for Tracked<F> {
        type Output = F::Output;

        fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<F::Output> {
            let this = &mut *self;
            {
                let mut w = lock(&this.wake.runtime);
                if !w.will_wake(cx.waker()) {
                    w.clone_from(cx.waker());
                }
            }
            this.clock.polls_tracked();
            let seen = {
                let mut f = this.task.flags();
                f.polling = true;
                f.woken = false;
                f.fired
            };
            let r = this
                .fut
                .as_mut()
                .poll(&mut Context::from_waker(&this.waker));
            {
                let mut f = this.task.flags();
                f.polling = false;
                f.polls += 1;
                f.seen = seen;
                f.ended |= r.is_ready();
            }
            this.clock.changed.notify_waiters();
            r
        }
    }

    impl<F: Future> Drop for Tracked<F> {
        fn drop(&mut self) {
            self.task.flags().ended = true;
            self.clock.changed.notify_waiters();
        }
    }
}

#[cfg(all(test, feature = "test-hooks"))]
mod tests;
