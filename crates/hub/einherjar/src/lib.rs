//! Einherjar, the agent sessions in the hub (agent system part 1; V2 runtime phase 5; `docs/develop/hub.md`,
//! "Sessions", "Crates of the hub"): the hub is every session's ACP client (`hermod`), answers its permissions through
//! the matrix, delivers its messages, and launches it inside Gleipnir with its provider's lock.  [`Hub`] holds them.
//!
//! - [`session`]: lifecycle, permissions, the mirror's shapes (Task 8a); prompts, queue and steer, transcripts,
//!   steps (Task 8b); moving to another model (Task 26).
//! - [`deliver`]: delivery and take-back (`messages/retract`) (Task 24).
//! - [`net`]: the session's provider proxy on `proxy.sock`, which the spec's relay port reaches; [`web`]: the
//!   browser's web proxy on `web.sock`.
//! - [`wake`]: a job's end prompts the session that started it; a queue wait is a step (Task 15).
//! - [`rewind`]: the restore level a provider gives and where a conversation is cut for a step.
//! - [`wheel`]: the user takes an agent's wheel and gives it back with what they changed.
//! - [`handoff`], [`probe`], [`before_tool_tool`]: a session handed to another, a profile's probe, the before-tool
//!   tool.
//! - [`pair`]: the pair door, a project chat's reads and writes of the checkout through the editor; [`follow`]: the
//!   follow feed.
//!
//! Its code takes a [`host::Host`] (starf's, plus the sessions' own parts of the hub) and reaches the edit history
//! through the port [`history::EditHistory`]; `ratatoskr::Front` implements them.  What goes with a session and
//! outlives it (the queue, transcripts, identity, grants, …) is `fylgja`'s; the launch is `dromi`'s, the lock `las`'s.

// the hub's paths the moved files use
use dromi as sandbox;
use dromi::launch;
use eykt::{clock, disk, stages, stall};
use fylgja::{config, explain, grants, identity, queue, transcript};
use las as lock;
use spegill as recording;
use stjorn::{brief, budget, hook_points, manager, matrix_gate, orch, runner, say, supervisor};
use stofn::proc;
use vitni::coord;

mod browser {
    pub use kanna::*;
}
mod dispatch {
    pub use stofn::caller::Caller;
}
mod settings {
    pub use hattr::*;
    pub use kall::editors as agents;
}
mod timeline {
    pub use starf::timeline::*;
}
mod work {
    pub use starf::work::*;
    pub use stjorn::bases;
}

mod agent_names;
pub mod agents_list;
mod agy_guard;
pub mod before_tool_tool;
#[cfg(test)]
mod claude_real;
pub mod deliver;
pub mod ended;
pub mod follow;
pub mod handoff;
pub mod history;
pub mod host;
pub mod net;
pub mod pair;
pub mod past;
mod platform;
pub mod port;
mod private_entry;
pub use private_entry::names_private_file;
pub mod probe;
pub mod rewind;
pub mod rules;
pub mod running;
pub mod session;
pub mod transcript_clean;
pub mod view_server;
pub mod wake;
pub mod web;
pub mod wheel;

// the editors' feed lives in `kall`: what an entry looks like on the wire, and what waits on the user
use kall::{markdown, tool_output, wire};

use crate::dispatch::Caller;
use crate::host::Host;
pub use queue::Origin;
use runstav::methods::agents::{
    DoParams, SessionStatus, Sessions, StartParams, Started, Transcript,
};
use runstav::methods::timeline::AgentStep;
use runstav::registry::Class;
use runstav::wire::Error;
use session::Session;
pub use session::turn_core::HoldSource;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use stjorn::cleared::Out;

/// A step as the hub announces it: a closed row of the `step` table (`agent-step` to the editors too).
pub type StepEvent = AgentStep;

/// The step channel (a slow receiver lags; it never holds a session up).
struct StepBus(tokio::sync::broadcast::Sender<StepEvent>);

impl Default for StepBus {
    fn default() -> StepBus {
        StepBus(tokio::sync::broadcast::channel(1024).0)
    }
}

