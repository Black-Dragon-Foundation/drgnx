//! The queue's public methods. Each is an ask to the owner thread (`owner.rs`): it takes a permit, sends one message,
//! and waits for the answer, so no runtime worker waits on the queue's state, however long a tick takes. The answer is
//! a [`villa::Result`]: the error is the owner's (it is gone, or the call came from the owner thread itself, which is
//! never allowed to ask). The body of each runs on the owner thread, as the method of the same name with the suffix
//! `_in`, which takes the state as an argument; those are the queue's own code, never a caller's. The hand-fed tests
//! reach them through `hand.rs`.

use super::*;
use runstav::methods::runners as wire;

/// How long the user's `reclaim` waits for the runner's plan.
const RECLAIM_WAIT: Duration = Duration::from_secs(30);

/// The plan MACHINE's runner answers on RX, waited for up to WAIT. A link that ended before the answer is the runner's
/// absence; a wait that ran out says only that we stopped waiting (the runner may still plan it, and its link is not
/// judged by a timer).
pub(super) async fn reclaim_answer(
    machine: &str,
    rx: tokio::sync::oneshot::Receiver<Vec<forseti::disk::plan::Evict>>,
    wait: Duration,
) -> villa::Result<Vec<forseti::disk::plan::Evict>> {
    match crate::clock::timeout(wait, rx).await {
        Ok(Ok(plan)) => Ok(plan),
        Ok(Err(_)) => Err(villa::Error::unavailable(format!(
            "{machine} ended the link before it answered the reclaim"
        ))),
        Err(stund::Elapsed) => Err(villa::Error::timeout(format!(
            "Gave up waiting for {machine} to answer the reclaim."
        ))),
    }
}

/// The reader of `jobs.manifests-per-key` ([`Queue::read_manifests_per_key`]).
pub type ManifestsRead = std::sync::Arc<dyn Fn() -> u64 + Send + Sync>;

impl Queue {
    /// [`Self::target_arch_on_owner`] with the fleet's architecture FLEET read before (a plan reads it once, then asks
    /// for every stage with no wait).
    pub fn target_arch_with(declared: Option<&str>, host: bool, fleet: &str) -> String {
        if let Some(a) = declared.filter(|a| !a.is_empty()) {
            return a.to_string();
        }
        if host {
            return LOCAL_ARCH.to_string();
        }
        fleet.to_string()
    }

    /// The distinct key facts (recorded keys) of the user's own runners of architecture ARCH that have read them, in
    /// order. No runner's facts are known: none. A shared runner's facts never count.
    pub(super) fn key_facts_of(st: &Core, arch: &str) -> Vec<BTreeMap<String, String>> {
        let mut out: Vec<BTreeMap<String, String>> = Self::mine_names(st)
            .iter()
            .filter_map(|n| st.runners.get(n))
            .filter(|r| r.r.arch == arch)
            .filter_map(|r| r.key_facts.clone())
            .collect();
        out.sort();
        out.dedup();
        out
    }

    /// One `probe` to RUNNER, to read its key facts again: a job of it ended with facts that differ from the facts of its
    /// lookup. The mismatch is the event; the answer replaces the runner's key facts (the `probe-result` handler).
    pub(super) fn reprobe(st: &Core, runner: &str) {
        if let Some(r) = st.runners.get(runner) {
            r.session.send(Frame::Probe);
        }
    }

    /// [`Self::key_facts_of`] as an ask, for the callers that are not on the owner.
    pub async fn key_facts(&self, arch: &str) -> villa::Result<Vec<BTreeMap<String, String>>> {
        let arch = arch.to_string();
        self.ask_owner(move |_, _, st| Self::key_facts_of(st, &arch))
            .await
    }

    /// `jobs.manifests-per-key` from now on, as READ says at each end of a recorded job (never kept).
    pub fn read_manifests_per_key(&self, read: ManifestsRead) {
        self.setup_tell(move |_, _, st| st.manifests_per_key = Some(read));
    }

    // checks and views

    /// `jobs/check-state`: where CHECK stands.
    pub async fn check_state(&self, check: &str) -> villa::Result<Option<wire::CheckState>> {
        let name = check.to_string();
        let (later, jobs) = self
            .ask_owner(move |_, q, st| q.check_state_in(st, &name))
            .await?;
        let found = jb::answered(later).await?;
        // the stages' log files are looked for on the owner thread, which holds the token
        let name = check.to_string();
        self.ask_owner(move |b, q, st| q.check_state_from(b, st, &jobs, &name, found))
            .await
    }

    /// `jobs/checks`: the open checks and the last LIMIT ended ones, as lines.
    pub async fn checks(&self, limit: usize) -> villa::Result<Vec<wire::CheckLine>> {
        let (later, read) = self
            .ask_owner(move |_, q, st| q.checks_in(st, limit))
            .await?;
        let listed = jb::answered(later).await?;
        let now = crate::clock::wall_secs() as u64;
        Ok(self.checks_from(&read, listed, now, limit))
    }

    /// The job in flight with IDENTITY under ROLE: a job with that identity joins it, and it goes with the higher of its
    /// own priority and RAISE, the joiner's (never lower: the waiting job is the same work).
    pub async fn find_live(
        &self,
        identity: &str,
        role: forseti::Role,
        raise: forseti::Priority,
    ) -> villa::Result<Option<super::checks::LiveJob>> {
        let identity = identity.to_string();
        self.ask_owner(move |_, q, st| q.find_live_in(st, &identity, role, raise))
            .await
    }

    /// A check under way. REUSED are the stages a reused pass answered.
    pub async fn open_check(
        &self,
        rec: super::checks::CheckRec,
        reused: BTreeMap<String, super::checks::JobEnd>,
    ) -> villa::Result<()> {
        self.ask_owner(move |_, q, st| q.open_check_in(st, rec, reused))
            .await
    }

    /// The graph now (the owner's), or as it was at AT: replayed from `graph_event` on the owner, on the store's one
    /// connection, after the writes made before it. The owner serves every write, so the replay is bounded: more than
    /// [`super::graph::REPLAY_MAX_ROWS`] events up to AT is refused, never held.
    pub async fn graph_at(&self, at: Option<u64>) -> villa::Result<super::graph::Graph> {
        let Some(t) = at else {
            return self.ask_owner(|_, q, st| q.graph_now_in(st)).await;
        };
        // the writer replays it after every batch sent before: the owner reads no file
        let later = self
            .ask_owner(move |_, _, st| {
                st.store
                    .later(move |c| super::graph::at_db(c, t, Some(super::graph::REPLAY_MAX_ROWS)))
            })
            .await?;
        later
            .await
            .map_err(|_| villa::Error::cancelled("the job store's writer ended"))?
            .map_err(|e| villa::Error::invalid(e.to_string()))
    }

