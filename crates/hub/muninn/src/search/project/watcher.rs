//! The project's watcher: its stream, the trees that join it, the tap and the tasks and threads the project owns.

use super::*;

impl Project {
    /// The watcher's events from now on; `tick` feeds them to the settle core, and tier 2 takes them while it waits. A
    /// tier 2 already waiting with no watcher waits for a wake alone (no timer), so the watcher wakes it: it looks
    /// again and settles the saves from now on.
    pub fn watch(&self, b2: &saman::Blocking, w: Arc<hrafn::ProjectWatch>) {
        let rx = hrafn::Watch::events(&*w);
        {
            let mut e = saman::lock(&self.inner.events);
            *e = Some(Vec::new());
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
                let Some(inner) = weak.upgrade() else { return };
                if inner.ending.load(std::sync::atomic::Ordering::Acquire) {
                    return;
                }
                match ev {
                    // a cookie is a proof for the gate that asked: kept apart, so that no pass that takes the events
                    // meanwhile can lose it
                    WatchEvent::Cookie { tree, id } => {
                        saman::lock(&inner.cookies).insert((tree, id));
                    }
                    // a loss is never dropped with a full queue: the tree's flag depends on it
                    WatchEvent::Lost { tree, why } => {
                        tracing::warn!("search: the watcher lost worktree {tree}: {why}");
                        saman::lock(&inner.lost).insert(tree);
                    }
                    ev => {
                        let mut held = saman::lock(&inner.events);
                        events::push_event(held.get_or_insert_with(Vec::new), ev);
                    }
                }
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
        self.inner.wake.notify_one();
        {
            let mut h = saman::lock(&self.inner.watcher);
            *h = Some(w);
        }
        let budget = eitri::fs::read_to_string(b2, MAX_USER_WATCHES)
            .ok()
            .and_then(|t| t.trim().parse::<usize>().ok())
            .map(|n| n / 2);
        *saman::lock(&self.inner.watch_budget) = budget;
    }

    /// TASK is the project's own for its whole life: [`Project::close`] ends it and waits for it.
    pub fn own_task(&self, task: crate::clock::Spawned<()>) {
        let mut o = saman::lock(&self.inner.owned);
        o.retain(|t| !t.is_finished());
        o.push(task);
    }

    /// THREAD is the project's own: [`Project::close`] joins it, so it must end when the project closes (a channel it
    /// reads closes then, or it looks at the project's end).
    pub fn own_thread(&self, thread: std::thread::JoinHandle<()>) {
        saman::lock(&self.inner.threads).push(thread);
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

    /// A second reader of the watcher's events from now on (one watcher per project): every event `tick` takes is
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