/// The count of session clean-ups that run now: each runs in a task of its own, which no caller cuts, and the hub's end
/// ([`Hub::shutdown`]) waits for all of them.
struct Cleanups(Arc<tokio::sync::watch::Sender<usize>>);

impl Default for Cleanups {
    fn default() -> Cleanups {
        Cleanups(Arc::new(tokio::sync::watch::Sender::new(0)))
    }
}

/// One clean-up that runs: counted until it drops.
pub(crate) struct Cleaning(Arc<tokio::sync::watch::Sender<usize>>);

impl Drop for Cleaning {
    fn drop(&mut self) {
        self.0.send_modify(|n| *n -= 1);
    }
}

/// The sessions the hub holds (Tasks 8a, 8b fill it).
#[derive(Default)]
pub struct Hub {
    /// The sessions the hub holds, each one's cell: its row, its watch and the process serving it
    /// ([`session::SessionCell`]).  Lock order: this table, then a cell, then a process.
    cells: Mutex<HashMap<String, Arc<session::SessionCell>>>,
    db: OnceLock<urdr::Handle>,
    steps: StepBus,
    /// Each live session's ordinal, handle and monogram ([`identity`]).
    pub identities: Arc<identity::Pool>,
    /// The reasons a notice was raised for in this hub run: one notice per reason ([`net::no_browser_notice`]).
    noticed: Mutex<Vec<&'static str>>,
    /// What the jail of each session that resumes a past session gets of its CLI's file, by sid: written by the
    /// resume (`put_grant`, before the launch; `drop_grant` when it did not start), read by the launch.
    grants: Mutex<HashMap<String, dromi::Grant>>,
    /// The session clean-ups that run now.
    cleanups: Cleanups,
    /// The Agents panel's list: its bus store and the starts that run ([`agents_list`]).
    pub list: Arc<agents_list::AgentList>,
    /// The turns of the writes of the transcript files ([`transcript::Store`]).
    pub(crate) transcript_writes: Arc<saman::Serial>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    saman::lock(m)
}

impl Hub {
    /// Session SID resumes a past session with G (its launch reads it).
    pub fn put_grant(&self, sid: &str, g: dromi::Grant) {
        lock(&self.grants).insert(sid.to_owned(), g);
    }

    /// Session SID's grant is no more (its resume did not start).
    pub fn drop_grant(&self, sid: &str) {
        lock(&self.grants).remove(sid);
    }

    /// The sessions that hold a past session's grant.
    pub fn granted(&self) -> Vec<String> {
        lock(&self.grants).keys().cloned().collect()
    }

    /// The grant of session SID, when it resumes a past session.
    pub fn grant(&self, sid: &str) -> Option<dromi::Grant> {
        lock(&self.grants).get(sid).cloned()
    }

    /// Whether KIND is raised for the first time in this hub run (and from now on it is not).
    pub fn first_notice(&self, kind: &'static str) -> bool {
        let mut seen = lock(&self.noticed);
        let first = !seen.contains(&kind);
        if first {
            seen.push(kind);
        }
        first
    }

    /// `runtime.db`, where the sessions are recorded (the server gives it once, after it opened).
    pub fn open_store(&self, db: urdr::Handle) {
        annall::done(self.db.set(db), "mod");
    }

    pub fn db(&self) -> Option<&urdr::Handle> {
        self.db.get()
    }

    /// CELL is its session's in the table from now on, in place of any other.
    #[cfg(test)]
    pub(crate) fn insert_cell(&self, cell: Arc<session::SessionCell>) {
        lock(&self.cells).insert(cell.id.clone(), cell);
    }

    /// CELL in the table unless its session has one there already: the cell the table holds after (a cell made from
    /// the row by two doors at once is one).
    pub fn insert_cell_first(&self, cell: Arc<session::SessionCell>) -> Arc<session::SessionCell> {
        lock(&self.cells)
            .entry(cell.id.clone())
            .or_insert(cell)
            .clone()
    }

