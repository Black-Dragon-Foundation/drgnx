//! The mirrors' watch (`docs/develop/records.md`, "Who edits a mirror"): the hub's one task that moves the mirrors.
//! At the start every mirror is finished from its row ([`Worker::restart`]); then it takes, in the order they come,
//! the follower's passes (a quiet [`DEBOUNCE`] after the front's writes: [`stjorn::records::pass`]) and the OS's word
//! of a changed file in a mirror's folder (`eitri::watch`, not recursive), each sent to the worker as `FileSeen` by the
//! agent of an open claim or by nobody.  An overflow or a watch error is a rescan: every mirror is looked at.  So is
//! another deny list in force (`norn::deny::SharedDeny::changes`): a mirror may have waited for it ([`on_list`]).  No
//! poll and no timer.  It keeps no state of a mirror: the folders it watches are read again from the mirror rows after
//! every pass and every change it sends, and the rows are the only truth.

use eitri::watch::{Kinds, Spec, Watch as OsWatch, watch_with};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use stjorn::host::Host;
use stjorn::records::DEBOUNCE;
use stjorn::records::mirror::{self, Event};
use stjorn::records::worker::Worker;
use tokio::sync::mpsc;

/// What the OS said.
#[derive(Debug, PartialEq)]
pub enum Seen {
    /// These files changed (or their folder did).
    Files(Vec<PathBuf>),
    /// Events were lost (an overflow, a watch error): every mirror may have changed.
    Rescan,
}

/// The OS watch on the folders that hold the mirrors.
pub struct Watch {
    tx: mpsc::UnboundedSender<Seen>,
    rx: mpsc::UnboundedReceiver<Seen>,
    /// The folders the OS watches now, each a subscriber of the process's one OS watch (`eitri::watch`; the mirror rows
    /// decide what it should be).
    dirs: HashMap<PathBuf, OsWatch>,
    /// The mirrors the hooks' list names now (what was written; the mirror rows decide what it should be).
    listed: Option<Vec<PathBuf>>,
}

impl Watch {
    /// A watch on no folder yet.
    pub fn start() -> villa::Result<Watch> {
        let (tx, rx) = mpsc::unbounded_channel();
        Ok(Watch {
            tx,
            rx,
            dirs: HashMap::new(),
            listed: None,
        })
    }

    /// The watch and the hooks' mirrors list (`<hub state>/records/mirrors.json`) follow the mirror rows again: after
    /// every pass (a front write that may have adopted or ended a mirror: `records/adopt`, `records/write`, a forget)
    /// and every change sent.  The list is written when the set of mirrors changed.
    /// A folder whose watch begins now has its mirrors looked at once: the OS tells only of changes after the watch
    /// began, and a mirror may have changed since it was last read (an edit saved in place while the pass after its
    /// adoption read it half written).
    pub async fn follow(&mut self, worker: &Worker) {
        let now = live(worker).await;
        let begun = self.set(&now);
        let missed: Vec<PathBuf> = now
            .iter()
            .filter(|m| m.parent().is_some_and(|d| begun.iter().any(|b| b == d)))
            .cloned()
            .collect();
        send_seen(worker, missed).await;
        // a pass moves the mirrors by itself, not through the worker
        worker.tell_kept();
        if self.listed.as_ref() == Some(&now) {
            return;
        }
        match worker.write_list().await {
            Ok(()) => self.listed = Some(now),
            Err(e) => tracing::warn!("records: the mirrors list not written: {}", e.message()),
        }
    }

    /// The OS now watches the folders of MIRRORS, and only those: the folders whose watch began now.  A folder that
    /// cannot be watched (gone, the inotify limit) is left out and tried again at the next call; its mirrors are seen
    /// at the next rescan.
    pub fn set(&mut self, mirrors: &[PathBuf]) -> Vec<PathBuf> {
        let mut begun = Vec::new();
        let want: HashSet<PathBuf> = mirrors
            .iter()
            .filter_map(|p| p.parent().map(Path::to_path_buf))
            .collect();
        // a watch that is no longer wanted ends as it drops
        self.dirs.retain(|d, _| want.contains(d));
        for dir in want {
            if self.dirs.contains_key(&dir) {
                continue;
            }
            let spec = Spec {
                path: dir.clone(),
                kinds: Kinds::CHANGES,
                recursive: false,
            };
            let tx = self.tx.clone();
            let made = watch_with(spec, move |ev| {
                let seen = if ev.kinds.intersects(Kinds::OVERFLOW) {
                    Seen::Rescan
                } else {
                    Seen::Files(vec![ev.path])
                };
                if tx.send(seen).is_err() {
                    tracing::debug!("records: the mirrors' watch ended");
                }
            });
            match made {
                Ok(w) => {
                    self.dirs.insert(dir.clone(), w);
                    begun.push(dir);
                }
                Err(e) => {
                    tracing::info!(dir = %dir.display(), "records: a mirror's folder not watched: {e}")
                }
            }
        }
        begun
    }

