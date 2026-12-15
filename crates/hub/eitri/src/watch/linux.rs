//! The owner on Linux and Android: one inotify instance, one reader thread, one table.
//!
//! The table (`State`) is the only truth of what is watched. It is written under its one lock by `add` and `remove` and
//! by whoever reads the instance (a folder made in a recursive watch, a watch the kernel dropped). The reader thread
//! waits for the descriptor with no lock held, so an `add` never waits for an event; it reads the queue under the lock,
//! and a subscriber's function runs after the lock is released (`deliver`), in the order of the events.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};

use inotify::{EventMask, Inotify, WatchDescriptor, WatchMask, Watches};

use super::{Event, Kinds, Sub, Tell, refused};

/// A watched path: the kernel's watch, and who listens to it.
struct Dir {
    wd: WatchDescriptor,
    path: PathBuf,
    subs: BTreeSet<u64>,
}

struct Listener {
    sub: Sub,
    /// The watch ids of the folders it listens to.
    dirs: BTreeSet<i32>,
}

struct State {
    /// The instance. Its descriptor is non-blocking; whoever holds the table's lock reads it ([`State::pump`]).
    ino: Inotify,
    buf: Vec<u8>,
    /// The tellings taken and not yet run, in the order of the events; [`deliver`] runs them.
    pending: VecDeque<Tell>,
    /// Whether a thread is running the tellings of `pending`.
    delivering: bool,
    /// Told each time the queue runs empty ([`flush`] waits on it, with this lock).
    idle: Arc<Condvar>,
    watches: Watches,
    next: u64,
    subs: BTreeMap<u64, Listener>,
    dirs: BTreeMap<i32, Dir>,
}

/// One change as the reader got it.
struct Raw {
    wd: i32,
    mask: EventMask,
    cookie: u32,
    name: Option<PathBuf>,
}

pub(super) struct Owner {
    state: Arc<Mutex<State>>,
}

fn mask_of(k: Kinds) -> WatchMask {
    let table = [
        (Kinds::CREATE, WatchMask::CREATE),
        (Kinds::MODIFY, WatchMask::MODIFY),
        (Kinds::CLOSE_WRITE, WatchMask::CLOSE_WRITE),
        (Kinds::MOVED_IN, WatchMask::MOVED_TO),
        (Kinds::MOVED_OUT, WatchMask::MOVED_FROM),
        (Kinds::REMOVE, WatchMask::DELETE),
        // the watched path is gone from where it was: deleted or moved
        (
            Kinds::REMOVE_SELF,
            WatchMask::DELETE_SELF.union(WatchMask::MOVE_SELF),
        ),
        (Kinds::ATTRIB, WatchMask::ATTRIB),
    ];
    table
        .into_iter()
        .filter(|(kind, _)| k.intersects(*kind))
        .fold(WatchMask::empty(), |m, (_, w)| m | w)
}

fn kinds_of(m: EventMask) -> Kinds {
    let table = [
        (EventMask::CREATE, Kinds::CREATE),
        (EventMask::MODIFY, Kinds::MODIFY),
        (EventMask::CLOSE_WRITE, Kinds::CLOSE_WRITE),
        (EventMask::MOVED_TO, Kinds::MOVED_IN),
        (EventMask::MOVED_FROM, Kinds::MOVED_OUT),
        (EventMask::DELETE, Kinds::REMOVE),
        (
            EventMask::DELETE_SELF.union(EventMask::MOVE_SELF),
            Kinds::REMOVE_SELF,
        ),
        (EventMask::ATTRIB, Kinds::ATTRIB),
        (EventMask::Q_OVERFLOW, Kinds::OVERFLOW),
    ];
    table
        .into_iter()
        .filter(|(e, _)| m.intersects(*e))
        .fold(Kinds::NONE, |k, (_, kind)| k | kind)
}

impl State {
    /// What the kernel must report for a folder that SUBS listen to: their kinds, and for a recursive one the new
    /// entries, whose folders it watches too.
    fn mask(&self, subs: &BTreeSet<u64>) -> WatchMask {
        subs.iter()
            .filter_map(|id| self.subs.get(id))
            .fold(WatchMask::empty(), |m, l| {
                let grow = if l.sub.recursive {
                    WatchMask::CREATE | WatchMask::MOVED_TO
                } else {
                    WatchMask::empty()
                };
                m | mask_of(l.sub.kinds) | grow
            })
    }

    /// Makes subscriber ID a listener of the folder or file PATH (one watch on it, whoever else listens).
    fn join(&mut self, id: u64, path: &Path) -> io::Result<()> {
        let mut subs: BTreeSet<u64> = BTreeSet::from([id]);
        // the same path watched already: the kernel gives the same descriptor, and the mask is the union
        if let Some(d) = self.dirs.values().find(|d| d.path == path) {
            subs.extend(d.subs.iter().copied());
        }
        let mask = self.mask(&subs);
        let wd = self.watches.add(path, mask)?;
        let key = wd.get_watch_descriptor_id();
        let dir = self.dirs.entry(key).or_insert_with(|| Dir {
            wd,
            path: path.to_path_buf(),
            subs: BTreeSet::new(),
        });
        dir.subs.insert(id);
        if let Some(l) = self.subs.get_mut(&id) {
            l.dirs.insert(key);
        }
        Ok(())
    }

