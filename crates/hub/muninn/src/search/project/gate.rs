//! The gate: before a query is answered, its view is brought up to the checkout's git state as it is now, or the answer
//! says what lags (the cache rule, `AGENTS.md` "State: one owner, one writer": a derived index is keyed by a version read
//! at query time, never by a reading of the last seconds).
//!
//! One order for both kinds of view, and it counts:
//! 1. **The proofs** (a cookie of each tree: every event up to now has come back). With none (no watcher, a lost one, a
//!    cookie that is late) only a listing from now on can answer.
//! 2. **The need** ([`track::Need`]), read after the proofs: the last doubt and the last event of each tree. It is a value
//!    of this query, and what comes later is the next query's.
//! 3. **One step** that takes the events of every tree and writes them.
//! 4. **What is still missing**, and only that: the record says whether the rows have the need, and nothing else does.
//!
//! - **The base** is checked against its stamp too (the commit HEAD names, `built_from`). When it moved, something waits for
//!   a pass, or the rows do not have the need, the files are listed and diffed, with no quiet period: the quiet period is for
//!   passes nobody waits for. `index.lock` held means git is writing: the last pass answers, and the lag says so. All of it
//!   is waited for within [`Project::set_gate_wait`] (it queues behind tier 1's other work, as after a hub start): past
//!   it the answer is of the stored rows and says `BasePass`. After it the store is asked once more what waits: a file that
//!   changed under its pass is named with the same reason.
//! - **A worktree** is checked against its stamp (`tree.head`, `tree.index_stat`). A seeding tree is seeded, one whose stamp
//!   moved or whose rows do not have the need is re-diffed, any other is left. The gate waits for the tree's jobs within
//!   [`Project::set_gate_wait`] (2 s by default): a seed that has not ended leaves the base answering, a check that has not
//!   ended leaves the stored rows, and the lag is named.
//!
//! A file that is there and cannot be read (`hrafn::unread`) is a lag of its checkout's answers, with its path. No event tells
//! that it can be read again, so each query looks at these files first, and brings the rows up when one of them changed.
//!
//! The event source is an accelerator, never the only way: no step needs an event that may have been dropped.

use super::flight::Served;
use super::track::Need;
use super::*;
use hrafn::{Freshness, LagWhy, Lagging};

impl Project {
    /// Before a query, the base up to the checkout: the events written, and the diff of a listing when the rows do not have
    /// what the query needs (at most [`DIFF_LIMIT`] named, the listing reads and hashes only the files whose status moved).
    /// The pass that ran, and what the answer lags in.
    pub async fn base_gate(&self) -> Result<(Option<Refresh>, Freshness), ProjectError> {
        self.inner.join_main().await;
        let proved = self.inner.proof(hrafn::MAIN_TREE).await;
        let need = self.inner.tracks.need(hrafn::MAIN_TREE, proved);
        self.base_gated(need).await
    }