    /// Session ID's cell: the table's, else made from its row in `asession` ([`session::load_cell`], the one place a
    /// cell is made from a row).  A session with no row that has not ended is no session.
    pub async fn cell(
        &self,
        front: &dyn Host,
        id: &str,
    ) -> Result<Arc<session::SessionCell>, Error> {
        if let Ok(cell) = self.find_cell(id) {
            return Ok(cell);
        }
        let rec = session::read_rows(self, Some(id)).await.into_iter().next();
        match rec {
            Some(rec) => session::load_cell(self, front, rec)
                .await
                .ok_or_else(|| session::no_session(id)),
            None => Err(session::no_session(id)),
        }
    }

    /// CELL's session ended: its cell leaves the table (a newer cell of the sid stays).
    pub fn drop_cell(&self, cell: &Arc<session::SessionCell>) {
        let mut all = lock(&self.cells);
        if all.get(&cell.id).is_some_and(|c| Arc::ptr_eq(c, cell)) {
            all.remove(&cell.id);
        }
    }

    /// Every cell in the table.
    fn cells(&self) -> Vec<Arc<session::SessionCell>> {
        lock(&self.cells).values().cloned().collect()
    }

    /// Session ID's cell: its row, its watch, the process serving it.
    pub fn find_cell(&self, id: &str) -> Result<Arc<session::SessionCell>, Error> {
        lock(&self.cells)
            .get(id)
            .cloned()
            .ok_or_else(|| session::no_session(id))
    }

    /// The process serving session ID now.
    pub fn find_process(&self, id: &str) -> Result<Arc<Session>, Error> {
        self.find_cell(id)?
            .process()
            .ok_or_else(|| session::no_session(id))
    }

    /// The processes serving the sessions the hub holds.
    fn processes(&self) -> Vec<Arc<Session>> {
        self.cells().iter().filter_map(|c| c.process()).collect()
    }

    /// Session ID's gateway registration token, taken (so it is unregistered once).
    pub fn take_gateway(&self, id: &str) -> Option<String> {
        self.find_process(id).ok()?.take_gateway()
    }

    /// Who the session SID is, for the matrix's columns, as its row says now (none for a session the hub does not hold).
    pub fn who(&self, sid: &str) -> Option<norn::matrix::Who> {
        // its cell's view of its row: known while no process serves it too (a restored session that resumes)
        self.find_cell(sid).ok().and_then(|c| c.who())
    }

    /// The worktree session SID works in (none for a session the hub does not hold).
    pub fn worktree(&self, sid: &str) -> Option<PathBuf> {
        self.find_process(sid).ok().map(|s| s.worktree())
    }

    /// What session SID is doing now: its running step's title, the agent's own words (none: between steps, or a
    /// session the hub does not hold).
    pub fn doing(&self, sid: &str) -> Option<String> {
        self.find_process(sid).ok()?.doing()
    }

    /// A session on PROFILE, started by CALLER (the user's connection), in the directory and role of P.
    pub async fn start(
        &self,
        front: &dyn Host,
        p: StartParams,
        caller: &Caller,
    ) -> Result<Started, Error> {
        session::open(self, front, p, caller).await
    }

    /// A worker a manager started (Task 25): as [`Hub::start`], with PARENT (the manager's session id) as its parent,
    /// so its budget comes out of the manager's, and session id SID (its delegation is recorded under it first).  The
    /// hub acts on a request the manager's tool already checked.
    pub async fn start_child(
        &self,
        front: &dyn Host,
        p: StartParams,
        parent: &str,
        sid: &str,
    ) -> Result<Started, Error> {
        let hub_as_user = crate::runner::user();
        let parent = Some(parent.to_owned());
        session::open_as(self, front, p, &hub_as_user, parent, Some(sid.to_owned())).await
    }

    /// Stop: cancel the running turn (the queue waits until the user delivers it or sends something).  A session
    /// with no turn running is ended instead (a tombstone row): its process (SIGTERM, then SIGKILL after a grace
    /// period) and what is bound to it go.
    pub async fn stop(&self, id: &str) -> Result<bool, Error> {
        let cell = self.find_cell(id)?;
        if cell.process().is_some_and(|s| s.stop_turn()) {
            return Ok(true);
        }
        cell.end_by(session::life::Event::Stop, session::Going::Stopped)
            .await;
        Ok(true)
    }

