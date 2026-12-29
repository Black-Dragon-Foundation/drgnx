//! saman (*saman*, together): concurrency (docs/develop/standards/concurrency.md).
//!
//! - [`lock`]: a mutex's guard, also after a holder panicked (the poison is cleared; the first recovery is logged).
//! - [`Serial`]: one holder at a time across a step that blocks (a flush, an open); it holds no data. A [`lock`] guard
//!   is short: no call that takes the token runs while it is alive (`concurrency/no-guard-across-token`).
//! - [`Executor`]: the one tokio runtime of the work pool. [`Executor::spawn`] names each task and gives a [`Task`],
//!   which cancels the task when dropped; [`Task::detach`] lets it run on and must say why.
//!   [`Executor::drive`] runs a test body that mixes awaits and token steps (form 5:
//!   `entry(|b| Executor::new(n).unwrap().drive(async { .. }))`): never `block_on` there, since a token step may start
//!   a runtime of its own.
//! - [`Handle`]: spawns on one pool from another runtime's thread.
//! - [`Cancel`]: a cancellation token; [`Cancel::child`] is cancelled with its parent.
//! - [`spawn_thread`]: a named OS thread, for what must own one.
//! - [`Blocking`] and [`entry`]: the token that a call which blocks its thread takes (the helpers of `eitri`, `draugr`
//!   and `stofn`); an async caller awaits the helper's async form instead.
//! - [`unwinding`]: a token while the thread unwinds from a panic, the one place a `Drop` may clean up; a guard that
//!   holds a resource has an explicit end that takes the token.
//! - [`join`], [`recv`] and [`recv_timeout`]: the waits of `std` for a thread's end and a channel's message, with the
//!   token (the methods themselves are banned outside saman). With `test-util`, `recv_held` waits with no token, for a
//!   test of the stall watchdog that holds a runtime worker in sync work on purpose.
//! - [`apart`]: the one way a token step runs async work: on a thread and a runtime of its own, so under any caller
//!   (never a `block_on` in a function that takes the token; `no-runtime-under-token` refuses it).
//! - Every starter ([`spawn_thread`], [`spawn_blocking`] and the classes, [`spawn`], [`Executor::spawn`],
//!   [`Handle::spawn`], [`apart`]) carries the caller's own clock (`stund::local_provider`: a test's virtual one) to
//!   the work it starts, and a reused thread gets its own back after. With `log-scope` (dev-dependencies only),
//!   `log_scope` sets a test's own log on a thread, and the same starters carry it as they carry the clock.
//! - [`blocking`]: the classes of blocking work (git, files, SQLite, CPU), each with its threads and a queue bound.
//! - [`crew`]: a few threads that help the caller with one short work that is cut into parts and may borrow from it (the
//!   bands of a picture).
//! - [`stall`]: the task names a stall watchdog reads (which task each thread polls now).
//! - [`supervise`]: the rules of a child process the hub keeps (policies, restart intensity 3 in 60 s, one state).
//! - [`ordered`]: an owner task that awaits submitted jobs one at a time (where an async lock held across an await was).
//! - [`tree`]: the stop tree: every long-lived owner starts through it, ends in reverse start order within a bound, and
//!   ends with a typed [`tree::End`]. [`live_threads`] names the threads still running.
//! - [`wait`]: the hook told of each wait for a [`spawn_blocking`] thread (the hub's test clock counts it as a real wait).
//! - [`ui`]: [`ui::UiQueue::post`], the only way back to the UI thread, and the [`ui::Watchdog`] that times every UI
//!   handler.
//!
//! This crate owns the concurrency standard: nothing else starts a thread or a runtime, spawns a tokio task or locks a
//! `std::sync::Mutex` directly.

pub mod beat;
mod block;
pub mod blocking;
pub mod crew;
pub mod ordered;
pub mod owner;
pub mod plane;
mod serial;
pub mod stall;
pub mod supervise;
mod token;

