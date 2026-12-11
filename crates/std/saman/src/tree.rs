//! The stop tree: every long-lived owner of a process (a task, a thread, a store's thread, a child process) is started
//! through a [`Tree`], and the tree ends them all, last started first, each with a bound, each with a typed [`End`].
//!
//! - **Registration.** A task starts with [`Tree::task`]; a thread, a store's thread or a child with [`Tree::add`] (its
//!   `stop` asks the owner to end and waits for the end). The caller keeps no handle that could end the owner by being
//!   dropped: the end is the tree's.
//! - **Order.** [`Tree::stop`] ends the owners in reverse start order (a tree made [`Mode::Together`] asks all of its
//!   owners at once and waits for each). A sub-tree ([`Tree::sub`]) ends as one entry of its parent, where it started.
//! - **Bound.** An owner is waited for within [`WITHIN`] (its end is [`End::Stuck`], with what its state says, when it
//!   does not come), or without a bound ([`Bound::Notes`]: a store's thread holds queued writes, so the wait goes on
//!   and says every [`NOTE_EVERY`] what is still stopping). An `abandon` token cuts every wait: what still runs is
//!   [`End::Abandoned`].
//! - **No drop path.** A tree that drops with live owners is a bug: a [strict](Tree::strict) tree panics (naming the
//!   owners), any other logs an error and asks each owner to end. It never only asks and goes on silently.
//!
//! The clock of the bounds is `stund`'s (virtual in a test); the notes are in real time.

use crate::owner::ThreadEnd;
use crate::{Cancel, Task, lock, spawn};
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// A boxed future, what an owner's `stop` gives back.
pub type Boxed<T> = Pin<Box<dyn Future<Output = T> + Send>>;

/// How long a task, a thread or a child is waited for at the stop.
pub const WITHIN: Duration = Duration::from_secs(5);

/// How often, in real time, the stop says which unbounded owner still ends.
pub const NOTE_EVERY: Duration = Duration::from_secs(5);

/// What an owner is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// A task on the runtime: ended by dropping its future.
    Task,
    /// An OS thread: asked to end, then joined.
    Thread,
    /// A thread that holds a store (queued writes, a file's lease): asked to end, joined, with no bound.
    Store,
    /// A child process.
    Child,
}

impl Kind {
    fn bound(self) -> Bound {
        match self {
            Kind::Store => Bound::Notes,
            Kind::Task | Kind::Thread | Kind::Child => Bound::Within(WITHIN),
        }
    }
}

/// How long the stop waits for one owner.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Bound {
    /// At most this long on the clock `stund` holds; past it the end is [`End::Stuck`].
    Within(Duration),
    /// With no limit: a note says every [`NOTE_EVERY`] what still ends, and only `abandon` cuts the wait.
    Notes,
}

/// Why an owner ended. Every owner ends with one of these; free text never stands alone.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum End {
    /// It was asked to end and did.
    Stopped,
    /// It had ended on its own before the stop.
    Finished,
    /// Its end gave an error of this kind, with this sentence.
    Failed(villa::Kind, String),
    /// It panicked.
    Panicked,
    /// It did not end within its bound; CALL is what its state said then.
    Stuck { after: Duration, call: String },
    /// It stays on purpose: the tree lists it and does not end it. WHY is the reason, written where it started.
    Kept(&'static str),
    /// The stop was told to go on without it ([`Tree::stop`]'s `abandon`).
    Abandoned,
}

impl End {
    /// Whether the owner is gone or stays on purpose.
    pub fn is_clean(&self) -> bool {
        matches!(self, End::Stopped | End::Finished | End::Kept(_))
    }
}

impl fmt::Display for End {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            End::Stopped => f.write_str("stopped"),
            End::Finished => f.write_str("finished"),
            End::Failed(kind, message) => write!(f, "failed ({kind}): {message}"),
            End::Panicked => f.write_str("panicked"),
            End::Stuck { after, call } => {
                write!(f, "stuck after {} ms in {call}", after.as_millis())
            }
            End::Kept(why) => write!(f, "kept: {why}"),
            End::Abandoned => f.write_str("abandoned"),
        }
    }
}

/// How a tree ends its owners.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// One after the other, last started first; an owner is asked only after the owner started after it has ended.
    InOrder,
    /// All asked at once (last started first), then each waited for in that order: for owners with no order between
    /// them, as the hub's stores.
    Together,
}

