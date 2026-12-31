//! The front as the moved crates' host: `stjorn`'s [`Host`] and its ports (the sessions, the timeline, the edit
//! history, the jobs), `starf`'s host and `einherjar`'s (with its ports: the sessions' MCP sockets, the edit history),
//! so a `&Front` is a `&dyn Host` of each at every call; and `vaka`'s port to the runners queue. The jobs port is the
//! hub's runner (`leidangr`): no crate below the hub reaches it but through [`Jobs`].  `skyggna`'s host is the
//! debugger's (its work is in `debug_hub`).

use super::Front;
use crate::agents::session;
use crate::matrix_gate::{ActionCtx, Gate};
use einherjar::port::held;
use hattr::host::{Base, Boxed, Reader};
use leidangr::exec::feed::Delivery;
use leidangr::host::{Facts, HandlerSetting, Verdict};
use muninn::host::texts;
use runstav::methods::agents::{ById, DoParams, MoveParams, Snapshot, Started, Transcript};
use runstav::methods::exec::ExecDone;
use runstav::methods::search::ChainEntry;
use runstav::wire::Error;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock, Weak};
use stjorn::host::{
    AgentSession, Agents, BaseCommit, EndsGap, HeldBy, History, Host, JobEnds, Jobs, Projects,
    Recorded, Timeline,
};
use stofn::caller::Caller;
use stofn::origin::{HoldSource, Origin};

/// A front dropped without [`Front::end`] is a leak: its owners were never asked to end. The drop never blocks: it logs an
/// error and asks the hub to stop, and in tests (`cfg(test)`) it panics, unless the thread is already panicking.
impl Drop for Front {
    fn drop(&mut self) {
        if self.ended.load(std::sync::atomic::Ordering::SeqCst) {
            return;
        }
        tracing::error!("the front was dropped without `end()`: its owners were not ended");
        self.stop.ask(false);
        #[cfg(test)]
        if !std::thread::panicking() {
            panic!("the front was dropped without `end()`");
        }
    }
}

impl Base for Front {
    fn settings(&self) -> &Arc<hattr::Settings> {
        &self.settings
    }
}

impl Reader for Front {
    fn reads(&self) -> Arc<dyn hattr::reads::Reads> {
        self.settings.clone()
    }
    fn bus(&self) -> &straumr::Bus {
        self.bus.bus()
    }
    fn broadcast(&self, event: &str, data: Value) {
        Front::broadcast(self, event, data);
    }
}

impl Host for Front {
    fn writer(&self) -> &vitni::coord::Writer {
        &self.writer
    }
    fn editors(&self) -> &Arc<kall::editors::Editors> {
        &self.editors
    }
    fn dirs(&self) -> &OnceLock<stjorn::graph::StoreDirs> {
        &self.dirs
    }
    fn browser_nevers(&self) -> &kanna::nevers::Nevers {
        &self.browser_nevers
    }
    fn tools(&self) -> &Arc<verk::Coord> {
        &self.tools
    }
    fn orch(&self) -> &stjorn::orch::gates::Runs {
        &self.orch
    }
    fn queue(&self) -> &stjorn::orch::queue::Queue {
        &self.queue
    }
    fn groups(&self) -> &stjorn::orch::groups::Listed {
        &self.groups
    }
    fn runs(&self) -> &stjorn::runner::Runs {
        &self.core.runs
    }
    fn matrix(&self) -> &stjorn::matrix_gate::MatrixGate {
        &self.core.matrix
    }
    fn budgets(&self) -> &stjorn::budget::Budgets {
        &self.core.budgets
    }
    fn supervisor(&self) -> &stjorn::supervisor::Supervisor {
        &self.core.supervisor
    }
    fn briefs(&self) -> &stjorn::brief::Briefs {
        &self.core.briefs
    }
    fn manager(&self) -> &stjorn::manager::Managers {
        &self.core.manager
    }
    fn records(&self) -> &stjorn::records::Mirrors {
        &self.core.records
    }
    fn plugins(&self) -> &stjorn::plugins::Plugins {
        &self.core.plugins
    }
    fn predict(&self) -> &Arc<stjorn::runner::predict::Live> {
        &self.core.predict
    }
    fn huddles(&self) -> &Arc<stjorn::runner::huddle::Huddles> {
        &self.core.huddles
    }
    fn say(&self) -> &stjorn::say::Say {
        &self.core.say
    }
    fn outside(&self) -> &stjorn::outside::Bound {
        &self.core.outside
    }

    fn refresh_settings(&self) -> Boxed<'_, ()> {
        Box::pin(Front::refresh_settings(self))
    }
    fn follow_budget<'a>(&'a self, job: &'a str) -> Boxed<'a, ()> {
        Box::pin(self.gate.follow_budget(&self.core.budgets, job))
    }
    fn plugins_refresh(&self) {
        self.mcp.plugins_refresh();
    }
    fn outside_refresh(&self) {
        self.mcp.outside_refresh();
    }
    fn add_disk_source(&self, s: Arc<dyn forseti::disk::DiskSource>) -> Result<(), Error> {
        saman::lock(&self.disk_sources).push(s);
        Ok(())
    }
    fn start_sealed<'a>(
        &'a self,
        s: &'a stjorn::host::Sealed,
        p: runstav::methods::exec::StartParams,
    ) -> Boxed<'a, Result<runstav::methods::exec::Started, Error>> {
        Box::pin(self.runner_jobs.start_sealed(s, p))
    }

    fn agents(&self) -> &dyn Agents {
        self
    }
    fn timeline(&self) -> &dyn Timeline {
        self
    }
    fn history(&self) -> &dyn History {
        self
    }
    fn jobs(&self) -> &dyn Jobs {
        #[cfg(test)]
        if self
            .in_process_jobs
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            return &self.core;
        }
        &self.runner_jobs
    }
    fn projects(&self) -> &dyn Projects {
        self
    }
}

impl starf::host::Host for Front {
    fn timelines(&self) -> &starf::timeline::Timeline {
        &self.core.timeline
    }
    fn machines(&self) -> &starf::work::machines::Machines {
        &self.core.machines
    }
    fn asks(&self) -> &starf::work::asks::Asks {
        &self.core.asks
    }
    fn stamps(&self) -> &Arc<starf::work::conclusions::Stamps> {
        &self.core.stamps
    }
    fn presence(&self) -> &Arc<starf::work::presence::Live> {
        &self.core.presence
    }
    fn traces(&self) -> &Arc<starf::work::trace::Traces> {
        &self.core.traces
    }
    fn me(&self) -> Weak<dyn starf::host::Host> {
        match self.tool_hub.front.get() {
            Some(w) => w.clone(),
            None => Weak::<Front>::new(),
        }
    }
}

impl Front {
    /// This front as stjorn's host (for the calls that keep one: `Arc<dyn Host>`, `Weak<dyn Host>`).
    pub fn host(self: &Arc<Self>) -> Arc<dyn Host> {
        self.clone()
    }

    /// The ends of the hub's jobs from now on ([`JobEnds`], over the runner's events): the evidence watcher's and the
    /// wakes' subscription, taken before the jobs of an earlier hub are watched again.
    pub fn job_ends(&self) -> Box<dyn JobEnds> {
        Box::new(ServiceEnds(self.services.live().ends()))
    }
}