#[cfg(test)]
mod carry_tests;
#[cfg(feature = "log-scope")]
mod log_scope;
#[cfg(feature = "log-scope")]
pub use log_scope::{Scope, in_log_scope, log_scope};
pub mod tree;
pub mod wait;

#[cfg(feature = "test-util")]
pub use block::recv_held;
pub use block::{join, recv, recv_timeout};
pub use serial::{Serial, Turn};
pub use token::{Blocking, entry, unwinding};

use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError, TryLockError};
use std::task::{Context, Poll};

/// M's guard, also when a holder panicked: the data a panicking holder left is what the next caller sees.
///
/// A caller that must wait says where it waits ([`stall::lock_wait`]), so a stall's line names the place. A lock that is
/// free costs the one compare-exchange of `Mutex::lock` and no more: nothing is written or allocated for the record.
#[track_caller]
pub fn lock<T: ?Sized>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    match m.try_lock() {
        Ok(guard) => guard,
        Err(TryLockError::Poisoned(poisoned)) => recovered(poisoned),
        Err(TryLockError::WouldBlock) => lock_held(m, std::panic::Location::caller()),
    }
}

/// [`lock`] of M that another thread holds, asked for AT.
#[cold]
fn lock_held<'a, T: ?Sized>(
    m: &'a Mutex<T>,
    at: &'static std::panic::Location<'static>,
) -> MutexGuard<'a, T> {
    let _waits = stall::waits_at(at);
    m.lock().unwrap_or_else(recovered)
}