    /// `jobs/reads`: the rows job ID's recording left, as `(unit, body)`; the stage's own row has the empty
    /// unit ([`jb::recorded::STAGE_ROW`]). None: the store has no such job.
    pub async fn reads_rows(&self, id: &str) -> villa::Result<Option<Vec<(String, String)>>> {
        let job = id.to_string();
        let later = self
            .ask_owner(move |_, _, st| {
                st.store
                    .read_later(move |c| jb::recorded::reads_rows_in(c, &job))
            })
            .await?;
        jb::answered(later).await
    }

    /// `jobs/why`: what job ID waits for, and what that waits for, to the end of the chain.
    pub async fn why(&self, id: &str) -> villa::Result<Vec<wire::WhyStep>> {
        let id = id.to_string();
        // the chain may reach any live job: the writer reads each one's history, then the owner walks the chain
        let hist = self.histories(None).await?;
        // an output-keyed job's keys: the part that differs from the stage's last record, read by the writer
        let job = id.clone();
        let later = self
            .ask_owner(move |_, _, st| {
                st.store
                    .read_later(move |c| jb::passes::output_why_in(c, &job))
            })
            .await?;
        let keys = jb::answered(later).await?;
        let mut steps = self
            .ask_owner(move |_, q, st| q.why_in(st, &id, &hist))
            .await?;
        if let (Some(first), false) = (steps.first_mut(), keys.is_empty()) {
            first.text = format!("{} [{}]", first.text, keys.join("; "));
        }
        Ok(steps)
    }

    /// The phase histories of job ID, or of every live job (none), read by the writer: the owner reads no file.
    async fn histories(&self, id: Option<String>) -> villa::Result<super::views::Histories> {
        let later = self
            .ask_owner(move |_, _, st| {
                let ids = match id {
                    Some(id) => vec![id],
                    None => st.store.live().into_iter().map(|j| j.id).collect(),
                };
                st.store.histories_later(ids)
            })
            .await?;
        jb::answered(later).await
    }

    /// `jobs/tests`: how far job ID's tests are, as its runner last told; none when it is not running or reports none.
    pub async fn tests_of(&self, id: &str) -> villa::Result<Option<wire::TestProgress>> {
        let id = id.to_string();
        self.ask_owner(move |_, _, st| st.live.tests(&id).map(super::live::progress_wire))
            .await
    }

    /// The hub's own supervision of a job here read CPU above the guard's floor at NOW: a fact of life for job ID.
    pub async fn cpu_seen(&self, id: &str, now: u64) -> villa::Result<()> {
        let id = id.to_string();
        self.ask_owner(move |_, _, st| {
            // a job here has no frame that ends it: the facts of jobs that left the store go at each reading
            let live: BTreeSet<String> = st.store.live().into_iter().map(|j| j.id).collect();
            st.live.retain(&live);
            if live.contains(&id) {
                st.live.touch(&id, now, super::live::Fact::Cpu);
            }
        })
        .await
    }

    /// The jobs for a listing, in ONE owner message (F H1): each as the store holds it (an `Arc`: no body is copied, the owner
    /// reads no file and asks nothing back), and for each job that has not ended its queue row and its live facts, which
    /// only the owner has. LIVE_ONLY: just the jobs that have not ended, a canary left out. A caller builds its rows from
    /// this off the owner thread; a message per job made the owner copy and answer the whole history for each status.
    pub async fn listed(&self, live_only: bool, now: u64) -> villa::Result<JobList> {
        self.ask_owner(move |_, q, st| q.listed_in(st, live_only, now))
            .await
    }

    /// Job ID's live facts at NOW for its row and `jobs/why`: its test counts and its quiet mark.
    pub async fn live_row(&self, id: &str, now: u64) -> villa::Result<super::live::LiveRow> {
        let id = id.to_string();
        self.ask_owner(move |_, _, st| {
            let minutes = st.quiet_minutes.as_ref().map_or(QUIET_MINUTES, |r| r());
            st.live.row(&id, now, minutes)
        })
        .await
    }

    /// `jobs why`'s paragraph on the disk of running job ID ([`super::stall`]), for connection CONN: one look at its
    /// runner's jobs. Empty when the job waits for no disk, or the runner does not answer.
    pub async fn stall_lines(&self, conn: u64, id: &str, now: u64) -> Vec<String> {
        let job = id.to_string();
        let facts = self
            .ask_owner(move |_, _, st| {
                let runner = st.runner_of(&job)?;
                let names: std::collections::BTreeMap<String, String> = st
                    .store
                    .live()
                    .iter()
                    .map(|j| (j.id.clone(), j.spec.name.clone()))
                    .collect();
                let disk = st.disk.view(Some(&runner), now);
                let limit = disk.first().and_then(super::super::stall::limit_of);
                Some((runner, names, limit))
            })
            .await;
        let Ok(Some((runner, names, limit))) = facts else {
            return Vec::new();
        };
        let (sink, rx) = super::super::stall::one_look();
        let what = (hofr::telemetry::Level::Job, Vec::new(), 1000);
        let Ok(watch) = self.telemetry_watch(conn, &runner, what, sink).await else {
            return Vec::new();
        };
        match stund::timeout(std::time::Duration::from_secs(3), rx).await {
            Ok(Ok(samples)) => super::super::stall::paragraph(id, &samples, &names, limit),
            _ => {
                self.telemetry_unwatch(watch);
                Vec::new()
            }
        }
    }

    /// The job store's place on the change bus now: what `jobs/status` gives with its rows, read before them.
    pub async fn jobs_cursor(&self) -> villa::Result<straumr::Cursor> {
        self.ask_owner(|_, q, st| q.jobs_cursor_in(st)).await
    }

    /// Each runner's link health ([`Core::link_health`]), by name; a runner with none is not in the map.
    pub async fn link_health(
        &self,
    ) -> villa::Result<std::collections::BTreeMap<String, wire::LinkHealth>> {
        self.ask_owner(|_, _, st| {
            st.runners
                .keys()
                .filter_map(|n| st.link_health(n).map(|l| (n.clone(), l)))
                .collect()
        })
        .await
    }