impl einherjar::host::Host for Front {
    fn deny_shared(&self) -> Option<norn::deny::SharedDeny> {
        self.search.deny_shared()
    }
    fn private_list<'a>(&'a self) -> Boxed<'a, Result<einherjar::rules::Listed, Error>> {
        Box::pin(async move {
            let list = self.search.deny_list().await?;
            let listed: einherjar::rules::Listed =
                Arc::new(move |b: &saman::Blocking, path: &Path| list.refusal(b, path));
            Ok(listed)
        })
    }
    fn why_private<'a>(&'a self, path: PathBuf) -> Boxed<'a, villa::Result<Option<String>>> {
        Box::pin(async move {
            let listed = self
                .search
                .refusals(vec![path.clone()])
                .await
                .map_err(|e| villa::Error::unavailable(e.message))?;
            let listed = listed.into_iter().next().flatten();
            crate::clock::blocking(move |b| norn::deny::why_private(b, &path, listed))
                .await
                .map_err(|e| villa::Error::unavailable(e.to_string()))
        })
    }
    fn unsaved_in_editor<'a>(&'a self, path: PathBuf) -> Boxed<'a, bool> {
        Box::pin(async move {
            match laekr::streams::service_of(self) {
                Some(svc) => svc.holds_unsaved(&path).await.unwrap_or(true),
                None => true,
            }
        })
    }
    fn overlay_holds<'a>(&'a self, key: &'a str, path: &'a Path) -> Boxed<'a, bool> {
        Box::pin(async move {
            let Some(svc) = laekr::streams::service_of(self) else {
                return false;
            };
            let key = key.to_owned();
            match svc.overlay_holds(path, move |k| k == key).await {
                Ok(held) => held,
                Err(e) => {
                    tracing::warn!(error = %e, "the overlay check of a write failed");
                    false
                }
            }
        })
    }
    fn agent_hub(&self) -> &einherjar::Hub {
        &self.core.agents
    }
    fn mcp(&self) -> &dyn einherjar::host::Mcp {
        &self.mcp
    }
    fn pair(&self) -> &Arc<einherjar::pair::door::Door> {
        &self.pair
    }
    fn follows(&self) -> &Arc<einherjar::follow::Follows> {
        &self.follows
    }
    fn shell_env(&self) -> &stofn::shell_env::ShellEnv {
        &self.shell_env
    }
    fn provider_key_envs(&self) -> Vec<String> {
        Front::provider_key_envs(self)
    }
    fn login_env(&self) -> einherjar::host::LoginState {
        let state = self.core.login_env.state();
        self.read_login_env();
        state
    }
    fn keyless(&self, providers: &[String]) -> Vec<String> {
        self.gate.keyless(providers)
    }
    fn hub_cell(&self) -> &Arc<einherjar::host::HubCell> {
        &self.tool_hub.cell
    }
    fn edit_history(&self) -> Option<Arc<dyn einherjar::history::EditHistory>> {
        // the sessions write into the streams only
        let svc = self.streams.get()?.clone();
        let streams = laekr::streams::Sessions::new(
            svc,
            // a session's tool call reaches the streams only while its process runs, so no row says "ended" here
            Arc::new(|_| false),
        );
        Some(Arc::new(crate::review::Histories::new(streams, self)))
    }
    fn watch_folder<'a>(&'a self, root: &'a Path, sid: &'a str) -> Boxed<'a, ()> {
        let session = HeldBy::Session(sid.to_owned());
        Box::pin(laekr::streams::tap::watch_folder(self, root, session))
    }
    fn finish_pending_reverts(&self) -> Boxed<'_, ()> {
        Box::pin(laekr::undo::revert::finish_pending(self))
    }
    fn register_gateway<'a>(
        &'a self,
        chain: Vec<(String, Option<String>)>,
        job: &'a str,
        agent: &'a str,
        scope: &'a runstav::methods::timeline::BudgetScope,
        sid: Option<&'a str>,
    ) -> Boxed<'a, Result<runstav::methods::gateway::Registration, Error>> {
        Box::pin(
            self.gate
                .register_session(chain, job, agent, scope, self, sid),
        )
    }
    fn unregister_gateway<'a>(&'a self, token: &'a str) -> Boxed<'a, Result<bool, Error>> {
        Box::pin(self.gate.unregister(token))
    }
    fn session_units(&self) -> einherjar::host::SessionUnits {
        einherjar::host::SessionUnits {
            systemd_user: leidangr::exec::unit::systemd_user,
            scope: leidangr::exec::unit::session_scope,
            unit_name: leidangr::exec::unit::session_unit_name,
        }
    }
    fn past(&self) -> &Arc<einherjar::past::History> {
        &self.core.past
    }
    fn past_disks(&self) -> urdr::disk::Disks {
        self.search.disks()
    }
    fn private<'a>(
        &'a self,
        paths: Vec<PathBuf>,
    ) -> Boxed<'a, villa::Result<Vec<runstav::methods::files::Privacy>>> {
        Box::pin(async move {
            crate::private::words(self, paths)
                .await
                .map_err(|e| villa::Error::unavailable(e.message))
        })
    }
}

impl einherjar::host::Mcp for crate::sessions::McpHandle {
    fn socket_of(&self, sid: &str) -> Option<PathBuf> {
        self.0.socket_of(sid)
    }
    fn search_socket_of(&self, sid: &str) -> Option<PathBuf> {
        self.0.search_socket_of(sid)
    }
    fn plugins_socket_of(&self, sid: &str) -> Option<PathBuf> {
        self.0.plugins_socket_of(sid)
    }
    fn open(
        &self,
        p: runstav::methods::mcp::SessionParams,
    ) -> Boxed<'_, Result<runstav::methods::mcp::SessionAnswer, Error>> {
        Box::pin(self.0.open(p))
    }
    fn close<'a>(&'a self, sid: &'a str) -> Boxed<'a, Result<bool, Error>> {
        Box::pin(self.0.close(sid))
    }
    fn manager_tools<'a>(&'a self, sid: &'a str) -> Boxed<'a, ()> {
        Box::pin(self.0.manager_tools(sid))
    }
    fn mark_before_tool(&self, sid: &str) {
        self.0.mark_before_tool(sid);
    }
    fn plugins_flag(&self, sid: &str) -> Arc<std::sync::atomic::AtomicBool> {
        self.0.plugins_flag(sid)
    }
    fn served(&self, sid: &str) -> einherjar::host::Served {
        self.0.served(sid)
    }
}

