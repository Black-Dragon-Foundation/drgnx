//! Tier 1's passes (the watcher's events taken, the store's due pass run) and the fresh step of tier 2 (an edit's dirty
//! set embedded first); a move out of `project.rs` (Hrafn B3).

use super::*;

/// The free pages of the allocator go back ([`draugr::heap::trim`]), off the runtime's workers.
pub(super) async fn give_back_free_pages() {
    match clock::blocking(|_b| draugr::heap::trim()).await {
        Ok(Err(e)) if e.kind() != villa::Kind::Unavailable => {
            tracing::warn!("search: {}", e.message());
        }
        Ok(_) => {}
        Err(e) => tracing::warn!("search: the trim did not run: {e}"),
    }
}

impl Inner {
    /// What a pass, a save or a tree's job wrote made one more n-gram segment: the index's merger looks for merges. A
    /// merge changes no answer, so no pass, gate or job waits for it; the merger takes its steps one at a time, each its
    /// own small transaction, and waits between them while the store's thread says its disk is saturated
    /// ([`pressure::calm`]). One task, started by the first ask; `Notify` keeps an ask that came while it worked.
    pub(super) fn merge_soon(self: &Arc<Self>) {
        self.merge_asked
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.merge_kick.notify_one();
        if self
            .merger_started
            .swap(true, std::sync::atomic::Ordering::AcqRel)
        {
            return;
        }
        let me = self.clone();
        let h = clock::spawn("search:merge", async move {
            loop {
                me.merge_kick.notified().await;
                let asked = me.merge_asked.load(std::sync::atomic::Ordering::SeqCst);
                let begun = clock::now();
                let steps = me.merged_steps().await;
                let merged = !matches!(steps, Ok(0));
                match steps {
                    Ok(0) => {}
                    Ok(n) => tracing::info!(
                        "search: the index of {} merged in {n} steps, {} ms",
                        me.root.display(),
                        clock::now().saturating_duration_since(begun).as_millis()
                    ),
                    Err(e) => {
                        tracing::warn!("search: the index merge of {}: {e}", me.root.display())
                    }
                }
                // a merge that took steps has ended: what it freed goes back to the system. Before the word, so that who
                // waits for the merges finds it done
                if merged {
                    give_back_free_pages().await;
                    #[cfg(feature = "test-hooks")]
                    me.merge_trims
                        .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                }
                me.merge_done.send_modify(|d| *d = (*d).max(asked));
            }
        });
        saman::lock(&self.owned).push(h);
    }

    /// What [`hrafn::maintain`] does (the base view's delta folded when it is due, then the merge a step at a time until
    /// nothing is due), with the wait of [`pressure::calm`] before the fold and each step. How many steps it took.
    async fn merged_steps(&self) -> Result<usize, hrafn::StoreError> {
        pressure::calm(&self.store).await;
        if let Some(fold) = self.store.fold_begin(hrafn::View::Base).await? {
            self.store.fold_swap(fold).await?;
        }
        let mut steps = 0;
        for _ in 0..hrafn::ngram::merge::MAX_STEPS {
            pressure::calm(&self.store).await;
            if hrafn::ngram::merge::step(&self.store).await? == hrafn::ngram::merge::MergeStep::Idle
            {
                break;
            }
            steps += 1;
        }
        Ok(steps)
    }

    /// The pass that the store says is due, with how long the driver still waits for it. A git change waits for its quiet
    /// period, and each pass over everything keeps its pace ([`pace`]); a save waits until it has settled, a failed pass for
    /// its retry. No time: it is due now and no clock has to bring it back.
    async fn next_pass(&self) -> Result<Option<(Cause, Option<Duration>)>, ProjectError> {
        let base = self.base.clone();
        let locked = clock::blocking(move |b| index_locked(b, &base))
            .await
            .map_err(io::Error::other)?;
        let now = now_ms();
        let left = hrafn::state::due_in(&self.store, now, &SETTLE, locked)
            .await?
            .map(|ms| Duration::from_millis(u64::try_from(ms).unwrap_or(0)));
        Ok(
            match hrafn::state::due(&self.store, now, &NOW, locked).await? {
                Some(Due::All(cause @ (Cause::Git | Cause::Overflow | Cause::Rule))) => {
                    let quiet = left.unwrap_or(Duration::ZERO);
                    let wait = saman::lock(&self.pace).wait(quiet, clock::now());
                    Some((cause, Some(wait)))
                }
                // a failed pass, at its retry or brought forward by a save: a listing that fails is not repeated at the
                // speed of the saves. With no time, a pass that a kill cut or the project's first: due from the start, by
                // no event
                Some(Due::All(cause)) => {
                    let wait = left.map(|quiet| saman::lock(&self.pace).wait(quiet, clock::now()));
                    Some((cause, wait))
                }
                Some(Due::Files(_)) => Some((Cause::Edit, left)),
                // a failed pass before its retry
                None => left.map(|wait| (Cause::Startup, Some(wait))),
            },
        )
    }