/// The guard of a lock whose holder panicked.
#[cold]
fn recovered<T: ?Sized>(poisoned: PoisonError<MutexGuard<'_, T>>) -> MutexGuard<'_, T> {
    static LOGGED: AtomicBool = AtomicBool::new(false);
    if !LOGGED.swap(true, Ordering::Relaxed) {
        tracing::warn!(
            "a lock's holder panicked; the lock was recovered (logged once per process)"
        );
    }
    poisoned.into_inner()
}

/// F on a new OS thread named NAME, for what must own a thread (a blocking read of a descriptor, a UI toolkit's own
/// loop, a test's second thread); background work that can be a future goes on the [`Executor`]. F gets the thread's
/// [`Blocking`] token: the thread is its own, so it may block. [`villa::Kind::Unavailable`] when the system gives no
/// thread.
pub fn spawn_thread<F, T>(name: &str, f: F) -> villa::Result<std::thread::JoinHandle<T>>
where
    F: FnOnce(&Blocking) -> T + Send + 'static,
    T: Send + 'static,
{
    spawn_thread_with_stack(name, None, f)
}

/// [`spawn_thread`] with a stack of STACK bytes (`None`: the system's default), for a thread that needs a deep or a
/// deliberately small stack.
pub fn spawn_thread_with_stack<F, T>(
    name: &str,
    stack: Option<usize>,
    f: F,
) -> villa::Result<std::thread::JoinHandle<T>>
where
    F: FnOnce(&Blocking) -> T + Send + 'static,
    T: Send + 'static,
{
    let mut b = std::thread::Builder::new().name(name.to_string());
    if let Some(bytes) = stack {
        b = b.stack_size(bytes);
    }
    // counted from before the spawn to the end of F (a failed spawn drops the closure, and with it the count)
    let live = LiveThread::enter(name);
    let clock = stund::local_provider();
    #[cfg(feature = "log-scope")]
    let scope = log_scope::current();
    b.spawn(move || {
        let _live = live;
        let _clock = clock.map(stund::on_this_thread);
        #[cfg(feature = "log-scope")]
        let _scope = scope.map(log_scope);
        f(&Blocking::new())
    })
    .map_err(|e| {
        villa::Error::unavailable("The editor could not start a thread.")
            .with_detail(format!("starting thread {name}"))
            .with_source(e)
    })
}

/// The threads [`spawn_thread`] started that still run, by name, sorted: what a stop reads to say which thread outlived
/// it (the stop tree's test), exact once a thread's `join` returned.
pub fn live_threads() -> Vec<String> {
    let mut names: Vec<String> = lock(&LIVE).values().cloned().collect();
    names.sort();
    names
}

static LIVE: Mutex<BTreeMap<u64, String>> = Mutex::new(BTreeMap::new());
static LIVE_NEXT: AtomicU64 = AtomicU64::new(0);

/// A thread of [`spawn_thread`] in [`live_threads`] until this drops.
struct LiveThread(u64);

impl LiveThread {
    fn enter(name: &str) -> LiveThread {
        let id = LIVE_NEXT.fetch_add(1, Ordering::Relaxed);
        lock(&LIVE).insert(id, name.to_string());
        LiveThread(id)
    }
}

impl Drop for LiveThread {
    fn drop(&mut self) {
        lock(&LIVE).remove(&self.0);
    }
}

/// The work pool's runtime.
pub struct Executor {
    rt: tokio::runtime::Runtime,
}

impl Executor {
    /// A pool of WORKERS threads (at least one), named `saman-worker`.
    pub fn new(workers: usize) -> villa::Result<Executor> {
        Executor::tuned(workers, |_| {})
    }

    /// [`Executor::new`], with TUNE applied to the runtime's builder first: for a test that must watch the pool's
    /// threads come and go (`thread_keep_alive`, `on_thread_stop`).
    pub fn tuned(
        workers: usize,
        tune: impl FnOnce(&mut tokio::runtime::Builder),
    ) -> villa::Result<Executor> {
        let mut builder = tokio::runtime::Builder::new_multi_thread();
        builder
            .worker_threads(workers.max(1))
            .thread_name("saman-worker")
            .enable_all();
        tune(&mut builder);
        let rt = builder
            .build()
            .map_err(|e| villa::Error::from(e).with_detail("starting the work pool"))?;
        Ok(Executor { rt })
    }

    /// FUT on the pool, as a task named NAME. Dropping the [`Task`] cancels it.
    pub fn spawn<F>(&self, name: &'static str, fut: F) -> Task<F::Output>
    where
        F: Future + Send + 'static,
        F::Output: Send + 'static,
    {
        #[cfg(feature = "log-scope")]
        let fut = log_scope::carry(fut);
        Task {
            name,
            handle: Some(match stund::local_provider() {
                Some(clock) => self.rt.spawn(stund::scope(clock, fut)),
                None => self.rt.spawn(fut),
            }),
            waiting: Mutex::new(None),
        }
    }

    /// Run FUT to its end on this thread: for a command-line tool or a test, never on the UI thread.
    pub fn block_on<F: Future>(&self, fut: F) -> F::Output {
        self.rt.block_on(fut)
    }

    /// Run FUT to its end on this thread, the pool's handle entered (its tasks, timers and sockets work in FUT) but the
    /// thread not made a thread of the pool: a test body under [`entry`] whose sync steps take the token. Such a step
    /// may block this thread or start a runtime of its own (`draugr::run`), which [`Executor::block_on`] forbids, since
    /// that one makes the thread the runtime's. The pool's own threads run what FUT spawns; a sync step never runs
    /// inside a spawned task. Never from a runtime's thread nor the UI thread.
    pub fn drive<F: Future>(&self, fut: F) -> F::Output {
        let _pool = self.rt.enter();
        pollster::block_on(fut)
    }

    /// A [`Handle`] to this pool, for code that spawns on it from another runtime's thread.
    pub fn handle(&self) -> Handle {
        Handle(self.rt.handle().clone())
    }

    /// End the pool without waiting for its tasks: one that never yields (a guest spinning until its deadline) ends on
    /// its own thread, and this call returns at once. Consumes the pool, so nothing can spawn on it after.
    pub fn shutdown_background(self) {
        self.rt.shutdown_background();
    }

    /// End the pool, waiting at most WITHIN for its tasks to stop (a task that never yields is left on its thread):
    /// for a test that must see the pool's threads gone.
    pub fn shutdown_timeout(self, within: std::time::Duration) {
        self.rt.shutdown_timeout(within);
    }
}

/// A way to spawn on one pool from outside it: the pool the caller was started on ([`Handle::current`]) or one's
/// [`Executor::handle`]. [`spawn`] goes to the runtime the caller is running in; a handle goes to the one it names.
#[derive(Clone)]
pub struct Handle(tokio::runtime::Handle);

impl Handle {
    /// The pool the calling thread runs in; [`villa::Kind::Invalid`] outside one.
    pub fn current() -> villa::Result<Handle> {
        tokio::runtime::Handle::try_current()
            .map(Handle)
            .map_err(|e| {
                villa::Error::invalid("There is no work pool on this thread.").with_source(e)
            })
    }

    /// This handle's pool is the calling thread's while the guard lives: a thread of its own (a test's blocking step)
    /// may then start tasks there with [`spawn`]. It does not run them: the pool's own threads do.
    pub fn enter(&self) -> tokio::runtime::EnterGuard<'_> {
        self.0.enter()
    }

    /// FUT on this handle's pool, as a task named NAME. Dropping the [`Task`] cancels it.
    pub fn spawn<F>(&self, name: &'static str, fut: F) -> Task<F::Output>
    where
        F: Future + Send + 'static,
        F::Output: Send + 'static,
    {
        #[cfg(feature = "log-scope")]
        let fut = log_scope::carry(fut);
        Task {
            name,
            handle: Some(match stund::local_provider() {
                Some(clock) => self.0.spawn(stund::scope(clock, fut)),
                None => self.0.spawn(fut),
            }),
            waiting: Mutex::new(None),
        }
    }

    /// Every task of this pool with its async trace, as text: where each one waits (`ratatoskr debug stacks`). It may
    /// never finish while a worker of the pool is blocked for over 250 ms (tokio's note), so the caller bounds it. The one
    /// use of tokio's unstable task dump; builds without it (not Linux x86-64 or arm64, or no `--cfg tokio_unstable`) say
    /// so in the text.
    #[cfg(all(
        tokio_unstable,
        target_os = "linux",
        any(target_arch = "x86_64", target_arch = "aarch64")
    ))]
    pub async fn task_dump(&self) -> String {
        let dump = self.0.dump().await;
        task_lines(
            dump.tasks()
                .iter()
                .map(|task| (task.id().to_string(), task.trace().to_string())),
        )
    }

    /// See the build with the dump.
    #[cfg(not(all(
        tokio_unstable,
        target_os = "linux",
        any(target_arch = "x86_64", target_arch = "aarch64")
    )))]
    pub async fn task_dump(&self) -> String {
        "task dump: not built in (Linux builds carry `--cfg tokio_unstable` from .cargo/config.toml, and a RUSTFLAGS in the environment replaces it)".into()
    }
}

