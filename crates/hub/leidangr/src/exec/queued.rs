use super::*;
use crate::runners::job::publish::Request;
use crate::runners::queue::Submitted;
use runstav::page::{Page, PageInfo, after_key, cursor_gone, page_seq};
use std::collections::{HashMap, HashSet};

/// The ended jobs' records that one read of a list takes: the writer is busy with a page for some milliseconds only.
const ENDED_PAGE: usize = 200;

/// One job of a list: the facts that order it, and the record and row of a job that the owner handed out; none for an
/// ended job whose record the file holds.
struct Entry {
    submitted: u64,
    id: String,
    here: Option<(Option<Facts>, Arc<crate::runners::job::Job>)>,
}

/// A live job's row in the queue and its live facts.
type Facts = (Option<queue::Row>, queue::LiveRow);

fn store_unread(e: villa::Error) -> Error {
    error(
        ErrorCode::Internal,
        format!("the job store could not be read: {e}"),
    )
}

impl Runner {
    /// The job that REQUEST made before, when it did.
    pub async fn made(&self, request: &Request) -> Result<Option<String>, Refusal> {
        self.open_queue()?
            .made(request)
            .await
            .map_err(|e| refusal(e.message()))
    }

    /// [`Runner::start`] of a request that may come again: one job for one request, also after a restart.
    pub async fn start_once(&self, spec: ExecSpec, request: Request) -> Result<String, Refusal> {
        self.taking()?.clone().start_once(spec, request).await
    }
}

impl Inner {
    pub(super) fn dir(&self, id: &str) -> PathBuf {
        self.root.join(id)
    }

    /// What job ID is, from the job store: its `pending` (what it starts from) and its process; none for a job the store
    /// doesn't hold, or that has no start request (an artifact's build).
    pub(super) async fn meta(&self, id: &str) -> villa::Result<Option<Meta>> {
        Ok(self.queue.job(id).await?.as_ref().and_then(Self::meta_from))
    }

    /// [`Inner::meta`] of job J, as the store holds it.
    pub(super) fn meta_from(j: &crate::runners::job::Job) -> Option<Meta> {
        Some(meta_of(j, j.pending.as_ref()?))
    }

    /// How job ID ended, once the job layer recorded it: the job store's end (its status, its exit, when), and the
    /// summary and rows of its log that [`Inner::finish`] wrote beside it ([`Recorded`], an output). None while it runs,
    /// and between the store's end and that record, so a reader never sees an end without its summary.
    pub(super) async fn end(&self, id: &str) -> villa::Result<Option<End>> {
        match self.queue.job(id).await? {
            Some(j) => Ok(self.end_from_async(&j).await),
            None => Ok(None),
        }
    }

    /// [`Inner::end`] of job J, as the store holds it.
    pub(super) fn end_from(
        &self,
        b: &saman::Blocking,
        j: &crate::runners::job::Job,
    ) -> Option<End> {
        let text = eitri::fs::read_to_string(b, self.dir(&j.id).join(RECORDED)).ok()?;
        Self::end_of(j, &text)
    }

    /// Whether the folder of job ID holds a record of its end that reads ([`Inner::end_from`]).
    pub(super) fn end_recorded(&self, b: &saman::Blocking, id: &str) -> bool {
        eitri::fs::read_to_string(b, self.dir(id).join(RECORDED))
            .is_ok_and(|text| serde_json::from_str::<Recorded>(&text).is_ok())
    }

    /// [`Inner::end_from`] for an async caller.
    pub(super) async fn end_from_async(&self, j: &crate::runners::job::Job) -> Option<End> {
        let text = eitri::fs::read_to_string_async(self.dir(&j.id).join(RECORDED))
            .await
            .ok()?;
        Self::end_of(j, &text)
    }

    /// The end of job J with the record TEXT ([`Recorded`]).
    fn end_of(j: &crate::runners::job::Job, text: &str) -> Option<End> {
        let rec: Recorded = serde_json::from_str(text).ok()?;
        let e = j.phase.ended()?;
        Some(End {
            status: status_of(e),
            exit: exit_of(j),
            ended: rec.ended,
            summary: rec.summary,
            rows: rec.rows,
        })
    }

    /// The jobs SESSION started that run or wait, with what each is, read straight from the job store with no ask (the
    /// session code reads them where it holds a lock and cannot wait): a job is one of them until the store ends it.
    /// The same set as [`Inner::list`] with RUNNING. Read from the job store's file by a connection of its own
    /// ([`Queue::read_live_jobs`]): no ask, no cache, no lock of the queue's.
    pub(super) fn live_of(&self, session: &str) -> Vec<(Arc<crate::runners::job::Job>, Meta)> {
        self.live_all()
            .into_iter()
            .filter(|(of, ..)| of == session)
            .map(|(_, j, m)| (j, m))
            .collect()
    }

    /// [`Inner::live_of`] for every session, each job with the session that started it.
    pub(super) fn live_all(&self) -> Vec<(String, Arc<crate::runners::job::Job>, Meta)> {
        self.queue
            .read_live_jobs()
            .into_iter()
            .filter_map(|j| {
                let m = Self::meta_from(&j)?;
                let session = m.session.clone()?;
                Some((session, j, m))
            })
            .collect()
    }

    /// The files [`MOVED`] names, when job ID's tree moved while it ran.
    pub(super) fn moved(&self, b: &saman::Blocking, id: &str) -> Option<Vec<String>> {
        let text = eitri::fs::read_to_string(b, self.dir(id).join(MOVED)).ok()?;
        Some(text.lines().map(String::from).collect())
    }

    /// [`Inner::moved`] for an async caller.
    pub(super) async fn moved_async(&self, id: &str) -> Option<Vec<String>> {
        let text = eitri::fs::read_to_string_async(self.dir(id).join(MOVED))
            .await
            .ok()?;
        Some(text.lines().map(String::from).collect())
    }

    /// Job ID's facts, with the machine it ran on: only while the job store holds the job (an older job's machine is
    /// not known, so it is no one's evidence).
    pub(super) async fn facts(&self, id: &str) -> villa::Result<Option<vordr::facts::Facts>> {
        let path = self.dir(id).join(FACTS);
        let text = crate::clock::blocking(move |b| eitri::fs::read(b, path)).await;
        let facts = (text.ok().and_then(Result::ok))
            .and_then(|text| serde_json::from_slice::<vordr::facts::Facts>(&text).ok());
        let Some(mut f) = facts else {
            return Ok(None);
        };
        let Some(job) = self.queue.job(id).await? else {
            return Ok(None);
        };
        if let Some(m) = job.phase.site().map(|s| s.name().to_string())
            && m != queue::LOCAL
        {
            f.platform = format!("runner/{m}");
            f.env_stamp = format!("runner {m}");
        }
        Ok(Some(f))
    }

