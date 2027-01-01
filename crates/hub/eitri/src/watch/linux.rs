//! The owner on Linux and Android: one inotify instance, one reader thread, one table.
//!
//! The table (`State`) is the only truth of what is watched. It is written under its one lock by `add` and `remove` and
//! by whoever reads the instance (a folder made in a recursive watch, a watch the kernel dropped). The reader thread
//! waits for the descriptor with no lock held, so an `add` never waits for an event; it reads the queue under the lock,
//! and a subscriber's function runs after the lock is released (`deliver`), in the order of the events.
//!
//! The call that puts a watch on a path looks the path up, so a network folder that does not answer holds it. A watch of
//! one path (not a tree) makes that call with no lock held: every other watch, sync and drop goes on. A drop makes no
//! call that looks a path up.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};

use inotify::{EventMask, Inotify, WatchDescriptor, WatchMask, Watches};

use super::{Event, Kinds, Sub, Tell, door, refused};

/// The owner is gone (its reader failed): the next watch makes a new one. Only the inotify reader can fail so.
fn forget() {
    saman::lock(&door().owner).take();
}

/// A watched file or folder: the kernel's watch, and who listens to it. The kernel has one watch for each file or folder,
/// whatever path named it, so each listener keeps the path that it gave (a recursive one: the path that it joined).
struct Dir {
    wd: WatchDescriptor,
    subs: BTreeMap<u64, PathBuf>,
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
    /// The watches being put on a path now, with no lock held.
    adding: u32,
    /// How many watches were removed: a watch that was put while one was removed is put again.
    removed: u64,
    /// The events of watches that are not in the table, taken while one was being put.
    orphans: Vec<Raw>,
    /// A test's window: run once, with no lock held, between the kernel's answer for the path and the table's lock.
    #[cfg(test)]
    windows: BTreeMap<PathBuf, Box<dyn FnOnce() + Send>>,
}

/// The one call that looks a path up.
fn kernel_add(watches: &mut Watches, path: &Path, mask: WatchMask) -> io::Result<WatchDescriptor> {
    #[cfg(any(test, feature = "test-support"))]
    crate::fs::disk::gate(path);
    watches.add(path, mask)
}

