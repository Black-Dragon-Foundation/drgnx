//! The hand-fed tests' way into the queue: each call is a message to the queue's real owner thread, answered to the
//! calling thread, which waits for it. The state stays the owner's alone; there is no second door to it. A call runs as a
//! setup message, so it is answered before any restore (a hand-fed queue is never restored), and it never waits on a
//! runtime: a test may call it inside `block_on`.
//!
//! Test code only (`test` and the `test-support` feature, which the fleet tests of `ratatoskr` use). The names are the
//! ones the bodies had before the owner thread; the calls are the public asks, in a blocking spelling.

use super::*;
use std::future::Future;
use std::task::{Context, Poll, Wake, Waker};

/// FUT to its end on this thread, with no runtime: the thread parks while the owner works. The wait is bounded (30 s of
/// parks): an owner that never answers fails the test with a message and does not hang it. FUT runs `unconstrained`:
/// called inside a tokio task's poll, these polls would use up the task's cooperative budget (128), and every channel
/// would then answer Pending though its reply is there.
pub(super) fn block<F: Future>(fut: F) -> F::Output {
    let fut = tokio::task::unconstrained(fut);
    struct Unpark(std::thread::Thread);
    impl Wake for Unpark {
        fn wake(self: Arc<Self>) {
            self.0.unpark();
        }
    }
    let waker = Waker::from(Arc::new(Unpark(std::thread::current())));
    let mut cx = Context::from_waker(&waker);
    let mut fut = std::pin::pin!(fut);
    for _ in 0..300 {
        match fut.as_mut().poll(&mut cx) {
            Poll::Ready(v) => return v,
            Poll::Pending => std::thread::park_timeout(std::time::Duration::from_millis(100)),
        }
    }
    panic!("the queue's owner did not answer within 30 s");
}

/// The test door's refusal of a link event that filed work before the restore.
pub const NOT_RESTORED: &str = "the queue is not restored: this link event filed work whose answer waits for the restore \
     (restore the queue first, as a hub does)";