    /// `jobs/status`'s machine block at NOW.
    pub async fn machine_block(&self, now: u64) -> villa::Result<Vec<wire::MachineLine>> {
        self.ask_owner(move |_, q, st| q.machine_block_in(st, now))
            .await
    }

    /// `jobs/status`'s waiters.
    pub async fn waiter_lines(&self) -> villa::Result<Vec<wire::WaiterLine>> {
        self.ask_owner(|_, q, st| q.waiter_lines_in(st)).await
    }

    /// `jobs/history`: the runs of the job named NAME on each machine.
    pub async fn history_by_name(&self, name: &str) -> villa::Result<Vec<wire::HistoryLine>> {
        let name = name.to_string();
        self.ask_owner(move |_, q, st| q.history_by_name_in(st, &name))
            .await
    }

    /// `jobs/artifacts`: the artifacts the queue knows, of KIND when given.
    pub async fn artifact_lines(
        &self,
        kind: Option<&str>,
    ) -> villa::Result<Vec<wire::ArtifactLine>> {
        let kind = kind.map(String::from);
        self.ask_owner(move |_, q, st| q.artifact_lines_in(st, kind.as_deref()))
            .await
    }

    /// `jobs pin add|rm ID`: the user's pin on the artifacts whose key starts with ID. False: no artifact has that key.
    pub async fn pin_artifact(&self, id: &str, on: bool) -> villa::Result<bool> {
        let id = id.to_string();
        self.ask_owner(move |_, q, st| q.pin_artifact_in(st, &id, on))
            .await?
    }

    /// The user's pins now: artifact keys.
    pub async fn pins(&self) -> villa::Result<Vec<String>> {
        self.ask_owner(|_, q, st| q.pins_in(st)).await
    }

    /// `jobs retire`: the queue lets go of what the retired worktrees held; how many pins went.
    pub async fn retire(&self, paths: &[String]) -> villa::Result<u32> {
        let paths = paths.to_vec();
        self.ask_owner(move |_, q, st| q.retire_in(st, &paths))
            .await
    }

    /// Jobs waiting at least ten minutes that were not said yet, once each.
    pub async fn wait_notices(&self, now: u64) -> villa::Result<Vec<super::checks::Notice>> {
        self.ask_owner(move |_, q, st| q.wait_notices_in(st, now))
            .await
    }

    /// Looks at the graph now: every edge that appeared or went since the last look is one event.
    pub async fn graph_tick(&self, now: u64) -> villa::Result<()> {
        self.ask_owner(move |_, q, st| q.graph_tick_in(st, now))
            .await
    }

    /// The wait history lines of job ID, for `jobs why`, and a note when it started on battery.
    pub async fn wait_lines(&self, id: &str, now: u64) -> villa::Result<Vec<String>> {
        let hist = self.histories(Some(id.to_string())).await?;
        let record = self.job(id).await?;
        let id = id.to_string();
        self.ask_owner(move |_, q, st| q.wait_lines_in(st, &id, record.as_ref(), now, &hist))
            .await
    }

    /// This machine's switches: the ones given in P are set, then all of them are returned as they stand at NOW.
    pub async fn switches(
        &self,
        p: runstav::methods::runners::SwitchParams,
        now: u64,
    ) -> villa::Result<runstav::methods::runners::Switches> {
        self.ask_owner(move |_, q, st| q.switches_in(st, &p, now))
            .await
    }

    // the disk register and the telemetry

    /// Every machine's disk, or MACHINE's, as `runners/disk` shows it.
    pub async fn disk_view(
        &self,
        machine: Option<&str>,
        now: u64,
    ) -> villa::Result<Vec<super::disk::DiskView>> {
        let machine = machine.map(String::from);
        self.ask_owner(move |_, q, st| q.disk_view_in(st, machine.as_deref(), now))
            .await
    }

    /// Every runner's network facts, or RUNNER's, as the last probes read them.
    pub async fn net_view(
        &self,
        runner: Option<&str>,
    ) -> villa::Result<Vec<runstav::methods::runners::RunnerNet>> {
        let runner = runner.map(String::from);
        self.ask_owner(move |_, q, st| q.net_view_in(st, runner.as_deref()))
            .await?
    }

    /// The user pins item ID on MACHINE (ON) or lets it go; the runner hears its pins again.
    pub async fn disk_pin(&self, machine: &str, id: &str, on: bool) -> villa::Result<()> {
        let (machine, id) = (machine.to_string(), id.to_string());
        self.ask_owner(move |_, q, st| q.disk_pin_in(st, &machine, &id, on))
            .await?
    }

    /// The lines that say why item ID of MACHINE is in its state, at NOW.
    pub async fn disk_why(&self, machine: &str, id: &str, now: u64) -> villa::Result<Vec<String>> {
        let (machine, id) = (machine.to_string(), id.to_string());
        self.ask_owner(move |_, _q, st| st.disk.why(&machine, &id, now))
            .await?
    }

    /// The user's `runner reclaim`: MACHINE's runner plans it (DRY_RUN: only the plan, nothing removed) and answers.
    /// What goes, in order.
    pub async fn disk_reclaim(
        &self,
        machine: &str,
        dry_run: bool,
    ) -> villa::Result<Vec<forseti::disk::plan::Evict>> {
        let name = machine.to_string();
        let rx = self
            .ask_owner(move |_, q, st| q.disk_reclaim_in(st, &name, dry_run))
            .await??;
        reclaim_answer(machine, rx, RECLAIM_WAIT).await
    }

    /// The progress guard stopped job ID: a notice for the hub, told (the guard's task never waits for the owner).
    pub fn guard_stop(&self, id: &str, why: &str, report: &std::path::Path) {
        let (id, why, report) = (id.to_owned(), why.to_owned(), report.to_owned());
        self.tell_owner(move |_, q, st| q.guard_stop_in(st, &id, &why, &report));
    }

    /// The progress guard's reading of local job ID (none: no longer under the guard), told.
    pub fn set_guard_line(&self, id: &str, line: Option<String>) {
        let id = id.to_owned();
        self.tell_owner(move |_, q, st| q.set_guard_line_in(st, &id, line));
    }

    /// The hub's policy source: from now on a runner whose report names another policy hash than this source's for its
    /// disk hears the source's policy (`disk-policy`). A registration at the hub's start, so a `tell`.
    pub fn set_disk_policy(&self, f: super::disk::PolicyFn) {
        self.tell_owner(move |_, q, st| q.set_disk_policy_in(st, f));
    }

