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
//!   moved or whose rows do not have the need is re-diffed, any other is left. The gate waits for the tree's jobs in the same
//!   time: a seed that has not ended leaves the base answering, a check that has not ended leaves the stored rows, and the
//!   lag is named.
//!
//! **One short wait for one query** ([`Patience`], [`GATE_WAIT`]): the proofs, the step, the pass and the check take from one
//! time, each ends with its event, and what is started goes on without the query. A query does not wait for long work at
//! all ([`Inner::waits_until`]): it answers from the rows that there are, and names the files that lack when it knows them.
//!
//! A file that is there and cannot be read (`hrafn::unread`) is a lag of its checkout's answers, with its path. No event tells
//! that it can be read again, so each query looks at these files first, and brings the rows up when one of them changed.
//!
//! The event source is an accelerator, never the only way: no step needs an event that may have been dropped.

use super::flight::Served;
use super::track::{Lacks, Need};
use super::*;
use crate::search::parts;
use hrafn::{Freshness, LagWhy, Lagging};

/// How long one query may still wait. The time is counted once, from the query's start, and each of its waits takes from
/// it.
#[derive(Clone, Copy, Debug)]
pub(super) struct Patience {
    until: stund::Instant,
    /// The caller wants the pass itself: it waits also behind long work.
    for_pass: bool,
}

/// What FUT gives, or that the wait ended at UNTIL, which says nothing of FUT: the caller asks the record what the rows
/// have. A deadline, because a proof, a pass or a check can take any time and the query answers without it; the event
/// itself ends the wait before that.
async fn before<F: Future>(until: stund::Instant, fut: F) -> Result<F::Output, stund::Elapsed> {
    let left = until.saturating_duration_since(clock::now());
    clock::timeout(left, fut).await
}

impl Project {
    /// Before a query, the base up to the checkout: the events written, and the diff of a listing when the rows do not have
    /// what the query needs (at most [`DIFF_LIMIT`] named, the listing reads and hashes only the files whose status moved).
    /// The pass that ran, and what the answer lags in.
    pub async fn base_gate(&self) -> Result<(Option<Refresh>, Freshness), ProjectError> {
        self.base_gate_within(self.inner.patience()).await
    }

    /// [`base_gate`](Self::base_gate) in what PATIENCE leaves of the query's time.
    pub(super) async fn base_gate_within(
        &self,
        patience: Patience,
    ) -> Result<(Option<Refresh>, Freshness), ProjectError> {
        self.inner.join_main_soon();
        let proved = self.inner.proof(hrafn::MAIN_TREE, patience).await;
        let need = self.inner.tracks.need(hrafn::MAIN_TREE, proved);
        self.base_gated(need, patience).await
    }

    /// [`base_gate`](Self::base_gate) after its proof: the base has what NEED names, or the answer lags.
    pub(super) async fn base_gated(
        &self,
        mut need: Need,
        patience: Patience,
    ) -> Result<(Option<Refresh>, Freshness), ProjectError> {
        let inner = &self.inner;
        let mut lags = Vec::new();
        let mut ran = None;
        // The step and the pass queue behind other work. Each runs to its end without us, and the answer names what the
        // rows lack.
        let until = inner.waits_until(patience);
        // a pass is needed; it is for more than files that are known; and one of these did not end in time
        let (mut pass, mut whole, mut unlisted) = (false, false, false);
        if let Ok(Err(e)) = parts::part("events", before(until, inner.take_events())).await {
            tracing::warn!(
                "search: the events of {} before a query: {e}",
                inner.root.display()
            );
            lags.push(Lagging::of(LagWhy::BasePass));
        } else {
            // reads only, of git's files and the store's readers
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
            } else {
                if moved {
                    // the event of it can still be on its way: only a listing from now on is of this commit
                    need = inner.tracks.need(hrafn::MAIN_TREE, false);
                }
                // files whose step is on its way need no listing: the step writes them
                whole = matches!(runnable, Some(Due::All(_)))
                    || inner.tracks.lacks(hrafn::MAIN_TREE, need) == Lacks::Unknown
                    || inner.unread_moved(hrafn::View::Base, &inner.base).await?
                    || hrafn::index::langs_stale(&inner.store).await?;
                pass = whole || runnable.is_some();
            }
        }
        if pass {
            match parts::part("pass", before(until, inner.listed_pass())).await {
                Ok(Some(Ok(r))) => ran = r,
                Ok(Some(Err(e))) => {
                    tracing::warn!(
                        "search: the diff of {} before a query: {e}",
                        inner.root.display()
                    );
                    lags.push(Lagging::of(LagWhy::BasePass));
                }
                // it goes on without us: what lacks is files that are known, or not known before it ends
                Ok(None) | Err(stund::Elapsed) => unlisted = whole,
            }
        }
        // before the reads that say what lags: a change of the records after this tells the answer
        let settles = inner.settles.load(std::sync::atomic::Ordering::SeqCst);
        let owed = parts::part("owed", inner.store.owed_paths()).await?;
        if lags.is_empty() {
            // what the rows lack now: the events that no step has written, and what still waits for a pass (one that did not
            // end in time, a file that changed under its pass, a change that came meanwhile). A file whose parse is owed has
            // its own lag below
            let unended = matches!(
                hrafn::state::index_state(&inner.store).await?,
                hrafn::state::IndexState::Failed { .. } | hrafn::state::IndexState::Building { .. }
            );
            let events = inner.lacking(hrafn::MAIN_TREE, need, &inner.base).await?;
            let due = hrafn::state::due(&inner.store, now_ms(), &NOW, false).await?;
            let files = match (events, due) {
                _ if unended || unlisted => None,
                (Some(files), None) => Some(files),
                (Some(mut files), Some(Due::Files(dirty))) => {
                    let dirty = dirty.into_iter().filter(|f| !owed.contains(f)).collect();
                    files.extend(inner.shown(dirty, &inner.base).await?);
                    Some(files)
                }
                _ => None,
            };
            match files {
                None => lags.push(Lagging::of(LagWhy::BasePass)),
                Some(files) if files.is_empty() => {}
                Some(files) => lags.push(Lagging::with_files(LagWhy::BasePass, files)),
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
        if lags.iter().any(|l| l.why == LagWhy::BasePass) {
            inner.lag_said(settles);
        }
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
            checkout: self.inner.base.clone(),
            state: None,
            fresh,
        })
    }

    /// The base's rows brought up to the checkout, for a caller that wants the pass itself and not a quick answer: it waits up
    /// to [`PASS_WAIT`], also behind other work.
    pub async fn fresh_for_query(&self) -> Result<Option<Refresh>, ProjectError> {
        let patience = Patience {
            until: clock::now() + PASS_WAIT.max(*saman::lock(&self.inner.gate_wait)),
            for_pass: true,
        };
        Ok(self.base_gate_within(patience).await?.0)
    }
}