    /// The next word from the OS; none when the watch ended.
    pub async fn next(&mut self) -> Option<Seen> {
        self.rx.recv().await
    }
}

/// The mirrors among LIVE that SEEN names (every one for a rescan).
pub fn hits(seen: Seen, live: &[PathBuf]) -> Vec<PathBuf> {
    match seen {
        Seen::Rescan => live.to_vec(),
        Seen::Files(ps) => live.iter().filter(|m| ps.contains(m)).cloned().collect(),
    }
}

/// The mirrors that are not detached, from their rows (none when the store cannot be read: told).
async fn live(worker: &Worker) -> Vec<PathBuf> {
    match mirror::live(worker.db()).await {
        Ok(l) => l,
        Err(e) => {
            tracing::warn!("records: mirrors not read: {}", e.message());
            Vec::new()
        }
    }
}

/// SEEN sent to the worker for each mirror it names, by the claim's agent or nobody; then the OS watch and the list
/// follow the rows again.
pub async fn on_seen(worker: &Worker, watch: &mut Watch, seen: Seen) {
    let now = live(worker).await;
    send_seen(worker, hits(seen, &now)).await;
    watch.follow(worker).await;
}

/// `FileSeen` sent to the worker for each of PATHS, by the claim's agent or nobody.
async fn send_seen(worker: &Worker, paths: Vec<PathBuf>) {
    for path in paths {
        let author = match mirror::author_of(worker.db(), &path).await {
            Ok(a) => a,
            Err(e) => {
                tracing::warn!(path = %path.display(), "records: who wrote it: {}", e.message());
                continue;
            }
        };
        if let Err(e) = worker.send(&path, Event::FileSeen { author }).await {
            tracing::warn!(path = %path.display(), "records: {}", e.message());
        }
    }
}

/// Another deny list is in force: each mirror is looked at again, because one may have waited while the user's file had a
/// problem ([`mirror::Lane::refusal`]).  First the files: an edit that waited is taken as an edit, by the agent of a claim
/// that is still open or by nobody.  Then the pass: the records that changed in that time are rendered, and a decision or a
/// research that got no file then gets it now.  A mirror that ended waits too, when a text is left in its swap file.
pub async fn on_list(front: &dyn Host, worker: &Worker, watch: &mut Watch) {
    send_seen(worker, live(worker).await).await;
    if let Err(e) = worker.look_at_ended().await {
        tracing::warn!("records: the ended mirrors not looked at: {}", e.message());
    }
    stjorn::records::pass(front).await;
    watch.follow(worker).await;
}

/// The hub's mirrors task (spawned once at the hub's start).
pub async fn run(front: Arc<dyn Host>) {
    let Some(hub) = front.dirs().get().map(|d| d.hub.clone()) else {
        tracing::warn!("records: no hub folder: the mirrors are not watched");
        return;
    };
    let Some(graph) = front.tools().graph() else {
        tracing::warn!("records: no graph store: the mirrors are not watched");
        return;
    };
    // followed from before the first look at the mirrors: a list that comes while that runs is an event
    let mut lists = graph.deny.changes();
    let tell = front.clone();
    let worker = Worker::start(
        front.records().clone(),
        front.writer().db.clone(),
        hub,
        Arc::new(move |name: &str, body| tell.broadcast(name, body)),
    );
    // an edit made while the hub was down, or a render a crash cut short, is finished first
    if let Err(e) = worker.restart().await {
        tracing::warn!("records: mirrors not restarted: {}", e.message());
    }
    let mut watch = match Watch::start() {
        Ok(w) => w,
        Err(e) => {
            tracing::warn!("records: {}", e.message());
            return;
        }
    };
    watch.follow(&worker).await;
    let signals = front.writer().signals.clone();
    loop {
        tokio::select! {
            () = signals.records.notified() => {
                loop {
                    tokio::select! {
                        () = signals.records.notified() => {}
                        // timer: deadline — the quiet period that closes a burst of record changes; no event says a burst is over
                        () = crate::clock::sleep(DEBOUNCE) => break,
                    }
                }
                stjorn::records::pass(&*front).await;
                watch.follow(&worker).await;
            }
            seen = watch.next() => {
                let Some(seen) = seen else {
                    tracing::warn!("records: the mirrors' OS watch ended");
                    return;
                };
                on_seen(&worker, &mut watch, seen).await;
            }
            changed = lists.changed() => {
                if changed.is_err() {
                    tracing::warn!("records: the deny list is gone: the mirrors are not watched any more");
                    return;
                }
                on_list(&*front, &worker, &mut watch).await;
            }
        }
    }
}

#[cfg(test)]
mod tests;