    /// A hub-side producer's items join the disk register: a registration at the hub's start, so a `tell`.
    pub fn add_disk_source(&self, s: Arc<dyn forseti::disk::DiskSource>) {
        self.tell_owner(move |_, q, st| q.add_disk_source_in(st, s));
    }

    /// Connection CONN views RUNNER's samples of a level, of the ids (none: all), every so many ms at most (WHAT): the
    /// batches go to SINK until the connection closes ([`Queue::conn_closed`]). The watch's id.
    pub async fn telemetry_watch(
        &self,
        conn: u64,
        runner: &str,
        what: (hofr::telemetry::Level, Vec<String>, u64),
        sink: super::telemetry::Sink,
    ) -> villa::Result<u64> {
        let runner = runner.to_string();
        self.ask_owner(move |_, q, st| q.telemetry_watch_in(st, conn, &runner, what, sink))
            .await?
    }

    /// RUNNER's stored history RANGE asks for: the receiver of the answer (it closes when the link is lost).
    pub async fn telemetry_range(
        &self,
        runner: &str,
        range: hofr::telemetry::Range,
    ) -> villa::Result<tokio::sync::oneshot::Receiver<super::telemetry::Answered>> {
        let runner = runner.to_string();
        self.ask_owner(move |_, q, st| q.telemetry_range_in(st, &runner, range))
            .await?
    }

    // the job keys, the allow-lists and the pass records

    /// `runners/keys`: PAIRS held from now on. The names now held.
    pub async fn take_keys(
        &self,
        pairs: impl IntoIterator<Item = (String, secrecy::SecretString)>,
        now: u64,
    ) -> villa::Result<Vec<String>> {
        let pairs: Vec<_> = pairs.into_iter().collect();
        self.ask_owner(move |b, q, st| q.take_keys_in(b, st, pairs, now))
            .await
    }

    /// The hub's [`Keys`](crate::runners::keys::Keys) took some: the attempts that wait for one get it.
    pub async fn keys_came(&self, now: u64) -> villa::Result<()> {
        self.ask_owner(move |b, q, st| q.keys_came_in(b, st, now))
            .await
    }

    /// VALUE added to (ON) or removed from PROJECT's CLASS allow-list; the list after.
    pub async fn set_allow(
        &self,
        project: &ProjectId,
        class: &str,
        value: &str,
        on: bool,
    ) -> villa::Result<Vec<String>> {
        let (project, class, value) = (project.clone(), class.to_string(), value.to_string());
        self.ask_owner(move |_, q, st| q.set_allow_in(st, &project, &class, &value, on))
            .await?
    }

    /// PROJECT's CLASS allow-list.
    pub async fn allow_list(&self, project: &ProjectId, class: &str) -> villa::Result<Vec<String>> {
        let (project, class) = (project.clone(), class.to_string());
        self.ask_owner(move |_, q, st| q.allow_list_in(st, &project, &class))
            .await
    }

    /// What to say of PROJECT's CLASS allow-list when its row cannot be read; none for a list that can.
    pub async fn allow_lost(
        &self,
        project: &ProjectId,
        class: &str,
    ) -> villa::Result<Option<String>> {
        let (project, class) = (project.clone(), class.to_string());
        self.ask_owner(move |_, _, st| st.allow.lost(&project, &class))
            .await
    }

    /// `jobs records prune`: the jobs ended for [`PASSES_KEPT_S`] go with their passes; how many went.
    pub async fn prune_records(&self, now: u64) -> villa::Result<usize> {
        self.ask_owner(move |_, q, st| q.prune_records_in(st, now))
            .await
    }

    /// `jobs records forget`: the passes and recorded manifests of every stage named NAME (of PROJECT, or of all) go;
    /// what went for each project.
    pub async fn forget_records(
        &self,
        name: String,
        project: Option<String>,
    ) -> villa::Result<Vec<super::super::job::Forgotten>> {
        let bound = self.local.store_bounds().ask_bound();
        self.ask_owner(move |b, _, st| st.store.forget(b, &name, project.as_deref(), bound))
            .await?
    }

    /// The units of stage ID at TREE_KEY (its files FILES) that `jobs green` finds no pass for within MAX_AGE of NOW.
    pub async fn green_missing(
        &self,
        id: &forseti::stage::StageId,
        tree_key: &str,
        files: &[forseti::passkey::TreeFile],
        now: u64,
        max_age: Option<u64>,
    ) -> villa::Result<Option<Vec<String>>> {
        let (id, tree_key, files) = (id.clone(), tree_key.to_string(), files.to_vec());
        let later = self
            .ask_owner(move |_, q, st| q.green_missing_in(st, &id, &tree_key, &files, now, max_age))
            .await?;
        jb::answered(later).await
    }

    /// The units of traced stage ID at TREE_KEY that are green by the whole-tree pass, not by a manifest.
    pub async fn green_by_tree(
        &self,
        id: &forseti::stage::StageId,
        tree_key: &str,
        files: &[forseti::passkey::TreeFile],
    ) -> villa::Result<Vec<String>> {
        let (id, tree_key, files) = (id.clone(), tree_key.to_string(), files.to_vec());
        let later = self
            .ask_owner(move |_, q, st| q.green_by_tree_in(st, &id, &tree_key, &files))
            .await?;
        Ok(jb::answered(later).await?.unwrap_or_default())
    }

    /// The pass that answers a check's job in place of a run (see `reusable_in`).
    pub async fn reusable(
        &self,
        id: &forseti::stage::StageId,
        tree_key: &str,
        files: &[forseti::passkey::TreeFile],
        fresh: bool,
        timing: bool,
    ) -> villa::Result<Option<jb::Reused>> {
        let (id, tree_key, files) = (id.clone(), tree_key.to_string(), files.to_vec());
        let later = self
            .ask_owner(move |_, q, st| q.reusable_in(st, &id, &tree_key, &files, fresh, timing))
            .await?;
        jb::answered(later).await
    }

    /// The build that a check uses in place of its own (see `built_in`).
    pub async fn built(&self, key: &str) -> villa::Result<Option<Built>> {
        let key = key.to_string();
        self.ask_owner(move |_, q, st| q.built_in(st, &key)).await
    }

    /// The architecture of the fleet's first runner: what [`Queue::target_arch_with`] gives a stage that names none.
    pub async fn fleet_arch(&self) -> villa::Result<String> {
        self.ask_owner(|_, q, st| q.fleet_arch_in(st)).await
    }

    /// The build tools' identity of the Mac runners ([`Queue::mac_id_in`]).
    pub async fn mac_id(&self) -> villa::Result<Option<String>> {
        self.ask_owner(|_, q, st| q.mac_id_in(st)).await
    }

