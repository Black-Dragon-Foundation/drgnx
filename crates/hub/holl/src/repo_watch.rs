//! The watch of one repository, and when its status is read again (docs/develop/hub.md, "The Explorer's listing").
//!
//! [`watch_repo`] hears git's own files (the git dir, and the refs of the common dir) and the words of its owner
//! ([`Heard`]), and calls `read` once for each burst of them. [`Settle`] says when:
//! - a burst of git's events: after a quiet time, at the latest [`SETTLE_MAX`] after it began. While git holds a lock
//!   that it took, its command is not done: the read waits until the lock goes (an event), at the longest [`HELD_MAX`];
//! - a burst of writes in the folders: after a quiet time, at the latest [`WRITES_MAX`] after it began, and no sooner
//!   after the last read than [`PAUSE`] times as long as that read took. A git event does not wait for this.
//!
//! When nothing was heard, nothing waits and nothing wakes. Each deadline is one-shot and an event starts it: the OS
//! says each change and never "the burst is over".

use eitri::watch::{Event, Kinds, Spec, Watch, watch_with};
use std::cell::Cell;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::time::Duration;
use stund::real::Instant;

/// A burst is read once it is quiet this long...
pub(crate) const SETTLE: Duration = Duration::from_millis(50);
/// ...or this long after its first git event (a `git commit` writes the index, the ref and the log in turn).
pub(crate) const SETTLE_MAX: Duration = Duration::from_millis(250);
/// The longest a read waits for a lock that git holds (a git that died, or a commit that waits in an editor).
pub(crate) const HELD_MAX: Duration = Duration::from_secs(2);
/// The longest a burst of writes goes on before it is read (a build writes without a stop).
pub(crate) const WRITES_MAX: Duration = Duration::from_secs(2);
/// A read for writes starts no sooner after the last read than this many times as long as that read took.
pub(crate) const PAUSE: u32 = 10;

/// What a repository's watch hears.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Heard {
    /// Read now.
    Asked,
    /// One of git's files changed.
    Changed,
    /// A write or a new name in a folder of the repository that is watched.
    Written,
    /// Git took (true) or let go of (false) the lock file at this path.
    Lock(PathBuf, bool),
    /// A watched git dir is gone: its watches must be set again.
    Lost,
    /// A folder of the repository was listed again.
    Listed,
    Stop,
}

/// When a burst began, and when the last word of it came.
#[derive(Clone, Copy)]
struct Burst {
    first: Instant,
    last: Instant,
}

impl Burst {
    fn at(now: Instant) -> Burst {
        Burst {
            first: now,
            last: now,
        }
    }
}

/// What was heard since the last read, and so when the next one is due.
#[derive(Default)]
pub(crate) struct Settle {
    asked: bool,
    /// The burst of git's events, and the latest time to read it.
    git: Option<(Burst, Instant)>,
    writes: Option<Burst>,
    /// The locks git holds now, as its events said (one queue: in the order git took and let go of them).
    held: BTreeSet<PathBuf>,
    lost: bool,
    /// No read for writes starts before this.
    writes_from: Option<Instant>,
}

impl Settle {
    pub(crate) fn hear(&mut self, heard: Heard, now: Instant) {
        match heard {
            Heard::Asked => self.asked = true,
            Heard::Changed => {
                let (burst, _) = self
                    .git
                    .get_or_insert_with(|| (Burst::at(now), now + SETTLE_MAX));
                burst.last = now;
            }
            Heard::Written => self.writes.get_or_insert_with(|| Burst::at(now)).last = now,
            Heard::Lock(path, taken) => {
                if taken {
                    self.held.insert(path);
                } else {
                    self.held.remove(&path);
                }
                // what git writes after it lets go is the same command's: quiet again before the read
                if let Some((burst, end)) = &mut self.git {
                    burst.last = now;
                    *end = (*end).max(now + SETTLE);
                }
                if let Some(burst) = &mut self.writes {
                    burst.last = now;
                }
            }
            Heard::Lost => self.lost = true,
            Heard::Listed | Heard::Stop => {}
        }
    }

