use super::*;

impl Inner {
    pub(super) fn dir(&self, id: &str) -> PathBuf {
        self.root.join(id)
    }

    pub(super) fn meta(&self, id: &str) -> Option<Meta> {
        let text = crate::fsio::read_to_string(self.dir(id).join("meta.json")).ok()?;
        serde_json::from_str(&text).ok()
    }

    pub(super) fn end(&self, id: &str) -> Option<End> {
        let text = crate::fsio::read_to_string(self.dir(id).join("result.json")).ok()?;
        serde_json::from_str(&text).ok()
    }

    /// The files [`MOVED`] names, when job ID's tree moved while it ran.
    pub(super) fn moved(&self, id: &str) -> Option<Vec<String>> {
        let text = crate::fsio::read_to_string(self.dir(id).join(MOVED)).ok()?;
        Some(text.lines().map(String::from).collect())
    }

    pub(super) fn facts(&self, id: &str) -> Option<vordr::facts::Facts> {
        let text = std::fs::read(self.dir(id).join(FACTS)).ok()?;
        let mut f: vordr::facts::Facts = serde_json::from_slice(&text).ok()?;
        if let Some(m) = self.meta(id).and_then(|m| m.machine)
            && m != "local"
        {
            f.platform = format!("runner/{m}");
            f.env_stamp = format!("runner {m}");
        }
        Some(f)
    }

    /// The newest green job whose facts are F: done, exit 0, no failed row, not on a `shared` runner.
    pub(super) fn green_with(&self, f: &vordr::facts::Facts) -> Option<String> {
        let rd = std::fs::read_dir(&self.root).ok()?;
        let mut found: Vec<(f64, String)> = rd
            .flatten()
            .filter_map(|e| e.file_name().into_string().ok())
            .filter_map(|id| {
                let end = self.end(&id)?;
                let green = end.status == ExecStatus::Done
                    && end.exit == Some(0)
                    && !end
                        .rows
                        .iter()
                        .any(|r| r.verdict == vordr::rows::Verdict::Fail)
                    && !self.dir(&id).join(SHARED).exists();
                (green && self.facts(&id).as_ref() == Some(f)).then_some((end.ended, id))
            })
            .collect();
        found.sort_by(|a, b| b.0.total_cmp(&a.0));
        found.into_iter().next().map(|(_, id)| id)
    }

    pub(super) fn save_meta(&self, m: &Meta) -> Result<(), Refusal> {
        let dir = self.dir(&m.id);
        let tmp = dir.join("meta.tmp");
        crate::fsio::write(&tmp, serde_json::to_vec(m).unwrap_or_default())
            .and_then(|()| crate::fsio::rename(&tmp, dir.join("meta.json")))
            .map_err(|e| setup(format!("{}: {e}", dir.display())))
    }

    pub(super) fn row(&self, id: &str) -> Option<ExecRow> {
        let m = self.meta(id)?;
        let end = self.end(id);
        let q = self.queue.row(id);
        // a job on a runner has no process here: the queue says it runs there
        let remote = q
            .as_ref()
            .is_some_and(|q| q.machine.as_deref().is_some_and(|n| n != queue::LOCAL));
        let kind = kind::exec_kind(&m.kind);
        Some(ExecRow {
            id: m.id,
            session: m.session,
            task: None,
            kind,
            argv: m.argv,
            cwd: m.cwd,
            image: m.image,
            name: m.name,
            status: end.as_ref().map_or(
                if m.queued && !remote {
                    ExecStatus::Queued
                } else {
                    ExecStatus::Running
                },
                |e| e.status,
            ),
            started: m.started,
            ended: end.as_ref().map(|e| e.ended),
            timebox_s: m.timebox_s,
            unit: m.unit,
            summary: end.map(|e| e.summary),
            machine: q.as_ref().and_then(|q| q.machine.clone()).or(m.machine),
            attempt: q.as_ref().and_then(|q| q.attempt),
            waiting: q.as_ref().and_then(|q| q.waiting.clone()),
            priority: q.as_ref().map(|q| q.priority).or(m.priority),
            placed_why: q.as_ref().and_then(|q| q.placed_why.clone()),
        })
    }

