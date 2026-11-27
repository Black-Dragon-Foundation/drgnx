//! The git facts of a folder that `hello` and the report tools need (its worktree, HEAD, branch), read once per folder
//! and kept: a tool call answers from them and never waits on a second git.
//!
//! - **Warm.** The hub reads a folder's facts in the background when a bridge attaches ([`GitFacts::warm`]).
//! - **First fill.** A call that finds no facts waits for the one fill under way (or starts it); nothing else waits.
//! - **Stale.** Facts older than [`STALE`] answer at once and are read again in the background, once at a time.
//!
//! The git itself is a [`GitRun`], so a test can hold it.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use mimir::BoxFuture;

/// How long facts are served without a background read.
pub const STALE: Duration = Duration::from_secs(30);

/// git ARGS in DIR: the first line of its output, or `None` when git fails or times out.
pub type GitRun =
    Arc<dyn Fn(PathBuf, Vec<String>) -> BoxFuture<'static, Option<String>> + Send + Sync>;

/// What git says of a folder. `top` is as git printed it; the rest is `None` when the folder is no worktree.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Facts {
    pub top: Option<String>,
    pub head: Option<String>,
    pub branch: Option<String>,
}

#[derive(Default)]
struct Slot {
    facts: Mutex<Option<(Facts, stund::Instant)>>,
    /// Held while the first fill runs: a second caller waits here for it, never starting a git of its own.
    first: tokio::sync::Mutex<()>,
    refreshing: AtomicBool,
}

pub struct GitFacts {
    run: GitRun,
    slots: Mutex<HashMap<PathBuf, Arc<Slot>>>,
}

async fn read(run: &GitRun, dir: &Path) -> Facts {
    let git = |args: &[&str]| {
        run(
            dir.to_path_buf(),
            args.iter().map(|a| (*a).to_owned()).collect(),
        )
    };
    let top = git(&["rev-parse", "--show-toplevel"]).await;
    if top.is_none() {
        return Facts::default();
    }
    let (head, branch) = tokio::join!(
        git(&["rev-parse", "HEAD"]),
        git(&["branch", "--show-current"])
    );
    Facts { top, head, branch }
}

impl GitFacts {
    pub fn new(run: GitRun) -> Arc<GitFacts> {
        Arc::new(GitFacts {
            run,
            slots: Mutex::default(),
        })
    }

    fn slot(&self, dir: &Path) -> Arc<Slot> {
        saman::lock(&self.slots)
            .entry(dir.to_path_buf())
            .or_default()
            .clone()
    }

    /// DIR's facts: the kept ones at once (read again in the background when stale), else those of the first fill.
    pub async fn get(self: &Arc<GitFacts>, dir: &Path) -> Facts {
        let slot = self.slot(dir);
        let kept = saman::lock(&slot.facts).clone();
        if let Some((facts, at)) = kept {
            if at.elapsed() > STALE && !slot.refreshing.swap(true, Ordering::SeqCst) {
                self.refresh(dir, slot);
            }
            return facts;
        }
        let _first = slot.first.lock().await;
        if let Some((facts, _)) = &*saman::lock(&slot.facts) {
            return facts.clone();
        }
        let facts = read(&self.run, dir).await;
        *saman::lock(&slot.facts) = Some((facts.clone(), stund::Instant::now()));
        facts
    }

    fn refresh(self: &Arc<GitFacts>, dir: &Path, slot: Arc<Slot>) {
        let (me, dir) = (self.clone(), dir.to_path_buf());
        saman::spawn("norn-git-facts", async move {
            let facts = read(&me.run, &dir).await;
            *saman::lock(&slot.facts) = Some((facts, stund::Instant::now()));
            slot.refreshing.store(false, Ordering::SeqCst);
        })
        .detach("a background read of a folder's git facts ends by itself");
    }

    /// Reads DIR's facts in the background, as a bridge attaches.
    pub fn warm(self: &Arc<GitFacts>, dir: &Path) {
        let (me, dir) = (self.clone(), dir.to_path_buf());
        saman::spawn("norn-git-warm", async move {
            me.get(&dir).await;
        })
        .detach("a warm-up read ends by itself");
    }
}
