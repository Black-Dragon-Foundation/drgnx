//! The folders a connection watches for the Explorer (`explorer/list` with `watch`).
//!
//! One owner: [`Dirs`] holds, per connection, the set of watched folders, one `notify` watcher and one thread; every
//! change of the set goes through [`Dirs::set`] (one writer), and the watcher watches exactly the set. A connection has
//! an entry exactly while it watches a folder: the last folder taken off, or [`Dirs::gone`], ends the thread and the
//! watcher. The hub keeps nothing across a restart: a connection comes back by listing its open folders again.
//!
//! The thread hears the watcher, waits until a burst of changes settles, then tells the connection each watched
//! folder that changed, once. The editor lists the folder again.

use super::{Tell, invalid};
use notify::event::ModifyKind;
use notify::{EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use runstav::wire::Error;
use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// A burst of changes is told once no change came for this long ...
const SETTLE: Duration = Duration::from_millis(30);
/// ... or this long after its first change, whichever comes first.
const SETTLE_MAX: Duration = Duration::from_millis(100);

/// What the watcher's thread hears.
enum Heard {
    Changed(Vec<PathBuf>),
    /// The watcher lost events: every watched folder may have changed.
    Rescan,
    Stop,
}

/// A connection's watch: what it watches now.
struct Inner {
    watcher: RecommendedWatcher,
    dirs: HashSet<PathBuf>,
    /// A folder's true name where it differs from the name it was asked by (a link above it; macOS reports true names).
    aliases: HashMap<PathBuf, PathBuf>,
}

struct Conn {
    inner: Arc<Mutex<Inner>>,
    stop: Sender<Heard>,
}

/// The folders each connection watches.
#[derive(Default)]
pub(crate) struct Dirs {
    conns: Mutex<BTreeMap<u64, Conn>>,
}

/// A watcher sending what it sees to TX. A change of a file's data is not sent: the listing shows names only.
fn watcher(tx: Sender<Heard>) -> Option<RecommendedWatcher> {
    notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
        let heard = match res {
            Ok(ev) if ev.need_rescan() => Heard::Rescan,
            Ok(ev) => match ev.kind {
                EventKind::Create(_)
                | EventKind::Remove(_)
                | EventKind::Modify(ModifyKind::Name(_) | ModifyKind::Any | ModifyKind::Other) => {
                    Heard::Changed(ev.paths)
                }
                _ => return,
            },
            Err(_) => Heard::Rescan,
        };
        annall::done(tx.send(heard), "tx send");
    })
    .ok()
}

impl Dirs {
    /// CONN watches DIR from now (ON), or no longer does. A folder that cannot be watched is an error and stays out.
    pub(crate) fn set(&self, conn: u64, dir: PathBuf, on: bool, tell: &Tell) -> Result<(), Error> {
        let mut conns = saman::lock(&self.conns);
        let c = match conns.entry(conn) {
            Entry::Occupied(o) => o.into_mut(),
            Entry::Vacant(_) if !on => return Ok(()),
            Entry::Vacant(v) => v.insert(start(tell)?),
        };
        let (result, empty) = {
            let mut g = saman::lock(&c.inner);
            let result = if on {
                add(&mut g, dir)
            } else {
                remove(&mut g, &dir);
                Ok(())
            };
            (result, g.dirs.is_empty())
        };
        if empty && let Some(c) = conns.remove(&conn) {
            annall::done(c.stop.send(Heard::Stop), "tx send");
        }
        result
    }

    /// CONN is gone: its watch ends.
    pub(crate) fn gone(&self, conn: u64) {
        if let Some(c) = saman::lock(&self.conns).remove(&conn) {
            annall::done(c.stop.send(Heard::Stop), "tx send");
        }
    }

    /// The folders CONN watches.
    #[cfg(test)]
    pub(super) fn watched(&self, conn: u64) -> Vec<PathBuf> {
        saman::lock(&self.conns)
            .get(&conn)
            .map(|c| saman::lock(&c.inner).dirs.iter().cloned().collect())
            .unwrap_or_default()
    }

