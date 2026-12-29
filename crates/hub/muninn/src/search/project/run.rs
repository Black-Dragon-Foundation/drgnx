//! Tier 2's loop: the gates, the pass, the settling after it, and the wait for what is missing (Hrafn B3; the decision
//! and the clocks are in `tier2.rs`).

use super::*;
use hrafn::work::{self, After, End, Files, Needs};

impl Inner {
    /// What tier 2's loop did: its pass, from which [`tier2_state`](Self::tier2_state) derives the state.
    pub(super) fn publish(&self, pass: Tier2) {
        {
            let mut p = saman::lock(&self.pass);
            *p = pass;
        }
        self.restate();
    }

    /// Tier 2's one state, from the user's state, the sources (and the engine's wait) and the loop's pass: the user's
    /// pause or stop first, then no source, then what the pass did (a pass with no chain says no source, and gets the
    /// engine's reason here).
    pub(super) fn tier2_state(&self) -> Tier2 {
        if self.user() != UserState::On {
            return Tier2::Waiting(Wait::User);
        }
        let pass = saman::lock(&self.pass).clone();
        // why the engine is no source, read now from the owner's snapshot (none when the chain does not name it)
        let engine = || {
            if !self.names_engine.load(std::sync::atomic::Ordering::SeqCst) {
                return None;
            }
            let view = saman::lock(&self.engine_view);
            let access = view
                .as_ref()?
                .borrow()
                .access(crate::search::engine_owner::Purpose::Bulk);
            access.reason().map(|why| why.text())
        };
        match pass {
            _ if self.sources().is_empty() => Tier2::Waiting(Wait::NoSource(engine())),
            Tier2::Waiting(Wait::NoSource(_)) => Tier2::Waiting(Wait::NoSource(engine())),
            other => other,
        }
    }

    /// Sends [`tier2_state`](Self::tier2_state) when it changed: called after each of its inputs is written (and with
    /// none of their locks held). It is read under the watch's lock, so two of them never send in the wrong order.
    pub(super) fn restate(&self) {
        self.status.send_if_modified(|s| {
            let tier2 = self.tier2_state();
            let changed = s.tier2 != tier2;
            if changed {
                tracing::info!("search: tier 2 is now {tier2:?}");
            }
            s.tier2 = tier2;
            changed
        });
        self.announce();
    }

    /// The root's state as the user sees it: the user's pause or stop first, then what tier 2's one state says.
    pub(super) fn root_state(&self) -> RootState {
        match self.user() {
            UserState::Stopped => return RootState::Stopped,
            UserState::Paused => return RootState::Paused(PauseWhy::User),
            UserState::On => {}
        }
        let tier2 = self.status.borrow().tier2.clone();
        match tier2 {
            Tier2::Waiting(Wait::Battery) => RootState::Paused(PauseWhy::Battery),
            Tier2::Waiting(Wait::Load) => RootState::Paused(PauseWhy::Load),
            Tier2::Waiting(Wait::DiskFloor) => RootState::Paused(PauseWhy::DiskFloor),
            Tier2::Waiting(Wait::DenyList) => RootState::Paused(PauseWhy::DenyList),
            Tier2::Waiting(Wait::StoreSlow(why)) => RootState::Paused(PauseWhy::StoreSlow(why)),
            // no source at all, or none answered its probe (a built-in model not downloaded, a server not there)
            Tier2::Waiting(Wait::NoSource(Some(why))) => RootState::Paused(PauseWhy::Engine(why)),
            Tier2::Waiting(Wait::NoSource(None)) => RootState::Paused(PauseWhy::NoEmbedder),
            Tier2::Failed { reason, .. } => {
                RootState::Paused(PauseWhy::Failed(reason.detail().to_owned()))
            }
            Tier2::Running | Tier2::Waiting(Wait::Typing) => RootState::Running,
            // the user's wait while the user's state is on: tier 2 has not looked yet
            Tier2::Idle | Tier2::Waiting(Wait::User) => RootState::Idle,
        }
    }