/// The task dump's text of TASKS, each an id and the trace tokio recorded for it.
pub fn task_lines(tasks: impl IntoIterator<Item = (String, String)>) -> String {
    let mut out = String::new();
    for (id, trace) in tasks {
        if trace.trim().is_empty() {
            // tokio records a frame only where the task's poll reaches one of its own waits (its timers, sockets,
            // channels and locks): a task that waits on any other future has none
            out.push_str(&format!(
                "task {id}: no frames (it waits on a future tokio cannot see, or its poll recorded none)\n\n"
            ));
        } else {
            out.push_str(&format!("task {id}:\n{trace}\n\n"));
        }
    }
    if out.is_empty() {
        out.push_str("no task answered the dump\n");
    }
    out
}

/// Whether SENT, the result of a send on a channel (`mpsc`, `oneshot`, `watch`), reached a receiver. A receiver that is
/// gone is the ordinary end of a task whose listener left, so it is logged at debug under WHAT and never an error.
pub fn delivered<T, E>(sent: Result<T, E>, what: &str) -> bool {
    let ok = sent.is_ok();
    if !ok {
        tracing::debug!(what, "nobody was listening");
    }
    ok
}

/// FUT to its end on a thread of its own, with a current-thread runtime of its own and the caller's clock carried: the
/// one way a token step runs async work (docs/develop/standards/concurrency.md, "The `&Blocking` token"). The thread is
/// never under anyone's `block_on`, so the step runs under any caller; a `block_on` on the caller's own thread would
/// panic under one ("Cannot start a runtime from within a runtime"). It starts a thread and a runtime for each call:
/// for a step that already costs a process or a socket (`draugr::run`, norn's door), never for a hot path. FUT may
/// borrow from the caller, which waits for it (B shows it may). [`villa::Kind::Unavailable`] when the system gives no
/// thread.
pub fn apart<F>(_b: &Blocking, name: &str, fut: F) -> villa::Result<F::Output>
where
    F: Future + Send,
    F::Output: Send,
{
    let live = LiveThread::enter(name);
    let clock = stund::local_provider();
    #[cfg(feature = "log-scope")]
    let scope = log_scope::current();
    std::thread::scope(|s| {
        let thread = std::thread::Builder::new()
            .name(name.to_string())
            .spawn_scoped(s, move || {
                let _live = live;
                let _clock = clock.map(stund::on_this_thread);
                #[cfg(feature = "log-scope")]
                let _scope = scope.map(log_scope);
                // a pool of one worker, FUT driven on this thread: what FUT spawns runs, and a `block_in_place` in it
                // runs in place, as on the multi-thread pool of a caller
                Executor::new(1).map(|pool| pool.drive(fut))
            })
            .map_err(|e| {
                villa::Error::unavailable("The editor could not start a thread.")
                    .with_detail(format!("starting thread {name}"))
                    .with_source(e)
            })?;
        match thread.join() {
            Ok(out) => out,
            // FUT panicked: the caller panics with it, as it would have on its own thread
            Err(panic) => std::panic::resume_unwind(panic),
        }
    })
}