    /// How many connections have a watch.
    #[cfg(test)]
    pub(super) fn conns(&self) -> usize {
        saman::lock(&self.conns).len()
    }
}

/// A connection's first watch: its watcher and the thread that tells.
fn start(tell: &Tell) -> Result<Conn, Error> {
    let (tx, rx) = channel();
    let Some(watcher) = watcher(tx.clone()) else {
        return Err(invalid("watch", "the file watcher cannot start"));
    };
    let inner = Arc::new(Mutex::new(Inner {
        watcher,
        dirs: HashSet::new(),
        aliases: HashMap::new(),
    }));
    let (heard, tell) = (inner.clone(), tell.clone());
    saman::spawn_thread("explorer-watch", move || run(&rx, &heard, &tell))
        .map_err(|e| invalid("watch", e.message()))?;
    Ok(Conn { inner, stop: tx })
}

fn add(g: &mut Inner, dir: PathBuf) -> Result<(), Error> {
    if g.dirs.contains(&dir) {
        return Ok(());
    }
    g.watcher
        .watch(&dir, RecursiveMode::NonRecursive)
        .map_err(|e| invalid("dir", &format!("this folder cannot be watched: {e}")))?;
    if let Ok(true_name) = dir.canonicalize()
        && true_name != dir
    {
        g.aliases.insert(true_name, dir.clone());
    }
    g.dirs.insert(dir);
    Ok(())
}

fn remove(g: &mut Inner, dir: &Path) {
    if g.dirs.remove(dir) {
        annall::done(g.watcher.unwatch(dir), "explorer");
        g.aliases.retain(|_, listed| listed != dir);
    }
}

/// The folders a burst changed, by the names the connection asked with.
#[derive(Default)]
struct Burst {
    dirty: HashSet<PathBuf>,
    all: bool,
}

impl Burst {
    /// Take H into the burst; false when the thread is to end.
    fn hear(&mut self, h: Heard, inner: &Mutex<Inner>) -> bool {
        match h {
            Heard::Changed(paths) => {
                let g = saman::lock(inner);
                for p in paths {
                    let p = as_asked(&g.aliases, p);
                    if let Some(parent) = p.parent() {
                        self.dirty.insert(parent.to_path_buf());
                    }
                    self.dirty.insert(p);
                }
            }
            Heard::Rescan => self.all = true,
            Heard::Stop => return false,
        }
        true
    }
}

/// P as the connection named it: a watched folder, or a name in one, that the watcher reports by its true name.
fn as_asked(aliases: &HashMap<PathBuf, PathBuf>, p: PathBuf) -> PathBuf {
    if let Some(l) = aliases.get(&p) {
        return l.clone();
    }
    match (p.parent().and_then(|d| aliases.get(d)), p.file_name()) {
        (Some(l), Some(n)) => l.join(n),
        _ => p,
    }
}

/// The thread: wait for a change, let the burst settle, tell each watched folder it changed. Ends on `Stop` or when its
/// owner is gone.
fn run(rx: &Receiver<Heard>, inner: &Mutex<Inner>, tell: &Tell) {
    loop {
        let Ok(first) = rx.recv() else { return };
        let mut burst = Burst::default();
        if !burst.hear(first, inner) {
            return;
        }
        // the watcher's thread waits for the file system, outside the hub: real time, whatever clock the hub runs on
        let end = crate::clock::real_now() + SETTLE_MAX;
        loop {
            let left = end.saturating_duration_since(crate::clock::real_now());
            if left.is_zero() {
                break;
            }
            match rx.recv_timeout(SETTLE.min(left)) {
                Ok(h) if !burst.hear(h, inner) => return,
                Ok(_) => {}
                Err(RecvTimeoutError::Timeout) => break,
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
        let dirs: Vec<PathBuf> = saman::lock(inner).dirs.iter().cloned().collect();
        for d in dirs {
            if burst.all || burst.dirty.contains(&d) {
                tell(&d);
            }
        }
    }
}