    /// The root state on the bus: one change when [`Inner::root_state`] is not the one last published (the transition's
    /// one publish point: `restate` calls it after each input of the state is written). It publishes under the lock
    /// that holds the last state, so two callers never publish out of order, and it never waits for a subscriber.
    pub(super) fn announce(&self) {
        let Some((owner, last)) = self.state_bus.get() else {
            return;
        };
        let mut last = saman::lock(last);
        let now = self.root_state();
        if last.as_ref() == Some(&now) {
            return;
        }
        *last = Some(now);
        owner.transition(straumr::Delta::State {
            roots: std::iter::once(self.id.clone()).collect(),
        });
    }

    /// Waits until the user's pause, typing and the disk floor let a request go; whether it goes as `index now`, and
    /// what holds the local sources: the battery (unless `index now` or `search.battery-engine`), else a busy
    /// machine (unless `index now`). Remote sources are held by neither.
    pub(super) async fn gates(&self) -> (bool, tier2::Decision) {
        loop {
            let user = self.user_set();
            let typing_until = saman::lock(&self.gate).hold_until;
            let typing = typing_until.is_some_and(|t| t > clock::now());
            // typing holds the backlog only: an edit's dirty set goes on (Hrafn Task 36)
            let fresh = user.state == UserState::On && typing && self.has_fresh().await;
            // the host's facts, read on a blocking thread when something woke this loop (a read that did not finish holds
            // nothing); the store threads' own readings (never a copy here)
            let (root, state) = (self.power_root.clone(), self.state_dir.clone());
            let host = clock::blocking(move |b| tier2::Host {
                below_floor: crate::search::host::below_floor(b, &root, &state),
                on_battery: power::on_battery(b, &root),
                busy: crate::search::host::busy(b, &root),
            })
            .await
            .unwrap_or_default();
            let disks = pressure::by_disk(self.stores().await);
            let facts = tier2::Facts {
                user,
                deny_bypassed: self.deny_bypassed(),
                typing_until,
                fresh,
                host,
                battery_engine: self
                    .battery_engine
                    .load(std::sync::atomic::Ordering::Relaxed),
                disks: disks.iter().map(|s| s.disk.clone()).collect(),
            };
            // one reading of the clock for the whole decision: what holds, and for how long
            let now = clock::now();
            let decision = tier2::decide(&facts, now);
            let Some(wait) = decision.block.clone() else {
                return (user.now, decision);
            };
            self.publish(Tier2::Waiting(wait.clone()));
            // the wait ends on an event: the user, the host, a store's reading, the sources. A clock only where the
            // decision carries one (typing's end, a reading's going stale) or the hold has no event (tier2.rs)
            let at = saman::lock(&self.core).wake_at(
                now,
                &decision,
                self.host_watched.load(std::sync::atomic::Ordering::Relaxed),
            );
            let mut watches: Vec<_> = match wait {
                Wait::StoreSlow(_) => disks.into_iter().map(|s| s.watch).collect(),
                _ => Vec::new(),
            };
            tokio::select! {
                () = self.wake.notified() => {}
                () = urdr::pressure::changed_any(&mut watches) => {}
                () = sleep_to(at) => {}
            }
        }
    }

    /// Waits for what ends the hold of the local sources in D (the battery, the load): an event wakes tier 2, and a
    /// clock only where the hold has no event ([`tier2::Core::wake_at`]).
    ///
    /// SLOTS: a down source's own backoff is a deadline too while an edit waits fresh (the hold lets a fresh edit past,
    /// and a pass that found its source down filled nothing): the wait ends when that source is asked again.
    pub(super) async fn wait_hold(&self, d: &tier2::Decision, slots: &[Slot]) {
        let now = clock::now();
        let mut at = saman::lock(&self.core).wake_at(
            now,
            d,
            self.host_watched.load(std::sync::atomic::Ordering::Relaxed),
        );
        if self.has_fresh().await
            // timer: the source's own backoff (`SourceChain::next_due`): a server that starts sends no event
            && let Some(due) = slots.iter().filter_map(|s| s.chain.next_due(now)).min()
        {
            let due = now + due;
            at = Some(at.map_or(due, |a| a.min(due)));
        }
        tokio::select! {
            () = self.wake.notified() => {}
            () = sleep_to(at) => {}
        }
    }

