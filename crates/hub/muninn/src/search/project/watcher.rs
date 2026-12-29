//! The project's watcher: its stream, the main checkout's join, the trees that join it, the tap and the tasks the project
//! owns.

use super::*;

/// How many cookies later one that no query took is forgotten: far more than the queries that wait at the same time.
const UNTAKEN_COOKIES: u64 = 1024;

/// Test-hooks: an event that a reader has from its watcher, until everybody who waits for it is woken. The reader is a
/// thread, no task of the clock, and it wakes the waiters one after the other: without this a barrier can end when a test
/// was woken and the driver was not. One count for every project of the process, as the clock keeps one count for a name.
#[cfg(feature = "test-hooks")]
struct OnItsWay;

#[cfg(feature = "test-hooks")]
static ON_THEIR_WAY: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

#[cfg(feature = "test-hooks")]
impl OnItsWay {
    fn begin() -> OnItsWay {
        ON_THEIR_WAY.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        OnItsWay
    }

    fn count() -> usize {
        ON_THEIR_WAY.load(std::sync::atomic::Ordering::SeqCst)
    }
}

#[cfg(feature = "test-hooks")]
impl Drop for OnItsWay {
    fn drop(&mut self) {
        ON_THEIR_WAY.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

impl Inner {
    /// The main checkout asks for its watch again when it lost it, as a job of its own: the watcher walks the checkout, so a
    /// query does not wait for it. With no watcher, or with its watch on, nothing happens.
    pub(super) fn join_main_soon(self: &Arc<Self>) {
        if self.watcher().is_none() || !self.tracks.may_join(hrafn::MAIN_TREE) {
            return;
        }
        let me = self.clone();
        self.job(clock::spawn(
            "search:join",
            async move { me.join_main().await },
        ));
    }

    async fn join_main(&self) {
        let Some(w) = self.watcher() else { return };
        let Some(join) = self.tracks.join(hrafn::MAIN_TREE) else {
            return;
        };
        let (base, main) = (self.base.clone(), self.root.clone());
        let added = clock::blocking(move |b| w.add_tree(b, main_spec(b, &base, &main)))
            .await
            .unwrap_or_else(|e| Err(hrafn::AddError::Other(e.to_string())));
        if let Err(e) = &added {
            tracing::warn!("search: {} runs unwatched: {e}", self.root.display());
        }
        join.ended(added.is_ok());
        self.arrived.send_modify(|n| *n += 1);
    }

    /// Test-hooks: the place between an event in the project's queue and the wake for it ([`Project::hold_wake`]).
    #[cfg(feature = "test-hooks")]
    fn wake_hook(&self, b: &saman::Blocking) {
        let hold = saman::lock(&self.wake_hold).take();
        if let Some((at, go)) = hold {
            saman::delivered(at.send(()), "the reader is at the hold");
            // a test that ended lets it go too
            if saman::recv(b, &go).is_err() {
                tracing::debug!("search: the test let its hold go");
            }
        }
    }
}

impl Project {
    /// The watcher W serves the project from now on; the caller has joined the main checkout to it (or set its error).
    /// Nothing of before is in its events, so the main checkout's record begins with a doubt, and the driver lists once.
    pub fn watch(&self, b2: &saman::Blocking, w: Arc<hrafn::ProjectWatch>) {
        #[cfg(feature = "test-hooks")]
        clock::outside("search:events", OnItsWay::count);
        let rx = hrafn::Watch::events(&*w);
        let runs = saman::lock(&hrafn::Watch::shared_state(&*w))
            .error
            .is_none();
        match self.inner.tracks.join(hrafn::MAIN_TREE) {
            Some(join) => join.ended(runs),
            // another watcher than the one before: its events begin now too
            None => self
                .inner
                .tracks
                .doubt(hrafn::MAIN_TREE, track::Doubt::Joined),
        }
        // the watcher's stream is read by one thread that owns the blocking read; each event is pushed to the project
        // and wakes whoever waits on [`Inner::arrived`]. It blocks on the stream with no clock and ends with it:
        // [`Project::close`] ends the watcher ([`hrafn::Watch::end`] drops the stream's sender), and a watcher that
        // keeps its sender (a test's) ends the thread at its next event, which finds the project ended. The thread is
        // not joined: it holds the project only for the length of one event.
        let weak = Arc::downgrade(&self.inner);
        // the thread says it runs (its name is set inside it): `watch` returns once the reader reads
        let (started, running) = std::sync::mpsc::channel::<()>();
        match saman::spawn_thread("search:watch", move |b| {
            saman::delivered(started.send(()), "the watcher's reader runs");
            loop {
                let Ok(ev) = saman::recv(b, &rx) else { return };
                #[cfg(feature = "test-hooks")]
                let _on_its_way = OnItsWay::begin();
                let Some(inner) = weak.upgrade() else { return };
                if inner.ending.load(std::sync::atomic::Ordering::Acquire) {
                    return;
                }
                match ev {
                    // a cookie is a proof for the gate that asked: kept apart, so that no step that takes the events
                    // meanwhile can lose it. Every event before it is in the record by now
                    WatchEvent::Cookie { tree, id } => {
                        inner.tracks.proof_came(&tree);
                        let mut cookies = saman::lock(&inner.cookies);
                        // one whose query stopped waiting is taken by nobody
                        cookies.retain(|(key, old)| *key != tree || old + UNTAKEN_COOKIES > id);
                        cookies.insert((tree, id));
                    }
                    ev => {
                        if let WatchEvent::Lost { tree, why } = &ev {
                            tracing::warn!("search: the watcher lost worktree {tree}: {why}");
                        }
                        inner.tracks.push(ev);
                    }
                }
                #[cfg(feature = "test-hooks")]
                inner.wake_hook(b);
                inner.arrived.send_modify(|n| *n += 1);
            }
        }) {
            // the handle is let go: the thread ends with its stream, never by a join
            Ok(_) => {
                // a thread that ended before it said so (a panic at its start) leaves the channel closed: no wait
                if saman::recv(b2, &running).is_err() {
                    tracing::warn!("search: the watcher's reader ended before it ran");
                }
            }
            Err(e) => tracing::warn!(
                "search: the watcher of {} is not read: {e}",
                self.inner.root.display()
            ),
        }
        *saman::lock(&self.inner.watcher) = Some(w);
        // the driver takes the join
        self.inner.arrived.send_modify(|n| *n += 1);
        let budget = eitri::fs::read_to_string(b2, MAX_USER_WATCHES)
            .ok()
            .and_then(|t| t.trim().parse::<usize>().ok())
            .map(|n| n / 2);
        *saman::lock(&self.inner.watch_budget) = budget;
    }

    /// The base checkout as the watcher's main tree: what [`Project::watch`]'s caller joins to the watcher first (blocking:
    /// it reads git's files).
    pub fn main_tree(&self, b: &saman::Blocking) -> hrafn::TreeSpec {
        main_spec(b, &self.inner.base, &self.inner.root)
    }

    /// TASK is the project's own for its whole life: [`Project::close`] ends it and waits for it.
    pub fn own_task(&self, task: crate::clock::Spawned<()>) {
        let mut o = saman::lock(&self.inner.owned);
        o.retain(|t| !t.is_finished());
        o.push(task);
    }

    /// Another tree of this project (a worktree) joins the project's one watcher; its events are tagged with
    /// its key. Blocking: it walks the tree and runs git.
    pub fn add_tree(
        &self,
        b: &saman::Blocking,
        spec: hrafn::TreeSpec,
    ) -> Result<(), hrafn::AddError> {
        let w = {
            let h = saman::lock(&self.inner.watcher);
            h.clone()
        };
        match w {
            Some(w) => w.add_tree(b, spec),
            None => Err(hrafn::AddError::Other("the project has no watcher".into())),
        }
    }

    /// The project's watcher watches the branch BRANCH by its ref (`WatchEvent::Ref` on each move, whatever tree is on
    /// it).  Nothing without a watcher.
    pub fn watch_ref(&self, b: &saman::Blocking, branch: &str) {
        let w = {
            let h = saman::lock(&self.inner.watcher);
            h.clone()
        };
        if let Some(w) = w {
            w.watch_ref(b, branch);
        }
    }

    /// A second reader of the watcher's events from now on (one watcher per project): every event a step takes is
    /// copied to it.  Dropping the receiver ends the tap.
    pub fn tap(&self) -> Receiver<WatchEvent> {
        let (tx, rx) = std::sync::mpsc::channel();
        {
            let mut t = saman::lock(&self.inner.taps);
            t.push(tx);
        }
        rx
    }
}