impl Agents for Front {
    fn changes(&self) -> tokio::sync::watch::Receiver<u64> {
        self.tool_hub.cell.watch_sessions()
    }
    fn find(&self, id: &str) -> Result<Arc<dyn AgentSession>, Error> {
        self.core.agents.find_process(id).map(held)
    }
    fn get(&self, id: &str) -> Result<Transcript, Error> {
        self.core.agents.get(id)
    }
    fn snapshots(&self) -> Vec<Snapshot> {
        self.core.agents.snapshots()
    }
    fn who(&self, sid: &str) -> Option<norn::matrix::Who> {
        self.core.agents.who(sid)
    }
    fn worktree(&self, sid: &str) -> Option<PathBuf> {
        self.core.agents.worktree(sid)
    }
    fn db(&self) -> Option<&urdr::Handle> {
        self.core.agents.db()
    }
    fn keep_delegation<'a>(
        &'a self,
        sid: &'a str,
        cells: String,
        at: f64,
    ) -> Boxed<'a, Result<(), String>> {
        Box::pin(async move {
            let Some(db) = self.core.agents.db() else {
                return Ok(());
            };
            einherjar::session::store::keep_delegation(db, sid, cells, at)
                .await
                .map_err(|e| e.to_string())
        })
    }
    fn live_sessions(&self) -> Vec<Arc<dyn AgentSession>> {
        self.core
            .agents
            .live_sessions()
            .into_iter()
            .map(held)
            .collect()
    }
    fn prompt(&self, id: &str, text: stjorn::cleared::Out, origin: Origin) -> Result<(), Error> {
        self.core.agents.prompt(id, text, origin)
    }
    fn kill<'a>(&'a self, id: &'a str) -> Boxed<'a, Result<bool, Error>> {
        Box::pin(self.core.agents.kill(id))
    }
    fn lift_budget(&self, id: &str, resume: bool) -> Result<bool, Error> {
        self.core.agents.lift_budget(id, resume)
    }
    fn observations(&self) -> Vec<stjorn::supervisor::Obs> {
        self.core.agents.observations()
    }
    fn mark_stalled(&self, id: &str) {
        self.core.agents.mark_stalled(id);
    }
    fn drop_pending(&self, id: &str, source: HoldSource) -> Result<(), Error> {
        self.core.agents.drop_pending(id, source)
    }
    fn cancel_after_tool(&self, id: &str, source: HoldSource) -> Result<(), Error> {
        self.core.agents.cancel_after_tool(id, source)
    }
    fn rows_changed(&self, ids: Vec<String>) {
        self.core.agents.list.changed(ids);
    }
    fn start<'a>(
        &'a self,
        p: runstav::methods::agents::StartParams,
        caller: &'a Caller,
    ) -> Boxed<'a, Result<Started, Error>> {
        Box::pin(self.core.agents.start(self, p, caller))
    }
    fn start_child<'a>(
        &'a self,
        p: runstav::methods::agents::StartParams,
        parent: &'a str,
        sid: &'a str,
    ) -> Boxed<'a, Result<Started, Error>> {
        Box::pin(self.core.agents.start_child(self, p, parent, sid))
    }
    fn do_op<'a>(&'a self, caller: &'a Caller, p: DoParams) -> Boxed<'a, Result<bool, Error>> {
        Box::pin(self.core.agents.do_op(caller, p))
    }
    fn stop<'a>(&'a self, caller: &'a Caller, p: ById) -> Boxed<'a, Result<bool, Error>> {
        let p = runstav::methods::agents::StopParams {
            id: p.id,
            turn: None,
        };
        Box::pin(session::stop(self, caller, p))
    }
    fn move_to<'a>(
        &'a self,
        caller: &'a Caller,
        p: MoveParams,
    ) -> Boxed<'a, Result<Started, Error>> {
        Box::pin(session::move_to(self, caller, p))
    }
    fn rotate<'a>(&'a self, sid: &'a str, first: stjorn::cleared::Draft) -> Boxed<'a, bool> {
        Box::pin(session::rotate(&self.core.agents, self, sid, first))
    }
    fn record_role<'a>(&'a self, sid: &'a str, role: &'a str) -> Boxed<'a, ()> {
        Box::pin(session::record_role(&self.core.agents, sid, role))
    }
    fn delete_row<'a>(&'a self, sid: &'a str) -> Boxed<'a, ()> {
        Box::pin(async move {
            if let Some(db) = self.core.agents.db() {
                session::delete_row(db, sid).await;
            }
        })
    }
    fn recorded(&self) -> Boxed<'_, Vec<Recorded>> {
        Box::pin(async move {
            let rows = session::recorded(&self.core.agents).await;
            rows.into_iter()
                .map(|(sid, worktree)| Recorded { sid, worktree })
                .collect()
        })
    }
}

impl Timeline for Front {
    fn session_finished(&self, sid: &str) {
        self.core.timeline.session_finished(sid);
        laekr::undo::revert::session_ended(self, sid);
    }
    fn wire_for(&self, s: norn::read::steps::Step) -> Boxed<'_, runstav::methods::timeline::Step> {
        Box::pin(self.core.timeline.wire_for_async(self, s))
    }
}

impl History for Front {
    fn merge_record<'a>(
        &'a self,
        _state: &'a Path,
        target: &'a Path,
        _source: &'a Path,
        old: Option<String>,
    ) -> Boxed<'a, ()> {
        Box::pin(laekr::streams::merged::record(self, target, old))
    }
    fn base_commits(
        &self,
        _state: PathBuf,
        trees: Vec<PathBuf>,
    ) -> Boxed<'static, Vec<BaseCommit>> {
        Box::pin(async move {
            crate::clock::blocking(move |b| {
                trees
                    .into_iter()
                    .filter_map(|t| {
                        let commit = laekr::snapshot::head_of(b, &t)?;
                        Some(BaseCommit {
                            tree: t.to_string_lossy().into_owned(),
                            commit,
                        })
                    })
                    .collect::<Vec<_>>()
            })
            .await
            .unwrap_or_default()
        })
    }
    fn newest_write<'a>(
        &'a self,
        tree: &'a Path,
        rel: &'a str,
        sid: &'a str,
    ) -> Boxed<'a, Option<i64>> {
        Box::pin(async move {
            let svc = laekr::streams::service_of(self)?;
            let branch = svc.repo_branch_at(tree).await?;
            let (rel, sid) = (rel.to_owned(), sid.to_owned());
            svc.call(move |b, st| laekr::streams::work::newest_write(b, st, &branch, &rel, &sid))
                .await
                .ok()?
                .ok()?
        })
    }
    fn edited_files<'a>(&'a self, sid: &'a str) -> Boxed<'a, Vec<String>> {
        Box::pin(async move {
            match crate::work::edits::edited(self, sid).await {
                Ok(Some(c)) => c.files.into_iter().map(|c| c.path).collect(),
                _ => Vec::new(),
            }
        })
    }
}

/// The service's job ends as the plan runner and the wakes read them ([`JobEnds`]): a gap (a new link of the service)
/// reads as a lag, so the reader catches up from the job store.
struct ServiceEnds(tokio::sync::broadcast::Receiver<crate::live_jobs::Told>);

impl JobEnds for ServiceEnds {
    fn next(&mut self) -> Boxed<'_, Result<ExecDone, EndsGap>> {
        Box::pin(async move {
            use tokio::sync::broadcast::error::RecvError;
            match self.0.recv().await {
                Ok(crate::live_jobs::Told::Done(d)) => Ok(d),
                Ok(crate::live_jobs::Told::Gap) => Err(EndsGap::Lagged(0)),
                Err(RecvError::Lagged(n)) => Err(EndsGap::Lagged(n)),
                Err(RecvError::Closed) => Err(EndsGap::Closed),
            }
        })
    }
}