/// The most events of watches that are not in the table yet that are kept while one is being made.
const ORPHANS: usize = 1024;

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
    /// What the kernel must report for subscriber ID: its kinds, and for a recursive one the new entries, whose folders it
    /// watches too. The kernel joins it to the mask of the same file or folder ([`WatchMask::MASK_ADD`]), so no other
    /// subscriber's kinds are lost, whatever path that one gave.
    fn mask(&self, id: u64) -> WatchMask {
        self.subs.get(&id).map_or(WatchMask::empty(), |l| {
            let grow = if l.sub.recursive {
                WatchMask::CREATE | WatchMask::MOVED_TO
            } else {
                WatchMask::empty()
            };
            mask_of(l.sub.kinds) | grow | WatchMask::MASK_ADD
        })
    }

    /// Makes subscriber ID a listener of the folder or file PATH (one watch on it, whoever else listens).
    fn join(&mut self, id: u64, path: &Path) -> io::Result<()> {
        let mask = self.mask(id);
        let wd = kernel_add(&mut self.watches, path, mask)?;
        self.enter(id, path, wd);
        Ok(())
    }

    /// Puts the watch WD of PATH in the table, with subscriber ID as a listener.
    fn enter(&mut self, id: u64, path: &Path, wd: WatchDescriptor) {
        let key = wd.get_watch_descriptor_id();
        let dir = self.dirs.entry(key).or_insert_with(|| Dir {
            wd,
            subs: BTreeMap::new(),
        });
        // the latest path wins: a folder that was moved in a tree is joined again under its new name
        dir.subs.insert(id, path.to_path_buf());
        if let Some(l) = self.subs.get_mut(&id) {
            l.dirs.insert(key);
        }
    }

    /// One watch of a path is put: the events that came for it before it was in the table are told.
    fn entered(&mut self, key: Option<i32>, out: &mut Vec<Tell>) {
        let orphans = std::mem::take(&mut self.orphans);
        self.adding -= 1;
        for raw in orphans {
            if Some(raw.wd) == key {
                self.dispatch(raw, out);
            } else if self.adding > 0 {
                self.orphans.push(raw);
            }
        }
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
            // a folder that others listen to keeps its mask: a narrower one would look the path up again, and
            // each subscriber hears only the kinds it asked for
            if dir.subs.is_empty()
                && let Some(dir) = self.dirs.remove(&key)
            {
                self.removed += 1;
                if let Err(e) = self.watches.remove(dir.wd) {
                    // the kernel dropped it already (the folder is gone)
                    tracing::debug!(error = %e, "a watch was gone already");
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
            if self.adding > 0 && self.orphans.len() < ORPHANS {
                self.orphans.push(raw);
            }
            return;
        };
        if raw.mask.contains(EventMask::IGNORED) {
            // the kernel ended this watch (the folder is gone, or it was removed); a watch that is being put may be it
            self.dirs.remove(&raw.wd);
            self.removed += 1;
            return;
        }
        // each listener hears the change under its own path
        let listeners: Vec<(u64, PathBuf)> = dir
            .subs
            .iter()
            .map(|(id, path)| {
                let path = match &raw.name {
                    Some(n) => path.join(n),
                    None => path.clone(),
                };
                (*id, path)
            })
            .collect();
        let kinds = kinds_of(raw.mask);
        let cookie = (raw.cookie != 0).then_some(raw.cookie);
        for (id, path) in &listeners {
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
            for (id, path) in listeners {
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
            adding: 0,
            removed: 0,
            orphans: Vec::new(),
            #[cfg(test)]
            windows: BTreeMap::new(),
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
        if recursive {
            if let Err(e) = st.join_tree(id, &root, None) {
                st.leave(id);
                return Err(refused(&root, e));
            }
            return Ok(id);
        }
        let mask = st.mask(id);
        let mut watches = st.watches.clone();
        st.adding += 1;
        loop {
            let removed = st.removed;
            drop(st);
            let added = kernel_add(&mut watches, &root, mask);
            st = saman::lock(&self.state);
            #[cfg(test)]
            if let Some(window) = st.windows.remove(&root) {
                drop(st);
                window();
                st = saman::lock(&self.state);
            }
            let wd = match added {
                Ok(wd) => wd,
                Err(e) => {
                    let mut out = Vec::new();
                    st.entered(None, &mut out);
                    st.pending.extend(out);
                    st.leave(id);
                    drop(st);
                    deliver(&self.state);
                    return Err(refused(&root, e));
                }
            };
            if st.removed != removed {
                // the watch may be the one that was removed meanwhile
                continue;
            }
            let key = wd.get_watch_descriptor_id();
            st.enter(id, &root, wd);
            let mut out = Vec::new();
            st.entered(Some(key), &mut out);
            st.pending.extend(out);
            drop(st);
            deliver(&self.state);
            return Ok(id);
        }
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
            forget();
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

#[cfg(test)]
mod tests {
    use super::super::{Event, Kinds, Spec, Watch, watch};
    use std::path::{Path, PathBuf};
    use std::sync::mpsc::{self, Receiver};
    use std::time::Duration;

    fn spec(path: &Path) -> Spec {
        Spec {
            path: path.to_path_buf(),
            kinds: Kinds::CHANGES,
            recursive: false,
        }
    }

    /// A folder that does not answer holds the call that puts its watch: no other watch may wait for it.
    #[test]
    fn a_watch_that_is_being_put_holds_no_other_sync_or_drop() {
        let slow_dir = tempfile::tempdir().expect("a folder");
        let quick_dir = tempfile::tempdir().expect("a folder");
        let (quick, _events) = watch(spec(quick_dir.path())).expect("a watch");
        let slow = crate::fs::disk::slow(slow_dir.path());
        let held = spec(slow_dir.path());
        let adding = saman::spawn_thread("test:slow-watch", move |_b| watch(held).map(drop))
            .expect("a thread");
        slow.reached();
        let (done, was_done) = mpsc::channel();
        let other = saman::spawn_thread("test:other-watch", move |_b| {
            quick.sync();
            drop(quick);
            saman::delivered(done.send(()), "the test");
        })
        .expect("a thread");
        let in_time = saman::entry(|b| saman::recv_timeout(b, &was_done, Duration::from_secs(10)))
            .expect("entry");
        slow.release();
        in_time.expect("a sync and a drop waited for the watch that was being put");
        saman::entry(|b| {
            for thread in [saman::join(b, adding).map(drop), saman::join(b, other)] {
                thread.expect("the thread ends");
            }
        })
        .expect("entry");
    }

    /// The paths of the changes that W has heard so far.
    fn heard(w: &Watch, events: &Receiver<Event>) -> Vec<PathBuf> {
        w.flush();
        std::iter::from_fn(|| events.try_recv().ok())
            .map(|e| e.path)
            .collect()
    }

    /// RUN runs inside the next watch of PATH, after the kernel's answer and before the watch is in the table.
    fn in_the_window(path: &Path, run: impl FnOnce() + Send + 'static) {
        let owner = super::super::owner().expect("the owner");
        saman::lock(&owner.state)
            .windows
            .insert(path.to_path_buf(), Box::new(run));
    }

    fn write(path: &Path) {
        saman::entry(|b| crate::fs::write(b, path, "x"))
            .expect("entry")
            .expect("the file is written");
    }

    #[test]
    fn a_folder_watched_through_a_link_and_directly_tells_each_under_its_own_path() {
        let dir = tempfile::tempdir().expect("a folder");
        let (real, link) = (dir.path().join("real"), dir.path().join("link"));
        saman::entry(|b| {
            crate::fs::create_dir(b, &real)?;
            crate::fs::symlink(b, &real, &link)
        })
        .expect("entry")
        .expect("a folder and a link to it");
        let (by_link, link_events) = watch(spec(&link)).expect("a watch");
        let (by_name, name_events) = watch(spec(&real)).expect("a watch");
        write(&real.join("x"));
        let under_link = heard(&by_link, &link_events);
        let under_name = heard(&by_name, &name_events);
        assert!(under_link.contains(&link.join("x")), "{under_link:?}");
        assert!(under_name.contains(&real.join("x")), "{under_name:?}");
        assert!(
            under_link.iter().all(|p| p.starts_with(&link)),
            "{under_link:?}"
        );
        assert!(
            under_name.iter().all(|p| p.starts_with(&real)),
            "{under_name:?}"
        );
    }

    /// Changes that come before the watch is in the table are told too.
    #[test]
    fn a_change_made_while_a_watch_is_put_is_heard() {
        let dir = tempfile::tempdir().expect("a folder");
        let other_dir = tempfile::tempdir().expect("a folder");
        let (other, _events) = watch(spec(other_dir.path())).expect("a watch");
        let file = dir.path().join("x");
        let made = file.clone();
        in_the_window(dir.path(), move || {
            write(&made);
            other.sync();
        });
        let (w, events) = watch(spec(dir.path())).expect("a watch");
        let paths = heard(&w, &events);
        assert!(paths.contains(&file), "{paths:?}");
    }

    /// The other watch of the same folder is dropped between the kernel's answer and the table's lock: the kernel's watch
    /// is gone with it, so it is put again.
    #[test]
    fn a_watch_removed_while_the_same_folder_is_added_is_put_again() {
        let dir = tempfile::tempdir().expect("a folder");
        let (first, _events) = watch(spec(dir.path())).expect("a watch");
        in_the_window(dir.path(), move || drop(first));
        let (w, events) = watch(spec(dir.path())).expect("a watch");
        write(&dir.path().join("x"));
        let paths = heard(&w, &events);
        assert!(paths.contains(&dir.path().join("x")), "{paths:?}");
    }

    /// The folder is removed and made again in the same window: the kernel ends the watch by itself.
    #[test]
    fn a_folder_made_again_while_it_is_added_is_watched() {
        let dir = tempfile::tempdir().expect("a folder");
        let watched = dir.path().join("w");
        saman::entry(|b| crate::fs::create_dir(b, &watched))
            .expect("entry")
            .expect("a folder");
        let (first, _events) = watch(spec(&watched)).expect("a watch");
        let again = watched.clone();
        in_the_window(&watched, move || {
            saman::entry(|b| {
                crate::fs::remove_dir(b, &again)?;
                crate::fs::create_dir(b, &again)
            })
            .expect("entry")
            .expect("the folder is made again");
            first.sync();
        });
        let (w, events) = watch(spec(&watched)).expect("a watch");
        write(&watched.join("x"));
        let paths = heard(&w, &events);
        assert!(paths.contains(&watched.join("x")), "{paths:?}");
    }
}