    /// A cache FILE has a writer that is not this project (the hub that is leaving, this process's earlier project): a
    /// thread waits for the holder's release, the event that wakes tier 2 to try the cache again. One thread at a time;
    /// it holds no project (a weak reference), so a dropped project is not kept alive by it.
    fn watch_writer(self: &Arc<Self>, file: PathBuf) {
        use std::sync::atomic::Ordering;
        if self.writer_watch.swap(true, Ordering::AcqRel) {
            return;
        }
        let weak = Arc::downgrade(self);
        let spawned = saman::spawn_thread("hrafn-cache-writer-wait", move |b| {
            let released = hrafn::VectorCache::writer_released(b, &file);
            if let Some(inner) = weak.upgrade() {
                inner.writer_watch.store(false, Ordering::Release);
                match released {
                    Ok(()) => inner.wake.notify_one(),
                    Err(e) => tracing::warn!("a cache writer's release could not be awaited: {e}"),
                }
            }
        });
        if let Err(e) = spawned {
            self.writer_watch.store(false, Ordering::Release);
            tracing::warn!("a cache writer's release could not be awaited: {e}");
        }
    }

    /// The paths to embed first: open files, then recently edited ones, then the rest by git recency (MP-14).
    pub(super) async fn order(&self) -> Vec<String> {
        let cached = {
            let r = saman::lock(&self.recency);
            r.clone()
        };
        let recency = match cached {
            Some(r) => r,
            None => {
                let base = self.base.clone();
                let r = clock::blocking(move |b| git_recency(b, &base))
                    .await
                    .ok()
                    .and_then(Result::ok)
                    .unwrap_or_default();
                {
                    let mut c = saman::lock(&self.recency);
                    *c = Some(r.clone());
                }
                r
            }
        };
        let mut seen = HashSet::new();
        let take = |v: &Mutex<Vec<String>>| {
            let v = saman::lock(v);
            v.clone()
        };
        take(&self.open_paths)
            .into_iter()
            .chain(take(&self.recent_paths))
            .chain(recency)
            .filter(|p| seen.insert(p.clone()))
            .take(ORDER_PATHS)
            .collect()
    }