/// The language servers' port ([`tulkr::host::Host`]).
impl tulkr::host::Host for Front {
    fn languages(&self) -> Arc<skald::builtin::Languages> {
        self.search.parsers().current().kinds().languages().clone()
    }

    fn sandbox(&self) -> Boxed<'_, Result<Arc<tulkr::host::Sandboxing>, String>> {
        Box::pin(async move {
            if let Some(found) = self.language_servers.sandbox.get() {
                return Ok(found.clone());
            }
            let found = crate::clock::blocking(|b| {
                let exe = std::env::current_exe()
                    .map_err(|e| format!("no path for the hub's binary: {e}"))?;
                let sandbox = gleipnir::Sandbox::detect(
                    b,
                    gleipnir::Tier::Full,
                    dromi::helper_at(&exe),
                    None,
                )
                .map_err(|r| r.message)?;
                let context = dromi::context(b, &runstav::paths::Env::process());
                Ok::<_, String>(tulkr::host::Sandboxing { sandbox, context })
            })
            .await
            .map_err(|e| e.to_string())??;
            Ok(self
                .language_servers
                .sandbox
                .get_or_init(|| Arc::new(found))
                .clone())
        })
    }
    fn trusted<'a>(&'a self, root: &'a Path) -> Boxed<'a, bool> {
        Box::pin(async move {
            let env = runstav::paths::Env::process();
            let Some(home) = env.vars.get(stig::HOME_VAR).cloned() else {
                return false;
            };
            let file = runstav::paths::state_dir(&env).join("trusted-folders.toml");
            let (cell, root) = (self.tool_hub.cell.clone(), root.to_path_buf());
            crate::clock::blocking(move |b| {
                cell.trust.trusts(b, &file, Path::new(&home), &root).trusted
            })
            .await
            .unwrap_or(false)
        })
    }
    fn refusals<'a>(
        &'a self,
        paths: Vec<PathBuf>,
    ) -> Boxed<'a, villa::Result<Vec<Option<String>>>> {
        Box::pin(async move {
            self.search
                .refusals(paths)
                .await
                .map_err(|e| villa::Error::unavailable(e.message))
        })
    }
    fn unwritable<'a>(
        &'a self,
        root: &'a Path,
        paths: Vec<PathBuf>,
    ) -> Boxed<'a, villa::Result<Vec<Option<String>>>> {
        Box::pin(async move {
            let root = root.to_path_buf();
            crate::clock::blocking(move |b| {
                paths
                    .iter()
                    .map(|path| unwritable(b, &root, path))
                    .collect()
            })
            .await
        })
    }
    fn deny_changes(&self) -> Option<tokio::sync::watch::Receiver<u64>> {
        self.search.deny_changes()
    }
    fn memory(&self) -> Boxed<'_, tulkr::host::Memory> {
        Box::pin(machine_memory())
    }
    fn server_dir<'a>(&'a self, root: &'a Path, id: &'a str) -> Boxed<'a, villa::Result<PathBuf>> {
        Box::pin(async move {
            let dir = runstav::paths::cache_dir(&runstav::paths::Env::process())
                .join("servers")
                .join(format!("{:016x}", skra::doc_id_of(root).0))
                .join(id);
            crate::clock::blocking(move |b| {
                runstav::paths::private_dir(b, &dir)
                    .map_err(|e| villa::Error::io(format!("{}: {e}", dir.display())))?;
                Ok(dir)
            })
            .await?
        })
    }
    fn home(&self) -> Option<PathBuf> {
        runstav::paths::Env::process()
            .vars
            .get(stig::HOME_VAR)
            .map(PathBuf::from)
    }
    fn texts<'a>(
        &'a self,
        root: &'a Path,
        _conn: u64,
        kind: tulkr::view::Kind,
    ) -> Boxed<'a, villa::Result<tulkr::host::Texts>> {
        Box::pin(async move {
            let mut lies = tulkr::host::Texts::default();
            // the hub has one person; the callers of these methods are that person, who has no overlay
            if kind != tulkr::view::Kind::Reads {
                return Ok(lies);
            }
            let editor = super::index::unsaved_texts(self, root).await?;
            for (rel, text) in editor.texts {
                match String::from_utf8(text.to_vec()) {
                    Ok(text) => {
                        lies.texts.insert(root.join(rel), text);
                    }
                    Err(_) => lies.unknown.push(root.join(rel)),
                }
            }
            lies.unknown
                .extend(editor.unknown.into_iter().map(|(rel, _)| root.join(rel)));
            Ok(lies)
        })
    }
}

/// Why a change of several files of the project ROOT does not write PATH: the file is outside it (also by a link), or
/// the project's rules leave it out (generated, ignored by git, a secret, over the size that is read).
fn unwritable(b: &saman::Blocking, root: &Path, path: &Path) -> Option<String> {
    let real = |p: &Path| eitri::fs::canonicalize(b, p);
    let (Ok(root), Ok(real)) = (real(root), real(path)) else {
        return Some("it is not there".into());
    };
    let Some(rel) = real.strip_prefix(&root).ok().and_then(Path::to_str) else {
        return Some("it is outside the project".into());
    };
    // only a repository says what is generated or ignored
    let has_git = |a: &Path| eitri::fs::exists(b, a.join(".git")).unwrap_or(true);
    if !root.ancestors().any(has_git) {
        return None;
    }
    let allow = |_: &saman::Blocking, _: &str| true;
    match hrafn::files::why(b, &root, &hrafn::GitCli, &Default::default(), &allow, rel) {
        Ok(d) if d.verdict == hrafn::rules::Verdict::Ignored => Some(format!(
            "the project leaves it out ({})",
            d.rule.unwrap_or_else(|| "a rule".into())
        )),
        Ok(_) => None,
        Err(e) => Some(format!("the project's rules cannot be read: {e}")),
    }
}

/// The memory of this machine. Where the hub cannot read it, no server is refused for it.
async fn machine_memory() -> tulkr::host::Memory {
    #[cfg(target_os = "linux")]
    {
        let read = crate::clock::blocking(|b| {
            eitri::read_string(b, Path::new("/proc/meminfo"), eitri::SMALL_FILE)
        })
        .await;
        if let Ok(Ok(text)) = read {
            let mem = jord::linux::probe::parse_meminfo(&text);
            return tulkr::host::Memory {
                total: mem.total_mib,
                free: mem.available_mib,
            };
        }
    }
    tulkr::host::Memory {
        total: 0,
        free: u64::MAX,
    }
}

/// The edit history's port ([`laekr::host::Host`]).
impl laekr::host::Shown for Front {
    fn privacy_below<'a>(
        &'a self,
        root: PathBuf,
        paths: Vec<PathBuf>,
    ) -> Boxed<'a, villa::Result<Vec<runstav::methods::files::Privacy>>> {
        Box::pin(async move {
            crate::private::words_below(self, paths, Some(root))
                .await
                .map_err(|e| villa::Error::unavailable(e.message))
        })
    }
    fn privacy<'a>(
        &'a self,
        paths: Vec<PathBuf>,
    ) -> Boxed<'a, villa::Result<Vec<runstav::methods::files::Privacy>>> {
        Box::pin(async move {
            crate::private::words(self, paths)
                .await
                .map_err(|e| villa::Error::unavailable(e.message))
        })
    }
}