    pub(super) fn list(&self, session: Option<&str>, running: bool) -> Vec<ExecRow> {
        let Ok(rd) = std::fs::read_dir(&self.root) else {
            return vec![];
        };
        let mut rows: Vec<ExecRow> = rd
            .flatten()
            .filter_map(|e| self.row(&e.file_name().to_string_lossy()))
            .filter(|r| session.is_none_or(|s| r.session.as_deref() == Some(s)))
            .filter(|r| !running || matches!(r.status, ExecStatus::Running | ExecStatus::Queued))
            .collect();
        rows.sort_by(|a, b| b.started.total_cmp(&a.started));
        rows
    }

    /// A new job id (`x` + the ms + a counter); a check's id is one with `c` for `j`.
    pub fn new_id(&self) -> String {
        let ms = (now() * 1000.0) as u64;
        format!("x{ms:x}{:x}", self.seq.fetch_add(1, Ordering::Relaxed))
    }

    /// The spec with its folders made true names, and a session's job confined: its CWD is the session's worktree or
    /// inside it (a link out of it is resolved first), else refused.  A user's job works in the CWD it names.
    fn confine(mut spec: ExecSpec) -> Result<ExecSpec, Refusal> {
        let cwd = std::fs::canonicalize(&spec.cwd)
            .ok()
            .filter(|c| c.is_dir())
            .ok_or_else(|| refusal(format!("{} is not a folder", spec.cwd.display())))?;
        match (&spec.starter, spec.worktree.take()) {
            (Starter::Session(_) | Starter::Sealed(_), Some(wt)) => {
                let wt = std::fs::canonicalize(&wt)
                    .map_err(|_| refusal(format!("{} is not a folder", wt.display())))?;
                if !cwd.starts_with(&wt) {
                    return Err(refusal(format!(
                        "{} is outside your worktree {}: a job runs in your worktree or a folder inside it",
                        spec.cwd.display(),
                        wt.display()
                    )));
                }
                spec.worktree = Some(wt);
            }
            (Starter::Session(_) | Starter::Sealed(_), None) => {
                return Err(refusal("a session's job needs its worktree"));
            }
            (Starter::User, _) => spec.worktree = Some(cwd.clone()),
        }
        spec.cwd = cwd;
        Ok(spec)
    }

    /// The project registry, read from `runtime.db` the first time it is asked for.
    pub(super) async fn projects(&self) -> &Mutex<Projects> {
        self.projects
            .get_or_init(|| async { Mutex::new(Projects::open(self.hooks.runtime.clone()).await) })
            .await
    }

    /// SPEC's project, by the clone its tree is in: the registry's id, or none and why.
    pub async fn who(&self, spec: &ExecSpec) -> Who {
        let tree = spec.worktree.clone().unwrap_or_else(|| spec.cwd.clone());
        let mut p = saman::lock(self.projects().await);
        let r = p.resolve(&tree);
        r.for_job(&tree, &|i| {
            p.get(i).map_or_else(|| i.0.clone(), |x| x.name.clone())
        })
    }

    pub(super) async fn start(self: Arc<Self>, spec: ExecSpec) -> Result<String, Refusal> {
        let facts = if spec.starter == Starter::User && spec.user.no_timebox {
            None
        } else {
            facts_of(&spec).await
        };
        self.start_with(spec, facts).await
    }

    /// Start SPEC, its FACTS (computed at submit, with the tree they read) kept in the job's folder.
    pub(super) async fn start_with(
        self: Arc<Self>,
        spec: ExecSpec,
        facts: Option<(vordr::facts::Facts, Snap)>,
    ) -> Result<String, Refusal> {
        self.start_gap(spec, facts, |_| {}).await
    }