    /// The cause of the pass that the driver runs now, if one is due.
    pub(super) async fn due_now(&self) -> Result<Option<Cause>, ProjectError> {
        if let Some((cause, wait)) = self.next_pass().await? {
            return Ok(wait.is_none_or(|w| w.is_zero()).then_some(cause));
        }
        let built = self
            .store
            .meta_get(hrafn::index::META_BUILT_FROM)
            .await?
            .is_some();
        if !built {
            return Ok(Some(Cause::Startup));
        }
        // a grammar built (or a pack changed) since the last pass: the files parse again, though none changed
        Ok(hrafn::index::langs_stale(&self.store)
            .await?
            .then_some(Cause::Parse))
    }

    /// How long until the driver has something to do by time alone ([`Project::tick_in`]).
    pub(super) async fn tick_in(&self) -> Result<Option<Duration>, ProjectError> {
        // never sooner than one quiet period: a pass that did not clear what is due is not tried again at once
        let pass = self
            .next_pass()
            .await?
            .and_then(|(_, wait)| wait)
            .map(|wait| wait.max(SAVE_DEBOUNCE));
        // a step that failed: the store gives no event when it takes writes again, so it is tried once more by time
        let step = (!saman::lock(&self.untaken).is_empty()).then(|| hrafn::state::retry_after(1));
        let sweep = (*saman::lock(&self.swept))
            .map(|t| TREE_SWEEP.saturating_sub(clock::now().saturating_duration_since(t)));
        Ok([pass, step, sweep].into_iter().flatten().min())
    }

    /// The watcher's events that came (copied to the taps): the worktrees' go to their overlays (an overflow lost events
    /// of every tree), the main checkout's into the store (a save's path dirty, a git change or an overflow a pass over
    /// everything due).
    ///
    /// Taken means written: the take and the write are one job of [`Inner::taking`], one at a time and to its end, whoever
    /// stops waiting for it. So a caller that comes meanwhile waits for the step before it, and reads a store that has
    /// its events. Nothing in the step waits for tier 1, the gate or this queue (a tree's job is only started).
    pub(super) async fn take_events(self: &Arc<Self>) -> Result<(), ProjectError> {
        let me = self.clone();
        self.taking
            .run(async move { me.events_step().await })
            .await?
    }

    /// One step: what the last one could not write and what came since, written. An error gives all of it back in memory,
    /// so it also holds when the store is the cause; the next event, the driver's retry or a query tries again, and a query
    /// that finds the step failing says that it lags.
    async fn events_step(self: &Arc<Self>) -> Result<(), ProjectError> {
        let (taken, at) = self.taken_now();
        let wrote = self.write_events(&taken, at).await;
        if wrote.is_err() {
            *saman::lock(&self.untaken) = taken;
        } else if !taken.is_empty() {
            self.settle();
        }
        wrote
    }

    /// The records say something new of the rows. An answer that named a lag of the pass is told by one change of the
    /// store, after the records: the batches publish before the records say that they are in, so the last of them is no
    /// sign of the end.
    pub(super) fn settle(self: &Arc<Self>) {
        self.settles
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.tell_lag();
    }

    /// An answer names a lag of the pass that it read when [`Inner::settle`] had run SETTLES times: when it ran since,
    /// no other call tells this answer.
    pub(super) fn lag_said(self: &Arc<Self>, settles: u64) {
        self.lag_told
            .store(true, std::sync::atomic::Ordering::SeqCst);
        if self.settles.load(std::sync::atomic::Ordering::SeqCst) != settles {
            self.tell_lag();
        }
    }