impl laekr::host::Host for Front {
    fn operations<'a>(&'a self) -> Boxed<'a, villa::Result<Arc<laekr::ops::Ops>>> {
        Box::pin(crate::review::operations(self))
    }
    fn streams(&self) -> &laekr::streams::Hub {
        &self.streams
    }
    fn reverts(&self) -> &laekr::undo::revert::Reverts {
        &self.core.reverts
    }
    fn followed(&self) -> &laekr::streams::tap::Followed {
        &self.core.followed
    }
    fn parser_set(&self) -> Arc<hrafn::chunk::ParserSet> {
        self.search.parsers().current()
    }
    fn seen<'a>(&'a self, key: String) -> Boxed<'a, villa::Result<Vec<hefill::ledger::Sent>>> {
        Box::pin(async move {
            let Some(db) = self.gate.runtime_db() else {
                return Ok(Vec::new());
            };
            db.read(move |c| hefill::seen::ledger_of(c, &key))
                .await
                .map_err(|e| villa::Error::invalid(format!("the seen ledger: {e}")))
        })
    }
    fn refusals<'a>(
        &'a self,
        paths: Vec<std::path::PathBuf>,
    ) -> Boxed<'a, villa::Result<laekr::host::Refusals>> {
        Box::pin(async move {
            self.search
                .refusals(paths)
                .await
                .map_err(|e| villa::Error::unavailable(e.message))
        })
    }
    fn agent_refusals<'a>(
        &'a self,
        paths: Vec<std::path::PathBuf>,
    ) -> Boxed<'a, villa::Result<laekr::host::Refusals>> {
        Box::pin(async move {
            self.search
                .agent_refusals(paths)
                .await
                .map_err(|e| villa::Error::unavailable(e.message))
        })
    }
    fn deny_changes(&self) -> Option<tokio::sync::watch::Receiver<u64>> {
        self.search.deny_changes()
    }
    fn server_here<'a>(
        &'a self,
        root: &'a Path,
        path: &'a Path,
    ) -> Boxed<'a, Result<String, String>> {
        Box::pin(crate::language_servers::here(self, root, path))
    }
    fn server_ask<'a>(
        &'a self,
        ask: laekr::host::ServerAsk,
    ) -> Boxed<'a, villa::Result<laekr::host::ServerSaid>> {
        Box::pin(crate::language_servers::for_agent(self, ask))
    }
    fn editor_unsaved<'a>(
        &'a self,
        root: &'a Path,
    ) -> Boxed<'a, villa::Result<muninn::host::EditorTexts>> {
        Box::pin(super::index::unsaved_texts(self, root))
    }
    fn remotes(&self) -> &laekr::git_actions::Remotes {
        &self.core.git
    }
    fn send_to(&self, conn: u64, event: &str, data: Value) -> bool {
        Front::send_to(self, conn, event, data)
    }
    fn disks(&self) -> urdr::disk::Disks {
        self.search.disks()
    }
}

impl muninn::host::WhichProject for Front {
    fn which_project<'a>(
        &'a self,
        folder: &'a Path,
    ) -> Boxed<'a, Result<muninn::host::ProjectIs, muninn::host::Unknown>> {
        Box::pin(async move { self.door().which_project(folder).await })
    }
}

/// The search service's port ([`muninn::host::Host`]).
impl muninn::host::Host for Front {
    fn project_moved(
        &self,
        id: &str,
        m: muninn::host::ProjectMove,
    ) -> Boxed<'static, Result<Option<u64>, String>> {
        // now, not when the answer is awaited: the steps of a project count in the order of the calls
        let opened = matches!(m, muninn::host::ProjectMove::Opened { .. });
        let answer = self.opens.moved(id, m).map_err(|why| why.to_string());
        if opened && answer.is_ok() {
            // the search works: the projects that ended it before are the fault of their own
            self.services.progress(runstav::service::Service::Index);
        }
        Box::pin(std::future::ready(answer))
    }
    fn settings_of<'a>(&'a self, at: &'a Path) -> Boxed<'a, villa::Result<Vec<String>>> {
        Box::pin(async move {
            let who = self.door().identify(at).await?;
            self.settings.files_read(who).await
        })
    }
    fn is_touched<'a>(&'a self, root: &'a Path) -> Boxed<'a, bool> {
        let git = self.core.runs.git();
        Box::pin(async move { git.is_touched(root).await.unwrap_or(true) })
    }
    fn commit_links(
        &self,
        shas: Vec<String>,
    ) -> Boxed<'_, std::collections::HashMap<String, muninn::search::history::graph::CommitLinks>>
    {
        Box::pin(async move {
            let links = self.work_db.read(move |c| match c {
                Some(c) => muninn::search::history::graph::links(c, &shas),
                None => Ok(std::collections::HashMap::new()),
            });
            // a hit stands without them: a read that fails gives none
            links.await.unwrap_or_default()
        })
    }
    fn providers(
        &self,
        chain: Vec<hattr::providers::ChainStep>,
    ) -> Boxed<'_, muninn::host::Providers> {
        Box::pin(async move {
            let vectors_stamp = self.gate.vectors_stamp();
            muninn::host::Providers {
                embedders: self.gate.embedders(&chain),
                vectors: self.gate.vectors(),
                vectors_stamp,
            }
        })
    }
    fn spent<'a>(&'a self, job: &'a str) -> Boxed<'a, Result<f64, String>> {
        Box::pin(async move { self.gate.ledger().spent(job).await })
    }
    fn record_spend(&self, row: bifrost::engine::SpendRow) -> Boxed<'_, ()> {
        Box::pin(async move { self.gate.ledger().record(row).await })
    }
    fn put_settings(&self, rows: Vec<hattr::overrides::Override>) -> Boxed<'_, Result<(), Error>> {
        Box::pin(async move {
            let mut list = self.settings.global_overrides();
            list.retain(|had| rows.iter().all(|row| row.name != had.name));
            list.extend(rows);
            self.settings.set_overrides(None, list).await.map(|_| ())
        })
    }
    fn overlay_texts<'a>(
        &'a self,
        session: &'a str,
        root: &'a Path,
        known: Vec<texts::TextHash>,
    ) -> Boxed<'a, villa::Result<Vec<texts::HeldText>>> {
        Box::pin(async move {
            let held = super::index::overlay_texts(self, session, root).await?;
            texts::tell(held, known).await
        })
    }
    fn overlay_paths<'a>(
        &'a self,
        session: &'a str,
        root: &'a Path,
    ) -> Boxed<'a, villa::Result<Vec<String>>> {
        Box::pin(async move {
            let held = super::index::overlay_texts(self, session, root).await?;
            Ok(held.into_iter().map(|(path, _)| path).collect())
        })
    }
    fn unsaved_texts<'a>(
        &'a self,
        root: &'a Path,
        known: Vec<texts::TextHash>,
    ) -> Boxed<'a, villa::Result<texts::EditorHeld>> {
        Box::pin(async move {
            let muninn::host::EditorTexts {
                texts: held,
                unplaced,
                unknown,
            } = super::index::unsaved_texts(self, root).await?;
            let held = held
                .into_iter()
                .map(|(path, text)| (path, hrafn::aside::Body::Text(text)));
            Ok(texts::EditorHeld {
                texts: texts::tell(held.collect(), known).await?,
                unplaced,
                unknown,
            })
        })
    }
    fn file_anchors(&self) -> Boxed<'_, villa::Result<Option<muninn::host::Anchored>>> {
        Box::pin(async move {
            let db = self.tools().db();
            let live = stjorn::records::mirror::live(db).await?;
            let Ok(folder) = stjorn::records::memories::memory_root(&live, None) else {
                return Ok(None);
            };
            let anchors = db
                .read(|c| Ok(norn::write::memory::anchors::anchored(c)?))
                .await
                .map_err(|e| villa::Error::internal(e.to_string()))?;
            Ok(Some(muninn::host::Anchored { folder, anchors }))
        })
    }
    fn settle_anchors(
        &self,
        verdicts: Vec<norn::write::memory::anchors::Verdict>,
    ) -> Boxed<'_, villa::Result<()>> {
        Box::pin(async move {
            let meta =
                urdr::graph::TxMeta::new("hub", urdr::graph::Class::System, "memory/anchors");
            self.tools()
                .db()
                .write(meta, move |tx| {
                    Ok(norn::write::memory::anchors::settle(tx, &verdicts)?)
                })
                .await
                .map_err(|e| villa::Error::internal(e.to_string()))
        })
    }
    fn chain_moved(&self, retry: bool) -> Boxed<'_, ()> {
        let entities = self.search.entities();
        if retry {
            entities.retry_now();
        } else {
            entities.moved();
        }
        Box::pin(std::future::ready(()))
    }
    fn chain_entries(&self) -> Boxed<'_, Result<Vec<ChainEntry>, Error>> {
        Box::pin(std::future::ready(Ok(self.search.entities().entries())))
    }
    fn packs_loaded(&self) -> Boxed<'_, Result<(), Error>> {
        Box::pin(self.search.load_parsers())
    }
}