/// What the owners of a tree ended with, by path (`tree/owner`), in the order the stop took them.
pub type Ends = Vec<(String, End)>;

/// What a stop says of an owner while it is waited for: its queue, the call it runs.
pub type StateNote = Box<dyn Fn() -> String + Send + Sync>;

/// One owner: its name, what it is, how long it is waited for, and what it says of itself when it does not end.
pub struct Spec {
    name: &'static str,
    bound: Bound,
    state: Option<StateNote>,
    forced: Option<Forced>,
    asked: Option<Box<dyn Fn() -> bool + Send + Sync>>,
}

/// What the forced end of a process runs for an owner, with no runtime: asks it to end (once) and says whether it has.
pub type Forced = Box<dyn Fn() -> bool + Send>;

impl Spec {
    pub fn new(name: &'static str, kind: Kind) -> Spec {
        Spec {
            name,
            bound: kind.bound(),
            state: None,
            forced: None,
            asked: None,
        }
    }

    /// Whether the owner was asked to end already (F): a tree dropped with such an owner is no leak, because its end is
    /// under way and nothing waits for it. The part's drop may ask, never wait.
    pub fn asked(mut self, f: impl Fn() -> bool + Send + Sync + 'static) -> Spec {
        self.asked = Some(Box::new(f));
        self
    }

    /// What the forced end runs for this owner (a thread of a store: its stopper) when the stop does not come in time:
    /// the tree is the one list of such owners ([`Tree::take_forced`]).
    pub fn forced(mut self, f: impl Fn() -> bool + Send + 'static) -> Spec {
        self.forced = Some(Box::new(f));
        self
    }

    /// Wait for it at most D.
    pub fn within(mut self, d: Duration) -> Spec {
        self.bound = Bound::Within(d);
        self
    }

    /// Wait for it with no limit, noting every [`NOTE_EVERY`].
    pub fn notes(mut self) -> Spec {
        self.bound = Bound::Notes;
        self
    }

    /// What the owner says of itself while the stop waits for it (the notes and [`End::Stuck`] carry it).
    pub fn state(mut self, f: impl Fn() -> String + Send + Sync + 'static) -> Spec {
        self.state = Some(Box::new(f));
        self
    }
}

type StopFn = Box<dyn FnOnce() -> Boxed<End> + Send>;

enum Item {
    Owner(Spec, StopFn),
    Kept {
        name: &'static str,
        why: &'static str,
    },
    Sub(&'static str, Tree),
}

impl Item {
    fn name(&self) -> &'static str {
        match self {
            Item::Owner(spec, _) => spec.name,
            Item::Kept { name, .. } | Item::Sub(name, _) => name,
        }
    }
}

enum Phase {
    Running,
    Stopping,
    Stopped,
}

struct Core {
    items: Vec<Item>,
    phase: Phase,
}

struct Inner {
    name: &'static str,
    mode: Mode,
    strict: bool,
    core: Mutex<Core>,
    cancel: Cancel,
    done: tokio::sync::watch::Sender<Option<Arc<Ends>>>,
}

/// The owners of one scope, ended together. Cloning gives another handle to the same tree.
#[derive(Clone)]
pub struct Tree(Arc<Inner>);

impl fmt::Debug for Tree {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Tree").field("name", &self.0.name).finish()
    }
}

impl Tree {
    /// An empty tree NAME that ends its owners as MODE says. A tree dropped with live owners logs an error and asks each
    /// to end ([`Tree::strict`] panics instead).
    pub fn new(name: &'static str, mode: Mode) -> Tree {
        Tree::make(name, mode, false)
    }

    /// [`Tree::new`] that panics, naming the owners, when it is dropped with live owners: the hub's own tree (a bug in a
    /// start path that returns early) and the standard's tests.
    pub fn strict(name: &'static str, mode: Mode) -> Tree {
        Tree::make(name, mode, true)
    }

    fn make(name: &'static str, mode: Mode, strict: bool) -> Tree {
        Tree(Arc::new(Inner {
            name,
            mode,
            strict,
            core: Mutex::new(Core {
                items: Vec::new(),
                phase: Phase::Running,
            }),
            cancel: Cancel::new(),
            done: tokio::sync::watch::channel(None).0,
        }))
    }