    /// Job ID's row: what it is, where it is, its priority and why it waits, all from the job store, and its end once the
    /// job layer recorded it ([`Inner::end`]). Until then it runs, or is queued while the store holds it unplaced.
    pub(super) async fn row(&self, id: &str) -> villa::Result<Option<ExecRow>> {
        match self.queue.job(id).await? {
            Some(job) => Ok(self.row_of(Arc::new(job), None).await),
            None => Ok(None),
        }
    }

    /// The row of job J as the store holds it ([`Inner::row`]).
    ///
    /// FACTS: the job's queue row and live facts, read with the listing's one owner message ([`queue::Queue::listed`]); none
    /// for a single row, which asks for them.
    async fn row_of(
        &self,
        j: Arc<crate::runners::job::Job>,
        facts: Option<(Option<queue::Row>, queue::LiveRow)>,
    ) -> Option<ExecRow> {
        use crate::runners::job::Kind;
        let id = j.id.clone();
        // a job with a start request is a command or a stage; one with none is an artifact's build (an input job), which
        // the hub makes for a stage and the store alone describes
        let input = j.kind == Kind::Build && j.pending.is_none();
        let m = match &j.pending {
            Some(p) => meta_of(&j, p),
            None if input => input_meta_of(&j),
            None => return None,
        };
        // the status is the store's phase, never whether the job layer wrote its record: the record only gives the
        // summary and the rows
        let store_end = j.phase.ended().cloned();
        let end = self.end_from_async(&j).await;
        let status = match &store_end {
            Some(e) => status_of(e),
            None if j.phase.queued() => ExecStatus::Queued,
            None => ExecStatus::Running,
        };
        let ended = store_end
            .as_ref()
            .map(|e| end.as_ref().map_or(e.at as f64, |r| r.ended));
        let artifact = if input {
            j.spec.derived.build.as_ref().map(|b| b.name.clone())
        } else {
            None
        };
        let job = Some(j);
        let (q, live) = match facts {
            Some(f) => f,
            None => {
                let q = self.queue.row(&id).await.ok().flatten();
                // what a running job shows of itself: its tests, and since when it has been quiet
                let live = if matches!(status, ExecStatus::Running) {
                    self.queue
                        .live_row(&id, now() as u64)
                        .await
                        .unwrap_or_default()
                } else {
                    Default::default()
                };
                (q, live)
            }
        };
        let kind = if input {
            runstav::methods::exec::ExecKind::Input
        } else {
            kind::exec_kind(&m.kind)
        };
        Some(ExecRow {
            id: m.id,
            session: m.session,
            task: None,
            kind,
            argv: m.argv,
            cwd: m.cwd,
            image: m.image,
            name: m.name,
            status,
            started: m.started,
            ended,
            timebox_s: m.timebox_s,
            unit: m.unit,
            summary: end.map(|e| e.summary),
            machine: job
                .as_ref()
                .and_then(|j| j.phase.site())
                .map(|s| s.name().to_string()),
            attempt: q.as_ref().and_then(|q| q.attempt),
            waiting: q.as_ref().and_then(|q| q.waiting.clone()),
            priority: job.as_ref().map(|j| j.own.number()),
            worktree: job.as_ref().and_then(|j| j.place.worktree.clone()),
            tag: job.as_ref().and_then(|j| j.place.tag.clone()),
            placed_why: q.as_ref().and_then(|q| q.placed_why.clone()),
            end_reason: store_end.as_ref().map(crate::runners::job::end_reason),
            artifact,
            unreachable: job.as_ref().and_then(|j| unreachable_of(j)),
            tests: live.tests,
            quiet_since: live.quiet_since,
            paused: job
                .as_ref()
                .and_then(|j| crate::runners::job::render::paused(&j.phase)),
            cache: store_end.as_ref().and_then(crate::runners::job::cache_hits),
        })
    }

    /// The jobs, newest first, as the job store holds them: SESSION only that session's, RUNNING only those the store has
    /// not ended.
    pub(super) async fn list(
        &self,
        session: Option<&str>,
        running: bool,
    ) -> Result<Vec<ExecRow>, Error> {
        let entries = self.entries(session, running).await?;
        self.rows_for(&entries).await
    }

    /// One page of [`Inner::list`]: the rows of the page only are built, and only their records are read.
    pub(super) async fn list_page(
        &self,
        session: Option<&str>,
        running: bool,
        page: &Page,
        scope: &str,
    ) -> Result<(Vec<ExecRow>, PageInfo), Error> {
        let mut entries = self.entries(session, running).await?;
        loop {
            let start = match after_key::<String>(page)? {
                Some(after) => entries
                    .iter()
                    .position(|e| e.id == after)
                    .map(|i| i + 1)
                    .ok_or_else(cursor_gone)?,
                None => 0,
            };
            // the page, and one job more, which tells that jobs follow
            let end = entries.len().min(start + page.limit + 1);
            let rows = self.rows_for(&entries[start..end]).await?;
            if rows.len() == end - start {
                let keys: Vec<String> = entries.iter().map(|e| e.id.clone()).collect();
                return page_seq(&keys, page, scope, |i| {
                    rows.get(i - start).cloned().ok_or_else(|| {
                        error(
                            ErrorCode::Internal,
                            "the list has no row for one of its jobs",
                        )
                    })
                });
            }
            // the file no longer holds a job since the owner's word (retention): it is no job of this list
            let found: HashSet<&str> = rows.iter().map(|r| r.id.as_str()).collect();
            let mut i = 0;
            entries.retain(|e| {
                let keep = !(start..end).contains(&i) || found.contains(e.id.as_str());
                i += 1;
                keep
            });
        }
    }

