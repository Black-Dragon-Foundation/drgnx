//! The queue's public methods. Each is an ask to the owner thread (`owner.rs`): it takes a permit, sends one message,
//! and waits for the answer, so no runtime worker waits on the queue's state, however long a tick takes. The answer is
//! a [`villa::Result`]: the error is the owner's (it is gone, or the call came from the owner thread itself, which is
//! never allowed to ask). The body of each runs on the owner thread, as the method of the same name with the suffix
//! `_on_owner`; those are the queue's own code and its hand-fed tests, never a caller's.

use super::*;
use runstav::methods::runners as wire;

impl Queue {
    // checks and views

    /// `jobs/check-state`: where CHECK stands.
    pub async fn check_state(&self, check: &str) -> villa::Result<Option<wire::CheckState>> {
        let check = check.to_string();
        self.ask_owner(move |q| q.check_state_on_owner(&check))
            .await
    }

    /// The job in flight with IDENTITY under ROLE: a job with that identity joins it.
    pub async fn find_live(
        &self,
        identity: &str,
        role: forseti::Role,
    ) -> villa::Result<Option<super::checks::LiveJob>> {
        let identity = identity.to_string();
        self.ask_owner(move |q| q.find_live_on_owner(&identity, role))
            .await
    }

    /// A check under way. REUSED are the stages a reused pass answered.
    pub async fn open_check(
        &self,
        rec: super::checks::CheckRec,
        reused: BTreeMap<String, super::checks::JobEnd>,
    ) -> villa::Result<()> {
        self.ask_owner(move |q| q.open_check_on_owner(rec, reused))
            .await
    }

    /// The graph now, or as it was at AT.
    pub async fn graph_at(&self, at: Option<u64>) -> villa::Result<super::graph::Graph> {
        self.ask_owner(move |q| q.graph_at_on_owner(at)).await
    }

    /// `jobs/why`: what job ID waits for, and what that waits for, to the end of the chain.
    pub async fn why(&self, id: &str) -> villa::Result<Vec<wire::WhyStep>> {
        let id = id.to_string();
        self.ask_owner(move |q| q.why_on_owner(&id)).await
    }

    /// `jobs/status`'s machine block at NOW.
    pub async fn machine_block(&self, now: u64) -> villa::Result<Vec<wire::MachineLine>> {
        self.ask_owner(move |q| q.machine_block_on_owner(now)).await
    }

    /// `jobs/status`'s waiters.
    pub async fn waiter_lines(&self) -> villa::Result<Vec<wire::WaiterLine>> {
        self.ask_owner(|q| q.waiter_lines_on_owner()).await
    }

    /// `jobs/history`: the runs of the job named NAME on each machine.
    pub async fn history_by_name(&self, name: &str) -> villa::Result<Vec<wire::HistoryLine>> {
        let name = name.to_string();
        self.ask_owner(move |q| q.history_by_name_on_owner(&name))
            .await
    }

    /// `jobs/artifacts`: the artifacts the queue knows, of KIND when given.
    pub async fn artifact_lines(
        &self,
        kind: Option<&str>,
    ) -> villa::Result<Vec<wire::ArtifactLine>> {
        let kind = kind.map(String::from);
        self.ask_owner(move |q| q.artifact_lines_on_owner(kind.as_deref()))
            .await
    }

    /// `jobs pin add|rm ID`: the user's pin on the artifacts whose key starts with ID. False: no artifact has that key.
    pub async fn pin_artifact(&self, id: &str, on: bool) -> villa::Result<bool> {
        let id = id.to_string();
        self.ask_owner(move |q| q.pin_artifact_on_owner(&id, on))
            .await?
    }

    /// The user's pins now: artifact keys.
    pub async fn pins(&self) -> villa::Result<Vec<String>> {
        self.ask_owner(|q| q.pins_on_owner()).await
    }

    /// `jobs retire`: the queue lets go of what the retired worktrees held; how many pins went.
    pub async fn retire(&self, paths: &[String]) -> villa::Result<u32> {
        let paths = paths.to_vec();
        self.ask_owner(move |q| q.retire_on_owner(&paths)).await
    }

