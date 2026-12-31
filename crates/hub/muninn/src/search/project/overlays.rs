//! The worktree overlays: each tree's jobs in the hub (`Live`): its seed, check and re-checks; its watch, its drop and the
//! sweep; and the view that answers a query about a tree. How old a tree's rows are is its record's to say (`track`).

use super::*;
use crate::search::parts;

/// The tree of ROWS that goes for another: the least recently used one that no query uses now. None: each is in use, and the
/// cap is passed until the next opening.
fn least_used(rows: &[hrafn::TreeRow], in_use: impl Fn(&str) -> bool) -> Option<&hrafn::TreeRow> {
    rows.iter()
        .filter(|r| !in_use(&r.key))
        .min_by_key(|r| (r.last_used, r.id))
}

/// Who makes the first rows of a worktree that is being opened ([`Inner::open_soon`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum First {
    /// The opening makes them when there are none. Rows of an earlier run of the hub are the question's to check.
    Seed,
    /// The opening makes them, and checks the rows of an earlier run: no question follows that would do it.
    Rows,
}

/// The worktree KEY is being opened, until this goes ([`Inner::open_soon`]).
struct Opening {
    inner: Arc<Inner>,
    key: String,
}

impl Opening {
    /// None: KEY is being opened already.
    fn begin(inner: &Arc<Inner>, key: &str) -> Option<Opening> {
        saman::lock(&inner.opening)
            .insert(key.to_string())
            .then(|| Opening {
                inner: inner.clone(),
                key: key.to_string(),
            })
    }
}

impl Drop for Opening {
    fn drop(&mut self) {
        saman::lock(&self.inner.opening).remove(&self.key);
        self.inner.idle.send_modify(|n| *n += 1);
    }
}

impl Inner {
    pub(super) fn live<R>(&self, t: hrafn::TreeId, f: impl FnOnce(&mut Live) -> R) -> R {
        let mut g = saman::lock(&self.trees);
        f(g.entry(t).or_default())
    }

    pub(super) fn watcher(&self) -> Option<Arc<hrafn::ProjectWatch>> {
        {
            let h = saman::lock(&self.watcher);
            h.clone()
        }
    }

    /// The registered tree of SPEC and DOOR; none when it is not registered so. It writes nothing.
    pub(super) async fn registered(
        &self,
        spec: &hrafn::TreeSpec,
        door: hrafn::DoorKind,
    ) -> Result<Option<hrafn::TreeId>, ProjectError> {
        let rows = self.store.trees().await?;
        Ok(rows
            .into_iter()
            .find(|r| {
                r.key == spec.key
                    && Path::new(&r.root) == spec.root
                    && Path::new(&r.git_dir) == spec.gitdir
                    && r.door == door
            })
            .map(|r| r.id))
    }

    /// Whether the worktree KEY is being opened, or its use is being noted.
    pub(super) fn is_opening(&self, key: &str) -> bool {
        saman::lock(&self.opening).contains(key)
    }

    /// The tree of SPEC opened ([`open_tree`](Self::open_tree)) as a job of its own, one at a time for each tree: the store's
    /// writer can be behind a pass, and the watch walks the tree. Then its first rows are started, as FIRST says. For a tree
    /// that is open already it notes the use.
    pub(super) fn open_soon(
        self: &Arc<Self>,
        spec: hrafn::TreeSpec,
        door: hrafn::DoorKind,
        first: First,
    ) {
        let Some(opening) = Opening::begin(self, &spec.key) else {
            return;
        };
        let me = self.clone();
        self.job(clock::spawn("search:open", async move {
            let _opening = opening;
            let known = me.tracks.known(&spec.key);
            let opened = async {
                let t = me
                    .open_tree(&spec.key, &spec.root, &spec.gitdir, door)
                    .await?;
                // after the join: what changes from here on is an event
                let rows = me.store.trees().await?;
                match rows.iter().find(|r| r.id == t).map(|r| r.stage) {
                    Some(hrafn::TreeStage::Seeding(_)) => {
                        me.start(t, &spec.key, Job::Seed);
                    }
                    Some(hrafn::TreeStage::Seeded) if !known && first == First::Rows => {
                        me.start(t, &spec.key, Job::Check);
                    }
                    _ => {}
                }
                Ok::<_, ProjectError>(())
            };
            if let Err(e) = opened.await {
                tracing::warn!(
                    "search: worktree {} was not opened: {e}",
                    spec.root.display()
                );
            }
        }));
    }