    /// Remembers the paths a history version names as the most recently edited.
    pub(super) fn note_recent<'a>(&self, paths: impl Iterator<Item = &'a String>) {
        {
            let mut r = saman::lock(&self.recent_paths);
            for p in paths {
                r.retain(|o| o != p);
                r.insert(0, p.clone());
            }
            r.truncate(RECENT_PATHS);
        }
    }

    /// The sign bits of CACHE's vectors read now, in the background, so that the first question by meaning does not read
    /// them all. A read that fails is said in the log only: the question reads them itself.
    fn read_signs(self: &Arc<Self>, cache: &Arc<VectorCache>, dims: usize) {
        let (me, cache) = (self.clone(), cache.clone());
        self.job(clock::spawn("search:signs", async move {
            if let Err(err) = hrafn::query::read_signs(&me.store, &cache, dims).await {
                tracing::warn!("search: {}: the vectors were not read ahead: {err}", me.id);
            }
        }));
    }

    /// One chain per fingerprint the sources state now (a source that does not answer its probe is no failure: it is
    /// asked again at the next change). A swapped server states another fingerprint and gets another chain; the rows
    /// under the old one stay. A fingerprint's chain keeps its backoff from pass to pass.
    pub(super) async fn slots(
        self: &Arc<Self>,
        old: Vec<Slot>,
        battery: bool,
        overriding: bool,
    ) -> Vec<Slot> {
        let mut groups: Vec<(Identity, Vec<Arc<dyn Source>>)> = Vec::new();
        for s in self.sources() {
            // a remote source whose probe failed is asked again at its deadline, not at every wake
            if saman::lock(&self.probes).waiting(s.id(), clock::now()) {
                continue;
            }
            let Ok(id) = s.probe().await else {
                saman::lock(&self.probes).failed(s.id(), s.kind(), clock::now());
                continue;
            };
            saman::lock(&self.probes).answered(s.id());
            match groups.iter_mut().find(|(g, _)| g.fp == id.fp) {
                Some((_, v)) => v.push(s),
                None => groups.push((id, vec![s])),
            }
        }
        let mut old = old;
        let mut slots = Vec::new();
        for (id, sources) in groups {
            let cache = match self.cache_held(&id).await {
                Ok(c) => c,
                Err(err) => {
                    match &err {
                        ProjectError::Store(StoreError::Busy { file, .. }) => {
                            self.publish(Tier2::failed(Fault::CacheHeld(err.to_string())));
                            self.watch_writer(file.clone());
                        }
                        _ => self.publish(Tier2::failed(Fault::Cache(err.to_string()))),
                    }
                    continue;
                }
            };
            let mut slot = match old.iter().position(|s| s.chain.fingerprint() == id.fp) {
                Some(i) => {
                    let mut s = old.swap_remove(i);
                    s.chain.sync(sources);
                    s.cache = cache;
                    s
                }
                None => {
                    self.read_signs(&cache, id.record.dims as usize);
                    let chain = SourceChain::new(id.fp, sources, self.sends.clone());
                    Slot::new(chain, cache)
                }
            };
            slot.chain.set_gates(battery, overriding);
            slots.push(slot);
        }
        slots
    }

    pub(super) async fn tier2(self: Arc<Self>) {
        // no source yet: tier 2 waits for one ([`Project::set_sources`] wakes it)
        while self.sources().is_empty() {
            self.publish(Tier2::Waiting(Wait::NoSource(None)));
            self.wake.notified().await;
        }
        // a history that an earlier question made has its messages filled from here on, with no new question
        let history = crate::search::history::history_path(&self.state_dir, &self.id);
        if eitri::fs::present_async(&history).await
            && let Err(e) = self.history().await
        {
            tracing::warn!("search: the history did not open: {e}");
        }
        let mut slots: Vec<Slot> = Vec::new();
        loop {
            #[cfg(feature = "test-hooks")]
            if let Some(p) = &self.permits {
                match p.acquire().await {
                    Ok(permit) => permit.forget(),
                    Err(_) => return,
                }
            }
            let mut sent = false;
            let looked = loop {
                let (overriding, decision) = self.gates().await;
                let hold = decision.hold.clone().map(Tier2::Waiting);
                slots = self.slots(slots, hold.is_some(), overriding).await;
                // fresh edits first, past the battery and typing holds; then back to the gates. A step that filled
                // nothing (no source took the keys) goes on to the backlog's path, which waits for the sources, and
                // the edits stay fresh
                if self.has_fresh().await {
                    let fresh = crate::search::engine::as_caller(
                        format!("fresh {}", self.id),
                        self.fresh_pass(&mut slots),
                    );
                    match fresh.await {
                        Ok(n) if n > 0 => {
                            self.publish(Tier2::Running);
                            self.status.send_modify(|s| s.embedded += n as u64);
                            continue;
                        }
                        Ok(_) => {}
                        Err(err) => self.publish(Tier2::failed(Fault::Store(err.to_string()))),
                    }
                }
                {
                    let mut v = saman::lock(&self.chains);
                    *v = slots
                        .iter()
                        .map(|s| (s.chain.fingerprint().hex(), s.chain.status()))
                        .collect();
                }
                let order = self.order().await;
                // a refused key whose time came before this is taken by the steps below
                let at = wall_ms();
                let mut reads = 0;
                let running = || self.publish(Tier2::Running);
                match run_pass_with(
                    &mut slots,
                    &self.store,
                    &order,
                    clock::now(),
                    &mut reads,
                    &running,
                )
                .await
                {
                    Ok(out) if out.filled => {
                        self.publish(Tier2::Running);
                        // the chunks filled (what `keys_missing` and the lag count); a path's vector rides along
                        self.status.send_modify(|s| s.embedded += out.chunks as u64);
                        sent = true;
                    }
                    Ok(out) if out.list_moved => {
                        self.wait_list().await;
                        continue;
                    }
                    // a disk that saturated since the gates: they wait for it, and say so
                    Ok(out) if out.slow => continue,
                    Ok(out) if out.held => {
                        // only the battery or the load keeps a local source from the work: wait for it to clear,
                        // `index now` or a change
                        self.publish(hold.unwrap_or(Tier2::Waiting(Wait::Battery)));
                        self.wait_hold(&decision, &slots).await;
                        continue;
                    }
                    Ok(out) => {
                        // the files have nothing left this pass: the history's commits, through the same chains and
                        // gates (§11B)
                        let history = crate::search::engine::as_caller(
                            format!("history {}", self.id),
                            self.history_pass(&mut slots),
                        );
                        match history.await {
                            Ok(b) if b.filled => {
                                self.publish(Tier2::Running);
                                // the commits' vectors are vectors written too
                                self.status.send_modify(|s| s.embedded += b.embedded as u64);
                                sent = true;
                            }
                            Ok(b) if b.list_moved => {
                                self.wait_list().await;
                                continue;
                            }
                            Ok(b) if b.slow => continue,
                            Ok(b) if b.held => {
                                self.publish(hold.unwrap_or(Tier2::Waiting(Wait::Battery)));
                                self.wait_hold(&decision, &slots).await;
                                continue;
                            }
                            Ok(b) => {
                                if let Some(why) = out.down.or(b.waiting) {
                                    self.publish(Tier2::failed(Fault::Down(why)));
                                }
                            }
                            Err(err) => self.publish(Tier2::failed(Fault::Store(err.to_string()))),
                        }
                    }
                    Err(err) => self.publish(Tier2::failed(Fault::Store(err.to_string()))),
                }
                break at;
            };
            if !sent {
                let ask_again = self.settle_now().await;
                // (unreferenced vectors are the caches' to collect: their hourly sweep)
                let now = clock::now();
                let pass = saman::lock(&self.pass).clone();
                // what ends the wait is an event (the engine's snapshot, an install, `set_sources`, the user, a store's
                // reading); a clock only where tier2.rs says none can exist
                let settled = saman::lock(&self.core).settle(
                    now,
                    &pass,
                    &tier2::SettleIn {
                        slots_empty: slots.is_empty(),
                        chain_due: slots.iter().filter_map(|s| s.chain.next_due(now)).min(),
                        probe_due: saman::lock(&self.probes).due(now),
                    },
                );
                // the instant, worked out before the state is said: a time left that is read before the clock moves and
                // turned into a deadline after it ends that much too late
                let due = settled.due.map(|d| now + d);
                let refused = self.refused_due(&slots, looked).await;
                let due = [due, ask_again, refused].into_iter().flatten().min();
                self.publish(settled.state);
                #[cfg(feature = "test-hooks")]
                {
                    let hold = saman::lock(&self.round_hold).clone();
                    if let Some(hold) = hold {
                        hold.pass().await;
                    }
                }
                self.until_missing(due).await;
                // the retry: running again until the pass says otherwise
                if matches!(*saman::lock(&self.pass), Tier2::Failed { .. }) {
                    self.publish(Tier2::Running);
                }
            }
        }
    }

    /// Nothing may leave the project now ([`Sends`]): waits until the project has followed the list, or a look has an answer
    /// again. Both wake tier 2 ([`Project::follow_list`], [`Project::list_answers`]); a project that the list touches ends.
    async fn wait_list(&self) {
        self.publish(Tier2::Waiting(Wait::DenyList));
        self.wake.notified().await;
    }

    /// One round of the history's fill over SLOTS, a window for each slot's chain (the built-in model's chain only when
    /// the others filled nothing); nothing when the history is not open.
    pub(super) async fn history_pass(
        &self,
        slots: &mut [Slot],
    ) -> Result<crate::search::history::Backfill, ProjectError> {
        let mut out = crate::search::history::Backfill::default();
        let Some(h) = self.history_opened().filter(|_| self.history_vectors()) else {
            return Ok(out);
        };
        for s in slots.iter() {
            self.history_hold(&h, &s.cache).await?;
        }
        // a sync read new commits: they are the newest, before every cursor's place
        if self
            .history_new
            .swap(false, std::sync::atomic::Ordering::AcqRel)
        {
            slots.iter_mut().for_each(|s| s.history.restart());
        }
        let now = clock::now();
        for builtin in [false, true] {
            if builtin && out.embedded > 0 {
                break;
            }
            for slot in slots.iter_mut().filter(|s| s.chain.is_builtin() == builtin) {
                // a chain that can take nothing now says why only when there is something to take
                if (!slot.chain.ready(now) || slot.saturated())
                    && h.window(&slot.cache, &After::Start, 1)
                        .await?
                        .items
                        .is_empty()
                {
                    continue;
                }
                if slot.saturated() {
                    out.slow = true;
                    continue;
                }
                let mut reads = 0;
                let quiet = || {};
                // the setting is asked with the list, before each request that carries a commit's text
                slot.chain.set_setting(Some(self.history_vectors.clone()));
                let step = slot.chain.step_with(
                    h.as_ref(),
                    &mut slot.history,
                    &slot.cache,
                    now,
                    &mut reads,
                    &quiet,
                );
                let step = step.await;
                slot.chain.set_setting(None);
                match step? {
                    FillOutcome::Filled { n, .. } => {
                        out.embedded += n;
                        out.filled = true;
                    }
                    FillOutcome::AllDown => {
                        if slot.chain.blocked_by_hold(now) {
                            out.held = true;
                        } else if out.waiting.is_none() {
                            out.waiting =
                                Some(slot.chain.why().unwrap_or("no source answers").to_owned());
                        }
                    }
                    // the round ends here: the project follows the list first
                    FillOutcome::ListMoved => {
                        // the setting went off under the fill: no list to follow
                        out.list_moved = self.history_vectors();
                        return Ok(out);
                    }
                    FillOutcome::Nothing => {}
                }
            }
        }
        if out.embedded > 0 {
            out.waiting = None;
            out.held = false;
        }
        Ok(out)
    }

    /// Waits until a wake finds a key missing for a source that answers, or until DUE (a source that is down is
    /// asked again when its backoff is over). A wake is only a hint: `Notify` keeps one sent while tier 2 was not
    /// waiting (a refresh, `index now` read before its wake), so one that finds nothing to do leaves tier 2 where it
    /// is, idle, and ends an `index now` when the index is complete, rather than taking it back to its gates.
    ///
    /// The watcher's events are tier 1's alone, whose driver takes them: its pass wakes this when it left keys missing.
    pub(super) async fn until_missing(self: &Arc<Self>, due: Option<stund::Instant>) {
        loop {
            tokio::select! {
                () = self.wake.notified() => {}
                () = async {
                    match due {
                        // timer: deadline — a source in its backoff is asked again; it sends no event when it is back
                        Some(at) => clock::sleep_until(at).await,
                        None => std::future::pending().await,
                    }
                } => return,
            }
            let asked = self.now_asked();
            match self.look().await {
                Look::Work => return,
                Look::Complete => self.end_now(asked).await,
                // the pass asks the source that did not answer, and gives it its deadline
                Look::Unknown(_) if self.user_set().now => return,
                Look::Unknown(_) => {}
            }
        }
    }

    /// Looks at the whole index: every source, its cache, tier 1, and the keys of the files and of the history. It asks no
    /// source that is in its backoff.
    async fn look(&self) -> Look {
        let sources = self.sources();
        let mut unknown = sources.is_empty().then(|| "there is no source".to_owned());
        for s in sources {
            if saman::lock(&self.probes).waiting(s.id(), clock::now()) {
                unknown = Some(format!("{} did not answer", s.id()));
                continue;
            }
            let id = match s.probe().await {
                Ok(id) => id,
                Err(e) => {
                    unknown = Some(format!("{} does not answer: {}", s.id(), e.0));
                    continue;
                }
            };
            let cache = match self.cache_held(&id).await {
                Ok(c) => c,
                Err(e) => {
                    unknown = Some(format!("the cache of {}: {e}", s.id()));
                    continue;
                }
            };
            let files = Files {
                store: &self.store,
                order: &[],
            };
            if !complete(&files, &cache).await {
                return Look::Work;
            }
            // the history's keys wake it too
            if let Some(h) = self.history_opened()
                && self.history_vectors()
                && !complete(h.as_ref(), &cache).await
            {
                return Look::Work;
            }
        }
        if let Some(why) = unknown {
            return Look::Unknown(why);
        }
        match hrafn::state::tier1_waits(&self.store).await {
            Ok(false) => Look::Complete,
            Ok(true) => Look::Unknown("files wait for tier 1".into()),
            Err(e) => Look::Unknown(format!("the store: {e}")),
        }
    }

    /// When a key that a source refused alone is asked again, the first of each slot's files and history, when that is
    /// after LOOKED (milliseconds): its time comes with no event.
    async fn refused_due(&self, slots: &[Slot], looked: i64) -> Option<stund::Instant> {
        let history = self.history_opened().filter(|_| self.history_vectors());
        let files = Files {
            store: &self.store,
            order: &[],
        };
        let mut next: Option<i64> = None;
        for slot in slots {
            let of_history = history.as_deref().map(|h| h as &dyn Needs);
            for of in [Some(&files as &dyn Needs), of_history]
                .into_iter()
                .flatten()
            {
                match of.count(&slot.cache).await {
                    Ok(count) => {
                        let due = count.next_try.filter(|at| *at > looked);
                        next = next.into_iter().chain(due).min();
                    }
                    Err(e) => tracing::warn!("search: when refused keys are asked again: {e}"),
                }
            }
        }
        let left = u64::try_from(next? - wall_ms()).unwrap_or(0);
        // timer: deadline — the retry time of a refused text ([`hrafn::state::POISON_RETRY`]) sends no event
        Some(clock::now() + Duration::from_millis(left))
    }

    /// The end of a pass that sent nothing: `index now` ends when a look finds the index complete. What it could not see
    /// or do keeps it on; then the answer is when a source that did not answer is asked again (none: an event says so).
    ///
    /// `probes` names each source this round did not reach, with its deadline. One that passed during the round is now:
    /// the look may have found that source's work, which no pass has tried. The next round asks the source, and so ends
    /// its entry or gives it a new deadline. Work with no such source has no clock here: the pass's failure has its own.
    async fn settle_now(self: &Arc<Self>) -> Option<stund::Instant> {
        if !self.user_set().now {
            return None;
        }
        let asked = self.now_asked();
        match self.look().await {
            Look::Complete => {
                self.end_now(asked).await;
                return None;
            }
            Look::Work => {}
            Look::Unknown(why) => tracing::info!(
                "search: `index now` of {} goes on: {why}",
                self.root.display()
            ),
        }
        let now = clock::now();
        saman::lock(&self.probes).due(now).map(|d| now + d)
    }

    /// `index now` ends: a look that began at the ask ASKED found the index complete.
    async fn end_now(self: &Arc<Self>, asked: u64) {
        if let Err(e) = self.now_done(asked).await {
            tracing::warn!(
                "search: the end of `index now` in {} is not kept: {e}",
                self.root.display()
            );
        }
    }
}

