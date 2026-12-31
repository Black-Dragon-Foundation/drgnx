//! The folders a connection watches for the Explorer (`explorer/list` with `watch`).
//!
//! One owner: [`Dirs`] holds, per connection, the set of watched folders (one `eitri::watch` subscription each) and one
//! thread; every change of the set goes through [`Dirs::set`] (one writer). A connection has an entry exactly while it
//! watches a folder: the last folder taken off, or [`Dirs::gone`], ends the thread and the watches. The hub keeps
//! nothing across a restart: a connection comes back by listing its open folders again.
//!
//! The thread hears the watches, waits until a burst of changes settles, then tells the connection each watched
//! folder that changed, once. The editor lists the folder again.
//!
//! The same watches say to the git statuses ([`Repos`]) which repository each watched folder is in, and each write and
//! name change in it: at once, since a repository has limits of its own for a burst.

use super::marks::Status;
use super::repos::{At, Repos};
use super::{Tell, invalid};
use eitri::watch::{Event, Kinds, Spec, Watch, watch_with};
use runstav::wire::Error;
use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use stund::real::Instant;

/// A burst of changes is told once no change came for this long ...
const SETTLE: Duration = Duration::from_millis(30);
/// ... or this long after its first change, whichever comes first.
const SETTLE_MAX: Duration = Duration::from_millis(100);

/// The changes of a folder that matter: the listing shows names only, so a change of a file's data is not asked for.
const NAMES: Kinds = Kinds::CREATE
    .union(Kinds::MOVED_IN)
    .union(Kinds::MOVED_OUT)
    .union(Kinds::REMOVE)
    .union(Kinds::REMOVE_SELF);

/// A finished write of a file in a folder: no change of the listing, and one of git's marks.
#[cfg(not(target_os = "macos"))]
const WRITES: Kinds = Kinds::CLOSE_WRITE;
/// macOS has no event for a close: it says that the file changed.
#[cfg(target_os = "macos")]
const WRITES: Kinds = Kinds::CLOSE_WRITE.union(Kinds::MODIFY);

/// What a connection's thread hears.
enum Heard {
    Changed(PathBuf),
    /// The OS lost events: every watched folder may have changed.
    Rescan,
    Stop,
}

/// The folders a connection watches now, by the names it asked with.
type Watched = Mutex<HashMap<PathBuf, Watch>>;

struct Conn {
    watched: Arc<Watched>,
    tx: Sender<Heard>,
}

/// The folders each connection watches.
#[derive(Clone)]
pub struct Dirs {
    /// The order of the listings of one folder.
    pub(super) turns: super::turns::Turns,
    conns: Arc<Mutex<BTreeMap<u64, Conn>>>,
    /// What a watch does when a folder changed.
    tell: Tell,
    /// The git status of each repository a watched folder is in.
    repos: Arc<Repos>,
}

impl Dirs {
    /// The hub's watches: a change of a watched folder is one change of the bus store `explorer` (instance INSTANCE, made
    /// for this run of the hub), which names the folder; every editor that follows the store hears it.
    pub fn publishing(bus: &straumr::Bus, instance: String) -> Dirs {
        let owner = straumr::Volatile::new(bus, "explorer", instance);
        Dirs::telling(Arc::new(move |dir: &Path| {
            owner.transition(straumr::Delta::Folders {
                dirs: BTreeSet::from([runstav::path_text::encode(dir)]),
            });
        }))
    }

    /// Watches that do TELL when a folder changed.
    pub fn telling(tell: Tell) -> Dirs {
        Dirs {
            turns: super::turns::Turns::default(),
            conns: Arc::default(),
            repos: Repos::new(tell.clone()),
            tell,
        }
    }

    /// [`Dirs::telling`] with the statuses of REPOS.
    #[cfg(test)]
    pub(super) fn over(tell: Tell, repos: Arc<Repos>) -> Dirs {
        Dirs {
            turns: super::turns::Turns::default(),
            conns: Arc::default(),
            tell,
            repos,
        }
    }

    /// The status of the repository at TOP, as its last read found it.
    pub(super) fn status(&self, top: &Path) -> Option<Arc<Status>> {
        self.repos.status(top)
    }

