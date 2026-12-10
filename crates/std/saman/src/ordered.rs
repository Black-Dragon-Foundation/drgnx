//! An ordered owner: one task that awaits each submitted job to its end, one at a time, in the order they were
//! submitted (docs/develop/standards/concurrency.md, "A lock across an await").
//!
//! It takes the place of a `tokio::sync::Mutex` that makes async operations take turns: no guard exists, so none lives
//! across an await. A job is a `'static` future that owns what it needs (an `Arc` of its owner, its arguments); the
//! state that the turns protect lives inside the jobs' owner, never beside a lock.
//!
//! - **Start.** An owner is made with [`Ordered::new`], where its part is made (no runtime needed), and started once by
//!   [`Ordered::start`], which puts its task in the stop tree: the part's own start does it, never a first job. A
//!   job queued before the start gets a [`villa::Kind::Unavailable`] error ("not started"), never a wait. A part that
//!   is itself an owner in the stop tree starts its owner with [`Ordered::start_scoped`] and ends it with
//!   [`Ordered::end`] in its own end.
//! - **Order.** [`Ordered::run`] queues the job after every job queued before it and returns its output.
//! - **A caller that is dropped.** A job that was queued runs to its end: no half-done state. Work that must stop early
//!   takes a [`crate::Cancel`] that the job checks at its awaits.
//! - **The stop.** [`Ordered::stop`] (or the stop of the [`crate::tree::Tree`] that holds it) lets the job that runs
//!   finish and ends every job still queued: its caller gets a [`villa::Kind::Cancelled`] error, never a hang.
//! - **The end.** An owner whose task ended (the stop, a panic in a job, its runtime's end) is ended for good: a job
//!   after it gets a [`villa::Kind::Cancelled`] error, and nothing starts it again.

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, OnceLock};

use tokio::sync::{mpsc, oneshot};

use crate::tree::{End, Kind, Spec, Tree};
use crate::{Cancel, Handle, Task, delivered, lock, spawn};

type Job = Pin<Box<dyn Future<Output = ()> + Send>>;

struct Shared {
    name: &'static str,
    stop: Cancel,
    /// The queue of the task, set once by the start.
    queue: OnceLock<mpsc::UnboundedSender<Job>>,
    /// The task, until the tree's stop takes it to wait for its end.
    task: Mutex<Option<Task<()>>>,
}

/// A handle to one ordered owner. A clone is another handle to the same owner.
#[derive(Clone)]
pub struct Ordered(Arc<Shared>);

fn ended() -> villa::Error {
    villa::Error::cancelled("The owner of this work has ended.")
}

impl Ordered {
    /// An owner named NAME, not started: [`Ordered::start`] starts it.
    pub fn new(name: &'static str) -> Ordered {
        Ordered(Arc::new(Shared {
            name,
            stop: Cancel::new(),
            queue: OnceLock::new(),
            task: Mutex::new(None),
        }))
    }

    /// An owner named NAME, made and started in TREE on the runtime the caller runs in.
    pub fn in_tree(tree: &Tree, name: &'static str) -> Ordered {
        let ordered = Ordered::new(name);
        ordered.start(tree);
        ordered
    }

    /// The task started in TREE (one entry of it: the tree's stop ends it, [`Kind::Task`]) on the runtime the caller runs in.
    /// Once: a second start changes nothing and says so (false).
    pub fn start(&self, tree: &Tree) -> bool {
        self.start_with(tree, spawn)
    }

    /// [`Ordered::start`] on the runtime of HANDLE: for a part that is started where no runtime runs.
    pub fn start_on(&self, tree: &Tree, handle: &Handle) -> bool {
        self.start_with(tree, |name, fut| handle.spawn(name, fut))
    }

    /// The task started on the runtime the caller runs in, with no tree: for a part that is an owner in the stop tree
    /// itself and ends this one with its own end ([`Ordered::end`]). The task also ends when the last handle is dropped
    /// (the part's drop), never earlier. Once: a second start changes nothing and says so (false).
    pub fn start_scoped(&self) -> bool {
        self.begin(spawn)
    }

    /// The scoped owner ended: the job that runs finishes, the ones queued end, and the task is awaited. Nothing to wait
    /// for when the owner never started or ended before.
    pub async fn end(&self) -> End {
        self.0.stop.cancel();
        let task = lock(&self.0.task).take();
        match task {
            Some(task) => End::of_task(task.await),
            None => End::Stopped,
        }
    }

    fn begin(
        &self,
        spawn_task: impl FnOnce(&'static str, Pin<Box<dyn Future<Output = ()> + Send>>) -> Task<()>,
    ) -> bool {
        let (queue, rx) = mpsc::unbounded_channel();
        if self.0.queue.set(queue).is_err() {
            return false;
        }
        let task = spawn_task(self.0.name, Box::pin(consume(rx, self.0.stop.clone())));
        *lock(&self.0.task) = Some(task);
        true
    }

    fn start_with(
        &self,
        tree: &Tree,
        spawn_task: impl FnOnce(&'static str, Pin<Box<dyn Future<Output = ()> + Send>>) -> Task<()>,
    ) -> bool {
        if !self.begin(spawn_task) {
            return false;
        }
        let shared = self.0.clone();
        tree.add(Spec::new(self.0.name, Kind::Task), move || {
            shared.stop.cancel();
            let task = lock(&shared.task).take();
            Box::pin(async move {
                match task {
                    Some(task) => End::of_task(task.await),
                    None => End::Stopped,
                }
            })
        });
        true
    }

    /// JOB after every job queued before it, and its output. [`villa::Kind::Unavailable`] before the start;
    /// [`villa::Kind::Cancelled`] when the owner has ended or stopped before JOB ran. Dropping this future does not
    /// cancel JOB once it is queued.
    pub async fn run<T>(&self, job: impl Future<Output = T> + Send + 'static) -> villa::Result<T>
    where
        T: Send + 'static,
    {
        let Some(queue) = self.0.queue.get() else {
            return Err(villa::Error::unavailable(
                "The owner of this work has not started.",
            ));
        };
        let (reply, got) = oneshot::channel();
        let queued: Job = Box::pin(async move {
            let out = job.await;
            delivered(reply.send(out), "an ordered job's caller");
        });
        if queue.send(queued).is_err() {
            return Err(ended());
        }
        // the reply sender is dropped unsent when the job is ended unrun (the stop, a panic, the runtime's end)
        got.await.map_err(|_| ended())
    }

    /// Whether the owner has started and its task still runs (not stopped, not ended with its runtime).
    pub fn running(&self) -> bool {
        self.0.queue.get().is_some()
            && !self.0.stop.is_cancelled()
            && lock(&self.0.task)
                .as_ref()
                .is_some_and(|task| !task.is_finished())
    }

    /// Let the job that runs finish, and end every job still queued. Idempotent.
    pub fn stop(&self) {
        self.0.stop.cancel();
    }
}

async fn consume(mut rx: mpsc::UnboundedReceiver<Job>, stop: Cancel) {
    loop {
        let job = tokio::select! {
            biased;
            () = stop.cancelled() => break,
            job = rx.recv() => job,
        };
        match job {
            Some(job) => job.await,
            None => break,
        }
    }
    // a job dropped unrun drops its reply sender: its caller reads the end
    rx.close();
    while rx.try_recv().is_ok() {}
}