    // the runners

    /// Whether a runner of that name is known.
    pub async fn has_runner(&self, name: &str) -> villa::Result<bool> {
        let name = name.to_string();
        self.ask_owner(move |_, q, st| q.has_runner_in(st, &name))
            .await
    }

    /// Runner NAME's row.
    pub async fn runner(&self, name: &str) -> villa::Result<Option<RunnerRow>> {
        let name = name.to_string();
        self.ask_owner(move |_, q, st| q.runner_in(st, &name)).await
    }

    /// How many runners are known.
    pub async fn runners(&self) -> villa::Result<usize> {
        self.ask_owner(|_, q, st| q.runners_in(st)).await
    }

    /// Whether the user turned the opt-in FEATURE on for PROJECT on one of the runners.
    pub async fn opted_in(&self, feature: Feature, project: &ProjectId) -> villa::Result<bool> {
        let of = (feature, project.clone());
        self.ask_owner(move |_, _, st| st.runners.values().any(|r| r.r.enabled.contains(&of)))
            .await
    }

    /// How many runners other than this machine's own are known.
    pub async fn remote_runners(&self) -> villa::Result<usize> {
        self.ask_owner(|_, q, st| q.remote_runners_in(st)).await
    }

    /// This machine's job slots, `(all, free)`.
    pub async fn local_slots(&self) -> villa::Result<(usize, usize)> {
        self.ask_owner(|b, q, st| q.local_slots_in(b, st)).await
    }

    /// Runner NAME's bundle is new: unproven, offered no job until its health check passes.
    pub async fn set_unproven(&self, name: &str) -> villa::Result<()> {
        let name = name.to_string();
        self.ask_owner(move |_, q, st| q.set_unproven_in(st, &name))
            .await
    }

    /// Runner NAME is gone: its health row goes with it.
    pub async fn forget_health(&self, name: &str) -> villa::Result<()> {
        let name = name.to_string();
        self.ask_owner(move |_, q, st| q.forget_health_in(st, &name))
            .await
    }

    /// `runner upgrade`'s drain of runner NAME; the receiver gets the answer once its jobs have ended.
    pub async fn upgrade_drain(
        &self,
        name: &str,
    ) -> villa::Result<tokio::sync::oneshot::Receiver<Result<(), Vec<String>>>> {
        let name = name.to_string();
        self.ask_owner(move |_, q, st| q.upgrade_drain_in(st, &name))
            .await
    }

    /// Runner NAME's health check is due at the next tick.
    pub async fn check_now(&self, name: &str) -> villa::Result<()> {
        let name = name.to_string();
        self.ask_owner(move |_, q, st| q.check_now_in(st, &name))
            .await
    }

    /// Whether runner NAME has no link and wants one.
    pub async fn needs_redial(&self, name: &str) -> villa::Result<bool> {
        let name = name.to_string();
        self.ask_owner(move |_, q, st| q.needs_redial_in(st, &name))
            .await
    }

    /// Returns when a runner's link has been lost or said `bye` since the last return (one permit is kept for a loss that
    /// came while no one waited): the event the redial loop wakes for.
    pub async fn wait_link_lost(&self) {
        self.lost.notified().await;
    }

    /// A runner's link event was handled: whoever waits for one is woken ([`Queue::heard`]), and a link that ended
    /// wakes the redial loop (a permit stays if it is not waiting yet). The one place for both, so the owner thread and
    /// a hand-fed queue announce the same.
    pub(super) fn announce_link(&self, ended: bool) {
        self.heard.notify_waiters();
        if ended {
            self.lost.notify_one();
        }
    }

    /// A runner the queue may place on, over SESSION.
    pub async fn add_runner(&self, r: RemoteRunner, session: Session) -> villa::Result<()> {
        self.ask_owner(move |_, q, st| q.add_runner_in(st, r, session))
            .await
    }

    /// A runner the queue may place on, registered by the hub's start: it runs at once, before the restore (which the
    /// owner waits for before it takes any other message), and nothing waits for it.
    pub fn register_runner(&self, r: RemoteRunner, session: Session) {
        self.setup_tell(move |_, q, st| q.add_runner_in(st, r, session));
    }

    /// Runner NAME's upgrade is over (its bundle swapped, or the swap failed): its drain ends. Told, as it runs in a
    /// `Drop`.
    pub fn upgrade_done(&self, name: &str) {
        let name = name.to_string();
        self.tell_owner(move |_, q, st| q.upgrade_done_in(st, &name));
    }

    /// The hub restarts runner NAME's `serve` on purpose from now (`Registry::connect`: an upgrade, the update's bundle
    /// copy, a changed flag): a link lost meanwhile is no strike, until [`Queue::restart_done`].
    pub async fn restart_planned(&self, name: &str) -> villa::Result<()> {
        let name = name.to_string();
        self.ask_owner(move |_, q, st| q.restart_planned_in(st, &name))
            .await
    }

    /// The hub's restart of runner NAME's `serve` is over (linked again, or the link failed). Told, as it runs in a
    /// `Drop`.
    pub fn restart_done(&self, name: &str) {
        let name = name.to_string();
        self.tell_owner(move |_, q, st| q.restart_done_in(st, &name));
    }

    /// The probe of runner NAME's `add` (FACTS, when it read them, and FEATURES), taken as its link's `probe-result` is.
    pub async fn take_probe(
        &self,
        name: &str,
        facts: Option<hofr::Facts>,
        features: Vec<String>,
    ) -> villa::Result<()> {
        let name = name.to_string();
        self.ask_owner(move |_, q, st| {
            let now = q.now_secs();
            Queue::take_probe_in(st, &name, facts.as_ref(), features, now);
        })
        .await
    }

    /// What the queue knows now of runner NAME's machine; none: no such runner.
    pub async fn runner_facts(&self, name: &str) -> villa::Result<Option<RunnerFacts>> {
        let name = name.to_string();
        self.ask_owner(move |_, _, st| Queue::runner_facts_in(st, &name))
            .await
    }

    /// Runner NAME's opt-in features per project, as the registry's record has them.
    pub async fn set_enabled(
        &self,
        name: &str,
        enabled: BTreeSet<(Feature, ProjectId)>,
    ) -> villa::Result<()> {
        let name = name.to_string();
        self.ask_owner(move |_, q, st| q.set_enabled_in(st, &name, enabled))
            .await
    }