    /// The change that an answer with a lag waits for, when there is one. As a job: no caller waits for the writer.
    fn tell_lag(self: &Arc<Self>) {
        if !self
            .lag_told
            .swap(false, std::sync::atomic::Ordering::SeqCst)
        {
            return;
        }
        let me = self.clone();
        self.job(clock::spawn("search:lag-end", async move {
            if let Err(e) = me.store.tell().await {
                tracing::warn!(
                    "search: the end of a pass of {} could not be told: {e}",
                    me.root.display()
                );
            }
        }));
    }

    /// The events out of their queue, behind what the last step gave back, and the step's number in the count of the
    /// records. Each event goes to the taps here, once.
    fn taken_now(&self) -> (events::Taken, u64) {
        let mut taken = std::mem::take(&mut *saman::lock(&self.untaken));
        let batch = self.tracks.take();
        {
            let mut taps = saman::lock(&self.taps);
            taps.retain(|t| batch.events.iter().all(|e| t.send(e.clone()).is_ok()));
        }
        let at = batch.at;
        taken.take(batch);
        (taken, at)
    }

    /// TAKEN with each folder that went away as a change of the files that the rows of TREES have below it (past the queue's
    /// cap, one overflow). A folder of that name that is there again changes nothing: each file is read as it is now.
    async fn unfolded(
        &self,
        taken: &events::Taken,
        trees: &[hrafn::TreeRow],
    ) -> Result<events::Taken, ProjectError> {
        let mut out = taken.clone();
        for (key, dir) in std::mem::take(&mut out.folders) {
            let tree = trees.iter().find(|r| r.key == key).map(|r| r.id);
            // a worktree that is not registered has no rows
            if tree.is_none() && key != hrafn::MAIN_TREE {
                continue;
            }
            for path in hrafn::save::below(&self.store, tree, &dir).await? {
                out.file(key.clone(), path);
            }
        }
        out.bound();
        Ok(out)
    }

    /// TAKEN by the step AT, into the store; what is a worktree's goes to a job of it. The records say that the step is
    /// written only after the last write that can fail.
    async fn write_events(
        self: &Arc<Self>,
        taken: &events::Taken,
        at: u64,
    ) -> Result<(), ProjectError> {
        // the files that just changed are embedded before the rest; a step that is tried again notes them again
        self.note_recent(taken.hints.values().flatten());
        self.note_recent(taken.saves.iter());
        #[cfg(feature = "test-hooks")]
        self.events_hook().await?;
        let trees = self.store.trees().await?;
        let taken = &self.unfolded(taken, &trees).await?;
        let now = now_ms();
        if !taken.saves.is_empty() {
            // each save is one small commit with its row, grams and snapshot; what the fast path cannot vouch for is
            // dirty for the pass, and a change of the rules' or git's own files makes every path's answers due again
            let saves: Vec<hrafn::save::Save> = taken
                .saves
                .iter()
                .cloned()
                .map(|path| hrafn::save::Save {
                    path,
                    seq: self
                        .save_seq
                        .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
                        + 1,
                })
                .collect();
            let me = self.clone();
            let ctx = hrafn::save::SaveCtx {
                root: &self.base,
                git: Arc::new(GitCli),
                door: Arc::new(GitCli),
                config: &self.config,
                allow: {
                    let sieve = norn::deny::Sieve::default();
                    Arc::new(move |b: &saman::Blocking, p: &str| me.allowed(b, p, &sieve))
                },
                now_ms: now,
            };
            let out = hrafn::save::saved(&self.store, &ctx, &saves).await?;
            if !out.to_pass.is_empty() {
                hrafn::state::mark_dirty(&self.store, &out.to_pass, Cause::Edit, now).await?;
            }
            if out.full_pass {
                self.pass_due(Cause::Git, now).await?;
            }
            self.merge_soon();
        }
        // one mark says it: a pass over everything serves each of them
        if taken.overflow {
            self.pass_due(Cause::Overflow, now).await?;
        } else if taken.joined {
            self.pass_due(Cause::Startup, now).await?;
        } else if taken.git || taken.rules.contains(hrafn::MAIN_TREE) {
            self.pass_due(Cause::Git, now).await?;
        }
        self.watch_by_new_rules(&taken.rules, &trees).await;
        // the main checkout's search file is a rule of each worktree
        let all = taken.overflow || taken.saves.contains(hrafn::files::REPO_FILE);
        let checked = |key: &String| {
            all || taken.gits.contains(key) || taken.lost.contains(key) || taken.rules.contains(key)
        };
        let jobs: Vec<(&hrafn::TreeRow, Job)> = trees
            .iter()
            .filter_map(|r| {
                if checked(&r.key) {
                    return Some((r, Job::Check));
                }
                let paths = taken.hints.get(&r.key)?.iter().cloned().collect();
                Some((r, Job::Recheck { paths, step: at }))
            })
            .collect();
        // before the step counts as written, or a query could take a tree for current whose job has only begun
        for (r, _) in &jobs {
            self.tracks.owes(&r.key, at);
        }
        self.tracks.took(at);
        for (r, job) in jobs {
            self.start(r.id, &r.key, job);
        }
        Ok(())
    }

