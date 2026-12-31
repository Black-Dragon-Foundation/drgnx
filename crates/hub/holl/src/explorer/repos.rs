//! The git status of each repository that a watched Explorer folder is in.
//!
//! One owner: [`Repos`] holds one entry for each repository, not for each connection, exactly while a folder of it is
//! watched; the watched folders say so through [`Repos::hold`] (their one writer is `Dirs::set`). Each entry has one
//! task, which alone runs `git status` and writes the result ([`Repos::end`]): at most one read of a repository runs at
//! a time, and what comes during a read gives one more ([`crate::repo_watch`]). The status is in memory only: after a
//! restart of the hub, the editor lists its open folders again, which makes the entries again.

use super::Tell;
use super::marks::{self, Status};
use crate::repo_watch::{Heard, git_dirs, watch_repo};
use runstav::methods::explorer::Mark;
use runstav::path_text;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex, Weak};

/// The repository that holds a folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct At {
    /// The folder that holds the `.git`.
    pub top: PathBuf,
    /// The folder by its true name, under `top`.
    pub dir: PathBuf,
}

/// The innermost repository that holds DIR: the one of the nearest folder, DIR or one above it, that holds a `.git`,
/// also one that git is still making. None when there is no such folder, or when that `.git` is no repository's.
pub(crate) fn innermost(b: &saman::Blocking, dir: &Path) -> Option<At> {
    let dir = eitri::fs::canonicalize(b, dir).unwrap_or_else(|_| dir.to_path_buf());
    let top = dir
        .ancestors()
        .find(|d| eitri::fs::present(b, d.join(".git")))?
        .to_path_buf();
    git_dirs(b, &top)?;
    Some(At { top, dir })
}

/// Where a repository's status stands.
#[derive(Debug)]
enum State {
    /// A read runs, or the first one is to run; `last` is what the one before found.
    Reading {
        last: Option<Arc<Status>>,
    },
    Read {
        status: Arc<Status>,
    },
    /// The last read failed; the next event reads again.
    Failed {
        reason: String,
    },
}

impl State {
    /// The status of the last read that succeeded, if the last read did not fail.
    fn status(&self) -> Option<&Arc<Status>> {
        match self {
            State::Reading { last } => last.as_ref(),
            State::Read { status } => Some(status),
            State::Failed { .. } => None,
        }
    }
}

/// A watched folder of a repository.
struct Folder {
    /// Its true name.
    dir: PathBuf,
    /// Its path from the top.
    rel: String,
    /// It was removed since its last listing: the next one is of a folder that is new here.
    gone: bool,
}

struct Entry {
    /// Which task this entry's is: a task whose entry went writes nothing.
    id: u64,
    state: State,
    /// Each (connection, folder as it asked) that is watched here.
    folders: BTreeMap<(u64, PathBuf), Folder>,
    /// The words to the entry's task.
    tx: Sender<Heard>,
}

impl Entry {
    fn tell(&self, heard: Heard) {
        if self.tx.send(heard).is_err() {
            tracing::warn!("the task of a repository's status ended early");
        }
    }

    /// A write or a new name in the folder at REL asks for a read, unless git ignores that folder.
    fn written(&self, rel: &str) {
        let ignored = !rel.is_empty()
            && self.state.status().is_some_and(|status| {
                rel.match_indices('/')
                    .map(|(i, _)| &rel[..i])
                    .chain([rel])
                    .any(|p| status.marks.get(p) == Some(&Mark::Ignored))
            });
        if !ignored {
            self.tell(Heard::Written);
        }
    }
}

/// Makes the task of the repository at a top, for the entry of that number; the sending end of its words.
type Start =
    Box<dyn Fn(Weak<Repos>, &Path, u64) -> villa::Result<Sender<Heard>> + Send + Sync + 'static>;

pub(crate) struct Repos {
    entries: Mutex<BTreeMap<PathBuf, Entry>>,
    next: AtomicU64,
    /// What says that a watched folder is to be listed again.
    tell: Tell,
    start: Start,
}