    /// This machine's switches: the ones given are set, then all three are returned as they stand at NOW.
    pub async fn switches(
        &self,
        battery_ok: Option<bool>,
        heavy_for_min: Option<u32>,
        max_job_mib: Option<u64>,
        now: u64,
    ) -> villa::Result<(bool, Option<u64>, Option<u64>)> {
        self.ask_owner(move |q| q.switches_on_owner(battery_ok, heavy_for_min, max_job_mib, now))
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
        self.ask_owner(move |q| q.disk_view_on_owner(machine.as_deref(), now))
            .await
    }

    /// The user pins item ID on MACHINE (ON) or lets it go; the runner hears its pins again.
    pub async fn disk_pin(&self, machine: &str, id: &str, on: bool) -> villa::Result<()> {
        let (machine, id) = (machine.to_string(), id.to_string());
        self.ask_owner(move |q| q.disk_pin_on_owner(&machine, &id, on))
            .await?
    }

    /// The user's `runner reclaim`: MACHINE's items past their age and not pinned or in use, ordered removed (DRY_RUN:
    /// only listed). What goes, in order.
    pub async fn disk_reclaim(
        &self,
        machine: &str,
        dry_run: bool,
        now: u64,
    ) -> villa::Result<Vec<forseti::disk::Evict>> {
        let machine = machine.to_string();
        self.ask_owner(move |q| q.disk_reclaim_on_owner(&machine, dry_run, now))
            .await?
    }

    /// The progress guard stopped job ID: a notice for the hub, told (the guard's task never waits for the owner).
    pub fn guard_stop(&self, id: &str, why: &str, report: &std::path::Path) {
        let (id, why, report) = (id.to_owned(), why.to_owned(), report.to_owned());
        self.tell_owner(move |q| q.guard_stop_on_owner(&id, &why, &report));
    }

    /// The progress guard's reading of local job ID (none: no longer under the guard), told.
    pub fn set_guard_line(&self, id: &str, line: Option<String>) {
        let id = id.to_owned();
        self.tell_owner(move |q| q.set_guard_line_on_owner(&id, line));
    }

    /// A hub-side producer's items join the disk register: a registration at the hub's start, so a `tell`.
    pub fn add_disk_source(&self, s: Arc<dyn super::disk::DiskSource>) {
        self.tell_owner(move |q| q.add_disk_source_on_owner(s));
    }

    /// A viewer for RUNNER's LEVEL samples (IDS, none: all) every EVERY_MS at most: its batches go to SINK. The
    /// watch's id.
    pub async fn telemetry_watch(
        &self,
        runner: &str,
        level: sleipnir::proto::telemetry::Level,
        ids: Vec<String>,
        every_ms: u64,
        sink: super::telemetry::Sink,
    ) -> villa::Result<u64> {
        let runner = runner.to_string();
        self.ask_owner(move |q| q.telemetry_watch_on_owner(&runner, level, ids, every_ms, sink))
            .await?
    }

    /// RUNNER's stored history RANGE asks for: the receiver of the answer (it closes when the link is lost).
    pub async fn telemetry_range(
        &self,
        runner: &str,
        range: sleipnir::proto::telemetry::Range,
    ) -> villa::Result<tokio::sync::oneshot::Receiver<wire::TelemetryHistory>> {
        let runner = runner.to_string();
        self.ask_owner(move |q| q.telemetry_range_on_owner(&runner, range))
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
        self.ask_owner(move |q| q.take_keys_on_owner(pairs, now))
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
        self.ask_owner(move |q| q.set_allow_on_owner(&project, &class, &value, on))
            .await?
    }

    /// PROJECT's CLASS allow-list.
    pub async fn allow_list(&self, project: &ProjectId, class: &str) -> villa::Result<Vec<String>> {
        let (project, class) = (project.clone(), class.to_string());
        self.ask_owner(move |q| q.allow_list_on_owner(&project, &class))
            .await
    }

    /// `jobs records prune`: the jobs ended for [`PASSES_KEPT_S`] go with their passes; how many went.
    pub async fn prune_records(&self, now: u64) -> villa::Result<usize> {
        self.ask_owner(move |q| q.prune_records_on_owner(now)).await
    }