    /// Joins ID to DIR and, for a recursive subscriber, to every folder under it. With TOLD, a create for each entry found
    /// (a folder made while its watch was not yet there) is added to it.
    fn join_tree(
        &mut self,
        id: u64,
        dir: &Path,
        mut told: Option<&mut Vec<Tell>>,
    ) -> io::Result<()> {
        self.join(id, dir)?;
        let Ok(entries) = std::fs::read_dir(dir) else {
            return Ok(());
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let is_dir = entry.file_type().is_ok_and(|t| t.is_dir());
            if let Some(out) = told.as_deref_mut()
                && let Some(l) = self.subs.get(&id)
            {
                l.sub.hear(
                    Event {
                        path: path.clone(),
                        kinds: Kinds::CREATE,
                        is_dir,
                        ..Event::default()
                    },
                    out,
                );
            }
            if is_dir {
                // a folder gone while we look is no error
                match self.join_tree(id, &path, told.as_deref_mut()) {
                    Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
                    _ => {}
                }
            }
        }
        Ok(())
    }

    /// Takes subscriber ID out of every folder it listens to; a folder nobody listens to loses its watch.
    fn leave(&mut self, id: u64) {
        let Some(l) = self.subs.remove(&id) else {
            return;
        };
        for key in l.dirs {
            let Some(dir) = self.dirs.get_mut(&key) else {
                continue;
            };
            dir.subs.remove(&id);
            if dir.subs.is_empty() {
                if let Some(dir) = self.dirs.remove(&key)
                    && let Err(e) = self.watches.remove(dir.wd)
                {
                    // the kernel dropped it already (the folder is gone)
                    tracing::debug!(error = %e, "a watch was gone already");
                }
            } else {
                let subs = dir.subs.clone();
                let (path, wd) = (dir.path.clone(), dir.wd.clone());
                let mask = self.mask(&subs);
                if let Err(e) = self.watches.add(&path, mask) {
                    tracing::debug!(error = %e, ?wd, "a watch's mask was not narrowed");
                }
            }
        }
    }

    /// Takes every event the kernel has queued now and adds the tellings to OUT. An error is the end of the instance.
    fn pump(&mut self, out: &mut Vec<Tell>) -> io::Result<()> {
        loop {
            let batch: Vec<Raw> = match self.ino.read_events(&mut self.buf) {
                Ok(events) => events
                    .map(|e| Raw {
                        wd: e.wd.get_watch_descriptor_id(),
                        mask: e.mask,
                        cookie: e.cookie,
                        name: e.name.map(PathBuf::from),
                    })
                    .collect(),
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(()),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            };
            if batch.is_empty() {
                return Ok(());
            }
            for raw in batch {
                self.dispatch(raw, out);
            }
        }
    }

    /// Adds the telling of one change to OUT for each subscriber that asked for it, and grows the watches of a recursive
    /// one.
    fn dispatch(&mut self, raw: Raw, out: &mut Vec<Tell>) {
        if raw.mask.contains(EventMask::Q_OVERFLOW) {
            for l in self.subs.values() {
                l.sub.lost(out);
            }
            return;
        }
        let Some(dir) = self.dirs.get(&raw.wd) else {
            return;
        };
        if raw.mask.contains(EventMask::IGNORED) {
            // the kernel ended this watch (the folder is gone, or it was removed)
            self.dirs.remove(&raw.wd);
            return;
        }
        let path = match &raw.name {
            Some(n) => dir.path.join(n),
            None => dir.path.clone(),
        };
        let kinds = kinds_of(raw.mask);
        let cookie = (raw.cookie != 0).then_some(raw.cookie);
        let listeners: Vec<u64> = dir.subs.iter().copied().collect();
        for id in &listeners {
            if let Some(l) = self.subs.get(id) {
                l.sub.hear(
                    Event {
                        path: path.clone(),
                        kinds,
                        cookie,
                        is_dir: raw.mask.contains(EventMask::ISDIR),
                    },
                    out,
                );
            }
        }
        let made_folder = raw.mask.contains(EventMask::ISDIR)
            && raw.mask.intersects(EventMask::CREATE | EventMask::MOVED_TO);
        if made_folder {
            for id in listeners {
                if self.subs.get(&id).is_some_and(|l| l.sub.recursive)
                    && let Err(e) = self.join_tree(id, &path, Some(&mut *out))
                {
                    tracing::debug!(error = %e, folder = %path.display(), "a new folder was not watched");
                }
            }
        }
    }
}

impl Owner {
    /// The one instance, and the thread that reads it.
    pub(super) fn start() -> villa::Result<Owner> {
        let ino = Inotify::init().map_err(|e| refused(Path::new("(the instance)"), e))?;
        let fd = std::os::fd::AsRawFd::as_raw_fd(&ino);
        let state = Arc::new(Mutex::new(State {
            watches: ino.watches(),
            ino,
            buf: vec![0u8; 16 * 1024],
            pending: VecDeque::new(),
            delivering: false,
            idle: Arc::new(Condvar::new()),
            next: 1,
            subs: BTreeMap::new(),
            dirs: BTreeMap::new(),
        }));
        let reader = state.clone();
        saman::spawn_thread("eitri-watch", move |_b| read_loop(fd, &reader))?;
        Ok(Owner { state })
    }