/// FUT to its end on a new current-thread runtime: what `#[tokio::test]` gives a test, for a test that must not name the
/// runtime builder itself. Never from a runtime thread nor the UI thread.
pub fn block_on_current<F: Future>(fut: F) -> F::Output {
    match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt.block_on(fut),
        Err(e) => panic!("no current-thread runtime: {e}"),
    }
}

/// FUT to its end on a new current-thread runtime whose clock starts paused: what `#[tokio::test(start_paused = true)]`
/// gives a test. The clock is paused before the runtime starts, so timers fire on exact millisecond marks. A
/// `tokio::time::pause()` inside FUT pauses part-way into a millisecond, and every timer then rounds up by 1 ms.
#[cfg(feature = "test-util")]
pub fn block_on_paused<F: Future>(fut: F) -> F::Output {
    match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .start_paused(true)
        .build()
    {
        Ok(rt) => rt.block_on(fut),
        Err(e) => panic!("no current-thread runtime: {e}"),
    }
}

/// FUT as a task named NAME on the runtime the caller is running in (an [`Executor`] task, a `#[tokio::test]`, a
/// server's accept loop): for code that has no [`Executor`] of its own to call. Panics outside a runtime, as tokio's
/// own spawn does. Dropping the [`Task`] cancels it.
pub fn spawn<F>(name: &'static str, fut: F) -> Task<F::Output>
where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
{
    #[cfg(feature = "log-scope")]
    let fut = log_scope::carry(fut);
    Task {
        name,
        handle: Some(match stund::local_provider() {
            Some(clock) => tokio::spawn(stund::scope(clock, fut)),
            None => tokio::spawn(fut),
        }),
        waiting: Mutex::new(None),
    }
}

/// F on a blocking thread of the runtime the caller is running in, as a task named NAME. The caller is inside a wait
/// for the thread ([`wait`]'s hook) from now until it has the result, or drops or detaches the task. F gets the
/// [`Blocking`] token: a blocking thread may block.
#[track_caller]
pub fn spawn_blocking<F, T>(name: &'static str, f: F) -> Task<T>
where
    F: FnOnce(&Blocking) -> T + Send + 'static,
    T: Send + 'static,
{
    let clock = stund::local_provider();
    #[cfg(feature = "log-scope")]
    let scope = log_scope::current();
    Task {
        name,
        waiting: Mutex::new(wait::begin()),
        handle: Some(tokio::task::spawn_blocking(move || {
            // a pool thread is reused: the guards give it back its own clock and log scope after F
            let _clock = clock.map(stund::on_this_thread);
            #[cfg(feature = "log-scope")]
            let _scope = scope.map(log_scope);
            f(&Blocking::new())
        })),
    }
}

/// F on this thread, from sync code inside a task on a multi-thread runtime: the runtime moves this worker's other
/// work to a new thread while F runs, and this thread may not be a worker after it. F gets the [`Blocking`] token for
/// that reason. Panics on a current-thread runtime, as tokio's own does. [`wait`]'s leave hook is told first.
pub fn block_in_place<F, R>(f: F) -> R
where
    F: FnOnce(&Blocking) -> R,
{
    wait::leave();
    tokio::task::block_in_place(move || f(&Blocking::new()))
}

/// A spawned task. Awaiting it gives its output, or an error: [`villa::Kind::Cancelled`] when it was cancelled,
/// [`villa::Kind::Internal`] when it panicked. Dropping it cancels the task.
pub struct Task<T> {
    name: &'static str,
    handle: Option<tokio::task::JoinHandle<T>>,
    /// A blocking task's wait, as [`wait`]'s hook began it: dropped when the result is taken, or with the task. In a
    /// mutex that is never locked (it is replaced whole), so the task stays `Sync` whatever the hook returns.
    waiting: Mutex<Option<Box<dyn std::any::Any + Send>>>,
}

impl<T> Task<T> {
    pub fn name(&self) -> &'static str {
        self.name
    }

    /// Cancel the task and keep it: awaiting it then returns once it has ended, its future dropped with everything
    /// it held (dropping a task only asks for the cancel). A detached task is left as it is.
    pub fn abort(&self) {
        if let Some(h) = &self.handle {
            h.abort();
        }
    }

    /// Whether the task has ended (finished, panicked or been cancelled). A detached task reports `true`.
    pub fn is_finished(&self) -> bool {
        self.handle.as_ref().is_none_or(|h| h.is_finished())
    }

    /// Let the task run on with no one awaiting it. WHY is logged: a detached task is a decision, never a default.
    pub fn detach(mut self, why: &'static str) {
        tracing::debug!(task = self.name, why, "task detached");
        self.handle = None;
        self.waiting = Mutex::new(None);
    }
}

impl<T> Future for Task<T> {
    type Output = villa::Result<T>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let name = self.name;
        let Some(handle) = self.handle.as_mut() else {
            return Poll::Ready(Err(villa::Error::internal("A detached task was awaited.")));
        };
        let r = Pin::new(handle).poll(cx);
        if r.is_ready() {
            self.waiting = Mutex::new(None);
        }
        r.map(|r| {
            r.map_err(|e| {
                if e.is_cancelled() {
                    villa::Error::cancelled("The task was cancelled.").with_detail(name)
                } else {
                    villa::Error::internal("A background task failed.")
                        .with_detail(format!("task `{name}` panicked"))
                }
            })
        })
    }
}