    /// The tree KEY registered (evicting the least recently used tree past the resident cap), its use noted, its record open,
    /// and its watch asked for once (again after a loss, or when the job that asked went away).
    async fn open_tree(
        self: &Arc<Self>,
        key: &str,
        root: &Path,
        git_dir: &Path,
        door: hrafn::DoorKind,
    ) -> Result<hrafn::TreeId, ProjectError> {
        loop {
            let rows = self.store.trees().await?;
            if rows.iter().any(|r| r.key == key)
                || rows.len() < self.resident_cap.load(std::sync::atomic::Ordering::SeqCst)
            {
                break;
            }
            let Some(lru) = least_used(&rows, |key| self.is_opening(key)) else {
                break;
            };
            // one that was used meanwhile stays: another is the least recently used now
            if self.drop_tree(lru).await? {
                break;
            }
        }
        #[cfg(feature = "test-hooks")]
        {
            let hold = saman::lock(&self.open_hold).take();
            if let Some(hold) = hold {
                hold.pass().await;
            }
        }
        let t = self
            .store
            .tree_open(
                key,
                &root.to_string_lossy(),
                &git_dir.to_string_lossy(),
                door,
            )
            .await?;
        self.tracks.open(key);
        if let Some(w) = self.watcher()
            && let Some(join) = self.tracks.join(key)
        {
            let runs = self.watch_tree(w, t, key, root, git_dir).await;
            join.ended(runs);
        }
        Ok(t)
    }

    /// The tree joins the project's watcher W. Past the budget (or on `ENOSPC`) the least recently used other tree
    /// gives its watch up and is checked at query time instead; a tree that still finds no room runs unwatched. Whether the
    /// watch runs.
    async fn watch_tree(
        self: &Arc<Self>,
        w: Arc<hrafn::ProjectWatch>,
        t: hrafn::TreeId,
        key: &str,
        root: &Path,
        git_dir: &Path,
    ) -> bool {
        let spec = hrafn::TreeSpec {
            key: key.to_string(),
            root: root.to_path_buf(),
            gitdir: git_dir.to_path_buf(),
        };
        let add = |w: Arc<hrafn::ProjectWatch>, spec: hrafn::TreeSpec| async move {
            // it walks the tree, so a query never waits for it (`open_soon`)
            clock::blocking(move |b| w.add_tree(b, spec))
                .await
                .unwrap_or_else(|e| Err(hrafn::AddError::Other(e.to_string())))
        };
        let mut added = add(w.clone(), spec.clone()).await;
        if matches!(added, Err(hrafn::AddError::NoSpace(_))) && self.unwatch_lru(t).await {
            added = add(w.clone(), spec).await;
        }
        match added {
            Ok(()) => {
                let state = hrafn::Watch::shared_state(&*w);
                let over = || {
                    let budget = {
                        let b = saman::lock(&self.watch_budget);
                        *b
                    };
                    let used = {
                        let s = saman::lock(&state);
                        s.watched
                    };
                    budget.is_some_and(|b| used > b)
                };
                while over() && self.unwatch_lru(t).await {}
                true
            }
            Err(e) => {
                tracing::warn!("search: worktree {} runs unwatched: {e}", root.display());
                false
            }
        }
    }

    /// The least recently used watched tree other than KEEP gives its watch up. Whether there was one.
    pub(super) async fn unwatch_lru(&self, keep: hrafn::TreeId) -> bool {
        let Ok(rows) = self.store.trees().await else {
            return false;
        };
        let Some(lru) = rows
            .iter()
            .filter(|r| r.id != keep && self.tracks.watched(&r.key))
            .min_by_key(|r| (r.last_used, r.id))
        else {
            return false;
        };
        // before the watches go: no query takes the tree for watched meanwhile
        self.tracks.evicted(&lru.key);
        if let Some(w) = self.watcher() {
            let (w2, k) = (w.clone(), lru.key.clone());
            annall::done(
                clock::blocking(move |_b| w2.remove_tree(&k)).await,
                "clock::blocking",
            );
            {
                let state = hrafn::Watch::shared_state(&*w);
                let mut s = saman::lock(&state);
                s.unwatched.retain(|(k, _)| *k != lru.key);
                s.unwatched.push((
                    lru.key.clone(),
                    "the watch budget is spent: the least recently used worktree is checked at query time".into(),
                ));
            }
        }
        true
    }