    /// The units of stage ID at TREE_KEY (its files FILES) that `jobs green` finds no pass for within MAX_AGE of NOW.
    pub async fn green_missing(
        &self,
        id: &forseti::stage::StageId,
        tree_key: &str,
        files: &[(String, String)],
        now: u64,
        max_age: Option<u64>,
    ) -> villa::Result<Option<Vec<String>>> {
        let (id, tree_key, files) = (id.clone(), tree_key.to_string(), files.to_vec());
        self.ask_owner(move |q| q.green_missing_on_owner(&id, &tree_key, &files, now, max_age))
            .await
    }

    /// The pass that answers a check's job in place of a run (see `reusable_on_owner`).
    pub async fn reusable(
        &self,
        id: &forseti::stage::StageId,
        tree_key: &str,
        files: &[(String, String)],
        fresh: bool,
        timing: bool,
    ) -> villa::Result<Option<(String, u64)>> {
        let (id, tree_key, files) = (id.clone(), tree_key.to_string(), files.to_vec());
        self.ask_owner(move |q| q.reusable_on_owner(&id, &tree_key, &files, fresh, timing))
            .await
    }

    /// The architecture of the fleet's first runner: what [`Queue::target_arch_with`] gives a stage that names none.
    pub async fn fleet_arch(&self) -> villa::Result<String> {
        self.ask_owner(|q| q.fleet_arch_on_owner()).await
    }

    // the runners

    /// Whether a runner of that name is known.
    pub async fn has_runner(&self, name: &str) -> villa::Result<bool> {
        let name = name.to_string();
        self.ask_owner(move |q| q.has_runner_on_owner(&name)).await
    }

    /// Runner NAME's row.
    pub async fn runner(&self, name: &str) -> villa::Result<Option<RunnerRow>> {
        let name = name.to_string();
        self.ask_owner(move |q| q.runner_on_owner(&name)).await
    }

    /// How many runners are known.
    pub async fn runners(&self) -> villa::Result<usize> {
        self.ask_owner(|q| q.runners_on_owner()).await
    }

    /// How many runners other than this machine's own are known.
    pub async fn remote_runners(&self) -> villa::Result<usize> {
        self.ask_owner(|q| q.remote_runners_on_owner()).await
    }

    /// This machine's job slots, `(all, free)`.
    pub async fn local_slots(&self) -> villa::Result<(usize, usize)> {
        self.ask_owner(|q| q.local_slots_on_owner()).await
    }

    /// Whether a tick has work.
    pub async fn busy(&self) -> villa::Result<bool> {
        self.ask_owner(|q| q.busy_on_owner()).await
    }

    /// Runner NAME's bundle is new: unproven, offered no job until its health check passes.
    pub async fn set_unproven(&self, name: &str) -> villa::Result<()> {
        let name = name.to_string();
        self.ask_owner(move |q| q.set_unproven_on_owner(&name))
            .await
    }

    /// Runner NAME is gone: its health row goes with it.
    pub async fn forget_health(&self, name: &str) -> villa::Result<()> {
        let name = name.to_string();
        self.ask_owner(move |q| q.forget_health_on_owner(&name))
            .await
    }

    /// `runner upgrade`'s drain of runner NAME; the receiver gets the answer once its jobs have ended.
    pub async fn upgrade_drain(
        &self,
        name: &str,
    ) -> villa::Result<tokio::sync::oneshot::Receiver<Result<(), Vec<String>>>> {
        let name = name.to_string();
        self.ask_owner(move |q| q.upgrade_drain_on_owner(&name))
            .await
    }

    /// Runner NAME's health check is due at the next tick.
    pub async fn check_now(&self, name: &str) -> villa::Result<()> {
        let name = name.to_string();
        self.ask_owner(move |q| q.check_now_on_owner(&name)).await
    }

    /// Whether runner NAME has no link and wants one.
    pub async fn needs_redial(&self, name: &str) -> villa::Result<bool> {
        let name = name.to_string();
        self.ask_owner(move |q| q.needs_redial_on_owner(&name))
            .await
    }

    /// A runner the queue may place on, over SESSION.
    pub async fn add_runner(&self, r: RemoteRunner, session: Session) -> villa::Result<()> {
        self.ask_owner(move |q| q.add_runner_on_owner(r, session))
            .await
    }

    /// Runner NAME's features as its probe offered them.
    pub async fn set_features(&self, name: &str, features: Vec<String>) -> villa::Result<()> {
        let name = name.to_string();
        self.ask_owner(move |q| q.set_features_on_owner(&name, features))
            .await
    }