    /// The Stop of turn TURN of a session: false, and nothing changed, when that turn does not run.
    pub fn stop_one_turn(&self, id: &str, turn: u64) -> Result<bool, Error> {
        // a session that the hub does not hold runs no turn
        Ok(self
            .find_cell(id)
            .ok()
            .and_then(|c| c.process())
            .is_some_and(|s| s.stop_turn_of(turn)))
    }

    /// The user's message to a session.
    pub fn send(&self, id: &str, text: String) -> Result<(), Error> {
        self.prompt(id, Out::user(text), Origin::User)
    }

    /// TEXT from ORIGIN to session ID, through its cell's one door ([`session::SessionCell::prompt`]): a turn when it
    /// is idle, else queued (or steered, where the profile's mode says); a session with no process is resumed for it.
    /// It never cancels a turn.
    pub fn prompt(&self, id: &str, text: Out, origin: Origin) -> Result<(), Error> {
        let item = queue::Queued::new(text, origin);
        self.find_cell(id)?.prompt(item, false).map(drop)
    }

    /// Every session the hub holds that has not exited.
    pub fn live_sessions(&self) -> Vec<Arc<Session>> {
        self.processes()
            .into_iter()
            .filter(|s| s.status() != SessionStatus::Exited)
            .collect()
    }

    /// Every session that runs the agent NAME ends at once (its extension is removed); whether one is left.
    pub async fn end_agent(&self, name: &str) -> bool {
        let of = || {
            self.live_sessions()
                .into_iter()
                .filter(|s| s.profile == name)
        };
        for s in of().collect::<Vec<_>>() {
            annall::done(self.kill(&s.id).await.map(drop), "agents");
        }
        of().next().is_some()
    }

    /// A job's result for session ID, keyed KEY (`wake:JOB`), to its cell: a turn when it waits or idles, else queued;
    /// a session closed while it waited is resumed by it, an exited one keeps it queued for the user's resume.  The
    /// job's `wake` row goes with the row write that holds the prompt; one the session holds already is not taken.
    pub async fn wake(
        &self,
        front: &dyn Host,
        id: &str,
        out: Out,
        key: String,
    ) -> Result<session::Woke, Error> {
        let cell = self.cell(front, id).await?;
        let job = key.strip_prefix("wake:").unwrap_or(&key).to_owned();
        let item = queue::Queued::new(out, Origin::Hub).keyed(Some(key.clone()));
        let ev = session::life::Event::Wake {
            job: job.clone(),
            item,
        };
        cell.woken(front, ev, &job, &key).await
    }

    /// Pause: cancel the turn once the tool call running now completes, and hold the queue.
    pub fn cancel_after_tool(&self, id: &str, source: HoldSource) -> Result<(), Error> {
        self.find_process(id)?.pause_after_tool(source)
    }

    /// SOURCE no longer pauses a turn running, and no other source's pause goes: a budget raise lets a turn the budget
    /// paused go on past its next tool call, while a supervisor's pause on it still stops it there.  A hold on the
    /// queue stays (its owner lifts it: [`Hub::lift_budget`]).
    pub fn drop_pending(&self, id: &str, source: HoldSource) -> Result<(), Error> {
        self.find_process(id)?.drop_pending(source);
        Ok(())
    }

    /// The budget's raise lifts its hold on session ID's queue, with RESUME the continue first ("resumed by you"):
    /// false when the budget did not hold it, or it has exited.
    pub fn lift_budget(&self, id: &str, resume: bool) -> Result<bool, Error> {
        Ok(self.find_process(id)?.lift_budget(resume))
    }

    /// What the supervisor reads of every session the hub holds.
    pub fn observations(&self) -> Vec<crate::supervisor::Obs> {
        self.processes().iter().map(|s| s.observe()).collect()
    }