    /// Takes the events the kernel has queued now ([`super::Watch::sync`]).
    pub(super) fn sync(&self) {
        if let Err(e) = pump(&self.state) {
            tracing::debug!(error = %e, "the file-watch queue could not be read");
        }
    }

    /// [`Owner::sync`], and waits until the functions of the events taken so far have run ([`super::Watch::flush`]).
    pub(super) fn flush(&self) {
        if let Err(e) = flush(&self.state) {
            tracing::debug!(error = %e, "the file-watch queue could not be read");
        }
    }

    /// Adds SUB; its id is for [`Owner::remove`].
    pub(super) fn add(&self, sub: Sub) -> villa::Result<u64> {
        let mut st = saman::lock(&self.state);
        let id = st.next;
        st.next += 1;
        let (root, recursive) = (sub.root.clone(), sub.recursive);
        st.subs.insert(
            id,
            Listener {
                sub,
                dirs: BTreeSet::new(),
            },
        );
        let joined = if recursive {
            st.join_tree(id, &root, None)
        } else {
            st.join(id, &root)
        };
        if let Err(e) = joined {
            st.leave(id);
            return Err(refused(&root, e));
        }
        Ok(id)
    }

    pub(super) fn remove(&self, id: u64) {
        saman::lock(&self.state).leave(id);
    }
}

/// The reader: it blocks on the instance and wakes on a change only.
fn read_loop(fd: i32, state: &Mutex<State>) {
    loop {
        let mut p = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: one valid pollfd, the count is 1; the timeout -1 waits for an event (no timer). FD is the descriptor of
        // the instance in STATE, which this thread keeps alive.
        let n = unsafe { libc::poll(&mut p, 1, -1) };
        if n < 0 && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
            continue;
        }
        let pumped = pump(state);
        if let Err(e) = pumped {
            tracing::error!(error = %e, "the file-watch reader ended; the watchers look again");
            let mut out = Vec::new();
            {
                let mut st = saman::lock(state);
                st.subs.values().for_each(|l| l.sub.lost(&mut out));
                st.pending.extend(out);
            }
            super::forget();
            deliver(state);
            return;
        }
    }
}

/// Takes the queued events and runs their tellings, in the order the kernel made the events. The table's lock is
/// released before a subscriber's function runs (it may take a lock of its own).
fn pump(state: &Mutex<State>) -> io::Result<()> {
    let mut out = Vec::new();
    let pumped = {
        let mut st = saman::lock(state);
        let pumped = st.pump(&mut out);
        st.pending.extend(out);
        pumped
    };
    deliver(state);
    pumped
}

/// Runs the queued tellings. One thread delivers at a time (the one that finds the queue idle); another that took events
/// meanwhile leaves its tellings in the queue for it, so the order of the events is the order of the tellings, and no
/// thread waits for another.
fn deliver(state: &Mutex<State>) {
    /// Clears the flag if the deliverer ends by a panic in a subscriber's function (a clean end cleared it already).
    struct Panicked<'a>(Option<&'a Mutex<State>>);
    impl Drop for Panicked<'_> {
        fn drop(&mut self) {
            if let Some(state) = self.0 {
                saman::lock(state).delivering = false;
            }
        }
    }
    {
        let mut st = saman::lock(state);
        if st.delivering {
            return;
        }
        st.delivering = true;
    }
    let mut guard = Panicked(Some(state));
    let was = IN_TELLING.with(|c| c.replace(true));
    loop {
        let next = {
            let mut st = saman::lock(state);
            let next = st.pending.pop_front();
            if next.is_none() {
                // the queue is empty and the flag clears under one lock: a telling queued from now on finds it clear
                st.delivering = false;
                st.idle.notify_all();
            }
            next
        };
        match next {
            Some(t) => t.run(),
            None => {
                guard.0 = None;
                IN_TELLING.with(|c| c.set(was));
                return;
            }
        }
    }
}

thread_local! {
    /// Whether this thread is running a subscriber's function now (it must not wait for the queue to empty).
    static IN_TELLING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// [`pump`], then waits until every telling taken so far has run (not from inside a subscriber's function: that one is
/// one of them).
fn flush(state: &Mutex<State>) -> io::Result<()> {
    let pumped = pump(state);
    if IN_TELLING.with(std::cell::Cell::get) {
        return pumped;
    }
    let idle = saman::lock(state).idle.clone();
    let mut st = saman::lock(state);
    while st.delivering || !st.pending.is_empty() {
        if !st.delivering {
            drop(st);
            deliver(state);
            st = saman::lock(state);
            continue;
        }
        st = idle
            .wait(st)
            .unwrap_or_else(std::sync::PoisonError::into_inner);
    }
    pumped
}