    /// The tree's rows and registry row go, and its watch. False, and all of it stays, when the tree was used since R was
    /// read: who chose it judged that use, and the drop can wait for its turn behind a pass.
    pub(super) async fn drop_tree(
        self: &Arc<Self>,
        r: &hrafn::TreeRow,
    ) -> Result<bool, ProjectError> {
        #[cfg(feature = "test-hooks")]
        {
            let hold = saman::lock(&self.drop_hold).take();
            if let Some(hold) = hold {
                hold.pass().await;
            }
        }
        // not under a seed or check of it, nor under a base batch
        let (me, r) = (self.clone(), r.clone());
        self.tier1
            .run(self.in_turn(async move { me.dropped_tree(&r).await }))
            .await
            .map_err(io::Error::other)?
    }

    async fn dropped_tree(&self, r: &hrafn::TreeRow) -> Result<bool, ProjectError> {
        // a query uses it now, and its note of that is on the way to the store
        if self.is_opening(&r.key) {
            return Ok(false);
        }
        if !self.store.tree_drop(r).await? {
            return Ok(false);
        }
        // the record goes last: a query that opens the tree again meanwhile finds that nothing covers it, and the next one
        // asks for its watch again
        if let Some(w) = self.watcher() {
            let (w2, k) = (w.clone(), r.key.clone());
            annall::done(
                clock::blocking(move |_b| w2.remove_tree(&k)).await,
                "clock::blocking",
            );
            {
                let state = hrafn::Watch::shared_state(&*w);
                let mut s = saman::lock(&state);
                s.unwatched.retain(|(k, _)| *k != r.key);
            }
        }
        self.tracks.close(&r.key);
        {
            let mut t = saman::lock(&self.trees);
            t.remove(&r.id);
        }
        // the tree's rows are gone: a project held by the disk floor looks at the floor again
        self.caches.note_freed();
        Ok(true)
    }

    /// Starts JOB on tree T, whose key is KEY. A seed or check does not start while one runs (a check asked for meanwhile
    /// runs after it); re-checks queue. Whether it started.
    pub(super) fn start(self: &Arc<Self>, t: hrafn::TreeId, key: &str, job: Job) -> bool {
        if !matches!(job, Job::Recheck { .. }) {
            let go = self.live(t, |l| {
                if l.busy {
                    l.again |= matches!(job, Job::Check);
                    return false;
                }
                l.busy = true;
                true
            });
            if !go {
                return false;
            }
        }
        self.live(t, |l| l.jobs += 1);
        let (inner, key) = (self.clone(), key.to_string());
        let h = clock::spawn("search:tree", async move {
            let (i2, j2) = (inner.clone(), job.clone());
            let rt = tokio::runtime::Handle::current();
            // after any base batch: a base change moves the trees in its own transaction
            let r = inner
                .tier1
                .run(inner.in_turn(async move {
                    clock::blocking(move |_b| rt.block_on(i2.run(t, &j2))).await
                }))
                .await;
            let failed = match r {
                Ok(Ok(Ok(()))) => None,
                Ok(Ok(Err(e))) => Some(e.to_string()),
                Ok(Err(e)) => Some(e.to_string()),
                Err(e) => Some(e.to_string()),
            };
            if let Some(e) = failed {
                tracing::warn!("search: worktree overlay {}: {e}", t.0);
                // before the count falls: a gate that sees the tree idle sees this too
                inner.tracks.doubt(&key, track::Doubt::JobFailed);
            }
            if !matches!(job, Job::Recheck { .. }) {
                let again = inner.live(t, |l| {
                    l.busy = false;
                    std::mem::take(&mut l.again)
                });
                if again {
                    inner.start(t, &key, Job::Check);
                }
            }
            // after the follow-up is counted: the tree is idle only when nothing is left
            inner.live(t, |l| l.jobs = l.jobs.saturating_sub(1));
            inner.idle.send_modify(|n| *n += 1);
            // the job's write made one more n-gram segment: the owner merges them as an effect after the commit, as after a
            // save. Here, after the count fell, so a query's gate (`wait_idle`) never waits for it; a step is one small
            // transaction of the one writer, so a save or a check's write waits for one step at most
            inner.merge_soon();
        });
        {
            let mut j = saman::lock(&self.jobs);
            j.retain(|h| !h.is_finished());
            j.push(h);
        }
        true
    }