    /// When the next read is due; `None` when nothing was heard.
    pub(crate) fn due(&self, now: Instant) -> Option<Instant> {
        if self.asked {
            return Some(now);
        }
        let held = !self.held.is_empty();
        let git = self.git.map(|(burst, end)| {
            if held {
                burst.first + HELD_MAX
            } else {
                (burst.last + SETTLE).min(end)
            }
        });
        let writes = self.writes.map(|burst| {
            let at = if held {
                burst.first + HELD_MAX
            } else {
                (burst.last + SETTLE).min(burst.first + WRITES_MAX)
            };
            self.writes_from.map_or(at, |from| at.max(from))
        });
        git.into_iter().chain(writes).min()
    }

    /// A read starts: it covers all that was heard. Whether the watches must be set again.
    pub(crate) fn start(&mut self) -> bool {
        self.asked = false;
        self.git = None;
        self.writes = None;
        // a lock git still holds past HELD_MAX is no longer counted: its release, if any, is a change again
        self.held.clear();
        std::mem::take(&mut self.lost)
    }

    /// The read that started at STARTED ended at NOW.
    pub(crate) fn ended(&mut self, started: Instant, now: Instant) {
        self.writes_from = Some(now + now.saturating_duration_since(started) * PAUSE);
    }
}

/// The loop of a watch: NOW is the clock, WAIT the next word (at most for the time it is given; with none, until a word
/// comes), READ the read (its argument: set the watches again). Ends on [`Heard::Stop`], a closed channel, or READ
/// answering false.
pub(crate) fn run(
    now: impl Fn() -> Instant,
    mut wait: impl FnMut(Option<Duration>) -> Result<Heard, RecvTimeoutError>,
    mut read: impl FnMut(bool) -> bool,
) {
    let mut settle = Settle::default();
    loop {
        let at = now();
        let left = match settle.due(at) {
            Some(due) if due <= at => {
                let lost = settle.start();
                if !read(lost) {
                    return;
                }
                settle.ended(at, now());
                continue;
            }
            due => due.map(|due| due.saturating_duration_since(at)),
        };
        match wait(left) {
            Ok(Heard::Stop) | Err(RecvTimeoutError::Disconnected) => return,
            Ok(heard) => settle.hear(heard, now()),
            Err(RecvTimeoutError::Timeout) => {}
        }
    }
}

/// The git dir and the common dir of the repository at ROOT: `.git` itself, or for a linked worktree the folder its
/// `.git` file names and that folder's `commondir`; none when ROOT is not the top of a repository. A repository that git
/// is still making has them already; it is ready once its git dir holds `HEAD`.
pub(crate) fn git_dirs(b: &saman::Blocking, root: &Path) -> Option<(PathBuf, PathBuf)> {
    let dot = root.join(".git");
    let (gitdir, common) = if eitri::fs::is_dir(b, &dot) {
        (dot.clone(), dot)
    } else {
        let text = eitri::fs::read_to_string(b, &dot).ok()?;
        let gitdir = root.join(text.strip_prefix("gitdir:")?.trim());
        let common = eitri::fs::read_to_string(b, gitdir.join("commondir"))
            .map(|c| gitdir.join(c.trim()))
            .unwrap_or_else(|_| gitdir.clone());
        (gitdir, common)
    };
    eitri::fs::is_dir(b, &gitdir).then_some((gitdir, common))
}

/// The changes of git's files that ask for a read. Not their attributes: with a split index, each read of git sets the
/// time of `.git/sharedindex.*`, and a status must not wake its own watch.
const GIT_FILES: Kinds = Kinds::CREATE
    .union(Kinds::MODIFY)
    .union(Kinds::MOVED_IN)
    .union(Kinds::MOVED_OUT)
    .union(Kinds::REMOVE)
    .union(Kinds::REMOVE_SELF);