impl Queue {
    /// F run on the owner thread over its state, with the owner thread's token, and its answer: the one door of
    /// everything below. The caller gives no token: these calls block the caller only on the owner's answer.
    pub(super) fn hand<R: Send + 'static>(
        &self,
        f: impl FnOnce(&saman::Blocking, &Queue, &mut Core) -> R + Send + 'static,
    ) -> R {
        match self.setup_ask_blocking(f) {
            Ok(r) => r,
            // a panic the owner caught names itself; else the owner's phase says what a silent one is busy with
            Err(e) => match self.owner_ended() {
                Some(text) => panic!("the queue's owner ended: {text}"),
                None => {
                    let n = self.mail.report().now();
                    panic!(
                        "the queue's owner did not answer: {} (the owner is in phase {:?} for {} ms, {} messages waiting, {} batches taken)",
                        e.message(),
                        n.phase,
                        n.age_ms,
                        n.depth,
                        n.batches
                    )
                }
            },
        }
    }

    /// One tick at NOW, after the checks that ended since are told (what the job layer does in two steps).
    pub fn tick(&self, now: u64) -> Ticked {
        self.hand(move |b, q, st| {
            q.take_check_ends_in(b, st);
            st.handle(b, q, Msg::Tick, now)
        })
    }

    /// The end of a batch at NOW, as the owner makes it after the messages it took: the pass they asked for, none (so
    /// `None`) when they asked for none. What a message asks is set by [`Core::handle`] (a link event) and by the
    /// door's own submit; the hand-fed `tick` asks for both.
    pub fn batch_end(&self, now: u64) -> Option<Ticked> {
        self.hand(move |b, q, st| {
            q.take_check_ends_in(b, st);
            st.end_batch(b, q, now)
        })
    }

    /// The least time the queue waits for at NOW ([`Queue::next_due_in`]): what the owner publishes for its clock task.
    pub fn next_due_on_owner(&self, now: u64) -> Option<u64> {
        self.hand(move |_, q, st| q.next_due_in(st, now))
    }

    /// The clock reached the published deadline at NOW: the pass the owner makes for [`Msg::Due`].
    pub fn due(&self, now: u64) -> Ticked {
        self.hand(move |b, q, st| st.handle(b, q, Msg::Due, now))
    }

    /// A runner's link event at NOW: frames into the attempt state machine, its effects carried out. A panic names the
    /// refusal of [`Queue::try_on_link`].
    pub fn on_link(&self, ev: LinkEvent, now: u64) -> Vec<Outcome> {
        self.try_on_link(ev, now)
            .unwrap_or_else(|e| panic!("{}", e.message()))
    }

    /// [`Queue::on_link`], refused at once with [`NOT_RESTORED`] when the event filed work whose answer the owner holds
    /// until a restore (a hand-fed queue that was never restored would wait for it for ever).
    pub fn try_on_link(&self, ev: LinkEvent, now: u64) -> villa::Result<Vec<Outcome>> {
        self.hand(move |b, q, st| {
            let lost = LinkEvent::ends_link(&ev);
            let out = st.handle(b, q, Msg::Link(Box::new(ev)), now).outcomes;
            q.announce_link(lost);
            if st.answer_held {
                return Err(villa::Error::new(villa::Kind::Conflict, NOT_RESTORED));
            }
            Ok(out)
        })
    }

    /// The checks that ended and were not told yet, told to their callbacks and returned, then acknowledged.
    pub fn take_check_ends(&self) -> Vec<runstav::methods::runners::CheckEnded> {
        self.hand(|b, q, st| q.take_check_ends_in(b, st))
    }

    pub fn submit_on_owner(&self, s: Submit, now: u64) {
        self.hand(move |b, q, st| {
            q.submit_in(b, st, s, now);
            // as the owner's `Submit` arm asks
            st.wake = st.wake.or(super::wake::Wake::BOTH);
        })
    }

    pub fn set_disk_policy_on_owner(&self, f: super::disk::PolicyFn) {
        self.hand(move |_, q, st| q.set_disk_policy_in(st, f))
    }

    pub fn disk_reclaim_on_owner(
        &self,
        machine: &str,
        dry_run: bool,
    ) -> villa::Result<tokio::sync::oneshot::Receiver<Vec<forseti::disk::plan::Evict>>> {
        let machine = machine.to_string();
        self.hand(move |_, q, st| q.disk_reclaim_in(st, &machine, dry_run))
    }

    pub fn adopt_on_owner(&self, id: &str, own: Priority, now: u64) {
        let id = id.to_string();
        self.hand(move |b, q, st| q.adopt_in(b, st, &id, own, now))
    }

    pub fn serve_on_owner(&self, s: Submit, now: u64) -> villa::Result<()> {
        self.hand(move |b, q, st| q.serve_in(b, st, s, now))
    }

    pub fn ended_on_owner(&self, id: &str, e: Exited, now: u64) -> Option<End> {
        let id = id.to_string();
        self.hand(move |b, q, st| q.ended_in(b, st, &id, e, now))
    }

    pub fn release_on_owner(&self, id: &str) {
        let id = id.to_string();
        self.hand(move |b, q, st| q.release_in(b, st, &id))
    }

    pub fn stop_on_owner(&self, id: &str, by: &str, now: u64) -> villa::Result<Phase> {
        let (id, by) = (id.to_string(), by.to_string());
        self.hand(move |b, q, st| q.stop_in(b, st, &id, &by, now))
    }

    pub fn cloud_gone_on_owner(&self, runner: &str, now: u64) -> Vec<Outcome> {
        let runner = runner.to_string();
        self.hand(move |b, q, st| q.cloud_gone_in(b, st, &runner, now))
    }

    /// The store's restart at NOW over the jobs ALIVE says still run here.
    pub fn restart_on_owner(
        &self,
        alive: std::collections::HashSet<String>,
        now: u64,
    ) -> Vec<Outcome> {
        self.hand(move |b, q, st| q.restart_in(b, st, &|id| alive.contains(id), now))
    }

    pub fn restore_kept_on_owner(&self, k: Kept) {
        self.hand(move |_, q, st| q.restore_kept_in(st, k))
    }

    pub fn job_on_owner(&self, id: &str) -> Option<QJob> {
        let id = id.to_string();
        self.hand(move |_, q, st| q.job_in(st, &id))
    }

    pub fn row_on_owner(&self, id: &str) -> Option<Row> {
        let id = id.to_string();
        self.hand(move |_, q, st| q.row_in(st, &id))
    }

    pub fn spec_on_owner(&self, id: &str) -> Option<JobSpec> {
        let id = id.to_string();
        self.hand(move |_, q, st| q.spec_in(st, &id))
    }

    pub fn pins_on_owner(&self) -> Vec<String> {
        self.hand(|_, q, st| q.pins_in(st))
    }

    pub fn pin_artifact_on_owner(&self, id: &str, on: bool) -> villa::Result<bool> {
        let id = id.to_string();
        self.hand(move |_, q, st| q.pin_artifact_in(st, &id, on))
    }

    pub fn retire_on_owner(&self, paths: &[String]) -> u32 {
        let paths = paths.to_vec();
        self.hand(move |_, q, st| q.retire_in(st, &paths))
    }

    pub fn prefer_on_owner(&self, session: &str, to: Machine) -> villa::Result<String> {
        let session = session.to_string();
        self.hand(move |_, q, st| q.prefer_in(st, &session, to))
    }

    pub fn move_job_on_owner(&self, id: &str, to: Machine) -> villa::Result<Moved> {
        let id = id.to_string();
        self.hand(move |_, q, st| q.move_job_in(st, &id, to))
    }

    pub fn restart_on_on_owner(
        &self,
        id: &str,
        to: Machine,
        now: u64,
    ) -> villa::Result<Vec<Outcome>> {
        let id = id.to_string();
        self.hand(move |b, q, st| q.restart_on_in(b, st, &id, to, now))
    }

    pub fn runner_on_owner(&self, name: &str) -> Option<RunnerRow> {
        let name = name.to_string();
        self.hand(move |_, q, st| q.runner_in(st, &name))
    }

    pub fn has_runner_on_owner(&self, name: &str) -> bool {
        let name = name.to_string();
        self.hand(move |_, q, st| q.has_runner_in(st, &name))
    }

    pub fn add_runner_on_owner(&self, r: RemoteRunner, session: Session) {
        self.hand(move |_, q, st| q.add_runner_in(st, r, session))
    }

    pub fn set_runner_on_owner(&self, name: &str, trust: RunnerTrust, accept: Accept) -> bool {
        let name = name.to_string();
        self.hand(move |_, q, st| q.set_runner_in(st, &name, trust, accept))
    }

    pub fn session_on_owner(&self, name: &str) -> Option<Session> {
        let name = name.to_string();
        self.hand(move |_, q, st| q.session_in(st, &name))
    }

    pub fn set_session_on_owner(&self, name: &str, session: Session) -> bool {
        let name = name.to_string();
        self.hand(move |b, q, st| q.set_session_in(b, st, &name, session))
    }

    pub fn set_features_on_owner(&self, name: &str, features: Vec<String>) {
        let name = name.to_string();
        self.hand(move |_, q, st| q.set_features_in(st, &name, features))
    }

    pub fn set_enabled_on_owner(&self, name: &str, enabled: BTreeSet<(Feature, ProjectId)>) {
        let name = name.to_string();
        self.hand(move |_, q, st| q.set_enabled_in(st, &name, enabled))
    }

    pub fn runner_jobs_on_owner(&self, name: &str) -> u32 {
        let name = name.to_string();
        self.hand(move |_, q, st| q.runner_jobs_in(st, &name))
    }

    pub fn available_mib_on_owner(&self, name: &str) -> Option<u64> {
        let name = name.to_string();
        self.hand(move |_, q, st| q.available_mib_in(st, &name))
    }

    pub fn remove_runner_on_owner(&self, name: &str) -> villa::Result<()> {
        let name = name.to_string();
        self.hand(move |b, q, st| q.remove_runner_in(b, st, &name))
    }

    pub fn check_now_on_owner(&self, name: &str) {
        let name = name.to_string();
        self.hand(move |_, q, st| q.check_now_in(st, &name))
    }

    pub fn upgrade_done_on_owner(&self, name: &str) {
        let name = name.to_string();
        self.hand(move |_, q, st| q.upgrade_done_in(st, &name))
    }

    pub fn upgrade_drain_on_owner(
        &self,
        name: &str,
    ) -> tokio::sync::oneshot::Receiver<Result<(), Vec<String>>> {
        let name = name.to_string();
        self.hand(move |_, q, st| q.upgrade_drain_in(st, &name))
    }

    pub fn local_slots_on_owner(&self) -> (usize, usize) {
        self.hand(|b, q, st| q.local_slots_in(b, st))
    }

    pub fn set_allow_on_owner(
        &self,
        project: &ProjectId,
        class: &str,
        value: &str,
        on: bool,
    ) -> villa::Result<Vec<String>> {
        let (project, class, value) = (project.clone(), class.to_string(), value.to_string());
        self.hand(move |_, q, st| q.set_allow_in(st, &project, &class, &value, on))
    }

    pub fn set_local_feature_on_owner(
        &self,
        project: &ProjectId,
        feature: Feature,
        on: bool,
    ) -> BTreeSet<(Feature, ProjectId)> {
        let project = project.clone();
        self.hand(move |_, q, st| q.set_local_feature_in(st, &project, feature, on))
    }

    pub fn local_feature_on_owner(&self, project: &ProjectId, feature: Feature) -> bool {
        let project = project.clone();
        self.hand(move |_, q, st| q.local_feature_in(st, &project, feature))
    }

    pub fn check_needs_on_owner(&self, spec: &JobSpec) -> villa::Result<()> {
        let spec = spec.clone();
        self.hand(move |b, q, st| q.check_needs_in(b, st, &spec))
    }

    pub fn check_state_on_owner(
        &self,
        _b: &saman::Blocking,
        check: &str,
    ) -> Option<runstav::methods::runners::CheckState> {
        let name = check.to_string();
        let (later, jobs) = self.hand(move |_, q, st| q.check_state_in(st, &name));
        let found = match block(jb::answered(later)) {
            Ok(f) => f,
            Err(e) => panic!("the job store's writer did not answer: {}", e.message()),
        };
        let name = check.to_string();
        self.hand(move |b, q, st| q.check_state_from(b, st, &jobs, &name, found))
    }

    pub fn open_check_on_owner(
        &self,
        rec: super::checks::CheckRec,
        reused: BTreeMap<String, super::checks::JobEnd>,
    ) {
        self.hand(move |_, q, st| q.open_check_in(st, rec, reused))
    }

    pub fn reusable_on_owner(
        &self,
        id: &forseti::stage::StageId,
        tree_key: &str,
        files: &[(String, String)],
        fresh: bool,
        timing: bool,
    ) -> Option<(String, u64)> {
        let (id, tree_key, files) = (id.clone(), tree_key.to_string(), files.to_vec());
        let later =
            self.hand(move |_, q, st| q.reusable_in(st, &id, &tree_key, &files, fresh, timing));
        match block(jb::answered(later)) {
            Ok(r) => r,
            Err(e) => panic!("the job store's writer did not answer: {}", e.message()),
        }
    }

    pub fn switches_on_owner(
        &self,
        p: runstav::methods::runners::SwitchParams,
        now: u64,
    ) -> runstav::methods::runners::Switches {
        self.hand(move |_, q, st| q.switches_in(st, &p, now))
    }

    pub fn graph_on_owner(&self) -> super::graph::Graph {
        self.hand(move |_, q, st| q.graph_now_in(st))
    }

    pub fn graph_tick_on_owner(&self, now: u64) {
        self.hand(move |_, q, st| q.graph_tick_in(st, now))
    }

    pub fn wait_notices_on_owner(&self, now: u64) -> Vec<super::checks::Notice> {
        self.hand(move |_, q, st| q.wait_notices_in(st, now))
    }

    pub fn wait_lines_on_owner(&self, id: &str, now: u64) -> Vec<String> {
        let id = id.to_string();
        self.hand(move |_, q, st| {
            let hist = std::iter::once((id.clone(), st.store.events(&id))).collect();
            q.wait_lines_in(st, &id, now, &hist)
        })
    }

    pub fn machine_block_on_owner(&self, now: u64) -> Vec<runstav::methods::runners::MachineLine> {
        self.hand(move |b, q, st| q.machine_block_in(b, st, now))
    }

    pub fn artifact_lines_on_owner(
        &self,
        kind: Option<&str>,
    ) -> Vec<runstav::methods::runners::ArtifactLine> {
        let kind = kind.map(String::from);
        self.hand(move |_, q, st| q.artifact_lines_in(st, kind.as_deref()))
    }

    pub fn guard_stop_on_owner(&self, id: &str, why: &str, report: &std::path::Path) {
        let (id, why, report) = (id.to_owned(), why.to_owned(), report.to_owned());
        self.hand(move |_, q, st| q.guard_stop_in(st, &id, &why, &report))
    }

    pub fn set_guard_line_on_owner(&self, id: &str, line: Option<String>) {
        let id = id.to_owned();
        self.hand(move |_, q, st| q.set_guard_line_in(st, &id, line))
    }

    pub fn disk_view_on_owner(
        &self,
        machine: Option<&str>,
        now: u64,
    ) -> Vec<super::disk::DiskView> {
        let machine = machine.map(String::from);
        self.hand(move |_, q, st| q.disk_view_in(st, machine.as_deref(), now))
    }

    pub fn disk_pin_on_owner(&self, machine: &str, id: &str, on: bool) -> villa::Result<()> {
        let (machine, id) = (machine.to_string(), id.to_string());
        self.hand(move |_, q, st| q.disk_pin_in(st, &machine, &id, on))
    }

    pub fn take_keys_on_owner(
        &self,
        _b: &saman::Blocking,
        pairs: impl IntoIterator<Item = (String, secrecy::SecretString)>,
        now: u64,
    ) -> Vec<String> {
        let pairs: Vec<_> = pairs.into_iter().collect();
        self.hand(move |b, q, st| q.take_keys_in(b, st, pairs, now))
    }

    pub fn telemetry_watch_on_owner(
        &self,
        runner: &str,
        level: sleipnir::proto::telemetry::Level,
        ids: Vec<String>,
        every_ms: u64,
        sink: super::telemetry::Sink,
    ) -> villa::Result<u64> {
        let runner = runner.to_string();
        self.hand(move |_, q, st| q.telemetry_watch_in(st, &runner, level, ids, every_ms, sink))
    }

    pub fn telemetry_range_on_owner(
        &self,
        runner: &str,
        range: sleipnir::proto::telemetry::Range,
    ) -> villa::Result<tokio::sync::oneshot::Receiver<runstav::methods::runners::TelemetryHistory>>
    {
        let runner = runner.to_string();
        self.hand(move |_, q, st| q.telemetry_range_in(st, &runner, range))
    }

    /// F over the state, for a test that reads or sets what no method of the queue does.
    #[cfg(test)]
    pub(super) fn core<R: Send + 'static>(
        &self,
        f: impl FnOnce(&mut Core) -> R + Send + 'static,
    ) -> R {
        self.hand(move |_, _, st| f(st))
    }

    /// What this machine's ladder decided (LOOKED, made by the test: the real one reads the machine) at NOW, applied as a
    /// tick applies it; what it did to the jobs.
    #[cfg(test)]
    pub(super) fn local_ladder_on_owner(
        &self,
        looked: crate::runners::local::LocalLadder,
        now: u64,
    ) -> Ticked {
        self.hand(move |b, q, st| {
            let mut t = Ticked::default();
            q.apply_local_ladder(b, st, looked, now, &mut t);
            t
        })
    }

    /// The job store's writer takes no batch until the guard is dropped (a test holds it to look at an owner whose disk is
    /// slow).
    #[cfg(test)]
    pub(crate) fn pause_writer(&self, _b: &saman::Blocking) -> jb::writer::Pause {
        self.hand(|b, _, st| st.store.pause_writer(b))
    }

    /// The last batch the owner sent to the writer.
    #[cfg(test)]
    pub(super) fn writer_seq(&self) -> u64 {
        self.hand(|_, _, st| st.store.seq())
    }

    /// The last batch the writer acknowledged.
    #[cfg(test)]
    pub(super) fn writer_acked(&self) -> u64 {
        self.hand(|_, _, st| st.store.acked())
    }

    /// The owner's start count.
    #[cfg(test)]
    pub(super) fn owner_epoch(&self) -> u64 {
        self.hand(|_, _, st| st.store.epoch())
    }

    /// The next batch fails in the writer (a test of the commit's failure).
    #[cfg(test)]
    pub(super) fn fail_next_batch(&self) {
        self.hand(|_, _, st| st.store.fail_next_batch())
    }

    /// Everything sent so far is committed and what it set going is done: the reads the writer made answered, the owner's
    /// steps from them taken, the frames behind their acks sent (a few rounds: each round hands the owner what the
    /// writer made of the one before).
    /// The file work of each round is done too ([`Queue::files_idle`]), and the owner's steps from its answers taken.
    #[cfg(test)]
    pub(super) fn settle(&self, b: &saman::Blocking) {
        for _ in 0..3 {
            for _ in 0..3 {
                self.hand(|b, _, st| st.store.flush(b));
            }
            self.files_idle(b);
        }
        for _ in 0..3 {
            if self.held_effects() == 0 {
                return;
            }
            self.hand(|b, _, st| st.store.flush(b));
        }
    }

    /// Every piece of file work sent so far is done (what it sends the owner is in the mailbox).
    #[cfg(test)]
    pub(super) fn files_idle(&self, b2: &saman::Blocking) {
        let (tx, rx) = std::sync::mpsc::channel();
        self.files.run(Box::new(move |_b| {
            saman::delivered(tx.send(()), "the file thread's turn");
        }));
        saman::recv_timeout(b2, &rx, std::time::Duration::from_secs(10))
            .expect("the queue's file thread did not reach the test's turn within 10 s");
    }

    /// How many effects wait for an ack.
    #[cfg(test)]
    pub(super) fn held_effects(&self) -> usize {
        self.hand(|_, _, st| st.gate.len())
    }

    /// Runner NAME's bundle passed a check at AT, before the test (a runner recorded and proven).
    #[cfg(test)]
    pub(crate) fn proven(&self, name: &str, at: u64) {
        let name = name.to_string();
        self.hand(move |_, _, st| {
            let h = Health::Healthy { at };
            st.store.set_health(&name, Some(&h)).unwrap();
        })
    }

    /// Job ID's process started here (P: what the hub finds it by after a restart, and stops it by).
    pub fn launched_on_owner(&self, id: &str, p: jb::Proc) -> villa::Result<()> {
        let id = id.to_string();
        self.hand(move |_, q, st| q.launched_in(st, &id, p))
    }

    /// Job ID ended on RUNNER with VERDICT at NOW, as the store has it when a runner's `finished` frame came.
    #[cfg(test)]
    pub(crate) fn ended_on_runner(
        &self,
        id: &str,
        runner: &str,
        verdict: forseti::Verdict,
        now: u64,
    ) {
        self.ended_on_runner_with(id, runner, verdict, None, now)
    }

    /// [`Queue::ended_on_runner`] with the failure the runner's result gave.
    #[cfg(test)]
    pub(crate) fn ended_on_runner_with(
        &self,
        id: &str,
        runner: &str,
        verdict: forseti::Verdict,
        failure: Option<jb::Failure>,
        now: u64,
    ) {
        let (id, runner) = (id.to_string(), runner.to_string());
        self.hand(move |b, q, st| {
            q.ended_on_runner_in(
                b,
                st,
                &id,
                &runner,
                super::jobs::Ending { verdict, failure },
                now,
            )
        })
    }
}