    /// [`Inner::start_with`], calling GAP once the job is in the queue and before this start's own tick: where the
    /// queue's own tick may run, which a test makes it do.
    pub(super) async fn start_gap(
        self: Arc<Self>,
        spec: ExecSpec,
        facts: Option<(vordr::facts::Facts, Snap)>,
        gap: impl FnOnce(&Arc<Self>),
    ) -> Result<String, Refusal> {
        if spec.argv.is_empty() || spec.argv[0].is_empty() {
            return Err(refusal("a job needs a command"));
        }
        let spec = Self::confine(spec)?;
        let id = self.new_id();
        let dir = self.dir(&id);
        std::fs::create_dir_all(&dir).map_err(|e| setup(format!("{}: {e}", dir.display())))?;
        if let Some((f, snap)) = &facts {
            crate::soft::done(
                crate::fsio::write(dir.join(FACTS), serde_json::to_vec(f).unwrap_or_default()),
                "crate::fsio::write",
            );
            crate::soft::done(
                crate::fsio::write(dir.join(SNAP), serde_json::to_vec(snap).unwrap_or_default()),
                "crate::fsio::write",
            );
        }
        // The user's servers (no time box: the editor's, which run for days) never queue: they start at once and count
        // only in the memory the machine shows.  Every other job enters the queue.
        if spec.starter == Starter::User && spec.user.no_timebox {
            let r = self.clone().launch(&id, &dir, spec, None).await;
            if r.is_err() {
                crate::soft::done(std::fs::remove_dir_all(&dir), "std::fs::remove_dir_all");
            }
            return r.map(|()| id);
        }
        // this start owns the job until its own tick: a tick of the queue's in between (its first, before this start
        // runs) leaves it claimed for this start rather than launching it on another task
        saman::lock(&self.admit).owned.insert(id.clone());
        let who = self.who(&spec).await;
        if let Err(e) = self.enqueue(&id, &dir, &spec, &who) {
            saman::lock(&self.admit).owned.remove(&id);
            crate::soft::done(std::fs::remove_dir_all(&dir), "std::fs::remove_dir_all");
            return Err(e);
        }
        gap(&self);
        // admitted at once: started here, so a refused launch is the start's answer (one that waits is the queue's)
        let (t, claimed) = {
            let mut a = saman::lock(&self.admit);
            let t = self.queue.tick(now() as u64);
            a.owned.remove(&id);
            (t, a.claimed.remove(&id))
        };
        self.queue.wake_tick();
        self.evict(t.evict);
        let mut mine = claimed.then(|| self.queue.slot(&id));
        for s in t.starts {
            if s == id {
                mine = Some(self.queue.slot(&s));
            } else {
                self.spawn_queued(s);
            }
        }
        self.outcomes(t.outcomes);
        let Some(slot) = mine else {
            return Ok(id);
        };
        let r = self.clone().launch(&id, &dir, spec, Some(slot)).await;
        if r.is_err() {
            self.live.remove(&id);
            crate::soft::done(std::fs::remove_dir_all(&dir), "std::fs::remove_dir_all");
            self.pump();
        }
        r.map(|()| id)
    }

    /// Record job ID as queued: a meta saying it waits, and its place in the queue (what to start is kept there). WHO is
    /// its project and, when its tree is in none, why ([`crate::runners::projects::Resolved::for_job`]).
    fn enqueue(&self, id: &str, dir: &Path, spec: &ExecSpec, who: &Who) -> Result<(), Refusal> {
        let _only_when_used_elsewhere = &dir;
        // a job may need only jobs the queue knows, never one that waits on it
        self.queue
            .check_needs(&spec.forseti_spec(id, &self.hooks.memory, &who.0))
            .map_err(|e| refusal(e.message()))?;
        let started = now();
        let session = spec.starter.session();
        self.save_meta(&Meta {
            id: id.to_string(),
            session: session.clone(),
            kind: spec.kind.name().to_string(),
            argv: spec.argv.clone(),
            cwd: spec.cwd.display().to_string(),
            started,
            timebox_s: spec.time_box().map(|t| t.as_secs_f64().ceil() as u64),
            deadline: spec.time_box().map(|t| started + t.as_secs_f64()),
            unit: None,
            pid: None,
            start_time: None,
            entity: None,
            image: spec.container.as_ref().map(|c| c.image.clone()),
            name: spec.user.name.clone(),
            queued: true,
            machine: None,
            priority: Some(spec.priority().number()),
            relay: None,
            keyed: false,
        })?;
        self.live.add(id, session);
        self.live
            .describe(id, spec.user.name.as_deref(), &spec.argv, started);
        // the tick wakes after start's own: a job admitted at once is start's to launch
        self.queue
            .enter(self.submit_of(id, spec, who), started as u64);
        Ok(())
    }