impl<T> Drop for Task<T> {
    fn drop(&mut self) {
        if let Some(h) = self.handle.take() {
            h.abort();
        }
    }
}

/// A cancellation token. Work checks it at its awaits ([`Cancel::cancelled`]); a [`Cancel::child`] is cancelled with
/// its parent, never the other way.
#[derive(Clone, Default)]
pub struct Cancel(tokio_util::sync::CancellationToken);

impl Cancel {
    pub fn new() -> Cancel {
        Cancel::default()
    }

    /// A token cancelled when this one is (and on its own).
    pub fn child(&self) -> Cancel {
        Cancel(self.0.child_token())
    }

    pub fn cancel(&self) {
        self.0.cancel();
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.is_cancelled()
    }

    /// Ready once this token is cancelled.
    pub async fn cancelled(&self) {
        self.0.cancelled().await;
    }
}

pub mod ui {
    //! The UI thread's side: a queue of closures posted from anywhere, run between frames, each timed.

    use std::sync::mpsc;
    use std::time::Duration;

    /// What a UI closure gets: the UI's state as it grows (for now the frame count).
    #[derive(Debug, Default)]
    pub struct UiCx {
        pub frame: u64,
    }

    type Job = Box<dyn FnOnce(&mut UiCx) + Send>;

    /// The sending side, for any thread or task.
    #[derive(Clone)]
    pub struct UiQueue {
        tx: mpsc::Sender<(&'static str, Job)>,
    }