    pub fn name(&self) -> &'static str {
        self.0.name
    }

    /// A token cancelled when the stop begins: a task may read it to end at its next await, before the tree ends it.
    pub fn cancel(&self) -> Cancel {
        self.0.cancel.child()
    }

    /// The names of the owners that live now, in the order they started (a sub-tree's owners under its name).
    pub fn names(&self) -> Vec<String> {
        let core = lock(&self.0.core);
        let mut names = Vec::new();
        for item in &core.items {
            match item {
                Item::Sub(name, tree) => {
                    names.extend(tree.names().into_iter().map(|n| format!("{name}/{n}")));
                }
                other => names.push(other.name().to_string()),
            }
        }
        names
    }

    /// What the forced end runs for the owners that have it ([`Spec::forced`]), by owner name, taken out of the tree (a
    /// second call gives none). The hub gives them to its control thread once, after its stores are in the tree.
    pub fn take_forced(&self) -> Vec<(&'static str, Forced)> {
        let mut core = lock(&self.0.core);
        let mut out = Vec::new();
        for item in &mut core.items {
            match item {
                Item::Owner(spec, _) => {
                    if let Some(f) = spec.forced.take() {
                        out.push((spec.name, f));
                    }
                }
                Item::Sub(_, tree) => out.extend(tree.take_forced()),
                Item::Kept { .. } => {}
            }
        }
        out
    }

    /// Whether the tree ended its owners ([`Tree::stop`] finished) and was not made to run again.
    pub fn is_stopped(&self) -> bool {
        matches!(lock(&self.0.core).phase, Phase::Stopped)
    }

    /// The owner SPEC, ended by what STOP starts: it asks the owner to end when called and the future it returns waits for
    /// the end. After the tree's stop began the owner is asked at once and not waited for (it is logged): nothing starts
    /// late and stays.
    pub fn add(&self, spec: Spec, stop: impl FnOnce() -> Boxed<End> + Send + 'static) {
        let mut core = lock(&self.0.core);
        match core.phase {
            Phase::Running => core.items.push(Item::Owner(spec, Box::new(stop))),
            Phase::Stopping | Phase::Stopped => {
                drop(core);
                tracing::error!(
                    tree = self.0.name,
                    owner = spec.name,
                    "an owner started after its tree's stop: it is asked to end at once"
                );
                if tokio::runtime::Handle::try_current().is_ok() {
                    drop(stop());
                }
            }
        }
    }

    /// FUT as a task NAME on the runtime the caller runs in, ended by dropping its future at the stop.
    pub fn task<F>(&self, name: &'static str, fut: F)
    where
        F: Future + Send + 'static,
        F::Output: Send + 'static,
    {
        let task = spawn(name, async move {
            drop(fut.await);
        });
        self.add(Spec::new(name, Kind::Task), move || {
            task.abort();
            Box::pin(async move { of_task(task.await) })
        });
    }

    /// A thread whose owner is a [`ThreadEnd`]: at the stop it is asked, and the tree awaits the thread's own end signal
    /// (no poll, no pool thread, no extra thread), then joins it (immediate). A thread whose signal does not come within
    /// the owner's bound is [`End::Stuck`] and is left: it is never joined, so no runtime waits for it.
    pub fn thread(&self, spec: Spec, mut thread: ThreadEnd) {
        self.add(spec, move || {
            thread.ask();
            // the wait for a thread is told to the test clock's barrier, as a blocking task's is ([`crate::wait`])
            let waiting = crate::wait::begin();
            Box::pin(async move {
                let _waiting = waiting;
                thread.wait_ended().await;
                thread.collect()
            })
        });
    }

    /// A thread or a store's thread SPEC, ended by STOP, which asks it to end and blocks until it has (a join): for an owner
    /// that cannot give a [`ThreadEnd`]. STOP runs on a thread of its own ([`crate::spawn_thread`]), never on a pool thread
    /// of the caller's runtime, so a STOP that does not return ends as [`End::Stuck`] and holds no runtime's drop; the
    /// stuck thread is left and `live_threads` names it. STOP gets the token of that thread, for the join and the files.
    pub fn blocking(&self, spec: Spec, stop: impl FnOnce(&crate::Blocking) + Send + 'static) {
        self.add(spec, move || {
            let (done, ended) = tokio::sync::oneshot::channel::<()>();
            let waiting = crate::wait::begin();
            let started = crate::spawn_thread("tree:stop", move |b| {
                stop(b);
                // a receiver that is gone is a stop that was given up on: nothing to tell
                crate::delivered(done.send(()), "a blocking owner's end");
            });
            Box::pin(async move {
                let _waiting = waiting;
                if let Err(e) = started {
                    return of_error(e);
                }
                // the sender is dropped without a send when STOP panics
                match ended.await {
                    Ok(()) => End::Stopped,
                    Err(_) => End::Panicked,
                }
            })
        });
    }

    /// The owner NAME stays on purpose: the tree lists it, and the stop does not end it. WHY says what ends it instead.
    pub fn kept(&self, name: &'static str, why: &'static str) {
        let mut core = lock(&self.0.core);
        if matches!(core.phase, Phase::Running) {
            core.items.push(Item::Kept { name, why });
        }
    }

    /// A tree NAME for a subsystem's owners, ended as one entry of this tree, where it started.
    pub fn sub(&self, name: &'static str, mode: Mode) -> Tree {
        let child = Tree::make(name, mode, self.0.strict);
        let mut core = lock(&self.0.core);
        if matches!(core.phase, Phase::Running) {
            core.items.push(Item::Sub(name, child.clone()));
        }
        child
    }

    /// Every owner ended, last started first. ABANDON cuts every unbounded wait (the user's second signal): what still ran
    /// is [`End::Abandoned`]. A tree that ended answers again with the same list; one that is ending waits for that end.
    pub async fn stop(&self, abandon: &Cancel) -> Arc<Ends> {
        self.stop_at(self.0.name, abandon).await
    }

    /// [`Tree::stop`], the owners' paths under PATH (a sub-tree's, under its parent's).
    async fn stop_at(&self, path: &str, abandon: &Cancel) -> Arc<Ends> {
        let begun = {
            let mut core = lock(&self.0.core);
            if matches!(core.phase, Phase::Running) {
                core.phase = Phase::Stopping;
                Some(std::mem::take(&mut core.items))
            } else {
                None
            }
        };
        let Some(items) = begun else {
            return self.ended().await;
        };
        self.0.cancel.cancel();
        let ends = Arc::new(run(path, items, self.0.mode, abandon).await);
        lock(&self.0.core).phase = Phase::Stopped;
        self.0.done.send_replace(Some(ends.clone()));
        ends
    }

    /// What the stop ended with, waited for when it is not over.
    async fn ended(&self) -> Arc<Ends> {
        let mut rx = self.0.done.subscribe();
        match rx.wait_for(|v| v.is_some()).await {
            Ok(v) => v.clone().unwrap_or_default(),
            Err(_) => Arc::default(),
        }
    }

    /// A tree that ended runs again, empty: its owners start again through it. Nothing happens to a tree that runs or ends.
    pub fn restart(&self) {
        let mut core = lock(&self.0.core);
        if matches!(core.phase, Phase::Stopped) {
            core.phase = Phase::Running;
            self.0.done.send_replace(None);
        }
    }
}