    /// Job ID with SPEC, of project WHO, as the queue takes it.
    fn submit_of(&self, id: &str, spec: &ExecSpec, who: &Who) -> Submit {
        let mut place = spec.place.clone();
        place.unregistered = who.1.clone();
        if place.image.is_none() {
            place.image = spec.container.as_ref().and_then(|c| {
                container::resolve(&c.caps, &c.image)
                    .ok()
                    .map(|r| r.to_string())
            });
        }
        // a runner's proxy reaches what the job's grant reaches here, pins aside: it gets none (a pin names an address
        // on this machine's network), so a job that reaches a pinned name stays here
        place.net_hosts = net_hosts_of(spec.container.as_ref());
        if let Some(c) = &spec.container
            && let Some(h) = pinned_host(&place.net_hosts, &c.caps.pins)
        {
            tracing::info!("job {id} runs on this machine only: it reaches {h}, a pinned name");
            place.local_only = true;
        }
        let fspec = spec.forseti_spec(id, &self.hooks.memory, &who.0);
        // inputs frozen at submit, for a job a runner could take: what it syncs, whatever the worktree holds later.
        // One that can't be frozen (not a git worktree, a submodule's change) stays on this machine.
        let mut inputs = None;
        if self.queue.runners() > 0 && place.may_leave() && place.unregistered.is_none() {
            let store = self.root.with_file_name("runner-store");
            // a stage of a check: the check's own freeze, made once for all its jobs
            let shared = place
                .pack
                .as_ref()
                .and_then(|p| saman::lock(&self.frozen).get(&p.check).cloned());
            if let Some(f) = shared {
                inputs = Some((*f).clone());
            } else {
                match sync::freeze(
                    &fspec.tree,
                    &[],
                    place.visibility,
                    place.shared_overlay,
                    &store,
                ) {
                    Ok(f) => inputs = Some(f),
                    Err(why) => {
                        tracing::info!("job {id} runs on this machine only: {why}");
                        place.local_only = true;
                    }
                }
            }
        }
        Submit {
            id: id.to_string(),
            session: spec.starter.session(),
            own: spec.priority(),
            spec: fspec,
            place,
            pending: serde_json::to_value(Pending::of(spec)).unwrap_or_default(),
            inputs,
        }
    }

    /// The queue's restart story, read from the job store (`runtime.db`'s `job` table): the jobs that waited wait
    /// again, those on runners keep their attempts, detached until their runner's `hello`, and those that ran here
    /// end unless their unit was adopted (RUNNING). A queued job an older hub left as `pending.json` (WAITING, oldest
    /// first) is entered once (the file goes once the store holds it).
    pub(super) async fn restore(self: Arc<Self>, waiting: Vec<String>, running: HashSet<String>) {
        if let Some(db) = &self.hooks.runtime {
            self.queue.restore_kept(queue::kept(db).await);
        }
        let outs = self.queue.restart(&|id| running.contains(id), now() as u64);
        self.outcomes(outs);
        for id in waiting {
            if self.queue.job(&id).is_some() {
                continue;
            }
            let dir = self.dir(&id);
            let file = dir.join("pending.json");
            let pending = crate::fsio::read_to_string(&file)
                .ok()
                .and_then(|t| serde_json::from_str::<Pending>(&t).ok());
            let Some(p) = pending else {
                crate::soft::done(
                    crate::fsio::write(
                        dir.join("log"),
                        "could not start: its start request is gone\n",
                    ),
                    "crate::fsio::write",
                );
                self.finish(&id).await;
                continue;
            };
            let started = self.meta(&id).map_or(now(), |m| m.started);
            let spec = p.into_spec();
            let who = self.who(&spec).await;
            self.queue
                .submit(self.submit_of(&id, &spec, &who), started as u64);
            if self.hooks.runtime.is_some() {
                self.queue.flush().await;
                if let Err(e) = std::fs::remove_file(&file) {
                    tracing::warn!("job {id}: {}: {e}", file.display());
                }
            }
        }
        self.pump();
    }

    /// A tick of the queue: start what this machine admits, carry out what ended on runners.
    pub(super) fn pump(self: &Arc<Self>) {
        let t = {
            let mut a = saman::lock(&self.admit);
            let mut t = self.queue.tick(now() as u64);
            // a job whose start is on its way is that start's to launch
            t.starts.retain(|id| {
                if a.owned.contains(id) {
                    a.claimed.insert(id.clone());
                    false
                } else {
                    true
                }
            });
            t
        };
        for id in t.starts {
            self.spawn_queued(id);
        }
        self.evict(t.evict);
        self.outcomes(t.outcomes);
    }

