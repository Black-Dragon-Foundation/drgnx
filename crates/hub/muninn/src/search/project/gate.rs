//! The gate: before a query is answered, its view is brought up to the checkout's git state as it is now, or the answer
//! says what lags (the cache rule, `AGENTS.md` "State: one owner, one writer": a derived index is keyed by a version read
//! at query time, never by a reading of the last seconds).
//!
//! - **The base** is checked against its stamp (the commit HEAD names, `built_from`) and the watcher's proof (a cookie:
//!   every event up to now has come back). A change the store says is due runs now, with no quiet period: the quiet
//!   period is for passes nobody waits for. `index.lock` held means git is writing: the last pass answers, and the lag
//!   says so. With no proof (no watcher, a lost one, a cookie that did not come back) the listing is diffed, as for a
//!   project with no watches. The passes are waited for within [`Project::set_gate_wait`] too (they queue behind tier 1's
//!   other work, as after a hub start): past it the answer is of the stored rows and says `BasePass`. After the passes the
//!   store is asked once more what waits: a file that changed under its pass is named with the same reason.
//! - **A worktree** is checked against its stamp (`tree.head`, `tree.index_stat`) and the proof. A seeding tree is seeded,
//!   a stale or unwatched one is re-diffed, a live and watched one with an unchanged stamp and a proof is left. The gate
//!   waits for the tree's jobs within [`Project::set_gate_wait`] (2 s by default): a seed that has not ended leaves the
//!   base answering, a check that has not ended leaves the stored rows, and the lag is named.
//!
//! The event source is an accelerator, never the only way: no step needs an event that may have been dropped.

use super::flight::Served;
use super::*;
use hrafn::{Freshness, LagWhy, Lagging};

/// No quiet period: what a query's gate applies.
const NOW: Settle = Settle {
    save: Duration::ZERO,
    git: Duration::ZERO,
};

impl Project {
    /// Before a query, the base up to the checkout: the pass that is due, or the diff of the listing (at most
    /// [`DIFF_LIMIT`] named, the listing reads and hashes only the files whose status moved). The pass that ran, and
    /// what the answer lags in.
    pub async fn base_gate(&self) -> Result<(Option<Refresh>, Freshness), ProjectError> {
        let inner = &self.inner;
        let watched = saman::lock(&inner.events).is_some();
        let proved = watched && inner.proof(hrafn::MAIN_TREE).await;
        let base = inner.base.clone();
        let (stamp, locked) =
            clock::blocking(move |b| (hrafn::stamp::of_root(b, &base), index_locked(b, &base)))
                .await
                .map_err(io::Error::other)?;
        let mut lags = Vec::new();
        let mut ran = None;
        // The passes queue behind tier 1's other work (the first pass after a hub start, a worktree's seed): the gate waits
        // for them at most the gate's wait. A pass that was queued runs to its end without us (`saman::ordered`), and the
        // answer names it as the lag.
        let wait = *saman::lock(&inner.gate_wait);
        let passes = async {
            if watched {
                match self.tick_with(&NOW).await {
                    Ok(r) => ran = r,
                    Err(e) => {
                        tracing::warn!(
                            "search: the pass of {} before a query: {e}",
                            inner.root.display()
                        );
                        lags.push(Lagging::of(LagWhy::BasePass));
                    }
                }
            }
            // what the store says is waiting, held back by git's lock or by a failed pass's retry
            let waiting = hrafn::state::due(&inner.store, now_ms(), &NOW, false).await?;
            let built = inner.store.meta_get(hrafn::index::META_BUILT_FROM).await?;
            let moved = stamp.head.is_some() && stamp.head != built;
            if locked && (waiting.is_some() || moved) {
                lags.push(Lagging::of(LagWhy::GitLocked));
            } else if !watched || !proved || moved {
                match self.diff_pass().await {
                    Ok(r) => ran = r.or(ran),
                    Err(e) => {
                        tracing::warn!(
                            "search: the diff of {} before a query: {e}",
                            inner.root.display()
                        );
                        lags.push(Lagging::of(LagWhy::BasePass));
                    }
                }
            }
            Ok::<(), ProjectError>(())
        };
        match clock::timeout(wait, passes).await {
            Ok(done) => done?,
            Err(stund::Elapsed) => lags.push(Lagging::of(LagWhy::BasePass)),
        }
        if !lags.iter().any(|l| l.why == LagWhy::BasePass)
            && matches!(
                hrafn::state::index_state(&inner.store).await?,
                hrafn::state::IndexState::Failed { .. } | hrafn::state::IndexState::Building { .. }
            )
        {
            lags.push(Lagging::of(LagWhy::BasePass));
        }
        // one lag of each reason: a failed tick and a failed diff are one lag of the base's pass
        lags.dedup_by(|a, b| a.why == b.why && a.files.is_empty() && b.files.is_empty());
        let owed = inner.store.owed_paths().await?;
        // what still waits after the gate's passes: a file that changed under its pass, a change that came meanwhile. A file
        // whose parse is owed has its own lag below
        if !lags
            .iter()
            .any(|l| matches!(l.why, LagWhy::GitLocked | LagWhy::BasePass))
        {
            match hrafn::state::due(&inner.store, now_ms(), &NOW, false).await? {
                Some(Due::All(_)) => lags.push(Lagging::of(LagWhy::BasePass)),
                Some(Due::Files(mut files)) => {
                    files.retain(|f| !owed.contains(f));
                    if !files.is_empty() {
                        lags.push(Lagging::with_files(LagWhy::BasePass, files));
                    }
                }
                None => {}
            }
        }
        // tier 1 is behind when the gate could not bring the base up (git's lock, a failed or unfinished pass) or a save
        // is owed; with the store thread saying its disk is saturated, the answer says that is why
        let behind = !owed.is_empty()
            || lags
                .iter()
                .any(|l| matches!(l.why, LagWhy::GitLocked | LagWhy::BasePass));
        if super::pressure::store_busy(&inner.store.pressure(), behind, eykt::clock::now()) {
            lags.push(Lagging::with_files(LagWhy::StoreBusy, owed.clone()));
        }
        if !owed.is_empty() {
            lags.push(Lagging::with_files(LagWhy::Owed, owed));
        }
        let built = inner.store.meta_get(hrafn::index::META_BUILT_FROM).await?;
        Ok((
            ran,
            Freshness {
                at: None,
                base: built,
                lags,
            },
        ))
    }