impl Drop for Inner {
    fn drop(&mut self) {
        let core = self.core.get_mut().unwrap_or_else(|p| p.into_inner());
        if !matches!(core.phase, Phase::Running) || core.items.is_empty() {
            return;
        }
        let live = |item: &&Item| match item {
            Item::Owner(spec, _) => !spec.asked.as_ref().is_some_and(|asked| asked()),
            _ => true,
        };
        if !core.items.iter().any(|item| live(&item)) {
            return;
        }
        let names: Vec<&str> = core.items.iter().filter(live).map(Item::name).collect();
        if self.strict && !std::thread::panicking() {
            panic!(
                "the stop tree `{}` was dropped with live owners: {}",
                self.name,
                names.join(", ")
            );
        }
        tracing::error!(
            tree = self.name,
            owners = names.join(", "),
            "a stop tree was dropped with live owners: each is asked to end"
        );
        if tokio::runtime::Handle::try_current().is_err() {
            return;
        }
        for item in std::mem::take(&mut core.items) {
            if let Item::Owner(_, stop) = item {
                drop(stop());
            }
        }
    }
}

/// What an owner begun at the stop is waiting on.
enum Begun {
    Owner {
        path: String,
        bound: Bound,
        state: Option<StateNote>,
        task: Task<End>,
    },
    Kept(String, &'static str),
    Sub(Task<Arc<Ends>>),
}

/// ITEMS ended, last started first, as MODE says.
fn run(path: &str, items: Vec<Item>, mode: Mode, abandon: &Cancel) -> Boxed<Ends> {
    let abandon = abandon.clone();
    let path = path.to_string();
    Box::pin(async move {
        let mut ends: Ends = Vec::new();
        let mut waiting = Vec::new();
        for item in items.into_iter().rev() {
            let begun = begin(&path, item, &abandon);
            match mode {
                Mode::InOrder => finish(begun, &abandon, &mut ends).await,
                Mode::Together => waiting.push(begun),
            }
        }
        for begun in waiting {
            finish(begun, &abandon, &mut ends).await;
        }
        ends
    })
}

/// ITEM asked to end (a sub-tree begins its own stop), not yet waited for.
fn begin(path: &str, item: Item, abandon: &Cancel) -> Begun {
    match item {
        Item::Owner(spec, stop) => {
            let name = spec.name;
            Begun::Owner {
                path: format!("{path}/{name}"),
                bound: spec.bound,
                state: spec.state,
                task: spawn("tree:stop", stop()),
            }
        }
        Item::Kept { name, why } => Begun::Kept(format!("{path}/{name}"), why),
        Item::Sub(name, tree) => {
            let abandon = abandon.clone();
            let path = format!("{path}/{name}");
            Begun::Sub(spawn("tree:stop-sub", async move {
                tree.stop_at(&path, &abandon).await
            }))
        }
    }
}

/// BEGUN waited for, its end added to ENDS (and logged: the stop's one line for each owner).
async fn finish(begun: Begun, abandon: &Cancel, ends: &mut Ends) {
    match begun {
        Begun::Kept(path, why) => {
            tracing::info!(owner = %path, end = %End::Kept(why), "stop: owner kept");
            ends.push((path, End::Kept(why)));
        }
        Begun::Sub(task) => match task.await {
            Ok(sub) => {
                ends.extend(sub.iter().cloned());
            }
            Err(e) => ends.push(("sub-tree".to_string(), of_error(e))),
        },
        Begun::Owner {
            path,
            bound,
            state,
            task,
        } => {
            let end = wait(&path, bound, state.as_deref(), task, abandon).await;
            if end.is_clean() {
                tracing::info!(owner = %path, end = %end, "stop: owner ended");
            } else {
                tracing::error!(owner = %path, end = %end, "stop: owner did not end cleanly");
            }
            ends.push((path, end));
        }
    }
}

/// TASK, an owner's end, waited for as BOUND says.
async fn wait(
    path: &str,
    bound: Bound,
    state: Option<&(dyn Fn() -> String + Send + Sync)>,
    mut task: Task<End>,
    abandon: &Cancel,
) -> End {
    let said = || state.map(|f| f()).unwrap_or_default();
    match bound {
        Bound::Within(d) => {
            tokio::select! {
                r = stund::timeout(d, &mut task) => match r {
                    Ok(r) => of_joined(r),
                    Err(_) => End::Stuck { after: d, call: said() },
                },
                () = abandon.cancelled() => End::Abandoned,
            }
        }
        Bound::Notes => loop {
            tokio::select! {
                r = &mut task => return of_joined(r),
                () = stund::real::sleep(NOTE_EVERY) => {
                    tracing::error!(
                        owner = %path,
                        state = %said(),
                        "stop: owner still ends ({}): the stop goes on once its queue is written",
                        said()
                    );
                }
                () = abandon.cancelled() => return End::Abandoned,
            }
        },
    }
}

/// An owner's stop task's result as an end.
fn of_joined(r: villa::Result<End>) -> End {
    match r {
        Ok(end) => end,
        Err(e) => of_error(e),
    }
}

fn of_task<T>(r: villa::Result<T>) -> End {
    End::of_task(r)
}

fn of_error(e: villa::Error) -> End {
    End::of_error(&e)
}

impl End {
    /// A task owner's result after its abort: output (it ended before), cancelled (the abort), or a panic or error.
    pub fn of_task<T>(r: villa::Result<T>) -> End {
        match r {
            Ok(_) => End::Finished,
            Err(e) if e.kind() == villa::Kind::Cancelled => End::Stopped,
            Err(e) => End::of_error(&e),
        }
    }

    /// The end an error of an owner's own stop is: a panic of its task (`Internal`), else a failure with its kind.
    pub fn of_error(e: &villa::Error) -> End {
        if e.kind() == villa::Kind::Internal {
            End::Panicked
        } else {
            End::Failed(e.kind(), e.message().to_string())
        }
    }
}