    /// CONN watches DIR from now (ON), or no longer does. A folder that cannot be watched is an error and stays out.
    /// AT is the repository whose marks DIR's listing shows.
    pub(crate) fn set(
        &self,
        b: &saman::Blocking,
        conn: u64,
        dir: PathBuf,
        on: bool,
        at: Option<&At>,
    ) -> Result<(), Error> {
        // the folder's true name where a link above it makes it differ: read before any lock is held
        let true_name = if on {
            eitri::fs::canonicalize(b, &dir).ok().filter(|t| *t != dir)
        } else {
            None
        };
        let mut conns = saman::lock(&self.conns);
        let c = match conns.entry(conn) {
            Entry::Occupied(o) => o.into_mut(),
            Entry::Vacant(_) if !on => return Ok(()),
            Entry::Vacant(v) => v.insert(start(&self.tell)?),
        };
        let (result, empty) = {
            let mut g = saman::lock(&c.watched);
            let result = if on {
                add(&mut g, &c.tx, &self.repos, conn, dir.clone(), true_name)
            } else {
                g.remove(&dir);
                Ok(())
            };
            (result, g.is_empty())
        };
        self.repos
            .hold(conn, &dir, at.filter(|_| on && result.is_ok()));
        if empty && let Some(c) = conns.remove(&conn) {
            end(&c);
        }
        result
    }

    /// CONN is gone: its watch ends.
    pub(crate) fn gone(&self, conn: u64) {
        let mut conns = saman::lock(&self.conns);
        if let Some(c) = conns.remove(&conn) {
            end(&c);
        }
        self.repos.gone(conn);
    }

    /// The folders CONN watches.
    #[cfg(test)]
    pub(super) fn watched(&self, conn: u64) -> Vec<PathBuf> {
        saman::lock(&self.conns)
            .get(&conn)
            .map(|c| saman::lock(&c.watched).keys().cloned().collect())
            .unwrap_or_default()
    }

    /// How many connections have a watch.
    #[cfg(test)]
    pub(super) fn conns(&self) -> usize {
        saman::lock(&self.conns).len()
    }
}

/// A connection's first watch: the thread that tells.
fn start(tell: &Tell) -> Result<Conn, Error> {
    let (tx, rx) = channel();
    let watched: Arc<Watched> = Arc::default();
    let (heard, tell) = (watched.clone(), tell.clone());
    saman::spawn_thread("explorer-watch", move |b| run(b, &rx, &heard, &tell))
        .map_err(|e| invalid("watch", e.message()))?;
    Ok(Conn { watched, tx })
}

/// End a connection's thread and drop its watches.
fn end(c: &Conn) {
    saman::lock(&c.watched).clear();
    annall::done(c.tx.send(Heard::Stop), "tx send");
}

fn add(
    g: &mut HashMap<PathBuf, Watch>,
    tx: &Sender<Heard>,
    repos: &Arc<Repos>,
    conn: u64,
    dir: PathBuf,
    true_name: Option<PathBuf>,
) -> Result<(), Error> {
    // a watch that is there is made again: the folder it was on may be gone, and another one may stand in its place
    let old = g.remove(&dir);
    // the folder is watched by its true name, and an event is told by the name the connection asked with
    let real = true_name.unwrap_or_else(|| dir.clone());
    let spec = Spec {
        path: real.clone(),
        kinds: NAMES.union(WRITES),
        recursive: false,
    };
    let (tx, asked, repos) = (tx.clone(), dir.clone(), repos.clone());
    let watch = watch_with(spec, move |e: Event| {
        if e.kinds.intersects(Kinds::REMOVE_SELF) {
            repos.removed(conn, &asked);
        }
        repos.wrote(conn, &asked);
        if !e.kinds.intersects(NAMES.union(Kinds::OVERFLOW)) {
            return;
        }
        let heard = if e.kinds.intersects(Kinds::OVERFLOW) {
            Heard::Rescan
        } else {
            Heard::Changed(as_asked(&real, &asked, e.path))
        };
        // a watch that is being dropped may still tell its last event to a thread that ended
        if tx.send(heard).is_err() {
            tracing::debug!("an explorer watch ended");
        }
    })
    .map_err(|e| {
        invalid(
            "dir",
            &format!("this folder cannot be watched: {}", e.message()),
        )
    })?;
    g.insert(dir, watch);
    // only now: a folder that stayed keeps its events between the two
    drop(old);
    Ok(())
}

/// The folders a burst changed, by the names the connection asked with.
#[derive(Default)]
struct Burst {
    dirty: HashSet<PathBuf>,
    all: bool,
}

impl Burst {
    /// Take H into the burst; false when the thread is to end.
    fn hear(&mut self, h: Heard) -> bool {
        match h {
            Heard::Changed(p) => {
                if let Some(parent) = p.parent() {
                    self.dirty.insert(parent.to_path_buf());
                }
                self.dirty.insert(p);
            }
            Heard::Rescan => self.all = true,
            Heard::Stop => return false,
        }
        true
    }
}