    /// The base as a view, after its gate.
    pub async fn base_view(&self) -> Result<ViewOf, ProjectError> {
        let (_, fresh) = self.base_gate().await?;
        Ok(ViewOf {
            view: hrafn::View::Base,
            worktree: None,
            root: self.inner.base.clone(),
            state: None,
            fresh,
        })
    }

    /// Before a query, for a project with no watches or no proof: the blobs diffed, tier 1 when any differ. Kept for the
    /// callers that want the pass only.
    pub async fn fresh_for_query(&self) -> Result<Option<Refresh>, ProjectError> {
        Ok(self.base_gate().await?.0)
    }

    /// The listing diffed against the store, a pass when any file differs (or a grammar arrived). Asks that come while a
    /// listing runs share the one after it ([`Flight`]): a burst costs at most two listings, and each ask is served by a
    /// listing that began after it. The pass that ran is the answer of the ask that made the listing; the others get none.
    async fn diff_pass(&self) -> Result<Option<Refresh>, ProjectError> {
        match self.inner.listings.ask(|| self.diff_pass_once()).await {
            Served::Ran(r) => r,
            Served::Shared { failed: false } => Ok(None),
            Served::Shared { failed: true } => {
                Err(io::Error::other("the base's listing for this ask failed").into())
            }
        }
    }

    /// One listing of the base, diffed against the store.
    async fn diff_pass_once(&self) -> Result<Option<Refresh>, ProjectError> {
        let inner = self.inner.clone();
        let ticket = hrafn::state::ticket(&inner.store).await?;
        let listed = clock::blocking(move |b| inner.list(b))
            .await
            .map_err(io::Error::other)??;
        let d = hrafn::fresh::diff(&self.inner.store, &listed, DIFF_LIMIT).await?;
        // a mark that is older than this listing goes with a pass, also when nothing differs any more: with no watcher
        // nothing else runs that pass, and the mark would be a lag of every answer
        let waiting = hrafn::state::due(&self.inner.store, now_ms(), &NOW, false).await?;
        if d.is_empty()
            && waiting.is_none()
            && !hrafn::index::langs_stale(&self.inner.store).await?
        {
            return Ok(None);
        }
        Ok(Some(self.refresh_as(None, Some((ticket, listed))).await?))
    }
}