    /// A pass over everything is due for CAUSE since NOW, and the driver's pace counts from now.
    async fn pass_due(&self, cause: Cause, now: i64) -> Result<(), ProjectError> {
        hrafn::state::mark_due(&self.store, cause, now).await?;
        saman::lock(&self.pace).asked(clock::now());
        Ok(())
    }

    /// The store's failed pass as the wire has it: its kind, never the text of its error (`failure.detail`). Git's text can
    /// name a file outside the checkout or one that the user keeps out, and the store's text its file in the hub's folder.
    /// The driver and the gate of a query log the text; `search/index`, which only the user calls, answers with it.
    pub(super) async fn failed_pass(
        &self,
    ) -> Result<Option<runstav::methods::search::FailedPass>, ProjectError> {
        let state = hrafn::state::index_state(&self.store).await?;
        let hrafn::state::IndexState::Failed { failure, retry_at } = state else {
            return Ok(None);
        };
        let left = u64::try_from(retry_at.saturating_sub(now_ms())).unwrap_or(0);
        Ok(Some(runstav::methods::search::FailedPass {
            why: match failure.kind {
                hrafn::state::FailKind::List => runstav::methods::search::FailedPassWhy::List,
                hrafn::state::FailKind::Store => runstav::methods::search::FailedPassWhy::Store,
            },
            failures: failure.count,
            retry_in_s: left.div_ceil(1000),
        }))
    }

    /// The trees KEYS have new rules of which files count, so a folder without a watch can count now. Each one that is watched
    /// joins the watcher again, which keeps its watches and adds the missing ones. What changed in such a folder before that is
    /// in no event: a second doubt says so. A tree that cannot join again is lost.
    async fn watch_by_new_rules(&self, keys: &BTreeSet<String>, trees: &[hrafn::TreeRow]) {
        for key in keys.iter().filter(|key| self.tracks.watched(key)) {
            let Some(w) = self.watcher() else { return };
            let tree = trees.iter().find(|r| r.key == *key);
            if tree.is_none() && key != hrafn::MAIN_TREE {
                continue;
            }
            let spec = tree.map(|r| hrafn::TreeSpec {
                key: r.key.clone(),
                root: PathBuf::from(&r.root),
                gitdir: PathBuf::from(&r.git_dir),
            });
            let base = self.base.clone();
            let main = self.root.clone();
            let joined = clock::blocking(move |b| {
                let spec = spec.unwrap_or_else(|| main_spec(b, &base, &main));
                w.add_tree(b, spec)
            })
            .await
            .unwrap_or_else(|e| Err(hrafn::AddError::Other(e.to_string())));
            match joined {
                Ok(()) => self.tracks.doubt(key, track::Doubt::Rules),
                Err(e) => {
                    self.tracks.push(WatchEvent::Lost {
                        tree: key.clone(),
                        why: e.to_string(),
                    });
                    self.arrived.send_modify(|n| *n += 1);
                }
            }
        }
    }

    /// Test-hooks: the place between the take of the watcher's events and their write ([`Project::hold_events`],
    /// [`Project::fail_events_once`]).
    #[cfg(feature = "test-hooks")]
    async fn events_hook(&self) -> Result<(), ProjectError> {
        let hold = saman::lock(&self.events_hold).take();
        if let Some(hold) = hold {
            hold.pass().await;
        }
        if self
            .events_fail
            .swap(false, std::sync::atomic::Ordering::SeqCst)
        {
            let refused = io::Error::other("the test's store refuses the write");
            return Err(StoreError::Io(refused).into());
        }
        Ok(())
    }

