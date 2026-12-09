//! What starts an intake or a worktree check: the OS's events on a journal folder and on an agent's worktree, never a timer.
//!
//! One `notify` watcher, kept by the service, and one thread that takes its words. A burst of events is one pass: the intake
//! reads every journal from the store's own position (so an event that was lost costs nothing the next one does not give),
//! and each worktree that changed is checked for the paths that changed.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use notify::{EventKind, RecursiveMode, Watcher};
use skra::StreamId;

use super::Service;
use super::intake::intake_all;
use super::worktrees::{agent_of, check_inner};

impl Service {
    /// Follows the journal folder of the project at `root` and the worktrees: an event on either asks for an intake or a
    /// check. Stops when the service ends.
    pub fn follow(self: &Arc<Self>, root: &Path) -> villa::Result<()> {
        let dir = self.journal_dir(root);
        std::fs::create_dir_all(&dir)?;
        {
            let mut w = saman::lock(&self.watcher);
            if w.is_none() {
                *w = Some(self.start_watch()?);
            }
        }
        self.watch_path(&dir);
        Ok(())
    }

    /// The watch also follows `dir` (when [`Service::follow`] made one): a folder that cannot be watched is told and left.
    pub(super) fn watch_path(&self, dir: &Path) {
        if let Some(os) = saman::lock(&self.watcher).as_mut()
            && let Err(e) = os.watch(dir, RecursiveMode::Recursive)
        {
            tracing::info!(dir = %dir.display(), "streams: a folder is not watched: {e}");
        }
    }

    fn start_watch(self: &Arc<Self>) -> villa::Result<notify::RecommendedWatcher> {
        let (tx, rx) = std::sync::mpsc::channel::<Vec<PathBuf>>();
        let os = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
            let paths = match res {
                Ok(ev) if matches!(ev.kind, EventKind::Access(_)) => return,
                Ok(ev) if ev.need_rescan() => Vec::new(),
                Ok(ev) => ev.paths,
                // a lost word: everything is looked at again
                Err(_) => Vec::new(),
            };
            if tx.send(paths).is_err() {
                tracing::debug!("streams: the OS watch ended");
            }
        })
        .map_err(|e| villa::Error::internal(format!("the streams' OS watch: {e}")))?;
        let weak = Arc::downgrade(self);
        saman::spawn_thread("streams-watch", move || {
            // the watcher is dropped with the service, which closes the channel and ends this loop
            while let Ok(mut paths) = rx.recv() {
                while let Ok(more) = rx.try_recv() {
                    paths.extend(more);
                }
                let Some(svc) = weak.upgrade() else {
                    break;
                };
                svc.on_seen(&paths);
            }
        })?;
        Ok(os)
    }

    /// One pass for the paths the OS named (none: a lost word, so every journal is read).
    fn on_seen(&self, paths: &[PathBuf]) {
        let journals = self.dir.join("journals");
        let worktrees = self.dir.join("worktrees");
        let mut intake = paths.is_empty();
        let mut changed: BTreeMap<u64, BTreeSet<PathBuf>> = BTreeMap::new();
        for p in paths {
            if p.starts_with(&journals) {
                intake = true;
            } else if let Ok(rel) = p.strip_prefix(&worktrees) {
                let mut parts = rel.components();
                if let Some(id) = parts
                    .next()
                    .and_then(|c| c.as_os_str().to_str())
                    .and_then(|s| s.parse::<u64>().ok())
                {
                    changed
                        .entry(id)
                        .or_default()
                        .insert(parts.as_path().to_path_buf());
                }
            }
        }
        if intake {
            let (projects, noted) = (self.projects(), self.noted.clone());
            let (waits, told) = (self.waits.clone(), self.hooks().quarantined);
            if let Err(e) =
                self.call_sync(move |st| intake_all(st, &projects, &noted, &waits, &*told))
            {
                tracing::warn!("streams: a pass over the journals failed: {}", e.message());
            }
        }
        let hooks = self.hooks();
        for (id, rels) in changed {
            let s = StreamId(id);
            let (dir, h) = (self.worktree_path(s), hooks.clone());
            let rels: Vec<PathBuf> = rels.into_iter().collect();
            let found = self.call_sync(move |st| {
                let Some(who) = agent_of(st, s) else {
                    return Ok(Vec::new());
                };
                check_inner(st, &h, &who, &dir, s, &rels)
            });
            match found {
                Ok(Ok(violations)) => violations.iter().for_each(|v| (hooks.note)(v)),
                Ok(Err(e)) | Err(e) => {
                    tracing::warn!(
                        stream = id,
                        "streams: a worktree check failed: {}",
                        e.message()
                    );
                }
            }
        }
    }
}