    /// Runner NAME's opt-in features per project, as the registry's record has them.
    pub async fn set_enabled(
        &self,
        name: &str,
        enabled: BTreeSet<(Feature, ProjectId)>,
    ) -> villa::Result<()> {
        let name = name.to_string();
        self.ask_owner(move |q| q.set_enabled_on_owner(&name, enabled))
            .await
    }

    /// The user's `runners/unbench`: NAME back in rotation, with no strikes.
    pub async fn unbench(&self, name: &str) -> villa::Result<()> {
        let name = name.to_string();
        self.ask_owner(move |q| q.unbench_on_owner(&name)).await
    }

    /// Runner NAME's session now.
    pub async fn session(&self, name: &str) -> villa::Result<Option<Session>> {
        let name = name.to_string();
        self.ask_owner(move |q| q.session_on_owner(&name)).await
    }

    /// Runner NAME on a new SESSION; false when no runner of that name is known.
    pub async fn set_session(&self, name: &str, session: Session) -> villa::Result<bool> {
        let name = name.to_string();
        self.ask_owner(move |q| q.set_session_on_owner(&name, session))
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
        self.ask_owner(move |q| q.set_runner_on_owner(&name, trust, accept))
            .await
    }

    /// How many jobs are offered to, or running on, runner NAME.
    pub async fn runner_jobs(&self, name: &str) -> villa::Result<u32> {
        let name = name.to_string();
        self.ask_owner(move |q| q.runner_jobs_on_owner(&name)).await
    }

    /// The memory runner NAME had available at its last ready, MiB.
    pub async fn available_mib(&self, name: &str) -> villa::Result<Option<u64>> {
        let name = name.to_string();
        self.ask_owner(move |q| q.available_mib_on_owner(&name))
            .await
    }

    /// Runner NAME forgotten. Refused, with the reason, while a job is on it.
    pub async fn remove_runner(&self, name: &str) -> villa::Result<()> {
        let name = name.to_string();
        self.ask_owner(move |q| q.remove_runner_on_owner(&name))
            .await?
    }

    /// FEATURE switched ON or off on this machine for PROJECT's jobs; the set after.
    pub async fn set_local_feature(
        &self,
        project: &ProjectId,
        feature: Feature,
        on: bool,
    ) -> villa::Result<BTreeSet<(Feature, ProjectId)>> {
        let project = project.clone();
        self.ask_owner(move |q| q.set_local_feature_on_owner(&project, feature, on))
            .await
    }

    /// This machine's opt-in features, per project.
    pub async fn local_features(&self) -> villa::Result<BTreeSet<(Feature, ProjectId)>> {
        self.ask_owner(|q| q.local_features_on_owner()).await
    }

    /// Whether this machine has FEATURE switched on for PROJECT's jobs.
    pub async fn local_feature(
        &self,
        project: &ProjectId,
        feature: Feature,
    ) -> villa::Result<bool> {
        let project = project.clone();
        self.ask_owner(move |q| q.local_feature_on_owner(&project, feature))
            .await
    }

    /// Job ID's spec as the queue holds it.
    pub async fn spec(&self, id: &str) -> villa::Result<Option<JobSpec>> {
        let id = id.to_string();
        self.ask_owner(move |q| q.spec_on_owner(&id)).await
    }

    /// The unit list the latest job of stage ID listed at the tree TREE_KEY.
    pub async fn unit_list(
        &self,
        id: &forseti::stage::StageId,
        tree_key: &str,
    ) -> villa::Result<Option<Vec<forseti::passkey::UnitDef>>> {
        let (id, tree_key) = (id.clone(), tree_key.to_string());
        self.ask_owner(move |q| q.unit_list_on_owner(&id, &tree_key))
            .await
    }

    /// Whether a job of SPEC may need what it names.
    pub async fn check_needs(&self, spec: &JobSpec) -> villa::Result<()> {
        let spec = spec.clone();
        self.ask_owner(move |q| q.check_needs_on_owner(&spec))
            .await?
    }

    // the jobs

    /// A job that runs here since before a hub restart: it counts against this machine's room.
    pub async fn adopt(&self, id: &str, own: Priority, now: u64) -> villa::Result<()> {
        let id = id.to_string();
        self.ask_owner(move |q| q.adopt_on_owner(&id, own, now))
            .await
    }