/// The runners queue as the dump of `debug stacks` reads it (`vaka`'s port). The queue and not the front, so that the dump
/// takes nothing of the front's.
pub(crate) struct DumpedQueue(pub(crate) Arc<leidangr::runners::queue::Queue>);

impl vaka::host::QueueDump for DumpedQueue {
    fn owner_report(&self) -> saman::owner::ReportNow {
        self.0.owner_report()
    }

    fn owner_kinds(&self) -> String {
        self.0.owner_kinds()
    }

    fn recent_frames(&self) -> Vec<String> {
        self.0.recent_frames()
    }
}

impl hlid::host::Host for Front {
    fn gate(&self) -> &hlid::gateway::Gate {
        &self.gate
    }
    fn is_live(&self, sid: &str) -> bool {
        self.mcp.is_live(sid)
    }
    fn session_socket<'a>(
        &'a self,
        sid: &'a str,
        serve: hlid::host::Serve,
    ) -> Boxed<'a, Result<PathBuf, Error>> {
        Box::pin(self.mcp.gateway_socket(sid, move |listener, cancel| {
            self.mcp.serve("gateway", serve(listener, cancel));
        }))
    }
    fn tool_results_cleared<'a>(&'a self, sid: &'a str) -> Boxed<'a, ()> {
        Box::pin(async move {
            crate::workbench::tool_results_cleared(&self.mcp, sid).await;
            // the session's turn core counts the clear cycles; a session with no process has none to count
            if let Ok(s) = self.core.agents.find_process(sid) {
                s.tool_results_cleared();
            }
        })
    }
    fn context_input(&self, sid: &str, tokens: u64, trigger: u32) {
        if let Ok(s) = self.core.agents.find_process(sid) {
            s.context_input(tokens, trigger);
        }
    }
}

/// The debugger's view of the edit history (`skyggna`'s port): the folder's branch, and the agent steps of its trunk.
/// The service and not the front, so that a bisect's reads on a blocking thread take nothing of the front's.
pub(crate) struct Steps(pub(crate) Option<Arc<laekr::streams::Service>>);

impl skyggna::host::History for Steps {
    fn branch(&self, b: &saman::Blocking, root: &Path) -> Option<String> {
        laekr::streams::sessions::head_branch(b, root)
    }

    fn steps(
        &self,
        b: &saman::Blocking,
        root: &Path,
        branch: &str,
        after: Option<usize>,
        since: f64,
    ) -> villa::Result<Vec<skyggna::host::AgentStep>> {
        let Some(svc) = &self.0 else {
            return Ok(Vec::new());
        };
        let branch = laekr::streams::sessions::repo_branch(b, root, branch);
        svc.call_sync(b, move |b, st| {
            let s = st.trunk(&branch)?;
            let events = st.events(b, s, None, &skra::Version::default())?;
            let mut v = Vec::new();
            for take in st.takes(b, s)? {
                let Some(session) = take.cause.session.clone() else {
                    continue;
                };
                if after.is_some_and(|a| take.index <= a) {
                    continue;
                }
                let at = events
                    .get(take.index)
                    .map_or(0.0, |e| e.time_ms as f64 / 1000.0);
                if at <= since {
                    continue;
                }
                let version = st.version_at(b, s, take.index + take.count)?;
                let mut texts = Vec::new();
                // a path that is not in the step's texts keeps what the base tree has
                let walk = st.walk(b, s)?;
                for (path, why) in &walk.left_out {
                    tracing::info!(path = %path.display(), "agent steps leave a file out: {why}");
                }
                for (path, doc) in walk.files {
                    let d = st.doc_at(b, s, doc, &version)?;
                    if d.exists {
                        texts.push((
                            path.to_string_lossy().into_owned(),
                            d.text.into_iter().collect::<String>(),
                        ));
                    }
                }
                v.push(skyggna::host::AgentStep {
                    index: take.index,
                    at,
                    session,
                    step: take.cause.step.clone(),
                    decision: take.cause.decision.clone(),
                    texts,
                });
            }
            Ok(v)
        })?
    }
}