    /// JOB on tree T, on the blocking pool: the tree's git door, its root, the base's rules.
    pub(super) async fn run(
        self: &Arc<Self>,
        t: hrafn::TreeId,
        job: &Job,
    ) -> Result<(), ProjectError> {
        // before anything is read: what happens from here on can be missing in a seed or a check
        let at = self.tracks.ticket();
        #[cfg(feature = "test-hooks")]
        {
            let hold = saman::lock(&self.tree_hold).take();
            if let Some(hold) = hold {
                hold.pass().await;
            }
        }
        let Some(row) = self.store.trees().await?.into_iter().find(|r| r.id == t) else {
            return Ok(());
        };
        #[cfg(feature = "test-hooks")]
        if self
            .tree_fail
            .swap(false, std::sync::atomic::Ordering::SeqCst)
        {
            return Err(io::Error::other("the test's worktree job fails").into());
        }
        let root = PathBuf::from(&row.root);
        // owned: the overlay's git work runs on a blocking class
        let door: Arc<dyn hrafn::TreeGit + Send + Sync> = Arc::from(hrafn::door(row.door));
        let (me, under, sieve) = (self.clone(), root.clone(), norn::deny::Sieve::default());
        let allow =
            Arc::new(move |b: &saman::Blocking, p: &str| me.allowed_at(b, &under, p, &sieve));
        // the repo's rules are read for every run, so an edit of `.drgnx/search.toml` takes effect at once
        let base = self.base.clone();
        let repo = crate::clock::blocking(move |b| hrafn::files::read_repo(b, &base))
            .await
            .map_err(|e| std::io::Error::other(e.to_string()))??;
        let cx = hrafn::overlay::Cx {
            store: &self.store,
            tree: t,
            root: &root,
            door,
            config: &self.config,
            repo: &repo,
            allow,
        };
        let s = match job {
            Job::Seed => hrafn::overlay::seed(&cx).await?,
            Job::Check => hrafn::overlay::rediff(&cx).await?,
            Job::Recheck { paths, .. } => {
                let s = hrafn::overlay::recheck(&cx, paths).await?;
                // a worktree's saves are an edit too: fresh in the agent's worktree view (Task 34)
                hrafn::state::stamp_edits(&self.store, t, paths, now_ms()).await?;
                s
            }
        };
        self.live(t, |l| {
            l.last = Some(s);
            if matches!(job, Job::Check) {
                l.checks += 1;
            }
        });
        match job {
            // each reads the whole tree
            Job::Seed | Job::Check => self.tracks.listed(&row.key, at),
            Job::Recheck { step, .. } => self.tracks.paid(&row.key, *step),
        }
        Ok(())
    }

    pub(super) async fn sweep(self: &Arc<Self>) -> Result<u32, ProjectError> {
        // before git's list: a worktree that is made and used after the list is not in question
        let rows = self.store.trees().await?;
        let main = self.root.clone();
        let listed = clock::blocking(move |b| worktree_list(b, &main))
            .await
            .map_err(io::Error::other)??;
        let now = (clock::wall_secs() * 1000.0) as i64;
        let idle = TREE_IDLE.as_millis() as i64;
        let mut dropped = 0;
        for r in rows {
            let root = Path::new(&r.root);
            let mut found = None;
            for (p, locked) in &listed {
                if same_path(p, root).await {
                    found = Some(*locked);
                    break;
                }
            }
            let keep = match found {
                None => false,
                // a locked worktree is never dropped, even with its folder gone (a removable disk)
                Some(true) => true,
                Some(false) => eitri::fs::is_dir_async(&root).await && now - r.last_used < idle,
            };
            if !keep && self.drop_tree(&r).await? {
                dropped += 1;
            }
        }
        Ok(dropped)
    }
}