/// The folders to watch for the repository at ROOT, each with whether its whole tree: its git dir (index, HEAD,
/// packed-refs), the common dir, and the common dir's refs (a linked worktree's branch moves from anywhere).
fn folders(b: &saman::Blocking, root: &Path) -> Vec<(PathBuf, bool)> {
    let Some((gitdir, common)) = git_dirs(b, root) else {
        return Vec::new();
    };
    let refs = common.join("refs");
    let mut folders = vec![(gitdir.clone(), false)];
    if common != gitdir {
        folders.push((common, false));
    }
    folders.push((refs, true));
    folders
}

/// The watches of the repository at ROOT, one for each of its [`folders`] that can be watched. Each is a subscriber of
/// the process's one OS watch, which gives the events of all of them in the order the kernel made them.
fn watches(b: &saman::Blocking, root: &Path, tx: &Sender<Heard>) -> Vec<Watch> {
    let tx = tx.clone();
    let on_event = Arc::new(move |ev: Event| {
        let send = |heard: Heard| {
            // a watch that is being dropped may still tell its last event to a thread that ended
            if tx.send(heard).is_err() {
                tracing::debug!("a repository's watch ended");
            }
        };
        if !ev.kinds.intersects(Kinds::OVERFLOW) && ev.path.extension().is_some_and(|e| e == "lock")
        {
            // git takes a lock by creating it, and lets go by renaming it into place or removing it; a lock is no change
            if ev.kinds.intersects(Kinds::CREATE) {
                send(Heard::Lock(ev.path.clone(), true));
            } else if ev.kinds.intersects(Kinds::REMOVE | Kinds::MOVED_OUT) {
                send(Heard::Lock(ev.path.clone(), false));
            }
            return;
        }
        if ev.kinds.intersects(Kinds::REMOVE_SELF) {
            send(Heard::Lost);
        }
        send(Heard::Changed);
    });
    folders(b, root)
        .into_iter()
        .filter_map(|(path, recursive)| {
            let on_event = on_event.clone();
            let spec = Spec {
                path,
                kinds: GIT_FILES,
                recursive,
            };
            watch_with(spec, move |ev| on_event(ev))
                .inspect_err(|e| tracing::warn!("a repository cannot be watched: {e}"))
                .ok()
        })
        .collect()
}

/// Watch the repository at ROOT and call READ once for each burst ([`Settle`]). TX is the sending end its watches use,
/// RX hears them and the owner. The watches are set before the first word is taken, so a change made once a read began
/// is never missed; they go with this call.
pub(crate) fn watch_repo(
    b: &saman::Blocking,
    root: &Path,
    tx: &Sender<Heard>,
    rx: &Receiver<Heard>,
    mut read: impl FnMut() -> bool,
) {
    let set = || {
        let held = watches(b, root, tx);
        let whole = !held.is_empty() && held.len() == folders(b, root).len();
        (held, whole)
    };
    let (mut held, first) = set();
    // whether each folder has its watch: one that could not be made is tried again before each read
    let whole = Cell::new(first);
    run(
        // the watcher's thread waits for the file system, outside the hub: real time, whatever clock the hub runs on
        crate::clock::real_now,
        |left| {
            let heard = match left {
                Some(left) => saman::recv_timeout(b, rx, left),
                None => saman::recv(b, rx).map_err(|_| RecvTimeoutError::Disconnected),
            };
            // a listing is no change: it asks for a read only where a watch is missing, to try it again
            heard.map(|heard| match heard {
                Heard::Listed if !whole.get() => Heard::Asked,
                heard => heard,
            })
        },
        |lost| {
            if lost || !whole.get() {
                // the new watches stand before the old ones go
                let (new, all) = set();
                drop(std::mem::replace(&mut held, new));
                whole.set(all);
            }
            read()
        },
    );
}

#[cfg(test)]
mod tests;
