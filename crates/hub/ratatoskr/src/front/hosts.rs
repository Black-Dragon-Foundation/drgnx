//! The front as the moved crates' host: `stjorn`'s [`Host`] and its ports (the sessions, the timeline, the edit
//! history), `starf`'s host and `einherjar`'s (with its ports: the sessions' MCP sockets, the edit history), so a
//! `&Front` is a `&dyn Host` of each at every call.

use super::Front;
use crate::agents::session;
use einherjar::port::held;
use runstav::methods::agents::{ById, DoParams, MoveParams, Snapshot, Started, Transcript};
use runstav::wire::Error;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock, Weak};
use stjorn::host::{AgentSession, Agents, Boxed, History, Host, Timeline};
use stofn::caller::Caller;
use stofn::origin::{HoldSource, Origin};

impl Host for Front {
    fn writer(&self) -> &vitni::coord::Writer {
        &self.writer
    }
    fn settings(&self) -> &Arc<hattr::Settings> {
        &self.settings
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
    fn tools(&self) -> &Arc<norn::tools::Coord> {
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
    fn exec(&self) -> &leidangr::exec::Runner {
        &self.core.exec
    }

    fn broadcast(&self, event: &str, data: Value) {
        Front::broadcast(self, event, data);
    }
    fn refresh_settings(&self) -> Boxed<'_, ()> {
        Box::pin(Front::refresh_settings(self))
    }
    fn follow_budget<'a>(&'a self, job: &'a str) -> Boxed<'a, ()> {
        Box::pin(self.gate.follow_budget(&self.core.budgets, job))
    }
    fn mark_manager(&self, sid: &str) {
        self.mcp.mark_manager(sid);
    }
    fn plugins_refresh(&self) {
        self.mcp.plugins_refresh();
    }
    fn exec_queue(&self) -> Result<Arc<leidangr::runners::queue::Queue>, Error> {
        crate::exec::queue(self)
    }
    fn start_sealed<'a>(
        &'a self,
        s: &'a stjorn::host::Sealed,
        p: runstav::methods::exec::StartParams,
    ) -> Boxed<'a, Result<runstav::methods::exec::Started, Error>> {
        Box::pin(crate::exec::start_sealed(self, s, p))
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
}

impl einherjar::host::Host for Front {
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
    fn hub_cell(&self) -> &Arc<einherjar::host::HubCell> {
        &self.tool_hub.cell
    }
    fn edit_history(&self) -> Option<Arc<dyn einherjar::history::EditHistory>> {
        // the sessions write into the streams only; the old history is fed by its own watcher until it is deleted
        let svc = self.streams.get()?.clone();
        Some(Arc::new(crate::streams::Sessions::new(
            svc,
            // a session's tool call reaches the history only while its process runs, so no row says "ended" here
            Arc::new(|_| false),
        )))
    }
    fn watch_folder<'a>(&'a self, root: &'a Path) -> Boxed<'a, ()> {
        Box::pin(crate::history::wire::watch_folder(self, root))
    }
    fn finish_pending_reverts(&self) -> Boxed<'_, ()> {
        Box::pin(crate::history::revert::finish_pending(self))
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
                .register_session(chain, job, agent, scope, &self.mcp, sid),
        )
    }
    fn unregister_gateway<'a>(&'a self, token: &'a str) -> Boxed<'a, Result<bool, Error>> {
        Box::pin(self.gate.unregister(token))
    }
}

impl einherjar::host::Mcp for crate::sessions::Sessions {
    fn socket_of(&self, sid: &str) -> Option<PathBuf> {
        Self::socket_of(self, sid)
    }
    fn search_socket_of(&self, sid: &str) -> Option<PathBuf> {
        Self::search_socket_of(self, sid)
    }
    fn plugins_socket_of(&self, sid: &str) -> Option<PathBuf> {
        Self::plugins_socket_of(self, sid)
    }
    fn note_who(&self, sid: &str, who: norn::matrix::Who) {
        Self::note_who(self, sid, who);
    }
    fn open(
        &self,
        p: runstav::methods::mcp::SessionParams,
    ) -> Boxed<'_, Result<runstav::methods::mcp::SessionAnswer, Error>> {
        Box::pin(Self::open(self, p))
    }
    fn close<'a>(&'a self, sid: &'a str) -> Boxed<'a, Result<bool, Error>> {
        Box::pin(Self::close(self, sid))
    }
    fn mark_manager(&self, sid: &str) {
        Self::mark_manager(self, sid);
    }
    fn manager_tools<'a>(&'a self, sid: &'a str) -> Boxed<'a, ()> {
        Box::pin(Self::manager_tools(self, sid))
    }
    fn mark_before_tool(&self, sid: &str) {
        Self::mark_before_tool(self, sid);
    }
    fn mark_project_chat(&self, sid: &str) {
        Self::mark_project_chat(self, sid);
    }
    fn plugins_flag(&self, sid: &str) -> Arc<std::sync::atomic::AtomicBool> {
        Self::plugins_flag(self, sid)
    }
    fn served(&self, sid: &str) -> einherjar::host::Served {
        Self::served(self, sid)
    }
}

impl Agents for Front {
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
    fn prompt(&self, id: &str, text: String, origin: Origin) -> Result<(), Error> {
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
        Box::pin(session::stop(self, caller, p))
    }
    fn move_to<'a>(
        &'a self,
        caller: &'a Caller,
        p: MoveParams,
    ) -> Boxed<'a, Result<Started, Error>> {
        Box::pin(session::move_to(self, caller, p))
    }
    fn rotate<'a>(&'a self, sid: &'a str, first: String) -> Boxed<'a, bool> {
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
    fn recorded(&self) -> Boxed<'_, Vec<(String, PathBuf)>> {
        Box::pin(session::recorded(&self.core.agents))
    }
}

impl Timeline for Front {
    fn session_finished(&self, sid: &str) {
        self.core.timeline.session_finished(sid);
    }
    fn wire_for(&self, s: norn::read::steps::Step) -> runstav::methods::timeline::Step {
        self.core.timeline.wire_for(self, s)
    }
}

impl History for Front {
    fn merge_record<'a>(
        &'a self,
        state: &'a Path,
        target: &'a Path,
        source: &'a Path,
        old: Option<String>,
    ) -> Boxed<'a, ()> {
        Box::pin(crate::history::merge::record(
            &self.core.history,
            state,
            target,
            source,
            old,
        ))
    }
    fn base_commits(
        &self,
        state: PathBuf,
        trees: Vec<PathBuf>,
    ) -> Boxed<'static, Vec<(String, String)>> {
        let hubs = self.core.history.clone();
        Box::pin(async move {
            crate::clock::blocking(move || {
                trees
                    .into_iter()
                    .filter_map(|t| {
                        let (hub, tree) = hubs.of_tree(&state, &t).ok()?;
                        let base = hub.base_commit(&tree).ok().flatten()?;
                        Some((t.to_string_lossy().into_owned(), base))
                    })
                    .collect::<Vec<_>>()
            })
            .await
            .unwrap_or_default()
        })
    }
    fn newest_write(&self, tree: &Path, rel: &str, sid: &str) -> Option<i64> {
        let state = self.dirs.get()?.hub.clone();
        let (hub, tree) = self.core.history.of_tree(&state, tree).ok()?;
        let text = hub.text(&tree, rel).ok()??;
        let len = text.chars().count();
        let spans = hub.blame(&tree, rel, 0..len).ok()?;
        spans
            .iter()
            .filter(|b| b.session.as_deref() == Some(sid))
            .map(|b| b.record)
            .max()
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