impl Project {
    /// The view a query about ROOT answers from: the base for the main checkout (or a folder in it); for a linked
    /// worktree its overlay, registered, watched and seeded on first use (H16 overlay design §6). The answer is exact or
    /// says what lags (`ViewOf::fresh`): the gate ([`gate`]) reads the stamp of the base and of the tree now, brings the
    /// rows up to it and waits for that within [`GATE_WAIT`]; a tree whose seed or check has not ended in that time answers
    /// from the base or its stored rows, with the lag named. TOUCHED: an agent's sandbox worked in the tree, so its git
    /// door is gix, never the CLI.
    ///
    /// The tree is opened, and its use noted, as a job of its own ([`Inner::open_soon`]): a query waits for it only when the
    /// tree is not open yet, and then in the same short time. A tree that is not registered in that time answers from the
    /// base, and the answer says that it is opened now.
    ///
    /// The order counts: the main checkout and the tree are proved together, and one step takes the events of both after
    /// that. A tree that joins its watch later than that is listed again after the join.
    pub async fn view_for(&self, root: &Path, touched: bool) -> Result<ViewOf, ProjectError> {
        // from here on: the query's waits all end at this one time
        let patience = self.inner.patience();
        let (given, main) = (root.to_path_buf(), self.inner.base.clone());
        let found = clock::blocking(move |b| tree_of(b, &given, &main));
        let found = parts::part("checkout", found)
            .await
            .map_err(io::Error::other)??;
        let Some((given_root, given_git)) = found else {
            return self.base_view().await;
        };
        // the overlay reads and watches the true names: `eitri` refuses a link in a path, and a watcher reports true names
        // (macOS's temporary folders are under /var, a link to /private/var)
        let spec =
            clock::blocking(move |b| crate::search::key::checkout(b, &given_root, &given_git))
                .await
                .map_err(io::Error::other)??;
        let (key, troot) = (spec.key.clone(), spec.root.clone());
        let inner = &self.inner;
        let door = hrafn::DoorKind::for_tree(touched);
        // before the look at the store: from here on no drop takes the tree away
        inner.open_soon(spec.clone(), door, First::Seed);
        let mut registered = inner.registered(&spec, door).await?;
        let mut main_proved = false;
        if registered.is_none() || !inner.tracks.known(&key) {
            // its first use, since it was made or since the hub began: a small checkout opens in the query's time. The main
            // checkout proves its events in the same time: after an opening that takes all of it, none is left for a proof
            inner.join_main_soon();
            ((), main_proved) = tokio::join!(
                parts::part("opening", inner.wait_opened(&key, patience)),
                inner.proof(hrafn::MAIN_TREE, patience)
            );
            registered = inner.registered(&spec, door).await?;
        }
        let Some(t) = registered else {
            let need = inner.tracks.need(hrafn::MAIN_TREE, main_proved);
            let mut base = self.base_gated(need, patience).await?.1;
            base.lags.push(hrafn::Lagging::of(hrafn::LagWhy::Seeding));
            return Ok(ViewOf {
                view: hrafn::View::Base,
                worktree: Some(key),
                root: self.inner.base.clone(),
                checkout: troot,
                state: Some(TreeState::Seeding(hrafn::SeedWhy::New)),
                fresh: base,
            });
        };
        inner.join_main_soon();
        let (main_proved, tree_proved) = tokio::join!(
            async { main_proved || inner.proof(hrafn::MAIN_TREE, patience).await },
            inner.proof(&key, patience)
        );
        let main_need = inner.tracks.need(hrafn::MAIN_TREE, main_proved);
        let tree_need = inner.tracks.need(&key, tree_proved);
        // the base is brought up to the checkout first: a tree's rows are a diff against it
        let (_, base_fresh) = self.base_gated(main_need, patience).await?;
        let (state, fresh) = inner
            .tree_gate(t, &key, &troot, base_fresh, tree_need, patience)
            .await?;
        let seeding = state.seeding();
        Ok(ViewOf {
            view: if seeding {
                hrafn::View::Base
            } else {
                hrafn::View::Tree(t)
            },
            worktree: Some(key),
            root: if seeding {
                self.inner.base.clone()
            } else {
                troot.clone()
            },
            checkout: troot,
            state: Some(state),
            fresh,
        })
    }

    /// What the view OF owes, read now: the owed files of the view (a save wrote their rows, their symbols and references
    /// come with the next pass), parsed from their bytes under the view's root, within the budget of
    /// [`hrafn::live`]. The hub's deny-list decides which paths are read at all. The structural answers (`outline`,
    /// `symbols`, `find_usages`) close their gap with it.
    pub async fn live_of(&self, of: &ViewOf) -> Result<hrafn::live::Live, ProjectError> {
        self.live_of_asides(of, None).await
    }