    /// The supervisor found the session silent: its wait is a `stalled` step.
    pub fn mark_stalled(&self, id: &str) {
        if let Ok(s) = self.find_process(id) {
            s.mark_stalled();
        }
    }

    /// Every step as it closes (the `step` row, written first).
    pub fn subscribe_steps(&self) -> tokio::sync::broadcast::Receiver<StepEvent> {
        self.steps.0.subscribe()
    }

    pub fn step_bus(&self) -> tokio::sync::broadcast::Sender<StepEvent> {
        self.steps.0.clone()
    }

    /// The turns running now, and the sessions whose last step is not written yet (restart-when-idle waits for these
    /// only; an idle chat does not hold an update).
    pub fn busy_count(&self) -> u64 {
        self.busy_ids().len() as u64
    }

    /// The ids of those sessions (`ratatoskr update` names them when it gives up waiting).
    pub fn busy_ids(&self) -> Vec<String> {
        self.processes()
            .iter()
            .filter(|s| {
                matches!(s.status(), SessionStatus::Busy | SessionStatus::Starting)
                    || s.steps_pending()
            })
            .map(|s| s.id.clone())
            .collect()
    }

    /// A clean-up that runs from now until the answer drops.
    /// How many clean-ups run now: for the rows that look at it.
    #[cfg(feature = "test-support")]
    pub fn cleanups_running(&self) -> usize {
        *self.cleanups.0.borrow()
    }

    pub(crate) fn cleaning(&self) -> Cleaning {
        self.cleanups.0.send_modify(|n| *n += 1);
        Cleaning(self.cleanups.0.clone())
    }

    /// The hub ends: every session's process group goes, its rows, transcript and queue stay for the next start.  A
    /// session whose process has already left its cell is not in that list: its clean-up, which ends its network, is
    /// waited for.
    pub async fn shutdown(&self) {
        let ends: Vec<_> = self
            .processes()
            .into_iter()
            .map(|s| {
                crate::clock::spawn_untracked(module_path!(), async move { s.shutdown().await })
            })
            .collect();
        for e in ends {
            annall::done(e.await, "mod");
        }
        let mut running = self.cleanups.0.subscribe();
        annall::done(running.wait_for(|n| *n == 0).await.map(drop), "mod");
    }

    /// After a restart: the recorded sessions resumed, their queued prompts delivered.
    pub async fn resume_all(&self, front: &dyn Host) {
        // a revert a crash cut short is finished before its session resumes
        front.finish_pending_reverts().await;
        session::resume_all(self, front).await;
    }

    /// The session ended at once (SIGKILL), whatever runs.
    pub async fn kill(&self, id: &str) -> Result<bool, Error> {
        self.find_cell(id)?
            .end_by(session::life::Event::Kill, session::Going::Killed)
            .await;
        Ok(true)
    }

    /// The user's answer to a permission request (`option` none rejects).
    pub async fn permission(
        &self,
        caller: &Caller,
        id: &str,
        request: &runstav::types::RequestId,
        option: Option<&str>,
    ) -> Result<bool, Error> {
        if caller.class != Class::User {
            return Err(session::refuse(
                "only the user answers a permission request",
            ));
        }
        self.find_process(id)?
            .answer_permission(request, option)
            .await
    }

    /// What the card of the question REQUEST of session ID can give for more than once (`agents/rules/card`).
    pub async fn rule_card(
        &self,
        caller: &Caller,
        id: &str,
        request: &runstav::types::RequestId,
    ) -> Result<runstav::methods::agents::RuleCard, Error> {
        if caller.class != Class::User {
            return Err(session::refuse("only the user reads this"));
        }
        self.find_process(id)?.rule_card(request).await
    }

    /// The Always grants of session ID (`agents/grants`).
    pub fn grants(
        &self,
        caller: &Caller,
        id: &str,
    ) -> Result<runstav::methods::agents::Grants, Error> {
        if caller.class != Class::User {
            return Err(session::refuse("only the user reads the grants"));
        }
        Ok(runstav::methods::agents::Grants {
            grants: self.find_process(id)?.grants(),
        })
    }