impl Inner {
    /// What a query that begins now may wait.
    pub(super) fn patience(&self) -> Patience {
        Patience {
            until: clock::now() + *saman::lock(&self.gate_wait),
            for_pass: false,
        }
    }

    /// Until when a query with PATIENCE waits for tier 1's work: not at all while a job runs that is older than the gate's
    /// wait. That job is no small edit (a first pass, a new commit, a worktree's first rows), so what is behind it does not
    /// come in the time of a query.
    fn waits_until(&self, patience: Patience) -> stund::Instant {
        let now = clock::now();
        let long = *saman::lock(&self.gate_wait);
        let behind_long = (*saman::lock(&self.turn_began))
            .is_some_and(|began| now.saturating_duration_since(began) >= long);
        if behind_long && !patience.for_pass {
            now
        } else {
            patience.until
        }
    }

    /// The files that the rows of the tree KEY at ROOT lack of NEED; none when more can lack than files that are known.
    async fn lacking(
        self: &Arc<Self>,
        key: &str,
        need: Need,
        root: &Path,
    ) -> Result<Option<Vec<String>>, ProjectError> {
        let files = match self.tracks.lacks(key, need) {
            Lacks::Nothing => return Ok(Some(Vec::new())),
            Lacks::Unknown => return Ok(None),
            Lacks::Files(files) => files,
        };
        Ok(Some(self.shown(files, root).await?))
    }

    /// The ones of FILES under ROOT that an answer may name. A file that the deny-list keeps out is in no answer, so it is no
    /// lag either: its save is an event, and marks it for the next pass, like any other.
    async fn shown(
        self: &Arc<Self>,
        files: Vec<String>,
        root: &Path,
    ) -> Result<Vec<String>, ProjectError> {
        let (me, root) = (self.clone(), root.to_path_buf());
        Ok(clock::blocking(move |b| {
            let sieve = norn::deny::Sieve::default();
            files
                .into_iter()
                .filter(|f| me.allowed_at(b, &root, f, &sieve))
                .collect()
        })
        .await
        .map_err(io::Error::other)?)
    }

    /// [`diff_pass`](Self::diff_pass) as a job of its own, and its result: a query that stops waiting ends neither the listing
    /// nor the pass, or a listing that is longer than a query's patience would never end. None: the project ended.
    async fn listed_pass(self: &Arc<Self>) -> Option<Result<Option<Refresh>, ProjectError>> {
        let (done, result) = tokio::sync::oneshot::channel();
        let me = self.clone();
        self.job(clock::spawn("search:listing", async move {
            if let Err(Err(e)) = done.send(me.diff_pass().await) {
                tracing::warn!("search: the diff of {}: {e}", me.root.display());
            }
        }));
        result.await.ok()
    }

    /// H is one of the project's running jobs ([`Inner::jobs`]).
    pub(super) fn job(&self, h: crate::clock::Spawned<()>) {
        let mut jobs = saman::lock(&self.jobs);
        jobs.retain(|h| !h.is_finished());
        jobs.push(h);
    }