    /// The main checkout's files as they are now, with the ticket that was taken before the listing began: what happens
    /// from then on can be missing in the files, and the ticket says so. The one place that lists them for the store.
    pub(super) async fn listed_now(self: &Arc<Self>) -> Result<Seen, ProjectError> {
        let begun = clock::now();
        saman::lock(&self.pace).begins();
        let ticket = track::Ticket {
            at: self.tracks.ticket(),
            stamp: hrafn::state::ticket(&self.store).await?,
            mark: self.save_seq.load(std::sync::atomic::Ordering::SeqCst),
        };
        // the token steps (git and the listing) on a blocking thread of their own: they may start a runtime of their
        // own, which they cannot inside the `block_on` that drives the pass
        let lister = self.clone();
        let (head, files) =
            clock::blocking(move |b| (GitCli.head(b, &lister.base).ok(), lister.list(b)))
                .await
                .map_err(io::Error::other)?;
        let now = clock::now();
        saman::lock(&self.pace).ended(now, now.saturating_duration_since(begun));
        Ok(Seen {
            ticket,
            head,
            files,
        })
    }

    /// TURN in tier 1's queue; none when it found nothing to write. A pass that ended the user's stop starts tier 2.
    pub(super) async fn turn(
        self: &Arc<Self>,
        turn: Turn,
    ) -> Result<Option<Refresh>, ProjectError> {
        let held = self.user() == UserState::Stopped;
        let ran = self.refresh_locked(turn).await?;
        if let Some(r) = &ran
            && self.end_stop(held, r.files_changed).await?
        {
            self.start_tier2();
            self.wake.notify_one();
        }
        Ok(ran)
    }

    /// Starts tier 2 (once; again when it ended), unless the user stopped it.
    pub(super) fn start_tier2(self: &Arc<Self>) {
        if self.user() == UserState::Stopped {
            return;
        }
        let mut t = saman::lock(&self.tier2_task);
        if t.as_ref().is_some_and(|h| !h.is_finished()) {
            return;
        }
        let inner = self.clone();
        let caller = format!("tier2 {}", inner.id);
        *t = Some(clock::spawn(
            "search:tier2",
            crate::search::engine::as_caller(caller, async move { inner.tier2().await }),
        ));
    }

    /// JOB, which is the running job of tier 1's queue: when it began is known until it ends, however it ends. Each job of
    /// that queue runs in here, and nothing else writes `turn_began`.
    pub(super) fn in_turn<T, J: Future<Output = T>>(
        &self,
        job: J,
    ) -> impl Future<Output = T> + use<T, J> {
        struct Turning(Arc<Mutex<Option<stund::Instant>>>);
        impl Drop for Turning {
            fn drop(&mut self) {
                *saman::lock(&self.0) = None;
            }
        }
        let began = self.turn_began.clone();
        async move {
            *saman::lock(&began) = Some(clock::now());
            let _turning = Turning(began);
            job.await
        }
    }

    /// Tier 1 now, one pass at a time: the listing (git and a read of every file) and the chunking (CPU work) run on
    /// the blocking pool, not on a runtime worker. A pass that changed files or left keys missing wakes tier 2. None: TURN
    /// found nothing to write.
    pub(super) async fn refresh_locked(
        self: &Arc<Self>,
        turn: Turn,
    ) -> Result<Option<Refresh>, ProjectError> {
        let me = self.clone();
        self.tier1
            .run(self.in_turn(async move {
                let ran = me.refreshed_once(turn).await;
                // a failure that repeats is told once: an asker would else start the failing pass again at each change
                let failed = ran.is_err();
                let was = me
                    .turn_failed
                    .swap(failed, std::sync::atomic::Ordering::SeqCst);
                if !(was && failed) {
                    me.settle();
                }
                ran
            }))
            .await
            .map_err(io::Error::other)?
    }