    /// The jobs of a list in its order, with no row built.
    async fn entries(&self, session: Option<&str>, running: bool) -> Result<Vec<Entry>, Error> {
        // the store's phase is the only truth of a job's status: a job it ended is no running row, whether or not its record
        // (the summary) is written ([`Inner::finish_unrecorded`] writes the ones a restart left)
        // one owner message: the jobs as the store holds them (shared, never copied) and each live job's row; every row is
        // built off the owner thread, with no message back per job
        let listed = self
            .queue
            .listed(running, now() as u64)
            .await
            .map_err(store_unread)?;
        let mut rows_of = listed.rows;
        let mut all: Vec<Entry> = listed
            .jobs
            .into_iter()
            .filter(|j| crate::runners::job::gone::listed(j))
            .filter(|j| session.is_none_or(|s| j.session.as_deref() == Some(s)))
            .filter(|j| !running || j.phase.ended().is_none())
            .map(|j| Entry {
                submitted: j.submitted,
                id: j.id.clone(),
                here: Some((rows_of.remove(&j.id), j)),
            })
            .collect();
        all.extend(
            listed
                .ended
                .into_iter()
                .filter(|k| k.listed)
                .filter(|k| session.is_none_or(|s| k.session.as_deref() == Some(s)))
                .map(|k| Entry {
                    submitted: k.submitted,
                    id: k.id,
                    here: None,
                }),
        );
        // newest first by when the job entered the store, then by its id (a start's ms and counter), never by the start of
        // its process: a queued job has none, and a whole-second submit time must not sort it behind the job ahead of it
        all.sort_by(|a, b| (b.submitted, &b.id).cmp(&(a.submitted, &a.id)));
        Ok(all)
    }

    /// The rows of ENTRIES, in their order.  The ended jobs' records come from the store's file, a page at a time: the
    /// store keeps none for a list.  A job that the file no longer holds has no row.
    async fn rows_for(&self, entries: &[Entry]) -> Result<Vec<ExecRow>, Error> {
        let ids: Vec<String> = entries
            .iter()
            .filter(|e| e.here.is_none())
            .map(|e| e.id.clone())
            .collect();
        let mut records = HashMap::new();
        for page in ids.chunks(ENDED_PAGE) {
            let read = self
                .queue
                .ended_records(page.to_vec())
                .await
                .map_err(store_unread)?;
            records.extend(read.into_iter().map(|j| (j.id.clone(), j)));
        }
        let mut rows = Vec::with_capacity(entries.len());
        for e in entries {
            let (facts, job) = match &e.here {
                Some((facts, job)) => (facts.clone(), job.clone()),
                None => match records.remove(&e.id) {
                    // an ended job has no row in the queue and no live facts
                    Some(j) => (Some((None, Default::default())), Arc::new(j)),
                    None => continue,
                },
            };
            if let Some(r) = self.row_of(job, facts).await {
                rows.push(r);
            }
        }
        Ok(rows)
    }

    /// A new job id (`x` + the ms + a counter); a check's id is one with `c` for `j`.
    pub fn new_id(&self) -> String {
        let ms = (now() * 1000.0) as u64;
        format!("x{ms:x}{:x}", self.seq.fetch_add(1, Ordering::Relaxed))
    }