    /// [`Project::live_of`] with the texts that are not on disk: each is parsed in place of the index's rows of its path
    /// (`hrafn::live::read_asides`).
    pub async fn live_of_asides(
        &self,
        of: &ViewOf,
        asides: Option<&hrafn::aside::Asides>,
    ) -> Result<hrafn::live::Live, ProjectError> {
        Ok(hrafn::live::read_asides(
            &self.inner.store,
            of.view,
            &of.root,
            self.allow_under(&of.root),
            asides,
            hrafn::live::OWED_BUDGET,
        )
        .await?)
    }

    /// The check of [`Project::allowed_under`] for ROOT, as the value that `hrafn` takes.
    pub fn allow_under(&self, root: &Path) -> Arc<hrafn::rules::Allow<'static>> {
        let (me, root) = (self.inner.clone(), root.to_path_buf());
        let sieve = norn::deny::Sieve::default();
        Arc::new(move |b: &saman::Blocking, p: &str| me.allowed_at(b, &root, p, &sieve))
    }

    /// Every worktree overlay of the project.
    pub async fn tree_status(&self) -> Result<Vec<TreeLive>, ProjectError> {
        let rows = self.inner.store.trees().await?;
        let counts: HashMap<i64, u32> = self
            .inner
            .store
            .handle()
            .read(|c| {
                let mut st =
                    c.prepare("select tree, count(*) from file where tree > 0 group by tree")?;
                let rows = st
                    .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                    .collect::<Result<_, _>>()?;
                Ok(rows)
            })
            .await
            .map_err(StoreError::from)?;
        Ok(rows
            .into_iter()
            .map(|r| {
                let (checks, last) = self.inner.live(r.id, |l| (l.checks, l.last));
                TreeLive {
                    rows: counts.get(&r.id.0).copied().unwrap_or(0),
                    id: r.id,
                    state: self.inner.tracks.state(&r.key, r.stage),
                    watched: self.inner.tracks.watched(&r.key),
                    key: r.key,
                    root: r.root,
                    door: r.door,
                    checks,
                    last,
                }
            })
            .collect())
    }

    /// Waits until the index's merger has looked at every commit made before this call (the merges it found are done;
    /// while the store's disk is saturated it waits for the thread's next reading).
    pub async fn merged(&self) {
        let want = self
            .inner
            .merge_asked
            .load(std::sync::atomic::Ordering::SeqCst);
        let mut done = self.inner.merge_done.subscribe();
        while *done.borrow_and_update() < want {
            if done.changed().await.is_err() {
                return;
            }
        }
    }

    /// Test-hooks: how many times the index's merger gave the allocator's free pages back.
    #[cfg(feature = "test-hooks")]
    pub fn merge_trims(&self) -> u64 {
        self.inner
            .merge_trims
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Waits until no seed, check, re-check or sweep of the trees runs, and the merges they asked for are done.
    pub async fn settle_trees(&self) {
        loop {
            let jobs: Vec<crate::clock::Spawned<()>> =
                saman::lock(&self.inner.jobs).drain(..).collect();
            if jobs.is_empty() {
                self.merged().await;
                return;
            }
            for j in jobs {
                annall::done(j.await, "project");
            }
        }
    }

    /// Drops the overlays of removed worktrees (not those `git worktree list` shows `locked`) and of trees unused
    /// for [`TREE_IDLE`]. How many.
    pub async fn sweep_trees(&self) -> Result<u32, ProjectError> {
        self.inner.sweep().await
    }
}

#[cfg(test)]
mod tests {
    //! test-pattern: pure (memory only).
    use super::*;

    /// A tree that a query uses stays, also when the store has not its use yet: the next one goes, and with none the cap is
    /// passed.
    #[test]
    fn a_tree_in_use_is_not_the_one_that_goes() {
        let row = |id: i64, last_used: i64| hrafn::TreeRow {
            id: hrafn::TreeId(id),
            key: format!("w{id}"),
            root: String::new(),
            git_dir: String::new(),
            branch: None,
            head: None,
            seeded_from: None,
            door: hrafn::DoorKind::for_tree(false),
            stage: hrafn::TreeStage::Seeded,
            last_used,
            index_stat: None,
        };
        let rows = [row(1, 7), row(2, 3), row(3, 5)];
        let goes = |used: &[&str]| least_used(&rows, |key| used.contains(&key)).map(|r| r.id.0);
        assert_eq!(goes(&[]), Some(2));
        assert_eq!(goes(&["w2"]), Some(3));
        assert_eq!(goes(&["w1", "w2", "w3"]), None);
    }
}