    /// The jobs here a whole-machine run's drain evicted (design §5.6): each is stopped and its request started
    /// again, so it waits in the queue until the run is done.
    fn evict(self: &Arc<Self>, ids: Vec<String>) {
        for id in ids {
            let Some(spec) = self
                .queue
                .pending(&id)
                .and_then(|v| serde_json::from_value::<Pending>(v).ok())
            else {
                tracing::warn!(
                    "job {id}: evicted for a whole-machine run, but its start request is gone"
                );
                continue;
            };
            let me = self.clone();
            crate::clock::spawn("exec:evict-restart", async move {
                if let Err(e) = me.clone().stop(&id).await {
                    tracing::warn!(
                        "job {id}: evicted for a whole-machine run, but not stopped: {}",
                        e.message
                    );
                    return;
                }
                if let Err(e) = me.start(spec.into_spec()).await {
                    tracing::warn!(
                        "job {id}: evicted for a whole-machine run, but not started again: {}",
                        e.message
                    );
                }
            });
        }
    }

    fn spawn_queued(self: &Arc<Self>, id: String) {
        let me = self.clone();
        let slot = self.queue.slot(&id);
        crate::clock::spawn("exec:queued", async move { me.run_queued(id, slot).await });
    }

    /// The queue's tick every 2 s and its runners' events, for as long as the jobs are open.
    pub(super) fn run_queue(
        inner: std::sync::Weak<Inner>,
        mut links: tokio::sync::mpsc::UnboundedReceiver<crate::runners::link::LinkEvent>,
    ) {
        let ticks = inner.clone();
        crate::clock::spawn("exec:queue-tick", async move {
            let mut every = crate::clock::interval(queue::TICK);
            loop {
                // an idle queue sets no timer: it waits for a job (or an attempt) to wait for
                let Some(q) = ticks.upgrade().map(|i| i.queue.clone()) else {
                    return;
                };
                if q.busy() {
                    every.tick().await;
                } else {
                    q.woken().await;
                    continue;
                }
                let Some(i) = ticks.upgrade() else { return };
                i.pump();
            }
        });
        crate::clock::spawn("exec:queue-links", async move {
            while let Some(ev) = links.recv().await {
                let Some(i) = inner.upgrade() else { return };
                let out = i.queue.on_link(ev, now() as u64);
                i.outcomes(out);
                i.pump();
            }
        });
    }

    /// What ended on a runner: its verdict becomes the job's end (`exit` and `why` as a job here writes them), a lost
    /// job ends lost, a late result stays in the folder as that attempt's. A `shared` runner's name goes to the job's
    /// [`SHARED`] file: its summary is labelled, and it never counts for a gate.
    pub(super) fn outcomes(self: &Arc<Self>, outs: Vec<Outcome>) {
        for o in outs {
            let (id, verdict, shared, split, machine, back, peaks) = match o {
                Outcome::Done {
                    id,
                    result,
                    shared,
                    machine,
                    back,
                    ..
                } => {
                    let split = result["split"].as_str().map(String::from);
                    // the biggest processes by command and unit (`jobs peaks`), as the runner measured them
                    let peaks = result["peaks"]
                        .as_array()
                        .filter(|a| !a.is_empty())
                        .map(|a| serde_json::Value::Array(a.clone()).to_string());
                    (
                        id,
                        queue::verdict_of(&result),
                        shared,
                        split,
                        machine,
                        back,
                        peaks,
                    )
                }
                Outcome::Lost { id } => (id, None, None, None, None, None, None),
                Outcome::Late { id, attempt, .. } => {
                    tracing::info!(
                        "job {id}: attempt {attempt} finished late; its result is kept, not applied"
                    );
                    continue;
                }
            };
            let dir = self.dir(&id);
            let write = |name: &str, text: &str| {
                if let Err(e) = crate::fsio::write(dir.join(name), text) {
                    tracing::warn!("job {id}: {name} not written: {e}");
                }
            };
            match verdict {
                Some(forseti::Verdict::Pass) => write("exit", "0\n"),
                Some(forseti::Verdict::Red) => write("exit", "1\n"),
                Some(forseti::Verdict::Cancelled) => write("why", "stopped"),
                Some(forseti::Verdict::Timeout) => write("why", "timed-out"),
                Some(v) => write(
                    "exit",
                    if matches!(v, forseti::Verdict::Crash) {
                        "134\n"
                    } else {
                        "1\n"
                    },
                ),
                None => {}
            }
            if let Some(runner) = shared {
                write(SHARED, &runner);
            }
            if let Some(line) = split {
                write(SPLIT, &line);
            }
            if let Some(text) = peaks {
                write(PEAKS, &text);
            }
            // the queue forgets the job now: its row keeps the runner it ran on
            if let Some(n) = machine
                && let Some(mut m) = self.meta(&id)
            {
                m.machine = Some(n);
                if let Err(e) = self.save_meta(&m) {
                    tracing::warn!("job {id}: its machine not kept: {}", e.message);
                }
            }
            let me = self.clone();
            crate::clock::spawn("exec:remote-end", async move {
                if let Some(back) = back {
                    me.take_back(&id, back).await;
                }
                me.finish(&id).await
            });
        }
    }

