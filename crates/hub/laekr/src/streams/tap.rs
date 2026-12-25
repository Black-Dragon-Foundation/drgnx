//! The checkouts that sessions and editors work in, in their projects' watchers. A project has one watcher, which more
//! checkouts join; the index's overlays and the merge queue's ref watcher read its one stream of events.
//!
//! Who works in a checkout holds it in the hub's list of open projects ([`watch_folder`]), and one task ([`follow`])
//! brings each checkout that is held into the watcher of its project. A project that closes and opens again has a new
//! watcher and a new epoch, so the task joins its checkouts again.
//!
//! The streams take what changed in a tree from the sessions' claims, never from this watcher.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Weak};

use stjorn::host::HeldBy;
use straumr::{Cursor, PROJECTS};
use tokio::sync::watch;

use crate::host::Host;

/// How far [`follow`] is: the version of the list of open projects whose checkouts have joined their watchers (none: the
/// task does not run).
pub struct Followed(Arc<watch::Sender<Option<u64>>>);

impl Default for Followed {
    fn default() -> Followed {
        Followed(Arc::new(watch::Sender::new(None)))
    }
}

impl Followed {
    /// Waits until the task has followed the list as it was at VERSION. No wait when the task does not run: the hub does
    /// not serve yet, or it stops.
    async fn at(&self, version: u64) {
        let mut now = self.0.subscribe();
        let there = now.wait_for(|at| at.is_none_or(|at| at >= version)).await;
        drop(there);
    }
}

/// The task runs as long as this lives: whoever waits for it goes on when it ends.
struct Runs(Arc<watch::Sender<Option<u64>>>);

impl Runs {
    fn followed(&self, version: u64) {
        self.0.send_replace(Some(version));
    }
}

impl Drop for Runs {
    fn drop(&mut self) {
        self.0.send_replace(None);
    }
}

/// The checkouts that are in their project's watcher: for each project, its epoch and the checkouts that joined.
#[derive(Default)]
struct Joined(BTreeMap<String, (u64, BTreeSet<PathBuf>)>);

/// The task that keeps each held checkout of the hub HOST's open projects in the watcher of its project, as long as the
/// hub runs. It wakes when the list of open projects changes.
pub async fn follow(host: Weak<dyn Host>) {
    let Some(h) = host.upgrade() else { return };
    let mut news = h.bus().subscribe([Cursor::start(PROJECTS.into())]);
    let runs = Runs(h.followed().0.clone());
    runs.followed(0);
    drop(h);
    let mut joined = Joined::default();
    loop {
        // the first delivery is the list's head: what was open before is followed too
        news.next().await;
        while news.try_next().is_some() {}
        let version = news.cursors().map(|c| c.version).max().unwrap_or(0);
        let Some(h) = host.upgrade() else { return };
        joined.step(&*h).await;
        runs.followed(version);
    }
}

impl Joined {
    /// Each checkout that the list of F says to follow, and that is not in its project's watcher yet, joins it. One that
    /// cannot join is tried again at the next change of the list.
    async fn step(&mut self, f: &dyn Host) {
        let open = f.projects().open();
        self.0
            .retain(|id, (epoch, _)| open.iter().any(|p| p.id == *id && p.epoch == *epoch));
        for p in open {
            let (_, joined) = self
                .0
                .entry(p.id.clone())
                .or_insert_with(|| (p.epoch, BTreeSet::new()));
            for root in p.checkouts {
                if joined.contains(&root) {
                    continue;
                }
                let Some(gitdir) = git_dir(f, &root).await else {
                    continue;
                };
                let at = root.clone();
                let named =
                    crate::clock::blocking(move |b| muninn::search::key::checkout(b, &at, &gitdir));
                // a folder that went away meanwhile
                let Ok(Ok(tree)) = named.await else {
                    continue;
                };
                if f.projects().join(&p.id, p.epoch, tree).await {
                    joined.insert(root);
                }
            }
        }
    }
}

/// The git folder of the checkout ROOT. None for a folder that is no git worktree, or one a sandboxed agent touched (plain
/// git never runs there).
async fn git_dir(f: &dyn Host, root: &Path) -> Option<PathBuf> {
    let r = root.to_path_buf();
    let (git_dir, _common) = crate::clock::blocking(move |b| stofn::gitdirs::git_dirs(b, &r))
        .await
        .ok()??;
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
    (!sandboxed).then_some(git_dir)
}

/// WHO works in the checkout ROOT from now on: its project is open and WHO holds the checkout, so the hub follows it.
/// Returns when it is in the project's watcher (or cannot be). Nothing for a folder that [`git_dir`] has none of.
pub async fn watch_folder(f: &dyn Host, root: &Path, who: HeldBy) {
    if git_dir(f, root).await.is_none() || !f.projects().hold(root, who).await {
        return;
    }
    if let Some(list) = f.bus().head(&PROJECTS.into()) {
        f.followed().at(list.version).await;
    }
}