    /// The spec with its folders made true names, and a session's job confined: its CWD is the session's worktree or
    /// inside it (a link out of it is resolved first), else refused.  A user's job works in the CWD it names.
    fn confine(b: &saman::Blocking, mut spec: ExecSpec) -> Result<ExecSpec, Refusal> {
        let cwd = eitri::fs::canonicalize(b, &spec.cwd)
            .ok()
            .filter(|c| eitri::fs::is_dir(b, c))
            .ok_or_else(|| refusal(format!("{} is not a folder", spec.cwd.display())))?;
        match (&spec.starter, spec.worktree.take()) {
            (Starter::Session(_) | Starter::Sealed(_), Some(wt)) => {
                let wt = eitri::fs::canonicalize(b, &wt)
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

    /// The project registry: norn's project table (the hub's work.db), asked through its door; none without a store.
    pub(super) async fn projects(&self) -> &Projects {
        self.projects
            .get_or_init(|| async { Projects::new(self.hooks.projects.clone()) })
            .await
    }

    /// SPEC's project, by the clone its tree is in: the registry's id, or none and why.
    pub async fn who(&self, spec: &ExecSpec) -> Who {
        let tree = spec.worktree.clone().unwrap_or_else(|| spec.cwd.clone());
        let r = self.projects().await.resolve(&tree).await;
        self.who_of(&tree, &r).await
    }

    /// [`Inner::who`] for a start: a tree git did not answer for is refused (the words say to ask again), never put in
    /// no project, which a job that may not leave this machine would wait on for good.
    async fn who_for_start(&self, spec: &ExecSpec) -> Result<Who, Refusal> {
        let tree = spec.worktree.clone().unwrap_or_else(|| spec.cwd.clone());
        let r = self.projects().await.resolve(&tree).await;
        if let crate::runners::projects::Resolved::GitUnanswered(_) = &r {
            let (_, why) = r.for_job(&tree, &|i| i.0.clone());
            return Err(refusal(why.unwrap_or_default()));
        }
        Ok(self.who_of(&tree, &r).await)
    }

    async fn who_of(&self, tree: &std::path::Path, r: &crate::runners::projects::Resolved) -> Who {
        let known = self.projects().await.list().await;
        r.for_job(tree, &|i| {
            known
                .iter()
                .find(|x| x.id == *i)
                .map_or_else(|| i.0.clone(), |x| x.name.clone())
        })
    }

    /// [`Inner::start`] of a request that may come again: the job that it made the first time is the answer then.
    pub(super) async fn start_once(
        self: Arc<Self>,
        spec: ExecSpec,
        request: Request,
    ) -> Result<String, Refusal> {
        let facts = facts_of(&spec).await;
        Box::pin(self.start_body(spec, facts, Some(request), |_| {})).await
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

    /// [`Inner::start_with`], calling GAP once the job is made and before it is sent to the queue's owner: where the
    /// queue's own tick may run, which a test makes it do (the job's start is its own reply's either way).
    pub(super) async fn start_gap(
        self: Arc<Self>,
        spec: ExecSpec,
        facts: Option<(vordr::facts::Facts, Snap)>,
        gap: impl FnOnce(&Arc<Self>),
    ) -> Result<String, Refusal> {
        // boxed: the body holds a whole job across its awaits, over the dispatch arm's bound (`stofn::arm::ARM_MAX`)
        Box::pin(self.start_body(spec, facts, None, gap)).await
    }

    async fn start_body(
        self: Arc<Self>,
        spec: ExecSpec,
        facts: Option<(vordr::facts::Facts, Snap)>,
        request: Option<Request>,
        gap: impl FnOnce(&Arc<Self>),
    ) -> Result<String, Refusal> {
        if spec.argv.is_empty() || spec.argv[0].is_empty() {
            return Err(refusal("a job needs a command"));
        }
        // the store's restart story first: a job that enters before it would be ended as one the last hub left
        // (the restart's alive set was read at open, without it)
        let mut restored = self.restored.subscribe();
        annall::done(
            restored.wait_for(|done| *done).await.map(|_| ()),
            "restored",
        );
        let spec = saman::blocking::FS
            .run("leidangr-confine", move |b| Self::confine(b, spec))
            .await
            .map_err(|e| setup(format!("the job's folders are not read: {e}")))??;
        let id = self.new_id();
        let dir = self.dir(&id);
        crate::disk::make_dirs(&dir)
            .await
            .map_err(|e| setup(format!("{}: {e}", dir.display())))?;
        if let Some((f, snap)) = facts {
            // the snapshot lists the whole tree: written off the runtime's threads
            let (facts_file, snap_file) = (dir.join(FACTS), dir.join(SNAP));
            let blocking = crate::clock::blocking(move |b| {
                annall::done(
                    eitri::fs::write(b, facts_file, serde_json::to_vec(&f).unwrap_or_default()),
                    "eitri::fs::write",
                );
                annall::done(
                    eitri::fs::write(b, snap_file, serde_json::to_vec(&snap).unwrap_or_default()),
                    "eitri::fs::write",
                );
            });
            annall::done(blocking.await, "facts written");
        }
        // The user's servers (no time box: the editor's, which run for days) never queue: they enter the job store
        // running here, start at once and count only in the memory the machine shows.  Every other job enters the
        // queue.
        if spec.starter == Starter::User && spec.user.no_timebox {
            let who = match self.who_for_start(&spec).await {
                Ok(w) => w,
                Err(e) => {
                    annall::done(crate::disk::remove_tree(&dir).await, "remove_tree");
                    return Err(e);
                }
            };
            // it runs here only: nothing is frozen for a runner
            let mut here = spec.clone();
            here.place.local_only = true;
            let entered = match self
                .placed(&id, &here, &who)
                .and_then(|place| self.submit_of(&id, &here, &who, place, None))
            {
                Ok(s) => self
                    .queue
                    .serve(s, now() as u64)
                    .await
                    .map_err(|e| refusal(e.message())),
                Err(e) => Err(e),
            };
            let r = match entered {
                Ok(()) => self.clone().launch(&id, &dir, spec, None).await,
                Err(e) => Err(e),
            };
            // a machine's fact that stops the launch is the job's end (infra, naming it), never the start's answer
            if let Err(e) = &r
                && e.rule == Rule::Setup
            {
                self.end_unstarted(&id, &dir, &e.message).await;
                return Ok(id);
            }
            if r.is_err() {
                annall::done(self.queue.release(&id).await, "release");
                annall::done(crate::disk::remove_tree(&dir).await, "remove_tree");
            }
            return r.map(|()| id);
        }
        let who = match self.who_for_start(&spec).await {
            Ok(w) => w,
            Err(e) => {
                annall::done(crate::disk::remove_tree(&dir).await, "remove_tree");
                return Err(e);
            }
        };
        // the placement and the freeze of its inputs first: blocking work, never under the queue's locks
        let (place, inputs) = match self.placed_frozen(&id, &spec, &who).await {
            Ok(p) => p,
            Err(e) => {
                annall::done(crate::disk::remove_tree(&dir).await, "remove_tree");
                return Err(e);
            }
        };
        let submit = match self.submit_of(&id, &spec, &who, place, inputs) {
            Ok(s) => s,
            Err(e) => {
                annall::done(crate::disk::remove_tree(&dir).await, "remove_tree");
                return Err(e);
            }
        };
        gap(&self);
        // the queue's owner takes the job (its needs checked there) and ticks with its batch: the reply carries this
        // job's own start when it was admitted at once, so a refused launch is the start's answer (one that waits is the
        // queue's). A reply nobody awaits leaves the start to the queue's output task, which launches it once.
        let entered = match self.queue.submit_once(submit, request).await {
            Ok(Ok(Submitted::New(slot))) => slot,
            Ok(Ok(Submitted::Before(first))) => {
                annall::done(crate::disk::remove_tree(&dir).await, "remove_tree");
                return Ok(first);
            }
            Ok(Err(why)) => {
                annall::done(crate::disk::remove_tree(&dir).await, "remove_tree");
                return Err(refusal(why));
            }
            Err(e) => {
                // the owner went down with this submit in a batch: the job may be in the store all the same (a stop,
                // or a rebuild that kept it). It is then entered: its start, if it had one, goes to the queue's output
                let q = self.queue.clone();
                let jid = id.clone();
                let kept = crate::clock::blocking(move |_b| q.read_has(&jid))
                    .await
                    .unwrap_or(false);
                if kept {
                    return Ok(id);
                }
                annall::done(crate::disk::remove_tree(&dir).await, "remove_tree");
                return Err(refusal(e.message()));
            }
        };
        let Some(slot) = entered else {
            return Ok(id);
        };
        let r = self.clone().launch(&id, &dir, spec, Some(slot)).await;
        // the same answer whichever of the machine's probe and this start came first: a machine's fact that stops the
        // launch ends the job infra, naming it, and the start says Ok
        if let Err(e) = &r
            && e.rule == Rule::Setup
        {
            self.end_unstarted(&id, &dir, &e.message).await;
            return Ok(id);
        }
        if r.is_err() {
            annall::done(crate::disk::remove_tree(&dir).await, "remove_tree");
            self.pump();
        }
        r.map(|()| id)
    }

    /// Job ID with SPEC, of project WHO, as the queue takes it: its placement ([`Inner::placed`]) and its frozen inputs
    /// ([`Inner::inputs_for`]) made before, off the runtime's threads.
    fn submit_of(
        &self,
        id: &str,
        spec: &ExecSpec,
        who: &Who,
        place: Placement,
        inputs: Option<sync::Frozen>,
    ) -> Result<Submit, Refusal> {
        let fspec = spec.forseti_spec(id, &self.hooks.memory, &who.0);
        Ok(Submit {
            id: id.to_string(),
            session: spec.starter.session(),
            own: spec.priority(),
            spec: fspec,
            place,
            pending: Some(Pending::of(spec)),
            inputs,
        })
    }

    /// SPEC as a job that is not submitted: with no id and no inputs, since the job that builds again takes those of the
    /// job that needs it.
    pub(super) async fn build_job(&self, spec: ExecSpec) -> Result<BuildJob, Refusal> {
        let spec = saman::blocking::FS
            .run("leidangr-confine", move |b| Self::confine(b, spec))
            .await
            .map_err(|e| setup(format!("the job's folders are not read: {e}")))??;
        let who = self.who_for_start(&spec).await?;
        let place = self.placed("", &spec, &who)?;
        let s = self.submit_of("", &spec, &who, place, None)?;
        Ok(BuildJob {
            session: s.session,
            own: s.own,
            spec: s.spec,
            place: s.place,
            pending: s.pending,
        })
    }

    /// The inputs of job ID, frozen for the runners that may take it, and its placement with the machine it stays on
    /// when they can't be (not a git worktree, a submodule's change). The freeze is blocking work ([`Inner::freeze_inputs`]):
    /// it never runs on a thread of the runtime.
    ///
    /// A check's stage is always frozen: every runner, this machine's in-process one too, runs it on its synced inputs,
    /// whatever runners are linked now (a hub that has just started, a runner machine that is down). A command is frozen
    /// only when a runner other than this machine's is linked; one that is not frozen has no inputs, so it stays here.
    pub(super) async fn placed_frozen(
        &self,
        id: &str,
        spec: &ExecSpec,
        who: &Who,
    ) -> Result<(Placement, Option<sync::Frozen>), Refusal> {
        let mut place = self.placed(id, spec, who)?;
        let stage = place.pack.is_some();
        if place.unregistered.is_some() || (!stage && !place.may_leave()) {
            return Ok((place, None));
        }
        if !stage && self.queue.remote_runners().await.unwrap_or(0) == 0 {
            place.local_only = true;
            return Ok((place, None));
        }
        let tree = spec.forseti_spec(id, &self.hooks.memory, &who.0).tree;
        match self.freeze_inputs(&tree, &place).await {
            Ok(f) => Ok((place, Some(f))),
            Err(why) => {
                tracing::info!("job {id} runs on this machine only: {why}");
                place.local_only = true;
                Ok((place, None))
            }
        }
    }

    /// The tree TREE frozen for a job of PLACE: the check's own freeze when PLACE is a stage of a check (made once for
    /// all its jobs, [`Inner::frozen`]), else a freeze of its own, one at a time ([`Inner::freezing`]) on a blocking thread:
    /// it walks the tree and copies its uncommitted bytes into the blob store.
    pub(super) async fn freeze_inputs(
        &self,
        tree: &Path,
        place: &Placement,
    ) -> Result<sync::Frozen, String> {
        let shared = place
            .pack
            .as_ref()
            .and_then(|p| saman::lock(&self.frozen).get(&p.check).cloned());
        if let Some(f) = shared {
            return Ok((*f).clone());
        }
        let store = self.root.with_file_name("runner-store");
        let (tree, visibility, overlay) =
            (tree.to_path_buf(), place.visibility, place.shared_overlay);
        #[cfg(any(test, feature = "test-support"))]
        let freezer = self.hooks.doubles.freezer.clone();
        let freeze = move |b: &saman::Blocking| {
            #[cfg(any(test, feature = "test-support"))]
            if let Some(f) = freezer {
                return f(&tree);
            }
            sync::freeze(b, &tree, &[], visibility, overlay, &store)
        };
        // one walk at a time: the walk is a job of the owner `freezing`, run on a blocking thread
        let walked = self
            .freezing
            .run(async move { crate::clock::blocking(freeze).await })
            .await;
        match walked {
            Ok(Ok(r)) => r.map_err(|e| e.to_string()),
            Ok(Err(e)) => Err(e.to_string()),
            Err(e) => Err(e.to_string()),
        }
    }

    /// Job ID's placement as submit takes it from SPEC, of project WHO.
    ///
    /// An image the allow-list does not hold by digest ([`container::resolve`]) refuses the job here, at submit: the
    /// start's answer, never a job that waits and fails later.
    fn placed(&self, id: &str, spec: &ExecSpec, who: &Who) -> Result<Placement, Refusal> {
        let mut place = spec.place.clone();
        place.unregistered = who.1.clone();
        // a job that names an image runs in it, whatever `runners.image` is. A pack job's image is its toolchain's, never a
        // name of this list: its start names it ([`Placement::image_of`]), and its project's `image` list holds it
        if place.pack.is_none()
            && let Some(c) = &spec.container
        {
            place.image = Some(container::resolve(&c.caps, &c.image)?.to_string());
        }
        // a runner's proxy reaches what the job's grant reaches here, pins aside: it gets none (a pin names an address
        // on this machine's network), so a job that reaches a pinned name stays here
        // A pack job reaches exactly what its entry declares (`hosts`, the base pack's for a gate), never a grant's
        place.net_hosts = place_net_hosts(&place, spec.container.as_ref());
        if let Some(c) = &spec.container
            && let Some(h) = pinned_host(&place.net_hosts, &c.caps.pins)
        {
            tracing::info!("job {id} runs on this machine only: it reaches {h}, a pinned name");
            place.local_only = true;
        }
        Ok(place)
    }

    /// The queue's restart story, read from the job store (`jobs.db`'s `job` table): the jobs that waited wait
    /// again, those on runners keep their attempts, detached until their runner's `hello`, and those that ran here
    /// end unless the kernel still has their process (the job store's restart asks it). The jobs here it adopted.
    pub(super) async fn restore(self: Arc<Self>) -> HashSet<String> {
        let kept = queue::kept(&self.queue, self.hooks.sessions.as_deref()).await;
        // a plain job whose process is gone is taken by what it left: its own exit is this layer's to end
        // ([`Inner::reattach`]), and one that never had the word to start runs after all; a keyed or a networked one ends
        // with its hub, whatever it left
        let root = self.root.clone();
        let left = Box::new(move |b: &saman::Blocking, j: &crate::runners::job::Job| {
            use crate::runners::job::adopt::Left;
            let plain = Self::meta_from(j).is_some_and(|m| !m.keyed && m.relay.is_none());
            let Some(p) = j.proc.as_ref().filter(|_| plain) else {
                return Left::Nothing;
            };
            let dir = root.join(&j.id);
            if unit::left_exit(b, &dir, p.pid, p.start_time).is_some() {
                Left::Exit
            } else if unit::never_went(b, &dir, p.pid, p.start_time) {
                Left::NoGo
            } else {
                Left::Nothing
            }
        });
        // the owner holds every other message until this has run; its effects come back through the queue's output
        let adopted = self.queue.restore(kept, left).await.unwrap_or_else(|e| {
            tracing::warn!("runners: the queue was not restored: {}", e.message());
            HashSet::new()
        });
        let now = crate::clock::wall_secs() as u64;
        self.queue.stop_unserved_debug_jobs(now).await;
        adopted
    }

    /// The queue's owner built its state again from the job store (it panicked): its restart story runs again, and the
    /// kernel says again which processes here live, so no running job ends. The owner holds every other message until
    /// it has run; the adopted jobs' watches go on as they were.
    fn rebuilt(self: &Arc<Self>) {
        let me = self.clone();
        self.tasks.spawn("exec:queue-rebuilt", async move {
            // the writes the old state decided reach `jobs.db` first: the restart reads rows from there
            me.queue.flush().await;
            // a launch in flight has not stored its process yet: the restart reads the processes when none is
            me.queue.launches_settled().await;
            let _adopted = me.clone().restore().await;
            // the ends the store settled before the panic and that no folder records: carried out now
            match me.unrecorded_ends_off().await {
                Ok(ids) => {
                    for id in ids {
                        let me = me.clone();
                        let held = me.clone();
                        me.tasks.spawn("exec:end-recorded", async move {
                            held.finish(&id).await;
                        });
                    }
                }
                Err(e) => tracing::error!("runners: the ends after the rebuild are not read: {e}"),
            }
        });
    }

    /// A tick of the queue soon: the owner starts what this machine admits and takes in what ended on runners, and the
    /// queue's output task carries it out. Ticks asked for while one waits are one.
    pub(super) fn pump(self: &Arc<Self>) {
        self.queue.tick_soon();
    }

    /// What one batch of the queue's owner gave ([`Queue::take_out`]), carried out in order: the ends of checks, the
    /// starts, the evictions, the outcomes.
    fn carry_out(self: &Arc<Self>, b: &saman::Blocking, out: queue::Out) {
        let queue::Out {
            fx,
            ends,
            holds,
            mut pending,
            rebuilt,
        } = out;
        if rebuilt {
            self.rebuilt();
        }
        if !ends.is_empty() {
            self.queue.fire_check_ends(&ends);
            match &self.hooks.confirm_ends {
                Some(ended) => ended(),
                None => self
                    .queue
                    .told(ends.iter().map(|e| e.check.clone()).collect()),
            }
        }
        for id in fx.starts {
            let start = pending.remove(&id);
            self.spawn_queued(id, start);
        }
        self.evict(fx.evict, &mut pending);
        let ended = !fx.outcomes.is_empty();
        self.outcomes(b, fx.outcomes);
        // the end of a job is the end of a work that no call ends: its free pages go back here
        if ended
            && let Err(e) = draugr::heap::trim_if_grown(b)
            && e.kind() != villa::Kind::Unavailable
        {
            tracing::warn!("the memory of this process: {}", e.message());
        }
        // the batch's follow-on work is done: a test clock's barrier may go on
        drop(holds);
    }

    /// The jobs here a whole-machine run's drain evicted (design §5.6): each is stopped and its request started
    /// again, so it waits in the queue until the run is done.
    fn evict(
        self: &Arc<Self>,
        ids: Vec<String>,
        pending: &mut std::collections::HashMap<String, Pending>,
    ) {
        for id in ids {
            let Some(spec) = pending.remove(&id) else {
                tracing::warn!(
                    "job {id}: evicted for a whole-machine run, but its start request is gone"
                );
                continue;
            };
            let me = self.clone();
            self.tasks.spawn("exec:evict-restart", async move {
                // its placement is the job's own, in the store (read before the stop, which keeps the row)
                let Some(place) = me.queue.job(&id).await.ok().flatten().map(|j| j.place) else {
                    tracing::warn!(
                        "job {id}: evicted for a whole-machine run, but its placement is gone"
                    );
                    return;
                };
                if let Err(e) = me.clone().stop(&id).await {
                    tracing::warn!(
                        "job {id}: evicted for a whole-machine run, but not stopped: {}",
                        e.message
                    );
                    return;
                }
                if let Err(e) = me.start(spec.into_spec(place)).await {
                    tracing::warn!(
                        "job {id}: evicted for a whole-machine run, but not started again: {}",
                        e.message
                    );
                }
            });
        }
    }

    fn spawn_queued(self: &Arc<Self>, id: String, pending: Option<Pending>) {
        let me = self.clone();
        let slot = self.queue.slot(&id);
        self.tasks.spawn("exec:queued", async move {
            me.run_queued(id, slot, pending).await
        });
    }

    /// The queue's clock and its runners' events, for as long as the jobs are open. The clock is one deadline: the
    /// owner publishes the least time the queue waits for (a grace, a wall maximum, a health check, a gap, the day's
    /// retention), and this task sleeps to it once and tells the owner. A queue that waits for no time sets no timer.
    pub(super) fn run_queue(
        owner: &Arc<Inner>,
        mut links: tokio::sync::mpsc::UnboundedReceiver<crate::runners::link::LinkEvent>,
    ) {
        let inner = Arc::downgrade(owner);
        let clock = inner.clone();
        owner.tasks.spawn("exec:queue-clock", async move {
            let Some(mut rx) = clock.upgrade().map(|i| i.queue.clock_rx()) else {
                return;
            };
            loop {
                let due = rx.borrow_and_update().due;
                let Some(due) = due else {
                    // nothing waits for a time: the owner's next word is the only thing to wait for
                    if rx.changed().await.is_err() {
                        return;
                    }
                    continue;
                };
                let wait =
                    Duration::from_secs(due.saturating_sub(crate::clock::wall_secs() as u64));
                tokio::select! {
                    changed = rx.changed() => {
                        if changed.is_err() {
                            return;
                        }
                    }
                    // timer: deadline — the one time the queue waits for (a grace, the wall maximum of a runner that may
                    // be gone, a health check's retry, a gap, the day's retention); no event can say that time came
                    () = crate::clock::sleep(wait) => {
                        let Some(q) = clock.upgrade().map(|i| i.queue.clone()) else {
                            return;
                        };
                        q.due_soon();
                        // the owner's pass moves the deadline; until it publishes another, this one is spent
                        if rx.changed().await.is_err() {
                            return;
                        }
                    }
                }
            }
        });
        // the use of the jobs that run here has no event (`memory.current` does not notify, `memory.events` tells only a
        // limit that was met, and a PSI trigger tells a stall, not a use): it is read on an interval while one runs, and
        // never else.
        let sampler = inner.clone();
        owner.tasks.spawn("exec:queue-sample", async move {
            let Some(mut rx) = sampler.upgrade().map(|i| i.queue.clock_rx()) else {
                return;
            };
            loop {
                while !rx.borrow_and_update().sampling {
                    if rx.changed().await.is_err() {
                        return;
                    }
                }
                let mut every = crate::clock::interval(queue::SAMPLE);
                while rx.borrow().sampling {
                    // timer: deadline — the next reading of a job's memory is due; the kernel has no event for its use
                    every.tick().await;
                    let Some(q) = sampler.upgrade().map(|i| i.queue.clone()) else {
                        return;
                    };
                    q.sample_soon();
                }
            }
        });
        // the runners' events go to the queue's owner in the order they came; a frame that changes a state causes a tick
        // there (a log position or a clock reading never does)
        let fed = inner.clone();
        owner.tasks.spawn("exec:queue-links", async move {
            while let Some(ev) = links.recv().await {
                let Some(q) = fed.upgrade().map(|i| i.queue.clone()) else {
                    return;
                };
                q.send_link(ev).await;
            }
        });
        // what each batch of the owner gave, carried out in the batch's order
        owner.tasks.spawn("exec:queue-out", async move {
            let Some(mut out) = inner.upgrade().and_then(|i| i.queue.take_out()) else {
                return;
            };
            while let Some(o) = out.recv().await {
                let Some(i) = inner.upgrade() else { return };
                // in the batch's order: each is carried out before the next is taken
                if let Err(e) = crate::clock::blocking(move |b| i.carry_out(b, o)).await {
                    tracing::warn!("exec: a batch of the queue was not carried out: {e}");
                }
            }
        });
    }

    /// What the job store ended outside this machine's watch (on a runner, or never started): the job's end is
    /// recorded ([`Inner::finish`], its status the store's end), a command's verdict kept as its `exit`; a late result
    /// stays in the folder as that attempt's. A `shared` runner's name goes to the job's
    /// [`SHARED`] file: its summary is labelled, and it never counts for a gate.
    pub(super) fn outcomes(self: &Arc<Self>, b: &saman::Blocking, outs: Vec<Outcome>) {
        for o in outs {
            let (id, shared, split, back, peaks) = match o {
                Outcome::Done {
                    id,
                    result,
                    shared,
                    back,
                    ..
                } => {
                    let split = result["split"].as_str().map(String::from);
                    // the biggest processes by command and unit (`jobs peaks`), as the runner measured them
                    let peaks = result["peaks"]
                        .as_array()
                        .filter(|a| !a.is_empty())
                        .map(|a| serde_json::Value::Array(a.clone()).to_string());
                    (id, shared, split, back, peaks)
                }
                Outcome::Lost { id } => (id, None, None, None, None),
                Outcome::Freeze { id, frozen } => {
                    self.freeze_unit(b, &id, frozen);
                    continue;
                }
                // the store stopped the unit here (a stop, a frozen time box, a restart that found it stopping): its process
                // group goes, the one place that kills a job's process; its exit ends the job
                Outcome::Kill { id } => {
                    let me = self.clone();
                    self.tasks.spawn("exec:kill", async move {
                        me.kill_unit(&id).await;
                    });
                    continue;
                }
                Outcome::Late { id, attempt, .. } => {
                    tracing::info!(
                        "job {id}: attempt {attempt} finished late; its result is kept, not applied"
                    );
                    continue;
                }
            };
            let dir = self.dir(&id);
            let write = |name: &str, text: &str| {
                if let Err(e) = eitri::fs::write(b, dir.join(name), text) {
                    tracing::warn!("job {id}: {name} not written: {e}");
                }
            };
            // how the job ended, and the exit its verdict stands for, are the job store's ([`exit_of`])
            if let Some(runner) = shared {
                write(SHARED, &runner);
            }
            if let Some(line) = split {
                write(SPLIT, &line);
            }
            if let Some(text) = peaks {
                write(PEAKS, &text);
            }
            let me = self.clone();
            self.tasks.spawn("exec:remote-end", async move {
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
        let session = match self.meta(id).await {
            Ok(meta) => meta.and_then(|m| m.session),
            Err(e) => {
                tracing::warn!(
                    "job {id}: whose files these are was not read, so they are the runner's: {e}"
                );
                None
            }
        };
        let id = id.to_owned();
        let (dir, history) = (self.dir(&id), self.hooks.history.clone());
        annall::done(
            crate::clock::blocking(move |b| {
                Self::put_back(b, &dir, history.as_deref(), &id, session, &back);
            })
            .await,
            "crate::clock::blocking",
        );
    }

    /// What job ID's runner returned, put back on the calling (blocking) thread: [`Inner::take_back`] and the queue's hook
    /// ([`crate::runners::queue::Queue::on_returned`], which runs it before the job's end is decided).
    pub(super) fn put_back(
        b: &saman::Blocking,
        dir: &Path,
        history: Option<&dyn ReturnedHistory>,
        id: &str,
        session: Option<String>,
        back: &crate::runners::returned::Back,
    ) {
        let runner = back.runner.clone();
        let record = |tree: &Path, writes: &crate::runners::returned::Writes| {
            let Some(history) = history else {
                return Ok(());
            };
            history.record(b, tree, writes, session.as_deref(), &runner, now())
        };
        // a patch that comes while its session's revert runs is kept, and the revert lists it
        let patch = crate::runners::queue::returned_file(dir, "patch", "");
        let held = match (history, &session) {
            (Some(history), Some(sid))
                if eitri::fs::metadata(b, &patch).is_ok_and(|m| m.len() > 0) =>
            {
                history.patch_returned(b, sid, id)
            }
            _ => false,
        };
        let lines = crate::runners::returned::take_back(b, dir, back, held, &record);
        if !lines.is_empty() {
            let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
            if let Err(e) = eitri::fs::write(b, dir.join(RETURNED), text) {
                tracing::warn!("{}: {e}", dir.join(RETURNED).display());
            }
        }
    }

    /// A queued job was admitted here: start it, or end it when it cannot start (stopped while it waited, its spec
    /// gone, the launch refused); the reason is in its log and its end is the usual `exec-done`.
    async fn run_queued(self: Arc<Self>, id: String, slot: queue::Slot, pending: Option<Pending>) {
        let dir = self.dir(&id);
        let mut permit = Some(slot);
        // stopped since the tick placed it (the store holds it stopping, or ended): it never starts. Placed here, it is
        // starting until its launch is out ([`queue::Slot::to_process`])
        let job = self.queue.job(&id).await.ok().flatten();
        let stopped = !job.as_ref().is_some_and(|j| {
            matches!(
                j.phase,
                crate::runners::job::Phase::Starting { .. }
                    | crate::runners::job::Phase::Running { .. }
            )
        });
        let failed = if stopped {
            None
        } else {
            match (pending, job) {
                (Some(p), Some(j)) => {
                    let slot = permit.take().expect("the slot");
                    // its placement is the job's own, in the store
                    match self
                        .clone()
                        .launch(&id, &dir, p.into_spec(j.place), Some(slot))
                        .await
                    {
                        Ok(()) => return,
                        Err(e) => Some(e.message),
                    }
                }
                _ => Some("its start request is gone".to_string()),
            }
        };
        drop(permit);
        match failed {
            Some(why) => self.end_unstarted(&id, &dir, &why).await,
            None => {
                self.finish(&id).await;
                self.pump();
            }
        }
    }

    /// Job ID could not start (WHY): the log says so, and its end (infra, naming WHY: the launch recorded it, or its
    /// slot's drop ended it cancelled) is taken in.
    async fn end_unstarted(self: &Arc<Self>, id: &str, dir: &Path, why: &str) {
        annall::done(
            eitri::fs::write_async(dir.join("log"), format!("could not start: {why}\n")).await,
            "eitri::fs::write",
        );
        self.finish(id).await;
        self.pump();
    }
}

/// The hosts a runner's proxy gets for the job PLACE places (`start.net_hosts`): a pack job's are its entry's, any other
/// job's are its container's grant ([`super::net::hosts_for`]).
fn place_net_hosts(place: &Placement, container: Option<&ContainerJob>) -> Vec<String> {
    super::net::hosts_for(place.pack.as_ref(), net_hosts_of(container))
}

/// Job J as `Meta` has it, from the store's row: its `pending` P (what it starts from) and its process.
fn meta_of(j: &crate::runners::job::Job, p: &Pending) -> Meta {
    let proc = j.proc.as_ref();
    let started = proc.map_or(j.submitted as f64, |p| p.at);
    let timebox = (!p.user.no_timebox).then_some(p.timebox_s);
    Meta {
        id: j.id.clone(),
        session: j.session.clone(),
        kind: p.kind.clone(),
        argv: p.argv.clone(),
        cwd: p.cwd.display().to_string(),
        started,
        timebox_s: timebox.map(|t| t.ceil() as u64),
        deadline: timebox.map(|t| started + t),
        unit: proc.and_then(|p| p.unit.clone()),
        pid: proc.map(|p| p.pid),
        start_time: proc.map(|p| p.start_time),
        entity: proc.and_then(|p| p.entity.clone()),
        image: p.container.as_ref().map(|c| c.image.clone()),
        name: p.user.name.clone(),
        relay: proc.and_then(|p| p.relay.clone()),
        keyed: proc.is_some_and(|p| p.keyed),
    }
}

/// Job J's runner when it cannot be heard (detached: the attempt keeps running there until the grace ends), and since
/// when.
pub(super) fn unreachable_of(
    j: &crate::runners::job::Job,
) -> Option<runstav::methods::exec::Unreachable> {
    match &j.phase {
        crate::runners::job::Phase::Detached { runner, since, .. } => {
            Some(runstav::methods::exec::Unreachable {
                runner: runner.clone(),
                since: *since,
            })
        }
        _ => None,
    }
}

/// Job J, an artifact's build, as `Meta` has it: the store's row alone (it has no start request).
fn input_meta_of(j: &crate::runners::job::Job) -> Meta {
    let proc = j.proc.as_ref();
    let started = proc.map_or(j.submitted as f64, |p| p.at);
    Meta {
        id: j.id.clone(),
        session: j.session.clone(),
        kind: "input".into(),
        argv: j.spec.command.clone(),
        cwd: j.spec.tree.display().to_string(),
        started,
        timebox_s: Some(j.spec.timeout_s),
        deadline: None,
        unit: proc.and_then(|p| p.unit.clone()),
        pid: proc.map(|p| p.pid),
        start_time: proc.map(|p| p.start_time),
        entity: proc.and_then(|p| p.entity.clone()),
        image: None,
        name: j.spec.derived.build.as_ref().map(|b| b.name.clone()),
        relay: proc.and_then(|p| p.relay.clone()),
        keyed: proc.is_some_and(|p| p.keyed),
    }
}

/// The exit code of job J: the process's own, else the one its verdict stands for (a runner's result carries a verdict,
/// no code).
pub(super) fn exit_of(j: &crate::runners::job::Job) -> Option<i32> {
    j.exit
        .or_else(|| match j.phase.ended().map(|e| &e.verdict) {
            Some(forseti::Verdict::Pass) => Some(0),
            Some(forseti::Verdict::Red) => Some(1),
            Some(forseti::Verdict::Crash) => Some(134),
            _ => None,
        })
}

/// The status of a job the job store ended as END.
pub(super) fn status_of(end: &crate::runners::job::End) -> ExecStatus {
    use crate::runners::job::How;
    match &end.how {
        How::Cancelled(_) => ExecStatus::Stopped,
        How::Lost(_) => ExecStatus::Lost,
        How::Ran(_) => match &end.verdict {
            forseti::Verdict::Pass
            | forseti::Verdict::Red
            | forseti::Verdict::Crash
            | forseti::Verdict::Cached(_) => ExecStatus::Done,
            forseti::Verdict::Timeout => ExecStatus::TimedOut,
            forseti::Verdict::Cancelled => ExecStatus::Stopped,
            forseti::Verdict::Infra(why) if why == LOST => ExecStatus::Lost,
            forseti::Verdict::Oom
            | forseti::Verdict::Shed
            | forseti::Verdict::ContentionOom
            | forseti::Verdict::Suspect(_)
            | forseti::Verdict::Infra(_) => ExecStatus::Infra,
        },
        How::Need { .. }
        | How::NoMachine(_)
        | How::InputFailed { .. }
        | How::BuildLost { .. }
        | How::WaitedPast { .. }
        | How::Denied(_)
        | How::Oom(_)
        | How::HubRestarted
        | How::ProcessLost(_) => ExecStatus::Infra,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grant() -> ContainerJob {
        let v = crate::settings::RuntimeValues {
            agents_net_hosts: vec![("packages".into(), vec!["docs.rs:443".into()])],
            ..Default::default()
        };
        ContainerJob {
            image: "img".into(),
            caps: crate::settings::containers::caps(&v),
            net: Some(NetCell::ProviderAndPackages),
        }
    }

    /// [D] a pack job's entry hosts reach `place.net_hosts` at submit, whatever its container's grant says; an agent's
    /// container job (no pack) keeps its grant's hosts
    #[test]
    fn a_submitted_pack_jobs_hosts_are_its_entrys_and_an_agents_are_its_grants() {
        let mut pack = crate::runners::check::PackJob::default();
        pack.derived.hosts = vec!["crates.io:443".to_string()];
        let place = Placement {
            pack: Some(pack),
            ..Placement::default()
        };
        assert_eq!(
            place_net_hosts(&place, Some(&grant())),
            vec!["crates.io:443".to_string()]
        );
        assert_eq!(
            place_net_hosts(&place, None),
            vec!["crates.io:443".to_string()]
        );
        let agent = Placement::default();
        assert_eq!(
            place_net_hosts(&agent, Some(&grant())),
            vec!["docs.rs:443".to_string()]
        );
    }
}