    /// What job ID's runner returned, put back ([`crate::runners::returned::take_back`]) off the runtime's threads:
    /// its lines go to the job's [`RETURNED`] file, which its summary reads. An applied patch is one history version,
    /// the starting session's (or the runner's, for the user's job).
    async fn take_back(&self, id: &str, back: crate::runners::returned::Back) {
        let dir = self.dir(id);
        let session = self.meta(id).and_then(|m| m.session);
        let history = self.hooks.history.clone();
        let (runner, id) = (back.runner.clone(), id.to_owned());
        crate::soft::done(
            crate::clock::blocking(move || {
                let record = |tree: &Path, writes: &crate::runners::returned::Writes| {
                    let Some(history) = &history else {
                        return Ok(());
                    };
                    history.record(tree, writes, session.as_deref(), &runner, now())
                };
                // a patch that comes while its session's revert runs is kept, and the revert lists it
                let patch = crate::runners::queue::returned_file(&dir, "patch", "");
                let held = match (&history, &session) {
                    (Some(history), Some(sid)) if patch.metadata().is_ok_and(|m| m.len() > 0) => {
                        history.patch_returned(sid, &id)
                    }
                    _ => false,
                };
                let lines = crate::runners::returned::take_back(&dir, &back, held, &record);
                if !lines.is_empty() {
                    let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
                    if let Err(e) = crate::fsio::write(dir.join(RETURNED), text) {
                        tracing::warn!("{}: {e}", dir.join(RETURNED).display());
                    }
                }
            })
            .await,
            "crate::clock::blocking",
        );
    }

    /// A queued job was admitted here: start it, or end it when it cannot start (stopped while it waited, its spec
    /// gone, the launch refused); the reason is in its log and its end is the usual `exec-done`.
    async fn run_queued(self: Arc<Self>, id: String, slot: queue::Slot) {
        let dir = self.dir(&id);
        let pending = self
            .queue
            .pending(&id)
            .and_then(|v| serde_json::from_value::<Pending>(v).ok());
        let mut permit = Some(slot);
        // an image artifact's job carries no start request: the queue's spec is what this machine builds
        let build = pending
            .is_none()
            .then(|| self.queue.spec(&id))
            .flatten()
            .filter(|s| s.derived.build.as_ref().is_some_and(|b| b.kind == "image"));
        let failed = if dir.join("why").exists() {
            None
        } else if let Some(s) = build {
            let slot = permit.take().expect("the slot");
            match self.clone().build_image(&id, &dir, &s, slot).await {
                Ok(()) => return,
                Err(e) => Some(e.message),
            }
        } else {
            match pending {
                None => Some("its start request is gone".to_string()),
                Some(p) => {
                    let slot = permit.take().expect("the slot");
                    match self
                        .clone()
                        .launch(&id, &dir, p.into_spec(), Some(slot))
                        .await
                    {
                        Ok(()) => return,
                        Err(e) => Some(e.message),
                    }
                }
            }
        };
        drop(permit);
        if let Some(why) = failed {
            crate::soft::done(
                crate::fsio::write(dir.join("log"), format!("could not start: {why}\n")),
                "crate::fsio::write",
            );
        }
        self.finish(&id).await;
        self.pump();
    }
}
