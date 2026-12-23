//! Tier 1's passes (the watcher's events taken, the store's due pass run) and the fresh step of tier 2 (an edit's dirty
//! set embedded first); a move out of `project.rs` (Hrafn B3).

use super::*;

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
                me.merge_done.send_modify(|d| *d = (*d).max(asked));
            }
        });
        saman::lock(&self.owned).push(h);
    }

    /// What [`hrafn::maintain`] does (the base view's delta folded when it is due, then the merge a step at a time until
    /// nothing is due), with the wait of [`pressure::calm`] before the fold and each step. How many steps it took.
    async fn merged_steps(&self) -> Result<usize, hrafn::StoreError> {
        /// The most steps one look takes (as `hrafn::maintain`).
        const MAX_STEPS: usize = 4096;
        pressure::calm(&self.store).await;
        if let Some(fold) = self.store.fold_begin(hrafn::View::Base).await? {
            self.store.fold_swap(fold).await?;
        }
        let mut steps = 0;
        for _ in 0..MAX_STEPS {
            pressure::calm(&self.store).await;
            if hrafn::ngram::merge::step(&self.store).await? == hrafn::ngram::merge::MergeStep::Idle
            {
                break;
            }
            steps += 1;
        }
        Ok(steps)
    }

    /// How long until a save or a git change taken has settled, or a failed pass retries (what the store says is due
    /// by time alone).
    pub(super) async fn quiet_in(&self) -> Result<Option<Duration>, ProjectError> {
        let base = self.base.clone();
        let locked = clock::blocking(move |b| index_locked(b, &base))
            .await
            .map_err(io::Error::other)?;
        // never sooner than one quiet period: a pass that failed to clear what is due is not tried again at once
        Ok(hrafn::state::due_in(&self.store, now_ms(), &SETTLE, locked)
            .await?
            .map(|ms| Duration::from_millis(u64::try_from(ms).unwrap_or(0)).max(SAVE_DEBOUNCE)))
    }

    /// How long until the events taken have something due by time alone ([`Project::tick_in`]).
    pub(super) async fn tick_in(&self) -> Result<Option<Duration>, ProjectError> {
        let quiet = self.quiet_in().await?;
        let sweep = (*saman::lock(&self.swept))
            .map(|t| TREE_SWEEP.saturating_sub(clock::now().saturating_duration_since(t)));
        Ok([quiet, sweep].into_iter().flatten().min())
    }

    /// The watcher's events that came (copied to the taps): the worktrees' go to their overlays (an overflow lost events
    /// of every tree), the main checkout's into the store (a save's path dirty, a git change or an overflow a pass over
    /// everything due). The pass the store says is due now, if any.
    ///
    /// Taken means written: the take and the write are one job of [`Inner::taking`], one at a time and to its end, whoever
    /// stops waiting for it. So a caller that comes meanwhile waits for the step before it, and reads a store that has
    /// its events. Nothing in the step waits for tier 1, the gate or this queue (a tree's job is only started).
    pub(super) async fn take_events(
        self: &Arc<Self>,
        settle: &Settle,
    ) -> Result<Option<Due>, ProjectError> {
        let me = self.clone();
        self.taking
            .run(async move { me.events_step().await })
            .await??;
        let base = self.base.clone();
        let locked = clock::blocking(move |b| index_locked(b, &base))
            .await
            .map_err(io::Error::other)?;
        Ok(hrafn::state::due(&self.store, now_ms(), settle, locked).await?)
    }

    /// One step: what the last one could not write and what came since, written. An error gives all of it back in memory,
    /// so it also holds when the store is the cause; the next event, wake or query tries again, and a query that finds
    /// the step failing says that it lags.
    async fn events_step(self: &Arc<Self>) -> Result<(), ProjectError> {
        let taken = self.taken_now();
        let wrote = self.write_events(&taken).await;
        if wrote.is_err() {
            *saman::lock(&self.untaken) = taken;
        }
        wrote
    }

    /// The events and the lost trees out of their queues, behind what the last step gave back. Each event goes to the
    /// taps here, once.
    fn taken_now(&self) -> events::Taken {
        let mut taken = std::mem::take(&mut *saman::lock(&self.untaken));
        let lost: Vec<String> = saman::lock(&self.lost).drain().collect();
        lost.into_iter().for_each(|key| taken.lose(key));
        let events: Vec<WatchEvent> = saman::lock(&self.events)
            .as_mut()
            .map_or_else(Vec::new, std::mem::take);
        {
            let mut taps = saman::lock(&self.taps);
            taps.retain(|t| events.iter().all(|e| t.send(e.clone()).is_ok()));
        }
        events.into_iter().for_each(|e| taken.add(e));
        taken.bound();
        taken
    }

    /// TAKEN with each folder that went away as a change of the files that the rows have below it (past the queue's cap, one
    /// overflow). A folder of that name that is there again changes nothing: each file is read as it is now.
    async fn unfolded(&self, taken: &events::Taken) -> Result<events::Taken, ProjectError> {
        let mut out = taken.clone();
        if out.folders.is_empty() {
            return Ok(out);
        }
        let trees = self.store.trees().await?;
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

    /// TAKEN into the store.
    async fn write_events(self: &Arc<Self>, taken: &events::Taken) -> Result<(), ProjectError> {
        #[cfg(feature = "test-hooks")]
        self.events_hook().await?;
        let taken = &self.unfolded(taken).await?;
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
                allow: Arc::new(move |b: &saman::Blocking, p: &str| me.allowed(b, p)),
                now_ms: now,
            };
            let out = hrafn::save::saved(&self.store, &ctx, &saves).await?;
            if !out.to_pass.is_empty() {
                hrafn::state::mark_dirty(&self.store, &out.to_pass, Cause::Edit, now).await?;
            }
            if out.full_pass {
                hrafn::state::mark_due(&self.store, Cause::Git, now).await?;
            }
            self.merge_soon();
        }
        if taken.overflow {
            hrafn::state::mark_due(&self.store, Cause::Overflow, now).await?;
        } else if taken.git {
            hrafn::state::mark_due(&self.store, Cause::Git, now).await?;
        }
        // trees the watcher lost: unwatched for a typed reason in the same step, checked now, and their watch asked for
        // again at their next use. The main checkout's loss is a loss of events: every tree is stale and a pass is due
        let mut gits = taken.gits.clone();
        for key in &taken.lost {
            if let Some(r) = self
                .store
                .trees()
                .await?
                .into_iter()
                .find(|r| r.key == *key)
            {
                self.live(r.id, |l| {
                    l.watched = false;
                    l.tried = false;
                    l.lost = true;
                });
                if !r.state.seeding() {
                    self.store
                        .tree_mark(r.id, hrafn::TreeState::Unwatched(hrafn::UnwatchedWhy::Lost))
                        .await?;
                }
                gits.insert(key.clone());
            }
        }
        self.hints(&taken.hints, &gits, taken.overflow).await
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

    /// Tier 1 now, one pass at a time: the listing (git and a read of every file) and the chunking (CPU work) run on
    /// the blocking pool, not on a runtime worker. A pass that changed files or left keys missing wakes tier 2.
    pub(super) async fn refresh_locked(
        self: &Arc<Self>,
        cause: Option<Cause>,
        listed: Option<(i64, Vec<Listed>)>,
    ) -> Result<Refresh, ProjectError> {
        let me = self.clone();
        self.tier1
            .run(async move { me.refreshed_once(cause, listed).await })
            .await
            .map_err(io::Error::other)?
    }

    pub(super) async fn refreshed_once(
        self: &Arc<Self>,
        cause: Option<Cause>,
        listed: Option<(i64, Vec<Listed>)>,
    ) -> Result<Refresh, ProjectError> {
        // a row a save wrote after this point is the save's: the pass lists the tree after it
        let mark = self.save_seq.load(std::sync::atomic::Ordering::SeqCst);
        // the ticket is older than the listing: what is marked while the listing runs is the next pass's
        let (served, listed) = match listed {
            Some((ticket, l)) => (ticket, Some(l)),
            None => (hrafn::state::ticket(&self.store).await?, None),
        };
        // the token steps (git and the listing) on a blocking thread of their own: they may start a runtime of their
        // own, which they cannot inside the `block_on` that drives the pass below
        let lister = self.clone();
        let (head, listed) = crate::clock::blocking(move |b| {
            let head = GitCli.head(b, &lister.base).ok();
            let listed = match listed {
                Some(l) => Ok(l),
                None => lister.list(b),
            };
            (head, listed)
        })
        .await
        .map_err(io::Error::other)?;
        #[cfg(feature = "test-hooks")]
        {
            let hold = saman::lock(&self.pass_hold).take();
            if let Some(hold) = hold {
                hold.pass().await;
            }
        }
        let job = self.clone();
        let rt = tokio::runtime::Handle::current();
        let seen = Seen {
            mark,
            served,
            head,
            listed,
        };
        let begun = clock::now();
        let r = crate::clock::blocking(move |_b| rt.block_on(job.refresh(cause, seen)))
            .await
            .map_err(io::Error::other)??;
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
        Ok(r)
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
            for part in items.chunks(batch) {
                let out = slot.chain.fill_fresh(&slot.cache, part, clock::now()).await;
                slot.chain.record_skipped(&self.store, &slot.cache).await?;
                match out {
                    FillOutcome::Filled { n, .. } => chunks += n,
                    FillOutcome::AllDown | FillOutcome::Nothing => break,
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
            mark,
            served,
            head,
            listed,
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
            mark,
            served,
        };
        let r = hrafn::state::apply(&self.store, listed, &read, &refs, &pass).await?;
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