    /// The listing diffed against the store, a pass when any file differs (or a grammar arrived). Asks that come while a
    /// listing runs share the one after it ([`Flight`]): a burst costs at most two listings, and each ask is served by a
    /// listing that began after it. The pass that ran is the answer of the ask that made the listing; the others get none.
    async fn diff_pass(self: &Arc<Self>) -> Result<Option<Refresh>, ProjectError> {
        match self.listings.ask(|| self.diff_pass_once()).await {
            Served::Ran(r) => r,
            Served::Shared { failed: false } => Ok(None),
            Served::Shared { failed: true } => {
                Err(io::Error::other("the base's listing for this ask failed").into())
            }
        }
    }

    /// One listing of the base, diffed against the store in a turn of tier 1.
    async fn diff_pass_once(self: &Arc<Self>) -> Result<Option<Refresh>, ProjectError> {
        let seen = self.listed_now().await?;
        #[cfg(feature = "test-hooks")]
        {
            let hold = saman::lock(&self.listing_hold).take();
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
    /// cookie did not come back within PATIENCE; the caller checks the tree itself. A cookie that did not come back is said
    /// in the log one time, and no query asks for the next one before it comes ([`track::Tracks::proves`]). The file's own
    /// making and its removal wait for the disk, so each is a job that a query does not wait for past its time.
    pub(super) async fn proof(self: &Arc<Self>, key: &str, patience: Patience) -> bool {
        let Some(w) = self.watcher() else {
            return false;
        };
        if !self.tracks.proves(key) {
            return false;
        }
        let (made, mut id) = tokio::sync::oneshot::channel();
        let (me, watcher, k) = (self.clone(), w.clone(), key.to_string());
        self.job(clock::spawn("search:proof", async move {
            let of = (watcher.clone(), k.clone());
            let file = clock::blocking(move |b| of.0.cookie(b, &of.1)).await;
            if let Err(file) = made.send(file) {
                // the disk answers again: the next query asks for a proof
                me.tracks.proof_came(&k);
                if let Ok(Some(id)) = file {
                    me.forget(watcher, k, id);
                }
            }
        }));
        let id = match parts::part("proof-file", before(patience.until, &mut id)).await {
            Ok(Ok(Ok(Some(id)))) => id,
            Ok(_) => return false,
            Err(stund::Elapsed) => {
                // first the record, then the end of the wait: the job that finds nobody waiting takes the word back
                self.proof_is_late(key);
                id.close();
                if let Ok(file) = id.try_recv() {
                    self.tracks.proof_came(key);
                    if let Ok(Some(id)) = file {
                        self.forget(w, key.to_string(), id);
                    }
                }
                return false;
            }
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
        if let Ok(back) = parts::part("proof", before(patience.until, back)).await {
            return back;
        }
        // it can have come at this moment
        if saman::lock(&self.cookies).remove(&want) {
            return true;
        }
        self.proof_is_late(key);
        self.forget(w, want.0, want.1);
        false
    }

    /// No query asks for a proof of the tree KEY before the late one comes; said in the log one time.
    fn proof_is_late(&self, key: &str) {
        if self.tracks.proof_late(key) {
            tracing::warn!(
                "search: the watcher did not tell in time of the file that a query made in the git folder of {key}: each \
                 query checks that checkout itself until it does"
            );
        }
    }

    /// The file of the proof ID of the tree KEY goes: nobody waits for its event.
    fn forget(&self, w: Arc<hrafn::ProjectWatch>, key: String, id: u64) {
        self.job(clock::spawn("search:proof", async move {
            annall::done(
                clock::blocking(move |b| hrafn::Watch::forget_cookie(&*w, b, &key, id)).await,
                "clock::blocking",
            );
        }));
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
        // no answer is made of this: the caller asks the record what the rows have
        if let Err(stund::Elapsed) = before(until, idle).await {
            tracing::debug!("search: a query stopped waiting for worktree {}", t.0);
        }
    }

    /// Waits until the worktree KEY is not being opened, or until UNTIL.
    pub(super) async fn wait_opened(&self, key: &str, patience: Patience) {
        let mut changed = self.idle.subscribe();
        let opened = async {
            while self.is_opening(key) {
                if changed.changed().await.is_err() {
                    return;
                }
            }
        };
        if let Err(stund::Elapsed) = before(self.waits_until(patience), opened).await {
            tracing::debug!("search: a query answers while worktree {key} is opened");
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
        patience: Patience,
    ) -> Result<(TreeState, Freshness), ProjectError> {
        // the jobs that the step started, or another query's: they can be all that is missing
        self.wait_idle(t, self.waits_until(patience)).await;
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
                if self.tracks.lacks(key, need) == Lacks::Unknown
                    || self.unread_moved(hrafn::View::Tree(t), root).await?
                {
                    self.start(t, key, Job::Check);
                }
            }
            _ => {
                self.start(t, key, Job::Seed);
            }
        }
        self.wait_idle(t, self.waits_until(patience)).await;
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
            match self.lacking(key, need, root).await? {
                None => lags.push(Lagging::of(LagWhy::Checking)),
                Some(files) if files.is_empty() => {}
                Some(files) => lags.push(Lagging::with_files(LagWhy::Checking, files)),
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