/// P, a path under the folder REAL, under the name ASKED.
fn as_asked(real: &Path, asked: &Path, p: PathBuf) -> PathBuf {
    match p.strip_prefix(real) {
        Ok(rest) if rest.as_os_str().is_empty() => asked.to_path_buf(),
        Ok(rest) => asked.join(rest),
        Err(_) => p,
    }
}

/// The burst that FIRST begins, taken until it settles: NOW is the clock, WAIT the next word of the watches. `None` when
/// the thread is to end.
///
/// The deadline is one-shot and there is no event in its place: the OS says each change and never "the burst is over",
/// and `eitri::watch` passes each event on as it comes. So the wait ends when no change came for [`SETTLE`], and no
/// later than [`SETTLE_MAX`] after the first one.
fn settle(
    first: Heard,
    now: impl Fn() -> Instant,
    mut wait: impl FnMut(Duration) -> Result<Heard, RecvTimeoutError>,
) -> Option<Burst> {
    let mut burst = Burst::default();
    if !burst.hear(first) {
        return None;
    }
    let end = now() + SETTLE_MAX;
    loop {
        let left = end.saturating_duration_since(now());
        if left.is_zero() {
            return Some(burst);
        }
        match wait(SETTLE.min(left)) {
            Ok(h) => {
                if !burst.hear(h) {
                    return None;
                }
            }
            Err(RecvTimeoutError::Timeout) => return Some(burst),
            Err(RecvTimeoutError::Disconnected) => return None,
        }
    }
}

/// The thread: wait for a change, let the burst settle, tell each watched folder it changed. Ends on `Stop` or when its
/// owner is gone.
fn run(b: &saman::Blocking, rx: &Receiver<Heard>, watched: &Watched, tell: &Tell) {
    loop {
        let Ok(first) = saman::recv(b, rx) else {
            return;
        };
        // the watcher's thread waits for the file system, outside the hub: real time, whatever clock the hub runs on
        let Some(burst) = settle(first, crate::clock::real_now, |within| {
            saman::recv_timeout(b, rx, within)
        }) else {
            return;
        };
        let dirs: Vec<PathBuf> = saman::lock(watched).keys().cloned().collect();
        for d in dirs {
            if burst.all || burst.dirty.contains(&d) {
                tell(&d);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    //! test-pattern: pure (a clock moved by hand, scripted words of the watches; no file, no thread).
    use super::*;
    use std::collections::VecDeque;

    /// What [`settle`] hands back, and the virtual time it took, when the watches say each word GAP after the one before
    /// it (the first GAP after the burst began) and then nothing.
    fn settled(gaps: &[Duration]) -> (usize, Duration) {
        let clock = stund::Manual::default();
        let start = crate::clock::real_now();
        let mut words: VecDeque<Duration> = gaps.iter().copied().collect();
        let mut n = 0;
        let first = Heard::Changed(PathBuf::from("/r/d/first"));
        let burst = settle(
            first,
            || start + clock.elapsed(),
            |within| match words.front().copied() {
                Some(gap) if gap <= within => {
                    words.pop_front();
                    clock.advance(gap);
                    n += 1;
                    Ok(Heard::Changed(PathBuf::from(format!("/r/d/{n}"))))
                }
                _ => {
                    clock.advance(within);
                    if let Some(gap) = words.front_mut() {
                        *gap -= within;
                    }
                    Err(RecvTimeoutError::Timeout)
                }
            },
        )
        .unwrap();
        // each word is a path and its folder; the folder is one for all of them
        (burst.dirty.len() - 1, clock.elapsed())
    }

    /// A burst ends when nothing came for SETTLE, and SETTLE_MAX after its first change when changes go on.
    #[test]
    fn a_burst_ends_after_a_quiet_time_and_at_the_latest_at_its_deadline() {
        let ms = Duration::from_millis;
        assert_eq!(settled(&[]), (1, SETTLE), "one change, then quiet");
        assert_eq!(
            settled(&[ms(10), ms(10)]),
            (3, ms(20) + SETTLE),
            "a short burst"
        );
        assert_eq!(
            settled(&[ms(10), ms(40)]),
            (2, ms(10) + SETTLE),
            "a later change is the next burst's"
        );
        assert_eq!(
            settled(&[ms(20); 20]),
            (6, SETTLE_MAX),
            "changes that go on"
        );
    }
}