/// What a look at the whole index found ([`Inner::look`]).
enum Look {
    /// Each source answered, each cache opened, tier 1 has no work and no key is missing: the one proof that ends an
    /// `index now`.
    Complete,
    /// A key is missing, or a store could not say: the next pass's.
    Work,
    /// No key was seen missing, and not all of it was seen: why.
    Unknown(String),
}

/// Whether no key of OF is missing in CACHE. A look that a write crossed proves nothing, so it is made again; a store
/// error is the pass's to report, so it is not complete.
async fn complete(of: &dyn Needs, cache: &VectorCache) -> bool {
    loop {
        match work::end(of, cache).await {
            Ok(End::Complete) => return true,
            Ok(End::Written) => {}
            Ok(End::Work) | Err(_) => return false,
        }
    }
}

/// The wall time now, in milliseconds.
fn wall_ms() -> i64 {
    (clock::wall_secs() * 1000.0) as i64
}

/// Sleeps until AT on the hub's clock; never, with none.
async fn sleep_to(at: Option<stund::Instant>) {
    match at {
        // timer: deadline — the one clock tier2.rs arms for a wait: a deadline a fact carries (typing's end, a reading's
        // going stale) or a hold that no event ends
        Some(t) => clock::sleep_until(t).await,
        None => std::future::pending().await,
    }
}