impl Inner {
    /// Whether the watcher proves it has sent every event of the tree KEY up to now (Watchman's cookie: a file made in the
    /// tree's gitdir, whose own event comes back after every earlier one). False: no watcher, no proof to give, or the
    /// cookie did not come back within [`COOKIE_WAIT`]; the caller checks the tree itself.
    pub(super) async fn proof(&self, key: &str) -> bool {
        let Some(w) = self.watcher() else {
            return false;
        };
        let k = key.to_string();
        let id = match clock::blocking(move |b| w.cookie(b, &k)).await {
            Ok(Some(id)) => id,
            _ => return false,
        };
        let want = (key.to_string(), id);
        let mut arrived = self.arrived.subscribe();
        let back = async {
            loop {
                if saman::lock(&self.cookies).remove(&want) {
                    return true;
                }
                if arrived.changed().await.is_err() {
                    return false;
                }
            }
        };
        match clock::timeout(COOKIE_WAIT, back).await {
            Ok(back) => {
                if !back {
                    saman::lock(&self.cookies).remove(&want);
                }
                back
            }
            // we stopped waiting: there is no proof, and the caller checks the tree itself
            Err(stund::Elapsed) => {
                saman::lock(&self.cookies).remove(&want);
                false
            }
        }
    }

    /// Waits until the tree T has no job in flight, at most the gate's wait: whether it has none (`false`: the gate's
    /// wake-ups ended), or `Elapsed` when we stopped waiting (a check may still run).
    async fn wait_idle(&self, t: hrafn::TreeId) -> Result<bool, stund::Elapsed> {
        let wait = *saman::lock(&self.gate_wait);
        let mut changed = self.idle.subscribe();
        let idle = async {
            loop {
                if self.live(t, |l| l.jobs == 0) {
                    return true;
                }
                if changed.changed().await.is_err() {
                    return false;
                }
            }
        };
        clock::timeout(wait, idle).await
    }

    /// The tree T (key KEY, root ROOT) up to its checkout: what it needs is started, and the gate waits for it. The
    /// tree's state after, and what the answer lags in (the base's lags too).
    pub(super) async fn tree_gate(
        self: &Arc<Self>,
        t: hrafn::TreeId,
        key: &str,
        root: &Path,
        base: Freshness,
    ) -> Result<(hrafn::TreeState, Freshness), ProjectError> {
        let rows = self.store.trees().await?;
        let row = rows.iter().find(|r| r.id == t);
        let state = row.map_or(hrafn::TreeState::Seeding(hrafn::SeedWhy::New), |r| r.state);
        let (watched, failed) = self.live(t, |l| (l.watched, l.failed));
        match state {
            hrafn::TreeState::Seeding(_) => {
                self.start(t, Job::Seed);
            }
            hrafn::TreeState::Live if watched => {
                let proved = self.proof(key).await;
                let r = root.to_path_buf();
                let stamp = clock::blocking(move |b| hrafn::stamp::of_root(b, &r))
                    .await
                    .map_err(io::Error::other)?;
                let same = row.is_some_and(|r| r.head == stamp.head && r.index_stat == stamp.index);
                if !proved || !same || failed {
                    self.start(t, Job::Check);
                }
            }
            _ => {
                // every query checks it, never a reading of the last seconds: while a check runs, one more runs after
                // it (an edit during the check is in the next)
                self.live(t, |l| l.checked = Some(stund::Pace::sent_at(clock::now())));
                self.start(t, Job::Check);
            }
        }
        // the answer says "checking" unless the tree was seen idle with no failed job; we stopped waiting is not "idle"
        let ended = matches!(self.wait_idle(t).await, Ok(true)) && !self.live(t, |l| l.failed);
        let row = self.store.trees().await?.into_iter().find(|r| r.id == t);
        let state = row.as_ref().map_or(state, |r| r.state);
        let mut lags = base.lags;
        if let hrafn::TreeState::Seeding(why) = state {
            lags.push(Lagging::of(match why {
                hrafn::SeedWhy::BaseMoved => LagWhy::SeedBaseMoved,
                hrafn::SeedWhy::New | hrafn::SeedWhy::Again => LagWhy::Seeding,
            }));
        } else if !ended || matches!(state, hrafn::TreeState::Stale(_)) {
            lags.push(Lagging::of(LagWhy::Checking));
        }
        Ok((
            state,
            Freshness {
                at: row.and_then(|r| r.head),
                base: base.base,
                lags,
            },
        ))
    }
}