/// The task on a thread of its own, with the watch of the repository.
fn on_a_thread(repos: Weak<Repos>, top: &Path, id: u64) -> villa::Result<Sender<Heard>> {
    let (tx, rx) = channel();
    let (watch_tx, top) = (tx.clone(), top.to_path_buf());
    saman::spawn_thread("explorer-git", move |b| {
        watch_repo(b, &top, &watch_tx, &rx, || {
            repos.upgrade().is_some_and(|repos| repos.read(b, &top, id))
        });
    })?;
    Ok(tx)
}

impl Repos {
    pub(crate) fn new(tell: Tell) -> Arc<Repos> {
        Repos::with_start(tell, Box::new(on_a_thread))
    }

    pub(super) fn with_start(tell: Tell, start: Start) -> Arc<Repos> {
        Arc::new(Repos {
            entries: Mutex::default(),
            next: AtomicU64::new(0),
            tell,
            start,
        })
    }

    /// CONN's watched folder DIR is in the repository AT from now; with none, in no repository (or no longer watched).
    /// A folder that is new here, or was removed since its last listing, asks for a read; one that was here does not (a
    /// listing is no change), unless the last read failed. The held folders below a top that is new here are told: they
    /// were another repository's until now.
    pub(crate) fn hold(self: &Arc<Self>, conn: u64, dir: &Path, at: Option<&At>) {
        let key = (conn, dir.to_path_buf());
        let mut entries = saman::lock(&self.entries);
        for (top, entry) in entries.iter_mut() {
            if at.is_none_or(|at| at.top != *top)
                && entry.folders.remove(&key).is_some()
                && at.is_some_and(|at| top.starts_with(&at.top))
            {
                // the folder went out to an outer repository: this one may be none any more, which its task finds
                entry.tell(Heard::Lost);
                entry.tell(Heard::Asked);
            }
        }
        drop_unheld(&mut entries);
        let Some(at) = at else {
            return;
        };
        let rel = at
            .dir
            .strip_prefix(&at.top)
            .map(path_text::encode)
            .unwrap_or_default();
        let folder = Folder {
            dir: at.dir.clone(),
            rel: rel.clone(),
            gone: false,
        };
        if let Some(entry) = entries.get_mut(&at.top) {
            let failed = matches!(entry.state, State::Failed { .. });
            if entry.folders.insert(key, folder).is_none_or(|old| old.gone) {
                entry.written(&rel);
            }
            entry.tell(if failed { Heard::Asked } else { Heard::Listed });
            return;
        }
        let below: BTreeSet<PathBuf> = entries
            .values()
            .flat_map(|e| &e.folders)
            .filter(|(_, f)| f.dir.starts_with(&at.top))
            .map(|((_, asked), _)| asked.clone())
            .collect();
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        match (self.start)(Arc::downgrade(self), &at.top, id) {
            Ok(tx) => {
                let entry = Entry {
                    id,
                    state: State::Reading { last: None },
                    folders: BTreeMap::from([(key, folder)]),
                    tx,
                };
                entry.tell(Heard::Asked);
                entries.insert(at.top.clone(), entry);
            }
            // the marks decorate the listing: it goes on without them, and the next one tries again
            Err(e) => tracing::warn!("no git marks for {}: {e}", at.top.display()),
        }
        drop(entries);
        for dir in below {
            (self.tell)(&dir);
        }
    }

    /// CONN's watched folder DIR was removed: its next listing is of a new folder.
    pub(crate) fn removed(&self, conn: u64, dir: &Path) {
        let key = (conn, dir.to_path_buf());
        for entry in saman::lock(&self.entries).values_mut() {
            if let Some(folder) = entry.folders.get_mut(&key) {
                folder.gone = true;
            }
        }
    }

    /// One read by the task ID of TOP; false when the task is to end. A top that is no repository any more ends its
    /// entry and tells its folders, which, listed again, move to the repository that holds them now.
    pub(super) fn read(&self, b: &saman::Blocking, top: &Path, id: u64) -> bool {
        let Some((gitdir, _)) = git_dirs(b, top) else {
            self.dissolve(top, id);
            return false;
        };
        // git is still making it: the event of its HEAD asks again
        if !eitri::fs::present(b, gitdir.join("HEAD")) {
            return true;
        }
        if !self.begin(top, id) {
            return false;
        }
        self.end(top, id, marks::read(b, top));
        true
    }