impl skyggna::host::Host for Front {
    fn debug(&self) -> &skyggna::wire::Hub {
        &self.debug
    }
    fn deny(&self) -> Option<norn::deny::SharedDeny> {
        self.search.deny_shared()
    }
    fn same_project<'a>(&'a self, sid: &'a str, root: &'a str) -> Boxed<'a, bool> {
        Box::pin(crate::debug_hub::same_project(self, sid, root))
    }
    fn trusted<'a>(&'a self, root: &'a Path) -> Boxed<'a, bool> {
        // the one answer of the trusted folders, as a language server's start gets it
        tulkr::host::Host::trusted(self, root)
    }
    fn gate<'a>(
        &'a self,
        sid: &'a str,
        op: &'static str,
        action: runstav::methods::matrix::Action,
        args: &'a Value,
    ) -> Boxed<'a, villa::Result<()>> {
        Box::pin(crate::debug_hub::gate(self, sid, op, action, args))
    }
    fn sink(&self) -> Arc<dyn kall::Sink> {
        self.editors.clone()
    }
    fn shell_env(&self) -> &stofn::shell_env::ShellEnv {
        &self.shell_env
    }
    fn tree(&self) -> &saman::tree::Tree {
        &self.tree
    }
    fn parsers(&self) -> Arc<hrafn::chunk::Parsers> {
        self.search.parsers()
    }
    fn writer(&self) -> vitni::coord::Writer {
        self.writer.clone()
    }
    fn store_open(&self) -> bool {
        self.dirs.get().is_some()
    }
    fn checkpoints(&self) -> Option<eykt::snapshot::Checkpoints> {
        self.dirs.get().map(|d| d.checkpoints.clone())
    }
    fn task_of(&self, root: &str) -> Option<String> {
        self.core
            .agents
            .snapshots()
            .into_iter()
            .find(|s| s.cwd.as_deref() == Some(root))
            .and_then(|s| s.task)
    }
    fn terminals(&self) -> Arc<dyn skyggna::Terminals> {
        Arc::new(crate::debug_hub::TermDoor {
            terms: self.core.terms.clone(),
            base: self.shell_env.vars_os(),
        })
    }
    fn sealed_start<'a>(
        &'a self,
        job: skyggna::host::SealedSpec,
    ) -> Boxed<'a, villa::Result<skyggna::host::SealedJob>> {
        Box::pin(crate::debug_hub::sealed_start(self, job))
    }
    fn job_stop<'a>(&'a self, id: &'a str) -> Boxed<'a, ()> {
        Box::pin(async move {
            annall::done(self.jobs().stop(id).await, "debug_hub");
        })
    }
    fn debug_job<'a>(
        &'a self,
        caller: &'a stofn::caller::Caller,
        ask: skyggna::host::DebugJobAsk,
    ) -> Boxed<'a, villa::Result<String>> {
        Box::pin(self.runner_jobs.start_debug(caller, ask))
    }
    fn history(&self) -> Arc<dyn skyggna::host::History> {
        Arc::new(Steps(laekr::streams::service_of(self)))
    }
    fn mirror_lines<'a>(&'a self, path: &'a str) -> Boxed<'a, Option<skyggna::marks::Lines>> {
        Box::pin(crate::editor::mirror_lines(self, path))
    }
    fn debug_seen<'a>(&'a self, roots: Vec<String>) -> Boxed<'a, ()> {
        Box::pin(self.mcp.debug_seen(roots))
    }
}

/// The events' way to the editor connections, for a feed of the jobs.
struct EditorTell(Arc<kall::editors::Editors>);

impl leidangr::host::Tell for EditorTell {
    fn tell(&self, conn: u64, event: &str, data: Value, lossy: bool) -> Delivery {
        if !lossy {
            return if self.0.send_to(conn, event, data) {
                Delivery::Sent
            } else {
                Delivery::Gone
            };
        }
        match self.0.send_to_lossy(conn, event, data) {
            kall::Delivery::Sent => Delivery::Sent,
            kall::Delivery::Dropped => Delivery::Backed,
            kall::Delivery::Gone => Delivery::Gone,
        }
    }
}

/// The jobs' handlers' rows: the hub decides here, the handlers ask.
impl leidangr::host::Host for Front {
    type Call = crate::call::Call;

    fn exec(&self) -> &leidangr::exec::Runner {
        &self.core.exec
    }

    fn job_keys(&self) -> &Arc<leidangr::runners::keys::Keys> {
        &self.core.job_keys
    }

    fn local_day(&self, secs: u64) -> i64 {
        crate::backup_timer::local(secs).day
    }

    fn worktree<'a>(&'a self, call: &'a Self::Call) -> Boxed<'a, villa::Result<Option<PathBuf>>> {
        Box::pin(async move {
            let c = call.caller()?;
            Ok(c.sid
                .as_deref()
                .and_then(|sid| self.core.agents.worktree(sid)))
        })
    }