    /// The user's server S enters the job store running here at NOW.
    pub async fn serve(&self, s: Submit, now: u64) -> villa::Result<()> {
        self.ask_owner(move |q| q.serve_on_owner(s, now)).await?
    }

    /// Job ID's attempt here ended as E says.
    pub async fn ended(&self, id: &str, e: Exited, now: u64) -> villa::Result<Option<End>> {
        let id = id.to_string();
        self.ask_owner(move |q| q.ended_on_owner(&id, e, now)).await
    }

    /// Job ID's process started here (P: what the hub finds it by after a restart, and stops it by).
    pub async fn launched(&self, id: &str, p: jb::Proc) -> villa::Result<()> {
        let id = id.to_string();
        self.ask_owner(move |q| q.launched_on_owner(&id, p)).await?
    }

    /// Job ID's process here exited, or it never started: its room goes.
    pub async fn release(&self, id: &str) -> villa::Result<()> {
        let id = id.to_string();
        self.ask_owner(move |q| q.release_on_owner(&id)).await
    }

    /// The user's (BY's) stop of job ID at NOW, wherever it is: its phase after.
    pub async fn stop(&self, id: &str, by: &str, now: u64) -> villa::Result<Phase> {
        let (id, by) = (id.to_string(), by.to_string());
        self.ask_owner(move |q| q.stop_on_owner(&id, &by, now))
            .await?
    }

    /// Job ID is bumped to priority 1; false when the queue doesn't hold it.
    pub async fn bump(&self, id: &str) -> villa::Result<bool> {
        let id = id.to_string();
        self.ask_owner(move |q| q.bump_on_owner(&id)).await
    }

    /// What job ID starts from (its `Pending`).
    pub async fn pending(&self, id: &str) -> villa::Result<Option<Value>> {
        let id = id.to_string();
        self.ask_owner(move |q| q.pending_on_owner(&id)).await
    }

    /// Every job the job store holds (LIVE: only those that have not ended).
    pub async fn jobs(&self, live: bool) -> villa::Result<Vec<QJob>> {
        self.ask_owner(move |q| q.jobs_on_owner(live)).await
    }

    /// Job ID as the job store holds it, ended or not.
    pub async fn job(&self, id: &str) -> villa::Result<Option<QJob>> {
        let id = id.to_string();
        self.ask_owner(move |q| q.job_on_owner(&id)).await
    }

    /// Job ID's row as the job store has it, while it is live.
    pub async fn row(&self, id: &str) -> villa::Result<Option<Row>> {
        let id = id.to_string();
        self.ask_owner(move |q| q.row_on_owner(&id)).await
    }

    /// The user moves job ID to TO.
    pub async fn move_job(&self, id: &str, to: Machine) -> villa::Result<Moved> {
        let id = id.to_string();
        self.ask_owner(move |q| q.move_job_on_owner(&id, to))
            .await?
    }

    /// Why TO can't take job ID.
    pub async fn refusal(&self, id: &str, to: &Machine) -> villa::Result<Option<String>> {
        let (id, to) = (id.to_string(), to.clone());
        self.ask_owner(move |q| q.refusal_on_owner(&id, &to)).await
    }

    /// The user's Restart of job ID, which runs on a runner, on TO.
    pub async fn restart_on(&self, id: &str, to: Machine, now: u64) -> villa::Result<Vec<Outcome>> {
        let id = id.to_string();
        self.ask_owner(move |q| q.restart_on_on_owner(&id, to, now))
            .await?
    }

    /// The user moves session SESSION: its next jobs go to TO (those started without a machine of their own), kept in
    /// `runtime.db` with the session's row. A machine the queue doesn't know is refused. The keeper's callback runs here,
    /// after the owner answered: a session with no recorded row is not restored after a restart, and neither is its
    /// preference.
    pub async fn prefer(&self, session: &str, to: Machine) -> villa::Result<()> {
        let id = session.to_string();
        let word = self
            .ask_owner(move |q| q.prefer_on_owner(&id, to))
            .await??;
        if let Some(keep) = saman::lock(&self.keep_machine).clone() {
            keep(session, &word);
        }
        Ok(())
    }
}