    /// The user's `runners/unbench`: NAME back in rotation, with no strikes.
    pub async fn unbench(&self, name: &str) -> villa::Result<()> {
        let name = name.to_string();
        self.ask_owner(move |_, q, st| q.unbench_in(st, &name))
            .await
    }

    /// Runner NAME's session now.
    pub async fn session(&self, name: &str) -> villa::Result<Option<Session>> {
        let name = name.to_string();
        self.ask_owner(move |_, q, st| q.session_in(st, &name))
            .await
    }

    /// Every runner's session now (the hub's stop ends them all).
    pub async fn sessions(&self) -> villa::Result<Vec<Session>> {
        self.ask_owner(move |_, q, st| q.sessions_in(st)).await
    }

    /// Runner NAME on a new SESSION; false when no runner of that name is known.
    pub async fn set_session(&self, name: &str, session: Session) -> villa::Result<bool> {
        let name = name.to_string();
        self.ask_owner(move |b, q, st| q.set_session_in(b, st, &name, session, None))
            .await
    }

    /// Runner NAME's trust and accept as its registry record now says; false when it is unknown.
    pub async fn set_runner(
        &self,
        name: &str,
        trust: RunnerTrust,
        accept: Accept,
    ) -> villa::Result<bool> {
        let name = name.to_string();
        self.ask_owner(move |_, q, st| q.set_runner_in(st, &name, trust, accept))
            .await
    }

    /// Runner NAME's role is ROLE: one `machine` frame, with the machine's `jobs.sizing` keys as the settings say now, on
    /// its session (no restart); false when it is unknown.
    pub async fn set_machine(&self, name: &str, role: forseti::MachineRole) -> villa::Result<bool> {
        let name = name.to_string();
        self.ask_owner(move |_, q, st| q.set_machine_in(st, &name, role))
            .await
    }

    /// The `jobs.sizing` settings changed (the hub's settings event): each linked runner hears one `machine` frame with
    /// its keys as they stand now, on its session (no new link). Told: the settings' event waits for nothing.
    pub fn sizing_changed(&self) {
        self.tell_owner(|_, _, st| {
            let frames: Vec<(Session, Frame)> = st
                .runners
                .iter()
                .map(|(name, r)| (r.session.clone(), st.machine_frame(name, r.r.role)))
                .collect();
            for (session, frame) in frames {
                session.send(frame);
            }
        });
    }

    /// The settings changed: each queued job goes by its project's send mode as MODE (the project's id) says it now
    /// ([`Queue::send_modes_in`]). Told: the settings' event waits for nothing.
    pub fn send_modes_changed(&self, mode: impl Fn(&str) -> Option<SendMode> + Send + 'static) {
        self.tell_owner(move |_, q, st| {
            q.send_modes_in(st, &mode);
        });
    }

    /// How many jobs are offered to, or running on, runner NAME.
    pub async fn runner_jobs(&self, name: &str) -> villa::Result<u32> {
        let name = name.to_string();
        self.ask_owner(move |_, q, st| q.runner_jobs_in(st, &name))
            .await
    }

    /// The `jobs.sizing` settings of machine NAME as the settings say now (the user's table, then the machine's own keys):
    /// what the registry reads for the runner's reserve and its bundle tries. The queue's reader is the one source.
    pub async fn machine_settings(&self, name: &str) -> villa::Result<forseti::SizingSettings> {
        let name = name.to_string();
        self.ask_owner(move |_, _, st| st.settings_of(&name, None))
            .await
    }

    /// The terms of runner NAME's free for jobs at its last state (none before its first).
    pub async fn free_terms(
        &self,
        name: &str,
    ) -> villa::Result<Option<forseti::control::FreeTerms>> {
        let name = name.to_string();
        self.ask_owner(move |_, q, st| q.free_terms_in(st, &name))
            .await
    }

    /// What runner NAME's ladder read at its last ready: what our jobs use and what the rest of the machine uses (MiB),
    /// and the jobs it froze.
    pub async fn load(&self, name: &str) -> villa::Result<Option<super::RunnerLoad>> {
        let name = name.to_string();
        self.ask_owner(move |_, q, st| q.load_in(st, &name)).await
    }

    /// Runner NAME forgotten. Refused, with the reason, while a job is on it.
    pub async fn remove_runner(&self, name: &str) -> villa::Result<()> {
        let name = name.to_string();
        self.ask_owner(move |b, q, st| q.remove_runner_in(b, st, &name))
            .await?
    }

    /// This machine's opt-in features per project are ENABLED now, as its registry record says.
    pub async fn set_local_features(
        &self,
        enabled: BTreeSet<(Feature, ProjectId)>,
    ) -> villa::Result<()> {
        self.ask_owner(move |_, q, st| q.set_local_features_in(st, enabled))
            .await
    }

    /// Runner NAME paused (ON) or not, as the registry's record says.
    pub async fn set_paused(&self, name: &str, on: bool) -> villa::Result<()> {
        let name = name.to_string();
        self.ask_owner(move |_, q, st| q.set_paused_in(st, &name, on))
            .await
    }

    /// Runner NAME's battery pause set (ON) or not, as the registry's record says.
    pub async fn set_battery_pause(&self, name: &str, on: bool) -> villa::Result<()> {
        let name = name.to_string();
        self.ask_owner(move |_, q, st| q.set_battery_pause_in(st, &name, on))
            .await
    }

    /// This machine's opt-in features, per project.
    pub async fn local_features(&self) -> villa::Result<BTreeSet<(Feature, ProjectId)>> {
        self.ask_owner(|_, q, st| q.local_features_in(st)).await
    }

    /// Whether this machine has FEATURE switched on for PROJECT's jobs.
    pub async fn local_feature(
        &self,
        project: &ProjectId,
        feature: Feature,
    ) -> villa::Result<bool> {
        let project = project.clone();
        self.ask_owner(move |_, q, st| q.local_feature_in(st, &project, feature))
            .await
    }

    /// Job ID's spec as the queue holds it.
    pub async fn spec(&self, id: &str) -> villa::Result<Option<JobSpec>> {
        let id = id.to_string();
        self.ask_owner(move |_, q, st| q.spec_in(st, &id)).await
    }

    /// The unit list the latest job of stage ID listed at the tree TREE_KEY.
    pub async fn unit_list(
        &self,
        id: &forseti::stage::StageId,
        tree_key: &str,
    ) -> villa::Result<Option<Vec<forseti::passkey::UnitDef>>> {
        let (id, tree_key) = (id.clone(), tree_key.to_string());
        let later = self
            .ask_owner(move |_, q, st| q.unit_list_in(st, &id, &tree_key))
            .await?;
        jb::answered(later).await
    }

