//! The project's watcher for the trees sessions work in: a second reader of its one stream of events (`Project::tap`), never a
//! second `notify` watcher. It does three things for each project, once: the files that change reach the index's overlays
//! as hints (the overlay of a worktree is checked again for them), the merge queue's ref watcher reads the same events,
//! and the integration branches are watched by their refs. A tree joins the project's watcher once.
//!
//! The streams take what changed in a tree from the sessions' claims, never from this watcher.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use hrafn::WatchEvent;

use crate::host::Host;

/// The projects whose events reach the overlays, and the trees the watchers serve: each once.
#[derive(Default)]
pub struct Taps {
    projects: Mutex<BTreeSet<PathBuf>>,
    trees: Mutex<BTreeSet<String>>,
}

/// A file that changed in a tree of the project: the tree's key (`hrafn::MAIN_TREE` for the main checkout, else
/// [`muninn::search::key::worktree_key`]) and the path relative to the tree's root.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Touched {
    pub worktree: String,
    pub path: String,
}

impl muninn::search::project::FileVersion for Touched {
    fn worktree_path(self) -> (String, String) {
        (self.worktree, self.path)
    }
}

/// What the watcher's event EV means to the index's overlays: the file it names. Git moves, locks and a lost queue are the
/// overlays' own: they watch their trees.
pub fn touched(ev: &WatchEvent) -> Option<Touched> {
    match ev {
        WatchEvent::File { tree, rel } => Some(Touched {
            worktree: tree.clone(),
            path: rel.clone(),
        }),
        _ => None,
    }
}

/// The watcher of the project the git worktree ROOT belongs to serves ROOT (a session starts there): its file events reach
/// the project's overlays as hints, and the merge queue's ref watcher and the integration branches' refs are watched.
/// None for a folder that is no git worktree, or one a sandboxed agent touched (plain git never runs there).
pub async fn watch_folder(f: &dyn Host, root: &Path) {
    let r = root.to_path_buf();
    let dirs = crate::clock::blocking(move |b| stofn::gitdirs::git_dirs(b, &r))
        .await
        .ok()
        .flatten();
    let Some((git_dir, _common)) = dirs else {
        return;
    };
    // the ledger read waits on work.db's read lock (std, held by others for a while): it runs on a blocking thread, never
    // on a worker (a worker held there stalls the runtime's tasks: `timeline/cap-prunes-finished-first`)
    let (git, handle, r) = (
        f.runs().git(),
        tokio::runtime::Handle::current(),
        root.to_path_buf(),
    );
    let sandboxed = crate::clock::blocking(move |_b| {
        handle.block_on(async move { git.is_touched(&r).await.unwrap_or(true) })
    })
    .await
    .unwrap_or(true);
    if sandboxed {
        return;
    }
    let key = muninn::search::key::worktree_key(root, &git_dir);
    if !saman::lock(&f.taps().trees).insert(key.clone()) {
        return;
    }
    let Ok(project) = f.index_project(root).await else {
        saman::lock(&f.taps().trees).remove(&key);
        return;
    };
    // the tree's key among the project's watcher: main is `MAIN_TREE`, a worktree joins the one watcher under its key
    let (t, p, g) = (root.to_path_buf(), project.clone(), git_dir);
    let added = crate::clock::blocking(move |b| {
        if eitri::fs::canonicalize(b, &t).is_ok_and(|r| r == p.base_root()) {
            return true;
        }
        let spec = hrafn::TreeSpec {
            key: muninn::search::key::worktree_key(&t, &g),
            root: t.clone(),
            gitdir: g,
        };
        match p.add_tree(b, spec) {
            Ok(()) => true,
            Err(e) => {
                tracing::warn!("search: {} runs unwatched: {e}", t.display());
                false
            }
        }
    })
    .await
    .unwrap_or(false);
    if !added {
        saman::lock(&f.taps().trees).remove(&key);
        return;
    }
    if !saman::lock(&f.taps().projects).insert(project.base_root().to_path_buf()) {
        return;
    }
    // the merge queue's ref watcher reads the same watcher's git events (once per repository)
    f.ref_watches().watch(
        project.base_root().to_path_buf(),
        project.tap(),
        f.tools().db().clone(),
        f.settings().clone(),
    );
    // the integration branches are watched by their refs: a merge made in a worktree the hub does not watch lands too
    let watched = project.clone();
    let branches = match f
        .settings()
        .integration_branches_in(project.base_root())
        .await
    {
        Ok(branches) => branches,
        Err(e) => {
            tracing::warn!("search: the integration branches are not watched by their refs: {e}");
            Vec::new()
        }
    };
    annall::done(
        crate::clock::blocking(move |b| {
            for branch in &branches {
                watched.watch_ref(b, branch);
            }
        })
        .await,
        "the integration branches' ref watches",
    );
    // the files that change reach the project's overlays (once per project): one thread owns the blocking read of the tap
    let (tx, rx) = tokio::sync::broadcast::channel(1024);
    // the feed's task and the tap's thread are the project's own: its close ends them (the tap's channel closes then)
    if let Some(feed) = project.feed(rx) {
        project.own_task(feed);
    }
    let tap = project.tap();
    match saman::spawn_thread("search:tap", move |b| {
        while let Ok(ev) = saman::recv(b, &tap) {
            if let Some(t) = touched(&ev)
                && tx.send(t).is_err()
            {
                return;
            }
        }
    }) {
        Ok(thread) => project.own_thread(thread),
        Err(e) => {
            tracing::warn!("search: {} runs unwatched: {e}", root.display());
            saman::lock(&f.taps().projects).remove(project.base_root());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // pattern: D
    #[test]
    fn a_watcher_event_of_a_file_is_a_hint_for_its_overlay() {
        let file = WatchEvent::File {
            tree: "t1".into(),
            rel: "src/a.rs".into(),
        };
        assert_eq!(
            touched(&file),
            Some(Touched {
                worktree: "t1".into(),
                path: "src/a.rs".into()
            })
        );
        for other in [
            WatchEvent::Git { tree: "t1".into() },
            WatchEvent::Rules { tree: "t1".into() },
            WatchEvent::Lock {
                tree: "t1".into(),
                held: true,
            },
            WatchEvent::Overflow,
            WatchEvent::Ref {
                branch: "main".into(),
            },
        ] {
            assert_eq!(touched(&other), None, "{other:?}");
        }
    }
}
