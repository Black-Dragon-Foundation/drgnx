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
}