    async fn refreshed_once(self: &Arc<Self>, turn: Turn) -> Result<Option<Refresh>, ProjectError> {
        let (cause, seen) = match turn {
            Turn::Pass(cause) => (cause, self.listed_now().await?),
            Turn::Diff(seen) => match self.differs(&seen).await? {
                Some(cause) => (cause, seen),
                None => return Ok(None),
            },
        };
        #[cfg(feature = "test-hooks")]
        {
            let hold = saman::lock(&self.pass_hold).take();
            if let Some(hold) = hold {
                hold.pass().await;
            }
        }
        let at = seen.ticket.at;
        let job = self.clone();
        let rt = tokio::runtime::Handle::current();
        let begun = clock::now();
        let r = crate::clock::blocking(move |_b| rt.block_on(job.refresh(cause, seen)))
            .await
            .map_err(io::Error::other)??;
        #[cfg(feature = "test-hooks")]
        {
            let hold = saman::lock(&self.pass_end_hold).take();
            if let Some(hold) = hold {
                hold.pass().await;
            }
        }
        self.tracks.listed(hrafn::MAIN_TREE, at);
        // what the pass wrote made n-gram segments: the merger looks for merges after the pass has ended, never in it
        self.merge_soon();
        tracing::info!(
            "search: tier 1 of {}: {} files, {} chunks in {} batches, {} ms",
            self.root.display(),
            r.files_changed,
            r.chunks_written,
            r.batches,
            clock::now().saturating_duration_since(begun).as_millis()
        );
        // an `index now` may have waited for this pass alone, also for one that found nothing
        if r.keys_missing > 0 || r.files_changed > 0 || self.user_set().now {
            self.wake.notify_one();
        }
        Ok(Some(r))
    }

    /// Whether SEEN, listed before this turn of tier 1, needs a pass, and the cause when it is known (the pass finds the
    /// others itself). It is asked in the turn: a pass that ran before it can have written the rows of an older listing.
    async fn differs(&self, seen: &Seen) -> Result<Option<Option<Cause>>, ProjectError> {
        // a pass with a newer listing went first: its rows cover all that this listing has
        if self.tracks.last_listing(hrafn::MAIN_TREE) > seen.ticket.at {
            return Ok(None);
        }
        let Ok(files) = &seen.files else {
            return Ok(Some(None));
        };
        let differ = !hrafn::fresh::diff(&self.store, files, DIFF_LIMIT)
            .await?
            .is_empty();
        // a mark goes with a pass, also when nothing differs any more: with no watcher nothing else runs that pass, and
        // the mark would be a lag of every answer
        let due = hrafn::state::due(&self.store, now_ms(), &NOW, false).await?;
        let failed = matches!(
            hrafn::state::index_state(&self.store).await?,
            hrafn::state::IndexState::Failed { .. }
        );
        let built = self.store.meta_get(hrafn::index::META_BUILT_FROM).await?;
        let moved = built.is_none() || (seen.head.is_some() && seen.head != built);
        let languages = hrafn::index::langs_stale(&self.store).await?;
        if !differ && due.is_none() && !failed && !moved && !languages {
            self.tracks.listed(hrafn::MAIN_TREE, seen.ticket.at);
            return Ok(None);
        }
        Ok(Some(match due {
            Some(Due::All(cause)) => Some(cause),
            None if languages && !differ && !failed && !moved => Some(Cause::Parse),
            _ => None,
        }))
    }

    /// The caches fresh edits are embedded into first: those of the main chains' fingerprints (the built-in model's
    /// fills only while they idle).
    pub(super) async fn fresh_caches(&self) -> Result<Vec<Arc<VectorCache>>, ProjectError> {
        let mut out: Vec<Arc<VectorCache>> = Vec::new();
        for id in self
            .sources()
            .iter()
            .filter(|s| s.kind() != crate::search::sources::SourceKind::Builtin)
            .filter_map(|s| s.identity())
        {
            let c = self.caches.get(&id).await?;
            if !out.iter().any(|o| o.fp_hex() == c.fp_hex()) {
                out.push(c);
            }
        }
        Ok(out)
    }

    /// Some main cache has fresh edits to embed: tier 2 embeds them before the backlog, past the battery and typing
    /// holds.
    pub(super) async fn has_fresh(&self) -> bool {
        let Ok(caches) = self.fresh_caches().await else {
            return false;
        };
        for c in &caches {
            if self.fresh_paths(c).await.is_ok_and(|p| !p.is_empty()) {
                return true;
            }
        }
        false
    }

    /// The files fresh for CACHE now: an edit's pass wrote them within the window and CACHE lacks their keys.
    pub(super) async fn fresh_paths(
        &self,
        cache: &VectorCache,
    ) -> Result<Vec<String>, ProjectError> {
        let since = now_ms() - hrafn::state::FRESH_WINDOW.as_millis() as i64;
        Ok(hrafn::state::fresh_of(&self.store, cache, since).await?)
    }