    /// Take back grant GRANT of session ID (`agents/grants/revoke`).
    pub async fn revoke_grant(
        &self,
        caller: &Caller,
        id: &str,
        grant: &str,
    ) -> Result<runstav::methods::agents::Revoked, Error> {
        if caller.class != Class::User {
            return Err(session::refuse("only the user takes a grant back"));
        }
        self.find_process(id)?.revoke_grant(grant).await
    }

    /// Matrix card CARD was settled (in the cockpit, or by an answer here): the requests waiting on it go on.
    pub async fn card_settled(&self, card: i64) {
        for s in self.live_sessions() {
            s.release_card(card, None).await;
        }
    }

    pub async fn do_op(&self, caller: &Caller, p: DoParams) -> Result<bool, Error> {
        if caller.class != Class::User {
            return Err(session::refuse("only the user does this"));
        }
        self.find_process(p.id.as_str())?.do_op(p)
    }

    /// Session ID as it is now, with every entry (the hub's own readers: the plan runner).  The cell owns the session's
    /// state and stays in the table until the session's list has run, so a cell whose process is gone (the agent exited,
    /// a relaunch or a close is under way, a stop or a kill has ended the row) answers with its own snapshot: the typed
    /// state (`exit`, `closed`, `ended`) and no entries (the transcript was written with the process's end).  Only a
    /// session the hub does not hold is `no session`.
    pub fn get(&self, id: &str) -> Result<Transcript, Error> {
        let cell = self.find_cell(id)?;
        if let Some(p) = cell.process() {
            return Ok(p.transcript());
        }
        cell.snapshot()
            .map(|session| Transcript {
                session,
                entries: Vec::new(),
                seq: 0,
                next: None,
                remaining: None,
            })
            .ok_or_else(|| session::no_session(id))
    }

    /// The session ID with a page of its entries. The entries only grow at the end, so an entry is named by its place.
    /// A cell with no process answers as `get` does: its typed state and no entries.
    pub fn get_page(
        &self,
        id: &str,
        limit: Option<u32>,
        cursor: Option<&runstav::types::Cursor>,
    ) -> Result<Transcript, Error> {
        use runstav::methods::agents::{TRANSCRIPT_DEFAULT_LIMIT, TRANSCRIPT_MAX_LIMIT};
        use runstav::page::{Page, page_offset};
        let scope = format!("agents/get|{id}");
        let page = Page::resolve(
            limit,
            cursor,
            TRANSCRIPT_DEFAULT_LIMIT,
            TRANSCRIPT_MAX_LIMIT,
            &scope,
        )?;
        let mut t = self.get(id)?;
        let (entries, info) = page_offset(std::mem::take(&mut t.entries), &page, &scope)?;
        t.entries = entries;
        t.next = info.next;
        t.remaining = info.remaining;
        Ok(t)
    }

    /// Every session the hub holds, as snapshots, oldest first (the plan runner's view: no shaping, no copy of the
    /// entries).
    pub fn snapshots(&self) -> Vec<runstav::methods::agents::Snapshot> {
        let mut all: Vec<(f64, runstav::methods::agents::Snapshot)> = self
            .cells()
            .iter()
            .filter_map(|c| match c.process() {
                Some(s) => Some((s.started, s.snapshot())),
                // a session with no process since the hub started: what its record and row say
                None => c.snapshot().map(|v| (c.started(), v)),
            })
            .collect();
        all.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.id.cmp(&b.1.id)));
        all.into_iter().map(|(_, v)| v).collect()
    }

    /// The sessions as CALLER may see them ([`stofn::shape::result`]): the shaped JSON itself, since a summary read
    /// back into a `Snapshot` would gain its empty lists again.
    pub fn list(&self, caller: &Caller) -> serde_json::Value {
        let sessions = self.snapshots();
        stofn::shape::result(
            caller,
            "agents/list",
            serde_json::json!(Sessions { sessions }),
        )
    }
}

pub use mimir::die_at;