    /// Whether a job of SPEC may need what it names.
    pub async fn check_needs(&self, spec: &JobSpec) -> villa::Result<()> {
        let spec = spec.clone();
        self.ask_owner(move |b, q, st| q.check_needs_in(b, st, &spec))
            .await?
    }

    // the jobs

    /// A job that runs here since before a hub restart: it counts against this machine's room. The hub's start adopts
    /// before the restore, so this runs at once (a setup message), and nothing waits for it.
    pub fn adopt(&self, _b: &saman::Blocking, id: &str, own: Priority, now: u64) {
        let id = id.to_string();
        self.setup_tell(move |b, q, st| q.adopt_in(b, st, &id, own, now));
    }

    /// The user's server S enters the job store running here at NOW.
    pub async fn serve(&self, s: Submit, now: u64) -> villa::Result<()> {
        self.ask_owner(move |b, q, st| q.serve_in(b, st, s, now))
            .await?
    }

    /// Job ID's attempt here ended as E says.
    pub async fn ended(&self, id: &str, e: Exited, now: u64) -> villa::Result<Option<End>> {
        let id = id.to_string();
        self.ask_owner(move |b, q, st| q.ended_in(b, st, &id, e, now))
            .await
    }

    /// The jobs whose end their record in the work graph has not taken yet (the store's outbox), oldest first.
    pub async fn work_ends(&self) -> villa::Result<Vec<String>> {
        let ids = self.ask_owner(|_, _, st| st.store.work_ends()).await?;
        ids.await
            .map_err(|_| villa::Error::unavailable("the job store ended"))
    }

    /// The end of job ID is kept for the work graph; on disk when this answers.
    pub async fn keep_work_end(&self, id: &str, now: u64) -> villa::Result<()> {
        let id = id.to_string();
        self.ask_owner(move |_, _, st| st.store.keep_work_end(&id, now))
            .await?
    }

    /// The work graph answered for the end of job ID.
    pub async fn work_end_told(&self, id: &str) -> villa::Result<()> {
        let id = id.to_string();
        self.ask_owner(move |_, _, st| st.store.work_end_told(&id))
            .await?
    }

    /// The hub takes the jobs' ends from now on ([`jb::Store::owe_ends`]). Before the restore this runs at once.
    pub fn owe_ends(&self) {
        self.setup_tell(|_, _, st| st.store.owe_ends());
    }

    /// The live jobs and the ends that the hub has not taken, in one look.
    pub async fn open_work(&self) -> villa::Result<jb::owed::OpenWork> {
        self.ask_owner(|_, _, st| st.store.open_work()).await
    }

    /// The jobs whose end the hub has not taken.
    pub async fn owed_ends(&self) -> villa::Result<Vec<String>> {
        self.ask_owner(|_, _, st| st.store.owed_ends()).await
    }

    /// The hub took the end of job ID.
    pub async fn end_taken(&self, id: &str) -> villa::Result<()> {
        let id = id.to_string();
        self.ask_owner(move |_, _, st| st.store.end_taken(&id))
            .await?
    }

    /// Job ID's process started here (P: what the hub finds it by after a restart, and stops it by).
    pub async fn launched(&self, id: &str, p: jb::Proc) -> villa::Result<()> {
        let id = id.to_string();
        self.ask_owner(move |_, q, st| q.launched_in(st, &id, p))
            .await?
    }

    /// Job ID's process here exited, or it never started: its room goes.
    pub async fn release(&self, id: &str) -> villa::Result<()> {
        let id = id.to_string();
        self.ask_owner(move |b, q, st| q.release_in(b, st, &id))
            .await
    }

    /// The user's (BY's) stop of job ID at NOW, wherever it is: its phase after.
    pub async fn stop(&self, id: &str, by: &str, now: u64) -> villa::Result<Phase> {
        let (id, by) = (id.to_string(), by.to_string());
        self.ask_owner(move |b, q, st| q.stop_in(b, st, &id, &by, now))
            .await?
    }

    /// The user's (BY's) `jobs pause` of job ID at NOW: its phase after.
    pub async fn pause(&self, id: &str, by: &str, now: u64) -> villa::Result<Phase> {
        let (id, by) = (id.to_string(), by.to_string());
        self.ask_owner(move |b, q, st| q.pause_in(b, st, &id, &by, now))
            .await?
    }

    /// The user's `jobs resume` of job ID at NOW: its phase after.
    pub async fn resume(&self, id: &str, now: u64) -> villa::Result<Phase> {
        let id = id.to_string();
        self.ask_owner(move |b, q, st| q.resume_in(b, st, &id, now))
            .await?
    }

    /// `jobs priority`: the live jobs named by JOB (an id) or TAG (a check's tag) go to priority NUMBER; the ids that
    /// changed (none: nothing live carries the name).
    pub async fn reprioritize(
        &self,
        job: Option<String>,
        tag: Option<String>,
        number: u8,
    ) -> villa::Result<Vec<String>> {
        self.ask_owner(move |_, q, st| {
            let ids = match (job, tag) {
                (Some(j), _) => vec![j],
                (None, Some(t)) => q.tagged_in(st, &t),
                _ => vec![],
            };
            q.reprioritize_in(st, &ids, number)
        })
        .await
    }

    /// Job ID is bumped to priority 1; false when the queue doesn't hold it.
    pub async fn bump(&self, id: &str) -> villa::Result<bool> {
        let id = id.to_string();
        self.ask_owner(move |_, q, st| q.bump_in(st, &id)).await
    }

    /// What job ID starts from (its `Pending`).
    pub(crate) async fn pending(&self, id: &str) -> villa::Result<Option<crate::exec::Pending>> {
        let id = id.to_string();
        self.ask_owner(move |_, q, st| q.pending_in(st, &id)).await
    }

    /// What reduces this machine's job admission: the user's switch that keeps every job off it (`jobs-off`), or another
    /// runner that has its account (`account-taken`); none while it admits as it should. Read from the local runner's own
    /// state, not through the owner: it answers while the owner is busy.
    pub fn local_degraded(&self) -> Vec<runstav::methods::hub::Degraded> {
        self.local
            .jobs_off()
            .into_iter()
            .chain(self.local.account_taken())
            .collect()
    }

    /// Why this machine's own runner is off though the user did not pause it: another runner has its account.
    pub fn local_off(&self) -> Option<String> {
        self.local.account_taken().map(|d| d.why)
    }