    fn dissolve(&self, top: &Path, id: u64) {
        let gone = {
            let mut entries = saman::lock(&self.entries);
            match entries.get(top) {
                Some(entry) if entry.id == id => entries.remove(top),
                _ => None,
            }
        };
        let tell: BTreeSet<PathBuf> = gone
            .iter()
            .flat_map(|e| e.folders.keys().map(|(_, dir)| dir.clone()))
            .collect();
        for dir in tell {
            (self.tell)(&dir);
        }
    }

    /// CONN is gone: its folders are held no longer.
    pub(crate) fn gone(&self, conn: u64) {
        let mut entries = saman::lock(&self.entries);
        for entry in entries.values_mut() {
            entry.folders.retain(|(c, _), _| *c != conn);
        }
        drop_unheld(&mut entries);
    }

    /// A file was written, or a name came or went, in CONN's watched folder DIR.
    pub(crate) fn wrote(&self, conn: u64, dir: &Path) {
        let key = (conn, dir.to_path_buf());
        let entries = saman::lock(&self.entries);
        for entry in entries.values() {
            if let Some(folder) = entry.folders.get(&key) {
                entry.written(&folder.rel);
            }
        }
    }

    /// The status of the repository at TOP, as its last read found it.
    pub(crate) fn status(&self, top: &Path) -> Option<Arc<Status>> {
        saman::lock(&self.entries).get(top)?.state.status().cloned()
    }

    /// The task ID of TOP starts a read; false when its entry is gone.
    pub(super) fn begin(&self, top: &Path, id: u64) -> bool {
        let mut entries = saman::lock(&self.entries);
        let Some(entry) = entries.get_mut(top).filter(|e| e.id == id) else {
            return false;
        };
        if let State::Failed { reason } = &entry.state {
            tracing::debug!("reading {} again after: {reason}", top.display());
        }
        entry.state = State::Reading {
            last: entry.state.status().cloned(),
        };
        true
    }

    /// The read of the task ID of TOP ended with READ. Each watched folder of the repository whose listing shows another
    /// mark than before is told, to be listed again; all of them when the branch differs.
    pub(super) fn end(&self, top: &Path, id: u64, read: villa::Result<Status>) {
        let tell: BTreeSet<PathBuf> = {
            let mut entries = saman::lock(&self.entries);
            let Some(entry) = entries.get_mut(top).filter(|e| e.id == id) else {
                return;
            };
            let before = entry.state.status().cloned().unwrap_or_default();
            entry.state = match read {
                Ok(status) => State::Read {
                    status: Arc::new(status),
                },
                Err(e) => State::Failed {
                    reason: e.to_string(),
                },
            };
            let after = entry.state.status().cloned().unwrap_or_default();
            if before == after {
                return;
            }
            let head = before.head != after.head;
            // a file that went from changed to staged keeps its mark: Source Control watches the top folder
            let listed = before.total != after.total || before.changes != after.changes;
            let changed = marks::changed(&before, &after);
            entry
                .folders
                .iter()
                .filter(|(_, f)| {
                    head || (listed && f.rel.is_empty())
                        || marks::shows_other(&before, &after, &changed, &f.rel)
                })
                .map(|((_, dir), _)| dir.clone())
                .collect()
        };
        for dir in tell {
            (self.tell)(&dir);
        }
    }

    /// Each repository that has an entry, with the folders held in it.
    #[cfg(test)]
    pub(super) fn held(&self) -> BTreeMap<PathBuf, BTreeSet<(u64, PathBuf)>> {
        saman::lock(&self.entries)
            .iter()
            .map(|(top, e)| (top.clone(), e.folders.keys().cloned().collect()))
            .collect()
    }
}

/// An entry no folder holds ends: its task and its watch go.
fn drop_unheld(entries: &mut BTreeMap<PathBuf, Entry>) {
    entries.retain(|_, entry| {
        let held = !entry.folders.is_empty();
        if !held {
            entry.tell(Heard::Stop);
        }
        held
    });
}

impl Drop for Repos {
    fn drop(&mut self) {
        for entry in saman::lock(&self.entries).values() {
            entry.tell(Heard::Stop);
        }
    }
}

#[cfg(test)]
mod tests;
