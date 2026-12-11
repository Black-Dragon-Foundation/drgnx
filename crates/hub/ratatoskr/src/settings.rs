//! The settings the hub reads itself live in `hattr`; this module re-exports them, so every `crate::settings::…` path
//! still holds.  [`agents`] (the editors the agents' settings tools ask) lives in `kall`.

use notify::{RecursiveMode, Watcher};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub use hattr::*;

pub use kall::editors as agents;

/// The hub applies an edit of a settings file at once: the OS tells the hub that a file in a watched folder changed, a
/// changed stamp reads the files again ([`crate::front::Front::refresh_settings`]: a file that does not parse keeps
/// the last good values and tells the problem, as at start). The folders are those of [`Settings::watched_files`],
/// followed again at each event and each time a project is served. No timer and no poll: the task waits on a channel.
/// The task is an owner of TREE: its stop ends it, and with it the OS watcher it holds (the watcher's thread joins as it
/// drops).
pub fn watch(front: &Arc<crate::front::Front>, tree: &saman::tree::Tree) {
    let weak = Arc::downgrade(front);
    let settings = front.settings.clone();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<()>();
    let os = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
        if matches!(&res, Ok(ev) if matches!(ev.kind, notify::EventKind::Access(_))) {
            return;
        }
        if tx.send(()).is_err() {
            tracing::debug!("settings: the files' watch ended");
        }
    });
    let mut os = match os {
        Ok(os) => os,
        Err(e) => {
            tracing::warn!("settings: the files are not watched, an edit needs a restart: {e}");
            return;
        }
    };
    // its notices go to the editors, so it is a tracked task like any that writes to a client
    crate::clock::spawn_in(tree, "settings:watch", async move {
        let mut dirs: HashSet<PathBuf> = HashSet::new();
        loop {
            let hop = {
                let settings = settings.clone();
                crate::clock::blocking(move |b| {
                    follow(b, &settings, &mut os, &mut dirs);
                    (os, dirs)
                })
                .await
            };
            match hop {
                Ok((o, d)) => {
                    os = o;
                    dirs = d;
                }
                Err(e) => {
                    tracing::warn!("settings: the files are not watched any more: {e}");
                    return;
                }
            }
            // an edit made before the folders were watched, or while they were looked at again, is seen here
            let changed = {
                let settings = settings.clone();
                crate::clock::blocking(move |b| settings.files_changed(b))
                    .await
                    .unwrap_or(false)
            };
            if changed {
                let Some(front) = weak.upgrade() else {
                    return;
                };
                front.refresh_settings().await;
            }
            tokio::select! {
                told = rx.recv() => {
                    if told.is_none() {
                        return;
                    }
                    while rx.try_recv().is_ok() {}
                }
                () = settings.served_moved().notified() => {}
            }
            if weak.strong_count() == 0 {
                return;
            }
        }
    });
}

/// The OS watches the folder of each settings file (the nearest folder that exists, for a file whose folder is not made
/// yet: the folder's making is an event, and the next call watches deeper), and no other.
fn follow(
    b: &saman::Blocking,
    settings: &Settings,
    os: &mut notify::RecommendedWatcher,
    dirs: &mut HashSet<PathBuf>,
) {
    let want: HashSet<PathBuf> = settings
        .watched_files()
        .iter()
        .filter_map(|f| nearest_folder(b, f))
        .collect();
    for gone in dirs.difference(&want).cloned().collect::<Vec<_>>() {
        if let Err(e) = os.unwatch(&gone) {
            tracing::debug!(dir = %gone.display(), "settings: unwatch: {e}");
        }
        dirs.remove(&gone);
    }
    for dir in want {
        if dirs.contains(&dir) {
            continue;
        }
        match os.watch(&dir, RecursiveMode::NonRecursive) {
            Ok(()) => {
                dirs.insert(dir);
            }
            Err(e) => {
                tracing::info!(dir = %dir.display(), "settings: a folder is not watched: {e}");
            }
        }
    }
}

/// The folder of FILE, or the nearest one above it that exists.
fn nearest_folder(b: &saman::Blocking, file: &Path) -> Option<PathBuf> {
    file.ancestors()
        .skip(1)
        .find(|d| eitri::fs::is_dir(b, &d))
        .map(Path::to_path_buf)
}
