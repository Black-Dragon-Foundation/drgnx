//! The settings the hub reads itself live in `hattr`; this module re-exports them, so every `crate::settings::…` path
//! still holds.  [`agents`] (the editors the agents' settings tools ask) lives in `kall`.

use crate::dirwatch::Aim;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub use hattr::*;

pub use kall::editors as agents;

/// The hub applies an edit of a settings file at once: the OS tells the hub that a file in a watched folder changed, a
/// changed stamp reads the files again ([`crate::front::Front::refresh_settings`]: a file that does not parse keeps
/// the last good values and tells the problem, as at start). The folders are those of [`Settings::watched_files`],
/// followed again at each event and each time a project is served. No timer and no poll: the task waits on a channel.
/// The task is an owner of TREE: its stop ends it, and with it the watches it holds (each is a subscriber of the
/// process's one OS watch, `eitri::watch`).
pub fn watch(front: &Arc<crate::front::Front>, tree: &saman::tree::Tree) {
    let weak = Arc::downgrade(front);
    let settings = front.settings.clone();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<()>();
    // its notices go to the editors, so it is a tracked task like any that writes to a client
    crate::clock::spawn_in(tree, "settings:watch", async move {
        let mut dirs: HashMap<PathBuf, Aim> = HashMap::new();
        loop {
            let hop = {
                let settings = settings.clone();
                let tx = tx.clone();
                crate::clock::blocking(move |b| {
                    follow(b, &settings, &tx, &mut dirs);
                    dirs
                })
                .await
            };
            match hop {
                Ok(d) => {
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

/// The OS watches the folder of each settings file, and no other: DIRS has one [`Aim`] for each, which also hears a folder
/// that is not made yet, goes, or is made again.
fn follow(
    b: &saman::Blocking,
    settings: &Settings,
    tx: &tokio::sync::mpsc::UnboundedSender<()>,
    dirs: &mut HashMap<PathBuf, Aim>,
) {
    let want: HashSet<PathBuf> = settings
        .watched_files()
        .iter()
        .filter_map(|f| f.parent().map(Path::to_path_buf))
        .collect();
    // a watch that is no longer wanted ends as it drops
    dirs.retain(|d, _| want.contains(d));
    for dir in want {
        dirs.entry(dir.clone())
            .or_insert_with(|| Aim::new(dir))
            .aim(b, tx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use eitri::watch::{Kinds, Spec};

    /// Pattern C: the OS's queue is taken to its end (`Watch::flush`) before each look; no wait and no clock. The config
    /// folder goes and comes back before the task looks again: an edit in the new folder is heard.
    #[test]
    fn an_edit_is_heard_after_the_config_folder_is_made_again() {
        saman::entry(|b| {
            let home = tempfile::tempdir().unwrap();
            let config = home.path().join("config");
            eitri::fs::create_dir(b, &config).unwrap();
            let db_dir = tempfile::tempdir().unwrap();
            let (_store, db) = crate::runtime_db::open(b, db_dir.path()).unwrap();
            let settings = Settings::new();
            settings.open(config.clone(), db);
            let (barrier, _events) = eitri::watch::watch(Spec {
                path: db_dir.path().to_path_buf(),
                kinds: Kinds::CREATE,
                recursive: false,
            })
            .unwrap();
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            let mut words = || {
                barrier.flush();
                std::iter::from_fn(|| rx.try_recv().ok()).count()
            };
            let mut dirs = HashMap::new();
            follow(b, &settings, &tx, &mut dirs);
            eitri::fs::remove_dir_all(b, &config).unwrap();
            eitri::fs::create_dir(b, &config).unwrap();
            assert_ne!(words(), 0, "the folder went");
            follow(b, &settings, &tx, &mut dirs);
            eitri::fs::write(b, config.join("settings.toml"), "").unwrap();
            assert_ne!(words(), 0, "an edit in the new folder");
        })
        .unwrap();
    }
}