    /// The keys CACHE lacks of PATHS' files (at most [`FRESH_KEYS`]).
    pub(super) async fn fresh_items(
        &self,
        cache: &VectorCache,
        paths: &[String],
    ) -> Result<Vec<Item>, ProjectError> {
        Ok(hrafn::missing_of(
            &self.store,
            cache,
            FRESH_KEYS,
            hrafn::query::DIR_WEIGHT > 0.0,
            paths,
        )
        .await?)
    }

    /// Tier 2's fresh step (Hrafn Task 36): each main chain fills its cache's keys of its fresh files past the battery
    /// rule (the user's pause and the disk floor still hold, in [`Inner::gates`]). A file is fresh for a cache until
    /// that cache has its keys; nothing is taken out here, and a step that fills nothing leaves them fresh. The chunk
    /// vectors written.
    pub(super) async fn fresh_pass(&self, slots: &mut [Slot]) -> Result<usize, ProjectError> {
        let mut chunks = 0;
        for slot in slots.iter_mut().filter(|s| !s.chain.is_builtin()) {
            let read = self.fresh_paths(&slot.cache).await?;
            if read.is_empty() {
                continue;
            }
            let items = self.fresh_items(&slot.cache, &read).await?;
            let batch = slot.chain.batch();
            let files = hrafn::work::Files {
                store: &self.store,
                order: &[],
            };
            for part in items.chunks(batch) {
                // the edits stay fresh, and the gates wait for the disk
                if slot.saturated() {
                    break;
                }
                let out = slot.chain.fill_fresh(&slot.cache, part, clock::now()).await;
                slot.chain.record_skipped(&files, &slot.cache).await?;
                match out {
                    FillOutcome::Filled { n, .. } => chunks += n,
                    // when the list moved, the pass over the backlog finds it too, and waits for it
                    FillOutcome::AllDown | FillOutcome::ListMoved | FillOutcome::Nothing => break,
                }
            }
        }
        Ok(chunks)
    }

    /// Tier 1's pass for CAUSE (none: a first build, a git change when the commit moved since the last pass, else an
    /// edit), over what [`Inner::refresh_locked`] SEEN before it. A listing that failed is the pass's failure, kept in
    /// the store. It runs on a blocking thread, under the `block_on` [`Inner::refresh_locked`] drives it with: it takes
    /// no token step of its own.
    pub(super) async fn refresh(
        &self,
        cause: Option<Cause>,
        seen: Seen,
    ) -> Result<Refresh, ProjectError> {
        let Seen {
            ticket,
            head,
            files,
        } = seen;
        let built = self.store.meta_get(hrafn::index::META_BUILT_FROM).await?;
        let cause = cause.unwrap_or(match &built {
            None => Cause::Startup,
            Some(b) if head.as_ref() != Some(b) => Cause::Git,
            Some(_) => Cause::Edit,
        });
        // the files' git recency is read again for the next batch
        {
            let mut r = saman::lock(&self.recency);
            *r = None;
        }
        // the pass reads each batch on saman's `FS` class, which gives this reader its token; eitri's read follows no
        // link in any component of the path
        let base = self.base.clone();
        let read = hrafn::read_with(move |b, p| {
            eitri::fs::read_capped(b, base.join(p), hrafn::files::MAX_FILE_BYTES)
        });
        let caches = self.models().await?;
        let refs: Vec<&VectorCache> = caches.iter().map(|c| c.as_ref()).collect();
        // the saves this pass serves head tier 2's order
        let saved: Vec<String> = hrafn::state::dirty(&self.store)
            .await?
            .into_iter()
            .filter(|r| r.cause == Cause::Edit)
            .map(|r| r.path)
            .collect();
        let pass = Pass {
            cause,
            head,
            at: now_ms(),
            mark: ticket.mark,
            served: ticket.stamp,
        };
        let r = hrafn::state::apply(&self.store, files, &read, &refs, &pass).await?;
        // the rows the pass wrote are stamped with their files' status once the racy window has passed (git's racy-clean
        // rule), so a scan trusts their bytes without a hash
        let now_ns = (clock::wall_secs() * 1e9) as i128;
        hrafn::save::restamp(&self.store, &self.base, now_ns).await?;
        self.note_recent(saved.iter());
        // the store's live key set, to each cache (MP-21); a fingerprint first proved later is held by tier 2
        for c in &caches {
            self.hold(c).await?;
        }
        Ok(r)
    }
}