    impl UiQueue {
        /// F to run on the UI thread at its next frame. [`villa::Kind::Unavailable`] once the UI loop is gone.
        pub fn post<F: FnOnce(&mut UiCx) + Send + 'static>(&self, f: F) -> villa::Result<()> {
            self.tx
                .send((std::any::type_name::<F>(), Box::new(f)))
                .map_err(|_| villa::Error::unavailable("The window is closed."))
        }
    }

    /// The UI thread's side: it runs what was posted, never blocking.
    pub struct UiLoop {
        rx: mpsc::Receiver<(&'static str, Job)>,
        dog: Watchdog,
    }

    impl UiLoop {
        /// Run every closure posted so far, each under the watchdog; how many ran. Never waits.
        pub fn run_pending(&mut self, cx: &mut UiCx) -> usize {
            let mut n = 0;
            while let Ok((name, job)) = self.rx.try_recv() {
                self.dog.run(name, || job(cx));
                n += 1;
            }
            n
        }
    }

    /// Block the UI thread until one of FDS is readable: an idle UI thread's one wait, with no timer and no timeout, so
    /// with nothing happening it never wakes. A wait a signal interrupted goes on.
    pub fn wait_readable(fds: &[std::os::fd::BorrowedFd<'_>]) -> villa::Result<()> {
        use rustix::event::{PollFd, PollFlags, poll};
        loop {
            let mut polled: Vec<PollFd<'_>> = fds
                .iter()
                .map(|fd| PollFd::new(fd, PollFlags::IN))
                .collect();
            match poll(&mut polled, None) {
                Ok(_) => return Ok(()),
                Err(rustix::io::Errno::INTR) => {}
                Err(e) => {
                    return Err(villa::Error::io("The UI thread's wait failed.").with_source(e));
                }
            }
        }
    }

    /// A UI queue and its loop.
    pub fn queue() -> (UiQueue, UiLoop) {
        let (tx, rx) = mpsc::channel();
        (
            UiQueue { tx },
            UiLoop {
                rx,
                dog: Watchdog::default(),
            },
        )
    }

    /// Times UI handlers on the installed clock (`stund::now`): over `warn` (8 ms) a warning, over `error`
    /// (100 ms) an error event, each with the handler's name.
    #[derive(Debug, Clone)]
    pub struct Watchdog {
        pub warn: Duration,
        pub error: Duration,
    }

    impl Default for Watchdog {
        fn default() -> Watchdog {
            Watchdog {
                warn: Duration::from_millis(8),
                error: Duration::from_millis(100),
            }
        }
    }

    impl Watchdog {
        /// F, timed as the handler NAME.
        pub fn run<R>(&self, name: &str, f: impl FnOnce() -> R) -> R {
            let start = stund::now();
            let r = f();
            let took = stund::now().saturating_sub(start);
            let ms = u64::try_from(took.as_millis()).unwrap_or(u64::MAX);
            if took > self.error {
                tracing::error!(handler = name, ms, "a UI handler held the UI thread");
            } else if took > self.warn {
                tracing::warn!(handler = name, ms, "a UI handler was slow");
            }
            r
        }
    }
}