    /// [`base_gate`](Self::base_gate) after its proof: the base has what NEED names, or the answer lags.
    pub(super) async fn base_gated(
        &self,
        mut need: Need,
    ) -> Result<(Option<Refresh>, Freshness), ProjectError> {
        let inner = &self.inner;
        let mut lags = Vec::new();
        let mut ran = None;
        // The passes queue behind tier 1's other work (the first pass after a hub start, a worktree's seed): the gate waits
        // for them at most the gate's wait. A pass that was queued runs to its end without us (`saman::ordered`), and the
        // answer names it as the lag.
        let wait = *saman::lock(&inner.gate_wait);
        let passes = async {
            if let Err(e) = inner.take_events().await {
                tracing::warn!(
                    "search: the events of {} before a query: {e}",
                    inner.root.display()
                );
                lags.push(Lagging::of(LagWhy::BasePass));
                return Ok(());
            }
            let base = inner.base.clone();
            let (stamp, locked) =
                clock::blocking(move |b| (hrafn::stamp::of_root(b, &base), index_locked(b, &base)))
                    .await
                    .map_err(io::Error::other)?;
            let now = now_ms();
            let runnable = hrafn::state::due(&inner.store, now, &NOW, locked).await?;
            // the lock is all that holds this one back
            let waiting = hrafn::state::due(&inner.store, now, &NOW, false).await?;
            let built = inner.store.meta_get(hrafn::index::META_BUILT_FROM).await?;
            let moved = stamp.head.is_some() && stamp.head != built;
            if locked && (moved || (waiting.is_some() && runnable.is_none())) {
                lags.push(Lagging::of(LagWhy::GitLocked));
                return Ok(());
            }
            if moved {
                // the event of it can still be on its way: only a listing from now on is of this commit
                need = inner.tracks.need(hrafn::MAIN_TREE, false);
            }
            if runnable.is_some()
                || !inner.tracks.current(hrafn::MAIN_TREE, need)
                || inner.unread_moved(hrafn::View::Base, &inner.base).await?
                || hrafn::index::langs_stale(&inner.store).await?
            {
                match self.diff_pass().await {
                    Ok(r) => ran = r,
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
        if lags.is_empty()
            && (!inner.tracks.current(hrafn::MAIN_TREE, need)
                || matches!(
                    hrafn::state::index_state(&inner.store).await?,
                    hrafn::state::IndexState::Failed { .. }
                        | hrafn::state::IndexState::Building { .. }
                ))
        {
            lags.push(Lagging::of(LagWhy::BasePass));
        }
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
        lags.extend(inner.unread_lag(hrafn::View::Base).await?);
        let built = inner.store.meta_get(hrafn::index::META_BUILT_FROM).await?;
        Ok((
            ran,
            Freshness {
                at: None,
                base: built,
                lags,
                unplaced: 0,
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

    /// One listing of the base, diffed against the store in a turn of tier 1.
    async fn diff_pass_once(&self) -> Result<Option<Refresh>, ProjectError> {
        let seen = self.inner.listed_now().await?;
        #[cfg(feature = "test-hooks")]
        {
            let hold = saman::lock(&self.inner.listing_hold).take();
            if let Some(hold) = hold {
                hold.pass().await;
            }
        }
        self.turn(Turn::Diff(seen)).await
    }
}

impl Inner {
    /// The lag of the files of VIEW's checkout that cannot be read; none when each can.
    async fn unread_lag(&self, view: hrafn::View) -> Result<Option<Lagging>, ProjectError> {
        let (first, all) = self.store.unread_first(view).await?;
        let files: Vec<String> = first.into_iter().map(|(path, _)| path).collect();
        Ok((all > 0).then(|| Lagging::of_first(LagWhy::Unreadable, files, all)))
    }

    /// Whether a file of VIEW's checkout at ROOT that could not be read changed since, or is gone. No event tells that a
    /// permission came back, so a query looks at these files, and only at these: at most [`hrafn::unread::LOOKED`].
    async fn unread_moved(&self, view: hrafn::View, root: &Path) -> Result<bool, ProjectError> {
        let (rows, _) = self.store.unread_first(view).await?;
        if rows.is_empty() {
            return Ok(false);
        }
        let root = root.to_path_buf();
        Ok(
            clock::blocking(move |b| !hrafn::unread::all_still(b, &root, &rows))
                .await
                .map_err(io::Error::other)?,
        )
    }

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

    /// Waits until the tree T has no job in flight, or until UNTIL: then a job may still run, and the record says what the
    /// rows lack.
    async fn wait_idle(&self, t: hrafn::TreeId, until: stund::Instant) {
        let mut changed = self.idle.subscribe();
        let idle = async {
            while self.live(t, |l| l.jobs > 0) {
                // the project ended: no job says that it is done any more
                if changed.changed().await.is_err() {
                    return;
                }
            }
        };
        let left = until.saturating_duration_since(clock::now());
        match clock::timeout(left, idle).await {
            Ok(()) => {}
            // no answer is made of this: the caller asks the record what the rows have
            Err(stund::Elapsed) => {
                tracing::debug!("search: a query stopped waiting for worktree {}", t.0);
            }
        }
    }

    /// The tree T (key KEY, root ROOT) up to its checkout: what its rows lack of NEED is started, and the gate waits for it.
    /// The tree's state after, and what the answer lags in (the base's lags too).
    pub(super) async fn tree_gate(
        self: &Arc<Self>,
        t: hrafn::TreeId,
        key: &str,
        root: &Path,
        base: Freshness,
        mut need: Need,
    ) -> Result<(TreeState, Freshness), ProjectError> {
        let until = clock::now() + *saman::lock(&self.gate_wait);
        // the jobs that the step started, or another query's: they can be all that is missing
        self.wait_idle(t, until).await;
        let r = root.to_path_buf();
        let stamp = clock::blocking(move |b| hrafn::stamp::of_root(b, &r))
            .await
            .map_err(io::Error::other)?;
        let unmade = hrafn::TreeStage::Seeding(hrafn::SeedWhy::New);
        let row = self.store.trees().await?.into_iter().find(|r| r.id == t);
        // what is started does not depend on the time that is left: the next query finds it done
        match row {
            Some(row) if row.stage == hrafn::TreeStage::Seeded => {
                if row.head != stamp.head || row.index_stat != stamp.index {
                    // the event of it can still be on its way: only a check from now on is of this commit
                    need = self.tracks.need(key, false);
                }
                if !self.tracks.current(key, need)
                    || self.unread_moved(hrafn::View::Tree(t), root).await?
                {
                    self.start(t, key, Job::Check);
                }
            }
            _ => {
                self.start(t, key, Job::Seed);
            }
        }
        self.wait_idle(t, until).await;
        let row = self.store.trees().await?.into_iter().find(|r| r.id == t);
        let stage = row.as_ref().map_or(unmade, |r| r.stage);
        let mut lags = base.lags;
        if let hrafn::TreeStage::Seeding(why) = stage {
            lags.push(Lagging::of(match why {
                hrafn::SeedWhy::BaseMoved => LagWhy::SeedBaseMoved,
                hrafn::SeedWhy::New
                | hrafn::SeedWhy::Again
                | hrafn::SeedWhy::Rebuilt
                | hrafn::SeedWhy::Reset => LagWhy::Seeding,
            }));
        } else {
            if !self.tracks.current(key, need) {
                lags.push(Lagging::of(LagWhy::Checking));
            }
            // the tree answers with its own files: the main checkout's that cannot be read are not in question
            lags.retain(|l| l.why != LagWhy::Unreadable);
            lags.extend(self.unread_lag(hrafn::View::Tree(t)).await?);
        }
        Ok((
            self.tracks.state(key, stage),
            Freshness {
                at: row.and_then(|r| r.head),
                base: base.base,
                lags,
                unplaced: 0,
            },
        ))
    }
}