    fn judge<'a>(
        &'a self,
        call: &'a Self::Call,
        action: norn::matrix::Action,
        facts: Facts,
    ) -> Boxed<'a, villa::Result<Verdict>> {
        Box::pin(async move {
            let c = call.caller()?;
            let Some(sid) = c.sid.as_deref() else {
                // an agent's class with no session id is never the user's; with no one to name it is refused
                return Ok(if matches!(c.class, runstav::registry::Class::Agent) {
                    Verdict::Never {
                        why: format!(
                            "{}: a connection with no session cannot name who asks",
                            action.id()
                        ),
                    }
                } else {
                    Verdict::Allow {
                        who: leidangr::runners::queue::USER.to_string(),
                    }
                });
            };
            let who = self.core.agents.who(sid).unwrap_or(norn::matrix::Who {
                role: Some(runstav::methods::matrix::Role::Worker),
                ..Default::default()
            });
            let name = crate::runners::controls::who_text(who.agent.as_deref(), sid);
            let mut ctx = ActionCtx::of_session(&self.core.runs.scopes(), sid);
            if facts.command.is_some() || !facts.paths.is_empty() {
                let paths: Vec<_> = facts.paths.iter().map(|p| p.to_string_lossy()).collect();
                ctx.facts = serde_json::from_value(
                    serde_json::json!({"command": facts.command, "paths": paths}),
                )
                .unwrap_or_default();
                // the card's row keeps no text that nobody judged: the job's folder is where its words name files
                let texts: Vec<String> = facts
                    .command
                    .iter()
                    .cloned()
                    .chain(paths.iter().map(|p| p.to_string()))
                    .collect();
                ctx.question = (!facts.question.is_empty())
                    .then(|| (facts.question.clone(), facts.start.clone()));
                ctx.hidden = match facts.paths.first() {
                    Some(root) => einherjar::names_private_file(self, root.clone(), texts).await,
                    None => true,
                };
            }
            Ok(
                match self
                    .core
                    .matrix
                    .decide(&self.settings, &self.writer, who, action, ctx)
                    .await
                {
                    Gate::Allow => Verdict::Allow { who: name },
                    Gate::Never(why) => Verdict::Never { why },
                    Gate::Ask(card) => Verdict::Ask {
                        card: card.to_string(),
                    },
                },
            )
        })
    }

    fn keys_protected(&self) -> Boxed<'_, villa::Result<Result<(), Error>>> {
        Box::pin(async move { Ok(self.gate.protects_keys()) })
    }

    fn key_env_names(&self) -> Boxed<'_, villa::Result<Vec<String>>> {
        Box::pin(async move { Ok(self.provider_key_envs()) })
    }

    fn push_refusal<'a>(&'a self, argv: &'a [String]) -> Boxed<'a, villa::Result<Option<String>>> {
        Box::pin(async move {
            Ok((crate::orch::push::parse(&argv.join(" ")) != crate::orch::push::Parsed::NotPush)
                .then(|| {
                    "argv: a job never pushes; push from your shell tool, where the push gate judges each ref it sends"
                        .to_string()
                }))
        })
    }

    fn project_names<'a>(&'a self, cwd: &'a Path) -> Boxed<'a, villa::Result<Vec<String>>> {
        Box::pin(Front::project_names(self, cwd))
    }

    fn setting<'a>(
        &'a self,
        projects: &'a [String],
        key: HandlerSetting,
    ) -> Boxed<'a, villa::Result<Option<Value>>> {
        Box::pin(async move {
            let name = key.key();
            Ok(projects
                .iter()
                .find_map(|pr| {
                    self.settings
                        .effective(name, Some(pr))
                        .filter(|(_, seen)| *seen)
                })
                .or_else(|| self.settings.effective(name, None))
                .map(|(v, _)| v))
        })
    }

    fn local_send_mode<'a>(&'a self, at: &'a Path) -> Boxed<'a, villa::Result<Option<Value>>> {
        Box::pin(async move {
            let (settings, at) = (self.settings.clone(), at.to_path_buf());
            Ok(crate::clock::blocking(move |b| {
                settings.project_local_value(b, &at, "runners.send")
            })
            .await
            .ok()
            .flatten())
        })
    }

    fn set_send_mode<'a>(
        &'a self,
        call: &'a Self::Call,
        folders: Vec<PathBuf>,
        mode: String,
    ) -> Boxed<'a, villa::Result<Result<String, Error>>> {
        Box::pin(async move {
            let action = norn::matrix::Action::JobSendMode;
            let by = match self.judge(call, action, Facts::default()).await? {
                Verdict::Allow { who } => who,
                refused => return Ok(Err(crate::runners::controls::refusal(action, refused))),
            };
            let settings = self.settings.clone();
            let value = serde_json::json!(mode);
            let written = crate::clock::blocking(move |b| {
                let mut last =
                    villa::Error::refused("no checkout of the project is known on this machine");
                for root in folders {
                    match settings.set_project_local_for_root(
                        b,
                        &root,
                        "runners.send",
                        value.clone(),
                    ) {
                        Ok(()) => return Ok(()),
                        Err(e) => last = e,
                    }
                }
                Err(last)
            })
            .await
            .map_err(|e| villa::Error::internal(e.to_string()))?;
            if let Err(e) = written {
                return Ok(Err(Error::new(
                    runstav::wire::ErrorCode::InvalidParams,
                    e.message().to_string(),
                )
                .with_path("project")));
            }
            // the project's jobs that wait already go by the new mode
            Ok(Ok(by))
        })
    }

    fn checks_shown(&self) -> Boxed<'_, villa::Result<usize>> {
        Box::pin(
            async move { Ok(self.settings.current().loaded.values.jobs_checks_shown as usize) },
        )
    }

    fn container_caps(&self) -> Boxed<'_, villa::Result<jord::linux::podman::Caps>> {
        Box::pin(async move {
            Ok(hattr::containers::caps(
                &self.settings.current().loaded.values,
            ))
        })
    }

    fn key_audit(&self) -> Boxed<'_, villa::Result<Vec<runstav::methods::runners::AuditRow>>> {
        Box::pin(leidangr::runners::keys::graph_audit(&self.writer.db))
    }

    fn teller(&self) -> Arc<dyn leidangr::host::Tell> {
        Arc::new(EditorTell(self.editors.clone()))
    }

    #[cfg(all(unix, not(target_os = "android")))]
    fn registry(&self) -> Option<Arc<leidangr::runners::registry::Registry>> {
        self.core.runners.get()
    }

    fn runners_changed(
        &self,
        runners: Vec<runstav::methods::runners::Runner>,
    ) -> Boxed<'_, villa::Result<()>> {
        Box::pin(async move {
            crate::runners::methods::publish(self, &runners);
            Ok(())
        })
    }

    fn runners_cursor(&self) -> Boxed<'_, villa::Result<straumr::Cursor>> {
        Box::pin(async move { Ok(self.bus.runners.cursor()) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::live_jobs::Told;
    use runstav::methods::exec::{ExecStatus, ExecSummary};

    fn done(id: &str) -> ExecDone {
        ExecDone {
            id: id.into(),
            session: Some("s1".into()),
            status: ExecStatus::Done,
            exit: Some(0),
            summary: ExecSummary {
                exit: Some(0),
                failing: vec![],
                lines: vec![],
                log: "/state/exec/x/log".into(),
            },
        }
    }

    /// The ends port gives each end in order; a gap of the service's link and a lag are told as a lag, and the end of
    /// the service's follower closes it.
    #[test]
    fn the_ends_are_the_ends_of_the_service_and_a_gap_or_a_lag_is_said() {
        saman::block_on_current(async move {
            let (tx, rx) = tokio::sync::broadcast::channel(2);
            let mut ends = ServiceEnds(rx);
            tx.send(Told::Gap).unwrap();
            tx.send(Told::Done(done("a"))).unwrap();
            assert_eq!(ends.next().await.map(|d| d.id), Err(EndsGap::Lagged(0)));
            assert_eq!(ends.next().await.map(|d| d.id), Ok("a".to_string()));
            // three ends into a channel of two: the oldest is dropped
            for id in ["b", "c", "d"] {
                tx.send(Told::Done(done(id))).unwrap();
            }
            assert_eq!(ends.next().await.map(|d| d.id), Err(EndsGap::Lagged(1)));
            assert_eq!(ends.next().await.map(|d| d.id), Ok("c".to_string()));
            assert_eq!(ends.next().await.map(|d| d.id), Ok("d".to_string()));
            drop(tx);
            assert_eq!(ends.next().await.map(|d| d.id), Err(EndsGap::Closed));
        });
    }

    /// The card of a job that names a private file keeps its kind and its answer, and no name of the file. The word check
    /// sees nothing in this command: git ignores the folder, which only the file judge knows.
    #[test]
    fn a_job_card_that_names_a_private_file_keeps_no_name_of_it() {
        saman::block_on_current(async move {
            let d = tempfile::tempdir().unwrap();
            let f = crate::runner::graph_plan_tests::front(d.path()).await;
            crate::session_has_lock(&f, "s1");
            let root = d.path().join("alpha");
            eitri::fs::create_dir_async(&root).await.unwrap();
            let ok = crate::proc::Command::new("git")
                .args(["init", "-q"])
                .current_dir(&root)
                .status_async()
                .await
                .unwrap();
            assert!(ok.success());
            eitri::fs::create_dir_async(&root.join("payroll"))
                .await
                .unwrap();
            let ignore = root.join(".gitignore");
            crate::clock::blocking(move |b| eitri::fs::write(b, &ignore, b"payroll/\n"))
                .await
                .unwrap()
                .unwrap();
            let call = crate::call::Open::new(&crate::dispatch::Caller {
                class: runstav::registry::Class::Agent,
                sid: Some("s1".into()),
                job: None,
                conn_id: 1,
            });
            let facts = Facts {
                command: Some("cat payroll/plans.txt".into()),
                paths: vec![root.clone()],
                ..Facts::default()
            };
            let verdict =
                leidangr::host::Host::judge(&f, &call, norn::matrix::Action::CodeCiConfig, facts)
                    .await
                    .unwrap();
            assert!(matches!(verdict, Verdict::Ask { .. }), "not asked");
            let kept: String = f
                .writer
                .db
                .read(|c| {
                    Ok(c.query_row(
                        "select coalesce((select group_concat(coalesce(title, '') || coalesce(data, '')) \
                         from card), '') || coalesce((select group_concat(coalesce(summary, '') || \
                         coalesce(data, '')) from event), '')",
                        [],
                        |r| r.get(0),
                    )?)
                })
                .await
                .unwrap();
            assert!(kept.contains("a command with private text"), "{kept}");
            for name in ["payroll", "plans"] {
                assert!(!kept.contains(name), "{name}: {kept}");
            }
            f.end_now().await;
        })
    }
}