    /// What a `runner resume local` tells while another runner has the account ([`Queue::set_paused`]): the task that runs
    /// this machine's `serve` waits for it.
    pub(in crate::runners) fn local_asked(&self) -> Arc<tokio::sync::Notify> {
        self.local.asked()
    }

    /// What a restart of the hub would cut short, one `job:ID` for each job whose attempt cannot outlive the hub: a job of
    /// the hub's own job layer that runs here (an in-place job: a session's, a sealed or keyed one, a server), and a job
    /// that runs on a runner whose user does not linger (its jobs end with the link). The hub's `status` says it, and
    /// `ratatoskr update` waits until it is empty. A queued or held job, an offer, and an attempt on a runner that lingers
    /// are not named: the job store keeps them, the runner's `serve` keeps the attempt in its unit, and the new hub takes
    /// it back at the runner's `hello` (`Phase::Detached`). Read from the store at the call, never kept.
    pub async fn unended_jobs(&self) -> villa::Result<Vec<String>> {
        self.ask_owner(move |_, q, st| {
            let live = q.jobs_in(st, true);
            // a runner the queue does not know has no linger known: its jobs count
            let lingers = |name: &str| st.runners.get(name).is_some_and(|r| r.linger);
            live.into_iter()
                // a runner's own health canary is no work of anyone's: a restart of the hub loses nothing by it
                .filter(|j| !is_canary(&j.id))
                .filter(|j| match &j.phase {
                    jb::Phase::Starting { site, .. }
                    | jb::Phase::Running { site, .. }
                    | jb::Phase::Frozen { site, .. }
                    | jb::Phase::Stopping { site, .. } => match site {
                        jb::Site::Local => true,
                        jb::Site::Runner(name) => !lingers(name),
                    },
                    _ => false,
                })
                .map(|j| format!("job:{}", j.id))
                .collect()
        })
        .await
    }

    /// Every job the job store holds (LIVE: only those that have not ended).
    pub async fn jobs(&self, live: bool) -> villa::Result<Vec<QJob>> {
        self.ask_owner(move |_, q, st| q.jobs_in(st, live)).await
    }

    /// [`jb::Store::ended_sessions`] of the job store.
    pub async fn ended_sessions(
        &self,
        after: Option<String>,
        limit: usize,
    ) -> villa::Result<jb::store::EndedPage> {
        self.ask_owner(move |_, _, st| st.store.ended_sessions(after.as_deref(), limit))
            .await
    }

    /// [`jb::Store::job_ids`] of the job store.
    pub async fn job_ids(&self, session: Option<Option<String>>) -> villa::Result<Vec<String>> {
        self.ask_owner(move |_, _, st| st.store.job_ids(session.as_ref()))
            .await
    }

    /// Job ID as the job store holds it, ended or not: one whose end is committed is read from the file.
    pub async fn job(&self, id: &str) -> villa::Result<Option<QJob>> {
        let asked = id.to_string();
        let at = self
            .ask_owner(move |_, _, st| st.store.record_at(&asked))
            .await?;
        match at {
            jb::store::RecordAt::Here(job) => Ok(job.map(|j| *j)),
            jb::store::RecordAt::InFile(reader) => {
                let mut read = jb::store::records_in(reader, vec![id.to_string()]).await?;
                read.pop().unwrap_or(Ok(None))
            }
        }
    }

    /// The records of the ended jobs IDS, whose ends are committed, from the file: the pages of a list of all.
    pub async fn ended_records(&self, ids: Vec<String>) -> villa::Result<Vec<QJob>> {
        #[cfg(test)]
        jb::store::RECORDS_ASKED.fetch_add(ids.len(), std::sync::atomic::Ordering::Relaxed);
        let reader = self
            .ask_owner(move |_, _, st| st.store.reader())
            .await?
            .ok_or_else(|| villa::Error::unavailable("the job store has no reader"))?;
        let read = jb::store::records_in(reader, ids).await?;
        // one row that cannot be read hides no other job of the list
        let said = |e: &villa::Error| tracing::warn!("a job is left out of the list: {e}");
        Ok(read
            .into_iter()
            .filter_map(|job| job.inspect_err(said).ok().flatten())
            .collect())
    }

    /// Job ID's row as the job store has it, while it is live.
    pub async fn row(&self, id: &str) -> villa::Result<Option<Row>> {
        let id = id.to_string();
        self.ask_owner(move |_, q, st| q.row_in(st, &id)).await
    }

    /// The user, or an agent (BY says who), moves job ID to TO.
    pub async fn move_job(&self, id: &str, to: Machine, by: &str) -> villa::Result<Moved> {
        let (id, by) = (id.to_string(), by.to_string());
        self.ask_owner(move |_, q, st| q.move_job_in(st, &id, to, &by))
            .await?
    }

    /// The user, or an agent (BY says who), starts queued job ID past its soft holds.
    pub async fn force_job(&self, id: &str, by: &str) -> villa::Result<()> {
        let (id, by) = (id.to_string(), by.to_string());
        self.ask_owner(move |_, q, st| q.force_job_in(st, &id, &by))
            .await?
    }

    /// Why TO can't take job ID.
    pub async fn refusal(&self, id: &str, to: &Machine) -> villa::Result<Option<String>> {
        let (id, to) = (id.to_string(), to.clone());
        self.ask_owner(move |_, q, st| q.refusal_in(st, &id, &to))
            .await
    }

    /// The user's Restart of job ID, which runs on a runner, on TO.
    pub async fn restart_on(
        &self,
        id: &str,
        to: Machine,
        by: &str,
        now: u64,
    ) -> villa::Result<Vec<Outcome>> {
        let (id, by) = (id.to_string(), by.to_string());
        self.ask_owner(move |b, q, st| q.restart_on_in(b, st, &id, to, &by, now))
            .await?
    }

    /// The user moves session SESSION: its next jobs go to TO (those started without a machine of their own), kept in
    /// `runtime.db` with the session's row. A machine the queue doesn't know is refused. The keeper's callback runs here,
    /// after the owner answered: a session with no recorded row is not restored after a restart, and neither is its
    /// preference.
    pub async fn prefer(&self, session: &str, to: Machine) -> villa::Result<()> {
        let id = session.to_string();
        let word = self
            .ask_owner(move |_, q, st| q.prefer_in(st, &id, to))
            .await??;
        if let Some(keep) = saman::lock(&self.keep_machine).clone() {
            keep(session, &word);
        }
        Ok(())
    }
}
