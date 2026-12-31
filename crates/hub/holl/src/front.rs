//! The front: what every connection shares, and every method's handler — its own (`hello`, `ping`, `status`,
//! `subscribe`, `shutdown`, `restart`, `events/since`, `coord/notify`, `env/set`), the writes of [`crate::coord`],
//! the store's methods of [`crate::graph`] (`graph/*`, `tasks/*`), the MCP hosting of [`crate::sessions`] (`mcp/*`),
//! the gateway of [`crate::gateway`] (`gateway/*`, `spend`), the settings' (`config/settings`, `config/changed`) and
//! the agent core's of [`crate::agent_core`] (`agents/*`, `job/*`, `exec/*`, `matrix/*`, …).  One `match` over
//! `Params` with no catch-all arm routes them, so a method without a handler does not compile; a group it hands to
//! another module's `serve` is checked against that `serve`'s arms by a test (a variant with none reaches no handler).
//!
//! [`Front::line`] is one line of one connection: [`dispatch::prelude`], the refusal noted, the handler, the answer
//! queued.

use crate::conn::Outbox;
use crate::coord::{self, Signals, ToolHub, Writer};
use crate::dispatch::{self, Call, ErrorAnswerOrDrop, Refusals};
use crate::gateway::Gate;
use crate::hello::{self, Session};
use crate::pair::open_set::OpenEv;
use crate::sessions::{self, Sessions};
use crate::store::WorkDb;
use crate::version::commit;
use runstav::line::MAX_HUB_LINE;
use runstav::methods::Params;
use runstav::methods::gateway::KeysHeld;
use runstav::methods::hub::{EnvSetResult, HubStatus, Runtime, StoreStatus, WriterState};
use runstav::methods::mcp::AttachAnswer;
use runstav::proof::Cap;
use runstav::registry;
use runstav::registry::{Class, Method};
use runstav::wire::{Answer, Error, ErrorAnswer, ErrorCode, Id};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use stjorn::host::Host as _;
use stofn::arm;
use stofn::exit::Exit;

mod beside;
#[cfg(all(test, feature = "test-hooks"))]
mod cut_tests;
#[cfg(test)]
mod gateway_host_tests;
#[cfg(all(test, target_os = "linux", target_env = "gnu"))]
mod give_back_tests;
mod hosts;
pub(crate) use hosts::DumpedQueue;
pub(crate) mod index;
#[cfg(test)]
mod index_host_tests;
#[cfg(test)]
pub(crate) mod open_projects_tests;
mod opens;
mod rules;

/// What `status` and the doctor say of agents: every session starts in the job sandbox (`agents::launch`), and a host
/// that cannot give one refuses to start the session.
pub const JOB_AGENTS: &str = "every session runs in the job sandbox; where it cannot, none starts";

/// How long `shutdown` waits for its answer to be written before the hub stops.
const SHUTDOWN_FLUSH: Duration = Duration::from_secs(1);

/// How long the hub's end waits, in real time, for what is queued to its connections to be written before it closes
/// them.
const END_FLUSH: Duration = Duration::from_secs(1);

fn lock_conns(
    m: &Mutex<HashMap<u64, Arc<Outbox>>>,
) -> std::sync::MutexGuard<'_, HashMap<u64, Arc<Outbox>>> {
    saman::lock(m)
}

/// What work.db says of itself (`meta`; none: the file has no such key): `status.store`'s fields of the same names.
#[derive(Clone, Debug, Default)]
pub struct StoreMarks {
    pub instance: Option<String>,
    pub rebuilt: Option<String>,
}

/// What every connection shares.
pub struct Front {
    pub cap: Cap,
    pub pid: u32,
    pub uid: u32,
    /// The main socket.
    pub socket: PathBuf,
    /// When the hub started (RFC 3339, UTC).
    pub started: String,
    pub work_db: WorkDb,
    /// The writer of the front's methods ([`crate::coord`]).
    pub writer: Writer,
    /// The coordination tools' shared state, on the same writer (for the MCP hosting).
    pub tools: Arc<verk::Coord>,
    /// The tools' view of the hub; [`ToolHub::bind`] gives it the front once that is in its `Arc`.
    pub tool_hub: Arc<ToolHub>,
    /// The projects that are open, and who holds each ([`crate::projects`]).
    pub(crate) opens: opens::Opens,
    /// The tools on the sessions' sockets and for outside bridges ([`crate::sessions`]).
    pub mcp: crate::sessions::McpHandle,
    /// The gateway ([`crate::gateway`]).
    pub gate: Gate,
    /// What the hub read of the settings files and the shipped defaults ([`crate::settings`]).
    pub settings: Arc<crate::settings::Settings>,
    /// The subscribers: the editors the agents' settings tools ask ([`crate::settings::agents`]).
    pub editors: Arc<crate::settings::agents::Editors>,
    /// The pair door: a paired chat's reads and writes of your checkout, through the editor ([`crate::pair`]).
    pub pair: Arc<crate::pair::door::Door>,
    /// The follow feed: where each followed session is, to the follow views ([`crate::editor::follow`]).
    pub follows: Arc<crate::editor::follow::Follows>,
    /// Hrafn, behind the questions that the hub asks it ([`index`]).
    pub search: index::Search,
    /// The Extensions view's catalog, the lock and the module table, merged in memory ([`crate::extensions`]).
    pub extensions: crate::extensions::Hub,
    /// The runs the orchestration gates started, in flight ([`crate::orch::gates`]).
    pub orch: crate::orch::gates::Runs,
    /// The merge queue's ready tasks and batches, by job ([`crate::orch::queue`]).
    pub queue: crate::orch::queue::Queue,
    /// The affected groups each batch tree needs ([`crate::orch::groups`]).
    pub groups: crate::orch::groups::Listed,
    /// The debug sessions, the trusted roots and each root's last start ([`crate::debug::wire`]).
    pub debug: crate::debug::wire::Hub,
    /// The open notebooks and their kernels ([`crate::notebook::rpc`]).
    pub notebooks: crate::notebook::rpc::Hub,
    /// The folders each connection watches for the Explorer ([`crate::explorer`]).
    pub explorer: crate::explorer::Dirs,
    /// The calls that run beside their connection's line, and the front that they share.
    turns: crate::turns::Turns,
    me: std::sync::OnceLock<std::sync::Weak<Front>>,
    pub(crate) packs: Arc<crate::packs::Packs>,
    /// The language servers ([`crate::language_servers`]).
    pub(crate) language_servers: crate::language_servers::Held,
    /// Test hooks (`--test-ignore-shutdown`): `shutdown` is answered and ignored, so `stop` reaches its signal.
    pub ignore_shutdown: AtomicBool,
    /// The store's other folders (home, config, `<state>/hub`), once the server opened it.
    pub dirs: OnceLock<crate::graph::StoreDirs>,
    /// Where the hub's stores are, once the server opened them.
    pub stores: OnceLock<runstav::stores::Stores>,
    /// The login shell's variables the editor sent (`env/set`): the base of what the hub starts.
    pub shell_env: crate::shell_env::ShellEnv,
    /// The agent core's state ([`crate::agent_core`]): sessions, jobs, plan runs, the matrix, …
    pub core: crate::agent_core::Core,
    /// The change bus and the connections' subscriptions to it ([`crate::bus`]).
    pub bus: crate::bus::Hub,
    /// The streams' service, once the hub has started it ([`laekr::streams`]).
    pub streams: laekr::streams::Hub,
    /// What every browser session's web proxy treats as the host itself: the host's addresses and the hub's own
    /// loopback ports ([`crate::browser::nevers`]), kept live once the hub starts its watches.
    pub browser_nevers: crate::browser::nevers::Nevers,
    /// The questions to git of `files/private` that run now.
    pub(crate) git_questions: Arc<crate::private::GitQuestions>,
    /// The hub's stop tree: every long-lived owner the hub starts is started through it and ends with the hub's stop, last
    /// started first (`docs/develop/hub.md`, "The stop"). It ends only through [`Front::end`].
    pub tree: saman::tree::Tree,
    /// The services the hub runs as processes ([`crate::services`]).
    pub services: Arc<crate::services::Services>,
    /// The jobs port: every job is the jobs service's.
    pub(crate) runner_jobs: crate::runners_jobs::RunnerJobs,
    /// A test's choice of the runner in its own process (`test_jobs`).
    #[cfg(test)]
    pub(crate) in_process_jobs: AtomicBool,
    /// Whether [`Front::end`] ran: a front dropped before it is a leak ([`Drop for Front`](Front)).
    ended: AtomicBool,
    refusals: Mutex<Refusals>,
    /// The hub's own producers of disk items: the jobs service asks for them ([`crate::runners_port`]).
    pub(crate) disk_sources: Mutex<Vec<Arc<dyn forseti::disk::DiskSource>>>,
    /// work.db's `meta.schema` at the last look (0: none).
    schema: AtomicU32,
    /// work.db's `meta.instance` and `meta.reset` at the last look (`status.store`).
    store_marks: Mutex<StoreMarks>,
    /// The hub's one stop request, shared with the control thread (`control::Stop`).
    stop: Arc<vaka::control::Stop>,
    next_conn: AtomicU64,
    /// Every connection served now, on any socket: what [`Front::end_connections`] closes.
    conns: Mutex<HashMap<u64, Arc<Outbox>>>,
    /// The hub's stall ring (`stalls/list`): written only by the stall watchdog ([`Front::with_stalls`]).
    stalls: Arc<crate::stalls::Stalls>,
}

/// The bound of the question `status` puts to the jobs service.
const JOBS_STATUS_WITHIN: std::time::Duration = std::time::Duration::from_secs(5);

/// The records views' port: a synced file's paragraph comments find their paragraphs again.
fn reanchor<'a>(
    db: &'a norn::store::CoordDb,
    path: &'a std::path::Path,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<usize, norn::store::CoordError>> + Send + 'a>,
> {
    Box::pin(crate::work::comments::reanchor(db, path))
}

impl Front {
    /// The front on the main SOCKET with the user's CAP, reading through WORK_DB and writing through COORD_DB; no graph
    /// store (the tests' fronts on a schema-6 file).
    pub fn new(
        cap: Cap,
        socket: PathBuf,
        work_db: WorkDb,
        coord_db: norn::store::CoordDb,
    ) -> Front {
        let bus = straumr::Bus::new(straumr::Limits::default());
        // strict: a live owner of this tree at its end fails the test (a test that needs one past its end ends it)
        let tree = saman::tree::Tree::strict("test-front", saman::tree::Mode::InOrder);
        // a writer the test's store started ends, joined, with the tree (last: it started first), so the file's lease
        // is free for the next front
        coord_db.register(&tree);
        Front::with_graph(cap, socket, work_db, coord_db, None, bus, tree)
    }

    /// [`Front::new`] with the graph store GRAPH the coordination tools read and write through (the hub's, on the
    /// graph writer that made or migrated work.db), and the hub's change BUS (the store owners publish on it; work.db's
    /// writer was given it before the front exists), and the hub's stop TREE (made at the server's start, so the owners
    /// that start before the front, the stores, are in it too): the parts that own tasks (search) take it here.
    pub fn with_graph(
        cap: Cap,
        socket: PathBuf,
        work_db: WorkDb,
        coord_db: norn::store::CoordDb,
        graph: Option<verk::GraphStore>,
        bus: straumr::Bus,
        tree: saman::tree::Tree,
    ) -> Front {
        let signals = Arc::new(Signals::default());
        let settings = Arc::new(crate::settings::Settings::new());
        // the levels are keyed by the id norn's table mints: the settings ask its door which project a folder is in
        settings.bind_projects(norn::project::Door::new(coord_db.clone()));
        let editors = Arc::new(crate::settings::agents::Editors::default());
        let hub = Arc::new(ToolHub {
            signals: signals.clone(),
            editors: editors.clone(),
            settings: settings.clone(),
            front: std::sync::OnceLock::new(),
            cell: Arc::default(),
        });
        let tool_hub = hub.clone();
        let uid = rustix::process::geteuid().as_raw();
        // the tools ask the hub's settings, by the task's project folder, whether only the user closes tasks
        let for_tasks = settings.clone();
        let coord = verk::Coord::new(coord_db.clone(), hub).with_closes(Arc::new(move |folder| {
            let settings = for_tasks.clone();
            Box::pin(async move { settings.only_user_closes_in(folder).await })
        }));
        let tools = Arc::new(match graph {
            Some(g) => coord.with_graph(g),
            None => coord,
        });
        let gate = Gate::new(coord_db.clone());
        let budgets = crate::budget::Budgets::default();
        gate.attach_budgets(budgets.clone());
        // the one change bus: the store owners publish on it, the connections subscribe to it
        settings.publish_to(bus.clone());
        // what may change an answer is followed on it (`Signals::follow_answers`)
        if signals.bus.set(bus.clone()).is_err() {
            tracing::warn!("the signals follow a bus already");
        }
        let bus = crate::bus::Hub::over(bus);
        let services = crate::services::Services::new(
            bus.bus(),
            urdr::new_instance(),
            crate::version::build_id().to_string(),
        );
        let matrix = crate::matrix_gate::MatrixGate::default();
        matrix.publish_to(bus.bus(), urdr::new_instance());
        matrix.announce_to(editors.clone());
        // one presence model: the door's writes show in it beside the sessions' own tool calls
        let presence = Arc::<crate::work::presence::Live>::default();
        // its file keys name the project norn's table says a checkout is in
        presence.bind_projects(norn::project::Door::new(coord_db.clone()));
        let pair = crate::pair::door::Door::new(editors.clone(), presence.clone());
        let follows = crate::editor::follow::Follows::new(editors.clone());
        let records = crate::records::Mirrors::default();
        records.set_reanchor(Arc::new(reanchor));
        records.bind_settings(settings.clone());
        // the Agents panel's rows: the sessions say their changes, and so does each outside agent that comes or goes
        let agents = crate::agents::Hub::default();
        agents.list.publish_to(bus.bus(), urdr::new_instance());
        let outside = crate::outside::Bound::default();
        let list = agents.list.clone();
        outside.on_change(move |id| list.changed([id.to_owned()]));
        Front {
            cap,
            pid: std::process::id(),
            uid,
            socket,
            started: stund::rfc3339(now()),
            work_db,
            writer: Writer {
                db: coord_db,
                signals,
            },
            mcp: crate::sessions::McpHandle::new(Sessions::new(uid, tools.clone(), &tree)),
            gate,
            settings,
            editors,
            pair,
            follows,
            search: index::Search::new(&services, &tree),
            extensions: crate::extensions::Hub::default(),
            orch: crate::orch::gates::Runs::default(),
            queue: crate::orch::queue::Queue::default(),
            groups: crate::orch::groups::Listed::default(),
            debug: crate::debug::wire::Hub::default(),
            notebooks: crate::notebook::rpc::Hub::default(),
            explorer: crate::explorer::Dirs::publishing(bus.bus(), urdr::new_instance()),
            turns: crate::turns::Turns::default(),
            me: std::sync::OnceLock::new(),
            packs: crate::packs::Packs::publishing(bus.bus(), urdr::new_instance()),
            language_servers: Default::default(),
            ignore_shutdown: AtomicBool::new(false),
            dirs: OnceLock::new(),
            stores: OnceLock::new(),
            shell_env: crate::shell_env::ShellEnv::default(),
            core: crate::agent_core::Core {
                login_env: Default::default(),
                agents,
                outside,
                budgets,
                matrix,
                presence,
                records,
                // the job store publishes on the hub's bus
                exec: crate::exec::Runner::with_bus(bus.bus().clone()),
                job_keys: Default::default(),
                job_key_names: Default::default(),
                shell_moved: std::sync::Arc::new(tokio::sync::watch::channel(0).0),
                plugins: {
                    let plugins = crate::plugins::Plugins::default();
                    plugins.publish_to(bus.bus(), urdr::new_instance());
                    plugins
                },
                machines: {
                    let machines = crate::work::machines::Machines::default();
                    machines.publish_to(bus.bus(), urdr::new_instance());
                    machines
                },
                ..Default::default()
            },
            opens: opens::Opens::new(bus.bus()),
            bus,
            streams: laekr::streams::Hub::default(),
            browser_nevers: crate::browser::nevers::Nevers::default(),
            git_questions: Arc::default(),
            tools,
            tool_hub,
            runner_jobs: crate::runners_jobs::RunnerJobs::new(services.clone()),
            #[cfg(test)]
            in_process_jobs: AtomicBool::new(false),
            services,
            tree,
            ended: AtomicBool::new(false),
            refusals: Mutex::new(Refusals::default()),
            disk_sources: Mutex::default(),
            schema: AtomicU32::new(0),
            store_marks: Mutex::default(),
            stop: Arc::new(vaka::control::Stop::new()),
            next_conn: AtomicU64::new(1),
            conns: Mutex::new(HashMap::new()),
            stalls: Arc::default(),
        }
    }

    /// This front answers `stalls/list` from STALLS, the ring the hub's stall watchdog writes (it starts before the
    /// front), and the ring publishes the bus store `stalls` on this front's bus from now on.
    pub fn with_stalls(mut self, stalls: Arc<crate::stalls::Stalls>) -> Front {
        stalls.publish_to(self.bus.bus(), urdr::new_instance());
        self.stalls = stalls;
        self
    }

    /// The owners of turns the front's parts keep, started in the front's stop tree, on the runtime the caller runs in:
    /// the hub's start does it before the front serves a request, a test front's builder does it after
    /// [`Front::with_graph`]. A part's turn before it is refused. They end with the tree ([`Front::end`]).
    pub fn start_owners(&self) {
        self.gate.start(&self.tree);
        self.mcp.start(&self.tree);
        self.settings.start_turns(&self.tree);
        // with no graph store there is no deny list to ask: no record file is read then, and no mirror moves
        if let Some(graph) = self.tools.graph() {
            self.core.records.start(&self.tree, graph.deny.clone());
        }
        // a mirror's write in an agent's step is not the step's alone (the review)
        let writes = self.core.operations.clone();
        self.core
            .records
            .lane()
            .on_write(Box::new(move |path| drop(writes.writing(path))));
        self.core.predict.start(&self.tree);
        self.core.operations.start(&self.tree);
    }

    /// The tasks that follow the open projects, until the hub's stop: the merge queue's refs, the checkouts that somebody
    /// works in, and what has each process of the search open the projects of the list. The stop ends them before the
    /// projects close ([`Front::close_projects`]).
    pub fn start_followers(self: &Arc<Self>) {
        let refs = stjorn::refs::follow(Arc::<Front>::downgrade(self));
        crate::clock::spawn_in(&self.tree, "refs:follow", refs);
        let checkouts = laekr::streams::tap::follow(Arc::<Front>::downgrade(self));
        crate::clock::spawn_in(&self.tree, "search:follow", checkouts);
        let reopen = index::linked::follow(Arc::<Front>::downgrade(self));
        crate::clock::spawn_in(&self.tree, "search:reopen", reopen);
    }

    /// The search ends at the hub's stop: no project opens from now on, and each open one closes.
    pub async fn close_projects(&self) {
        annall::done(
            self.opens.apply(crate::projects::Event::Stop),
            "the stop of the open projects",
        );
        self.search.index().end().await;
    }

    pub fn next_conn(&self) -> u64 {
        self.next_conn.fetch_add(1, Ordering::Relaxed)
    }

    /// The door to the project table (norn's): which project a folder is in. Everything that keys by project asks here.
    pub fn door(&self) -> norn::project::Door {
        norn::project::Door::new(self.writer.db.clone())
    }

    /// The names a project's settings are under for the folder AT: its minted id and its folder's name. A git that
    /// cannot answer, or a folder that matches two projects, is an error: the global settings are never used in the
    /// project's place.
    pub async fn project_names(&self, at: &std::path::Path) -> villa::Result<Vec<String>> {
        let who = self.door().identify(at).await?;
        let slug = who
            .root
            .file_name()
            .map(|n| n.to_string_lossy().into_owned());
        Ok(std::iter::once(who.id).chain(slug).collect())
    }

    /// Connection CONN is served, its lines going out through OUT (until [`Front::gone`]).
    pub fn serving(&self, conn: u64, out: &Arc<Outbox>) {
        lock_conns(&self.conns).insert(conn, out.clone());
    }

    /// The hub has stopped serving: every connection still open gets what is queued for it written (at most
    /// [`END_FLUSH`] of real time for all of them), then is closed, so its client reads its end of file now, before the
    /// hub waits on anything that can hang.
    pub async fn end_connections(&self) {
        let all: Vec<Arc<Outbox>> = lock_conns(&self.conns).values().cloned().collect();
        let flushed = crate::clock::real_timeout(END_FLUSH, async {
            for out in &all {
                out.flushed(END_FLUSH).await;
            }
        })
        .await;
        if flushed.is_err() {
            tracing::warn!("the hub ends with lines not yet written to a connection");
        }
        for out in all {
            out.close("closed a connection: the hub ends");
        }
        // and those `mcp/attach` handed to MCP, which left the registry then
        self.mcp.end_outside();
    }

    /// work.db's schema is SCHEMA now (0: no file), as `status.schema` says it.  A file of another schema than this hub's
    /// is deleted and made again at the next start.
    pub fn set_schema(&self, schema: u32) {
        let was = self.schema.swap(schema, Ordering::Relaxed);
        if was != schema && schema != 0 && schema != registry::SCHEMA {
            tracing::warn!(
                schema,
                "work.db is schema {schema}, not this hub's {}: it is deleted and made again at the next start",
                registry::SCHEMA
            );
        }
    }

    /// work.db's marks for `status.store`.
    pub fn note_store_marks(&self, marks: StoreMarks) {
        *saman::lock(&self.store_marks) = marks;
    }

    /// Wait until `shutdown` or `restart` (or restart-when-idle) asks the hub to stop: how it should end.
    pub async fn stopped(&self) -> Exit {
        self.stop.stopped().await
    }

    /// Ask the hub to end with exit 75 (`restart`, restart-when-idle).
    pub fn ask_restart(&self) {
        self.stop.ask(true);
    }

    /// The hub's one stop request (what asks for the forced end holds it).
    pub fn stop_request(&self) -> Arc<vaka::control::Stop> {
        self.stop.clone()
    }

    /// The front's end, the one way it ends: every owner of its tree (the search and session-socket one-shot tasks among
    /// them) ends, last started first. ABANDON cuts every unbounded wait (the user's second signal). A second call
    /// answers the same list. In tests (`cfg(test)`) an owner that did not end cleanly fails the test, unless the thread is
    /// already panicking.
    pub async fn end(&self, abandon: &saman::Cancel) -> Arc<saman::tree::Ends> {
        self.ended.store(true, Ordering::SeqCst);
        let ends = self.tree.stop(abandon).await;
        #[cfg(test)]
        if !std::thread::panicking() {
            let unclean: Vec<String> = ends
                .iter()
                .filter(|(_, e)| !e.is_clean())
                .map(|(name, e)| format!("{name}: {e}"))
                .collect();
            assert!(
                unclean.is_empty(),
                "the front's owners did not end cleanly: {}",
                unclean.join("; ")
            );
        }
        ends
    }

    /// [`Front::end`] for a test: every owner ends, none is abandoned.
    #[cfg(test)]
    pub(crate) async fn end_now(&self) {
        self.end(&saman::Cancel::new()).await;
    }

    /// The front's stop request is STOP, the one the control thread watches (the server's start, before any connection).
    pub fn with_stop(mut self, stop: Arc<vaka::control::Stop>) -> Front {
        self.stop = stop;
        self
    }

    /// The connection CONN is gone: no more events for it.
    pub fn gone(&self, conn: u64) {
        lock_conns(&self.conns).remove(&conn);
        self.services.conn_ended(conn);
        // after the connection left the registry: a hold that is made from now on finds no connection, and is not kept
        annall::done(
            self.opens.apply(crate::projects::Event::ConnGone { conn }),
            "the holds of a connection that ended",
        );
        self.editors.gone(conn);
        self.core.agents.list.views_ended(&self.editors);
        self.bus.gone(conn);
        self.pair.editor_gone(conn);
        self.follows.gone(conn);
        self.core.presence.gone(conn);
        self.core.buffers.gone(conn);
        self.core.terms.gone(conn);
        self.extensions.gone(conn);
        self.notebooks.gone(conn);
        self.explorer.gone(conn);
        self.turns.gone(conn);
        self.language_servers.gone(conn);
    }

    /// EVENT with DATA to every subscribed connection: queued for each before any is written (a queue never waits),
    /// so a newer event never reaches one subscriber before an older one.
    pub fn broadcast(&self, event: &str, data: Value) {
        self.editors.broadcast(event, data);
    }

    /// EVENT with DATA to connection CONN only (it must be subscribed); false when it took nothing.
    pub fn send_to(&self, conn: u64, event: &str, data: Value) -> bool {
        self.editors.send_to(conn, event, data)
    }

    /// `gateway/keys-changed` to the subscribers when the held keys' ids are no longer BEFORE (ids only).  A
    /// restarted hub holds none: a reconnecting editor asks `gateway/keys-held`, and hears this when its handover
    /// fills the set again.
    fn keys_changed(&self, before: &KeysHeld) {
        let now = self.gate.keys_held();
        if now != *before {
            self.broadcast("gateway/keys-changed", json!(now));
        }
    }

    /// `status`, for a caller that holds a token: the WAL's size read on this thread.
    pub fn status(&self, b: &saman::Blocking) -> HubStatus {
        let wal = self
            .wal_path()
            .map(|p| eitri::fs::metadata(b, p).map_or(0, |m| m.len()));
        self.status_with(wal)
    }

    /// `status`, for an async caller: the WAL's size read through the async file form.
    pub async fn status_async(&self) -> HubStatus {
        let wal = match self.wal_path() {
            Some(p) => Some(eitri::fs::metadata_async(p).await.map_or(0, |m| m.len())),
            None => None,
        };
        let mut status = self.status_with(wal);
        let search = self.search.index().state().await;
        status.embedder = search.embedder;
        status.watch = Some(search.watch);
        // counted at this call: a stored count would go stale with the next record
        if let Some(store) = &mut status.store
            && let Ok(unplaced) = self.work_db.unplaced().await
        {
            store.unplaced = unplaced;
        }
        status.degraded.splice(0..0, search.degraded);
        // the jobs that have not ended (a gate, a build): read from the job store at this call. `ratatoskr update` waits
        // for `busy` to be empty, so a restart never cuts a run short.
        // the hub makes `jobs.db` before the service starts: it knows that it was not there
        status.degraded.extend(self.core.exec.store_missing());
        match self.jobs_status().await {
            Ok(jobs) => {
                status.busy.extend(jobs.busy);
                status.degraded.extend(jobs.degraded);
            }
            // no answer is not an idle runner: an update waits, and the row says why
            Err(why) => {
                status.busy.push(format!("jobs not known: {why}"));
                status.degraded.push(runstav::methods::hub::Degraded {
                    part: "runners".into(),
                    kind: "down".into(),
                    why: format!("{why}; the disk cleanup waits too"),
                });
            }
        }
        status
    }

    /// What the jobs service says of its jobs, asked at this call; an error names why it is not known.
    async fn jobs_status(&self) -> Result<leidangr::port::calls::Status, String> {
        let asked = self.services.call(
            runstav::service::Service::Runners,
            leidangr::port::calls::STATUS,
            serde_json::Value::Null,
            None,
        );
        // timer: deadline — a service that lives and does not answer sends no event
        let answer = match crate::clock::timeout(JOBS_STATUS_WITHIN, asked).await {
            Ok(answered) => answered.map_err(|e| e.message)?,
            Err(lost) => return Err(format!("no answer: {lost}")),
        };
        serde_json::from_value(answer.result).map_err(|e| e.to_string())
    }

    /// The hub's `status`, WAL_BYTES being the WAL's size (none: no writer). It asks nobody, so it has nothing of the
    /// search (`embedder`, `watch`, its rows of `degraded`): the wire's `status` is [`Front::status_async`], and this one
    /// is for the tests that read the other fields.
    fn status_with(&self, wal_bytes: Option<u64>) -> HubStatus {
        let schema = self.schema.load(Ordering::Relaxed);
        let store = self.store_status(schema, wal_bytes);
        HubStatus {
            origin: None,
            pid: u64::from(self.pid),
            socket: Some(self.socket.to_string_lossy().into_owned()),
            started: Some(self.started.clone()),
            proto: Some(u64::from(registry::PROTO)),
            proto_min: Some(u64::from(registry::PROTO_MIN)),
            records: Some(u64::from(registry::RECORDS)),
            drgnx_version: Some(commit().into()),
            schema: Some(u64::from(schema)),
            store: Some(store),
            mcp: Some(self.mcp.status()),
            runtime: Some(Runtime {
                version: env!("CARGO_PKG_VERSION").into(),
                commit: commit().into(),
            }),
            refusals: Some(saman::lock(&self.refusals).status()),
            job_agents: Some(JOB_AGENTS.into()),
            gateway: Some(self.gate.status()),
            gateway_port: None,
            registrations: None,
            settings: Some(self.settings.current().status()),
            busy: self.core.agents.busy_ids(),
            recording: crate::recording::status(),
            watch: None,
            pressure: self.pressure_status(),
            disk_pressure: self.disk_pressure_status(),
            held_readers: self.held_readers_status(),
            degraded: Vec::new(),
            deny_list: self.search.deny_status(),
            embedder: None,
        }
    }

    /// `status.pressure`: the newest `store-pressure/*` fact of each store, as the bus holds it. The store threads publish
    /// their own pressure (the one writer each); nothing here walks the stores or asks them.
    fn pressure_status(&self) -> Vec<runstav::methods::hub::StorePressure> {
        let now_ms = stund::wall()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX));
        self.bus
            .bus()
            .lasts_of(runstav::methods::hub::PRESSURE_FACTS)
            .iter()
            .filter_map(|c| runstav::methods::hub::StorePressure::from_change(c, now_ms))
            .collect()
    }

    /// `status.disk_pressure`: the newest `disk-pressure/*` fact of each disk, as the bus holds it (each disk publishes its
    /// own; nothing here asks a store or a disk).
    fn disk_pressure_status(&self) -> Vec<runstav::methods::hub::DiskPressure> {
        let now_ms = stund::wall()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX));
        self.bus
            .bus()
            .lasts_of(runstav::methods::hub::DISK_FACTS)
            .iter()
            .filter_map(|c| runstav::methods::hub::DiskPressure::from_change(c, now_ms))
            .collect()
    }

    /// `status.held_readers`: the newest `store-readers/*` fact of each store, as the bus holds it (each store's read lane
    /// publishes its own; nothing here asks a store). A store whose last fact is an empty list is not listed.
    pub fn held_readers_status(&self) -> Vec<runstav::methods::hub::StoreReaders> {
        let now_ms = stund::wall()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX));
        self.bus
            .bus()
            .lasts_of(runstav::methods::hub::READERS_FACTS)
            .iter()
            .filter_map(|c| runstav::methods::hub::StoreReaders::from_change(c, now_ms))
            .collect()
    }

    /// The settings files read again when a stamp changed (at start, and when a session starts); the problems the last
    /// read did not have go to the subscribers as notices.
    pub async fn refresh_settings(&self) {
        for n in self.settings.expire(eykt::clock::now()) {
            self.broadcast("notice", n);
        }
        for n in self.settings.refresh().await {
            self.broadcast("notice", n);
        }
        // a front with no config folder (a test's) keeps the table it was given
        if self.settings.is_open() {
            self.apply_settings();
        }
        // the matrix or the deny list may have changed: that is a change of `settings` on the bus (the settings publish
        // it when what is in effect moved), which the browser sessions' web proxies follow and read again at once
    }

    /// The variables that hold a provider's key, for the providers in effect: `env/set`, a user's job and
    /// `agents/start`'s `env` never take them.
    pub(crate) fn provider_key_envs(&self) -> Vec<String> {
        let current = self.settings.current();
        crate::settings::providers::effective(
            &crate::settings::defaults().presets,
            &current.loaded.values.ai_providers,
        )
        .into_iter()
        .filter_map(|p| p.key_env.clone())
        .collect()
    }

    /// The provider table in effect (the settings files and the global overrides) is the gateway's.
    pub fn apply_settings(&self) {
        if let Err(e) = self.gate.apply(&self.settings.current().loaded.providers) {
            tracing::warn!("the settings' provider table does not apply: {}", e.message);
        }
        self.gate.apply_clearing(self.settings.clear_rule());
        // the embed role, its servers and `search.builtin` are settings
        self.search.entities().moved();
    }

    /// `config/settings`: the editor's values of PROJECT (none: global) kept as last good and put to work.
    pub(crate) async fn config_settings(
        &self,
        p: runstav::methods::config::SettingsParams,
    ) -> Result<runstav::methods::config::SettingsApplied, Error> {
        let list = p
            .overrides
            .into_inner()
            .into_iter()
            .map(|o| crate::settings::overrides::Override {
                name: o.name.into_inner(),
                value: o.value.0,
                source: o.source.into_inner(),
            })
            .collect();
        let project = p.project.map(|p| p.into_inner());
        for n in self.settings.expire(eykt::clock::now()) {
            self.broadcast("notice", n);
        }
        // a trust key's override is held for the user, never applied by this call
        let out = self
            .settings
            .ask_overrides(project.as_deref(), list)
            .await?;
        self.settings_moved();
        Ok(runstav::methods::config::SettingsApplied {
            applied: out.applied,
            pending: out
                .pending
                .into_iter()
                .map(|p| runstav::methods::config::SettingPending {
                    id: p.id,
                    key: p.key,
                    old: p.old.map(runstav::methods::config::SettingValue),
                    old_from: p.old_from,
                    new: runstav::methods::config::SettingValue(p.new),
                    origin: p.origin,
                    project: p.project,
                })
                .collect(),
        })
    }

    /// `settings/get`: a setting's value in effect, its source, and every level that sets it.
    pub(crate) async fn settings_get(
        &self,
        p: runstav::methods::settings::GetParams,
    ) -> Result<runstav::methods::settings::Got, Error> {
        let settings = self.settings.clone();
        let key = p.key.into_inner();
        let folder = p.project.map(|f| std::path::PathBuf::from(f.into_inner()));
        let k = key.clone();
        let e = crate::clock::blocking(move |b| settings.explain(b, &k, folder.as_deref()))
            .await
            .map_err(settings_internal)?
            .map_err(settings_refused)?;
        Ok(runstav::methods::settings::Got {
            key,
            value: e.value,
            from: e.from,
            layers: e
                .layers
                .into_iter()
                .map(|l| runstav::methods::settings::Layer {
                    level: l.level.to_owned(),
                    value: l.value,
                    file: l.file.map(|f| f.display().to_string()),
                })
                .collect(),
        })
    }

    /// `config/style`: the writing style in effect for the project: the setting `ai.writing-style`, resolved to its name
    /// and text (none when it is empty).
    pub(crate) async fn config_style(
        &self,
        p: runstav::methods::config::StyleParams,
    ) -> Result<runstav::methods::config::StyleAnswer, Error> {
        let settings = self.settings.clone();
        let folder = p.project.map(|f| std::path::PathBuf::from(f.into_inner()));
        let name = crate::clock::blocking(move |b| {
            settings.explain(b, "ai.writing-style", folder.as_deref())
        })
        .await
        .map_err(settings_internal)?
        .map_err(settings_refused)?
        .value
        .as_str()
        .unwrap_or_default()
        .to_owned();
        let style = crate::clock::blocking(move |b| hattr::styles::of_setting(b, &name))
            .await
            .map_err(settings_internal)?
            .map_err(settings_refused)?;
        Ok(runstav::methods::config::StyleAnswer {
            name: style.as_ref().map(|s| s.name.clone()),
            text: style.map(|s| s.text),
        })
    }

    /// `settings/set`: a value into one level's file, then the hub reads its files again.
    pub(crate) async fn settings_set(
        &self,
        p: runstav::methods::settings::SetParams,
    ) -> Result<runstav::methods::settings::SetDone, Error> {
        let settings = self.settings.clone();
        let key = p.key.into_inner();
        let folder = p.project.map(|f| std::path::PathBuf::from(f.into_inner()));
        let (k, v, level) = (key.clone(), p.value.0, p.level.clone());
        let file = crate::clock::blocking(move |b| {
            settings.set_level(b, &k, v, &level, folder.as_deref())
        })
        .await
        .map_err(settings_internal)?
        .map_err(settings_refused)?;
        self.refresh_settings().await;
        Ok(runstav::methods::settings::SetDone {
            key,
            level: p.level,
            file: file.display().to_string(),
        })
    }

    /// `config/settings-confirm`: the user's answer to a held override.
    pub(crate) async fn config_settings_confirm(
        &self,
        p: runstav::methods::config::SettingsConfirmParams,
    ) -> Result<runstav::methods::config::SettingsConfirmed, Error> {
        let done = self.settings.confirm(p.id.as_str(), p.allow).await?;
        for n in done.notices {
            self.broadcast("notice", n);
        }
        if done.applied {
            self.settings_moved();
        }
        Ok(runstav::methods::config::SettingsConfirmed {
            applied: done.applied,
        })
    }

    /// What follows a change of the overrides: the gateway's table, the plugin list, the answers.
    fn settings_moved(&self) {
        self.apply_settings();
        // the plugin list is a setting: a running session's snapshot says when the set it started with has moved
        self.mcp.plugins_refresh();
        // `agents.outside-manager` moves what the outside managers' bridges are served
        self.mcp.outside_refresh();
        // an override of a project may move what is in effect for it with the values for no project as they were: one
        // change of `settings`, which the browser sessions' web proxies follow
        self.settings.moved();
    }

    /// `status.store`: with the hub's graph writer, its opening rule's last answer (why the file could not be made, in
    /// `failed`) and the WAL's size. Whether it is ready is the writer's own answer, never the schema read at the tick.
    fn store_status(&self, schema: u32, wal_bytes: Option<u64>) -> StoreStatus {
        let StoreMarks { instance, rebuilt } = saman::lock(&self.store_marks).clone();
        let mut st = StoreStatus {
            schema: u64::from(schema),
            writer: WriterState::NotReady,
            writes: self.writer.signals.writes(),
            instance,
            rebuilt,
            unplaced: None,
            not_ready: None,
            stores: crate::doctor::store_outcomes(),
            failed: None,
            wal_bytes: None,
            last_backup: None,
            backup_ok: None,
            batches: None,
            replays: None,
            readers: None,
            gave_back: None,
        };
        if let Some(g) = self.tools.graph() {
            st.readers = Some(g.pool.in_use() as u64);
            if let Some((at, ok)) = crate::backup_timer::last().attempt {
                st.last_backup = Some(stund::rfc3339(at));
                st.backup_ok = Some(ok);
            }
        }
        if let Some(w) = self.writer.db.graph_writer() {
            let ws = w.status();
            st.batches = Some(ws.batches);
            st.replays = Some(ws.replays);
            st.gave_back = ws.gave_back.map(|g| runstav::methods::hub::GaveBack {
                bytes: g.bytes,
                ms: g.ms,
            });
            // the store's state is the one record of whether the file is open, and why not
            let state = w.state();
            st.writer = match &state {
                urdr::StoreState::Ready => WriterState::Ready,
                _ => WriterState::NotReady,
            };
            match state {
                urdr::StoreState::Ended(urdr::state::End::Failed(why)) => st.failed = Some(why),
                urdr::StoreState::NotReady(urdr::state::NotReady::Refused(why)) => {
                    st.not_ready = Some(why)
                }
                _ => {}
            }
            st.wal_bytes = wal_bytes;
        }
        st
    }

    /// The graph writer's WAL file, when the hub has a writer: its size is the one read of the files in `status`.
    fn wal_path(&self) -> Option<PathBuf> {
        let w = self.writer.db.graph_writer()?;
        let mut wal = w.path().as_os_str().to_owned();
        wal.push("-wal");
        Some(PathBuf::from(wal))
    }

    /// Where the connection S comes from, with what the hub knows now.
    pub(crate) fn origin(&self, s: &Session) -> crate::origin::Origin {
        s.peer.origin(self.outside(), |pid, start| {
            self.core.terms.started(pid, start)
        })
    }

    /// Count and log a refusal on connection CONN of CLASS.
    fn refused(&self, conn: u64, class: Class, method: Option<&str>, error: &Error) {
        saman::lock(&self.refusals).note(stund::rfc3339(now()), conn, class, method, error);
    }

    /// One line of the connection S, whose answers go to OUT: the dispatcher's checks, then the handler (a failure
    /// is `internal`; a refusal of its own, such as a wrong proof, is counted like the dispatcher's).  A
    /// notification is dispatched and never answered.
    pub async fn line(&self, s: &mut Session, out: &Arc<Outbox>, text: &str) {
        // what a program of an agent may not do is refused here, before a service or a handler sees the call
        let (dispatched, counted) = {
            let mut counted = None;
            let dispatched = dispatch::prelude_judged(s.class, s.proto, text, &mut |method| {
                if s.class != Class::User {
                    return None;
                }
                let verdict =
                    crate::gate::judge(method, &self.origin(s), self.settings.refuses_programs());
                counted = verdict.count;
                verdict.refuse
            });
            (dispatched, counted)
        };
        if let Some(line) = counted {
            crate::workbench::count_word(self, &line).await;
        }
        let call = match dispatched {
            Ok(c) => c,
            Err(ErrorAnswerOrDrop::Elsewhere(r)) => {
                let caller = s.caller();
                let caller = runstav::service::LinkCaller {
                    class: caller.class,
                    sid: caller.sid,
                    job: caller.job,
                    conn_id: caller.conn_id,
                };
                // `drgnx packs install` changed the lock: each follower is told, and the search reads the packs
                if r.method == "search/packs-reload" {
                    self.packs.disk_moved();
                }
                self.services.forward(*r, Some(caller), s.conn, out);
                return;
            }
            Err(ErrorAnswerOrDrop::Drop(why)) => {
                tracing::info!(conn = s.conn, "dropped {why}");
                return;
            }
            Err(ErrorAnswerOrDrop::Refused(r)) => {
                self.refused(s.conn, s.class, r.method.as_deref(), &r.error);
                if let Some(id) = r.id {
                    out.push(answer_line(
                        s.conn,
                        r.method.as_deref(),
                        id,
                        Err(r.error),
                        vec![],
                    ));
                }
                return;
            }
        };
        self.run(s, out, text, call).await;
    }

    /// The handler of CALL, and its answer.
    async fn answer(&self, s: &mut Session, out: &Arc<Outbox>, call: Call) {
        let Call {
            id,
            method,
            params,
            ignored,
        } = call;
        let caller = s.caller();
        let mut stop = false;
        let mut restart = false;
        // a new subscriber hears which keys kept registrations need, and the settings' problems, after its answer
        let mut need_keys = None;
        let mut settings_notices = Vec::new();
        // a settled card may be the one a session's permission request waits on (a matrix Ask)
        let settled = match &params {
            Params::CardsSettle(p) => i64::try_from(p.card).ok(),
            _ => None,
        };
        let result = match params {
            Params::Hello(p) => {
                let schema = self.schema.load(Ordering::Relaxed);
                let r = hello::hello(s, &self.cap, &p, schema).map(|r| json!(r));
                // the connection carries an editor session: its terminals draw on it once it subscribes
                if r.is_ok()
                    && let Some(session) = &p.session
                {
                    self.core.terms.note_session(s.conn, session.as_str());
                }
                r
            }
            Params::Ping(_) => Ok(json!({"pid": self.pid})),
            Params::ServicesList(_) => Ok(json!(self.services.list())),
            Params::ServicesRestart(p) => Ok(json!(self.services.restart(p.service))),
            Params::Status(_) => {
                let mut status = self.status_async().await;
                status.origin = Some(self.origin(s).words());
                Ok(json!(status))
            }
            Params::StallsList(_) => Ok(json!(self.stalls.list())),
            Params::Subscribe(_) => {
                self.editors.subscribe(s.conn, out.clone());
                // the events reach this connection now: its session's terminals draw here, from a reset each
                if let Some(session) = self.core.terms.session_of(s.conn) {
                    let (terms, conn) = (self.core.terms.clone(), s.conn);
                    annall::done(
                        saman::blocking::FS
                            .run("term-hello", move |b| terms.hello(b, conn, &session))
                            .await,
                        "term-hello",
                    );
                }
                need_keys = self.gate.pending_need_keys();
                settings_notices = self.settings.current().notices();
                Ok(json!(true))
            }
            // the change bus: the connection's cursors, its pump of changes and resyncs, the stores' heads
            Params::BusSubscribe(p) => Ok(json!(self.bus.subscribe(s.conn, out, p.cursors))),
            Params::BusUnsubscribe(_) => {
                self.bus.unsubscribe(s.conn);
                Ok(json!(true))
            }
            Params::BusHeads(_) => Ok(json!(self.bus.heads())),
            Params::Shutdown(_) => {
                stop = !self.ignore_shutdown.load(Ordering::Relaxed);
                Ok(json!(true))
            }
            Params::BrowserCheck(_) => {
                arm!({
                    self.refresh_settings().await;
                    Ok(json!(crate::browser::check::run(self).await))
                })
            }
            Params::BrowserFound(_) => Ok(json!(crate::browser::check::found(self).await)),
            Params::Restart(_) => {
                restart = true;
                Ok(json!(true))
            }
            Params::EventsSince(p) => self
                .work_db
                .events_since(p.since, p.limit)
                .await
                .map(|page| json!(page))
                .map_err(|e| internal(e.message().to_owned())),
            Params::CoordNotify(_) => {
                self.writer.signals.events_soon();
                self.writer.signals.notify_soon();
                Ok(json!(true))
            }
            // a session starts on the settings as the file says now
            Params::McpSession(p) => arm!(crate::workbench::mcp_session(self, p).await),
            Params::McpSessionClose(p) => {
                arm!(self.mcp.close(p.sid.as_str()).await.map(|b| json!(b)))
            }
            // the answer goes out first; the connection loop then hands the connection to MCP
            // with the role the user bound for its kind in its folder's project (none: unbound)
            Params::McpAttach(p) => match sessions::outside(s, p.kind.as_str()) {
                Ok(who) => {
                    // `outside` refused a connection with no peer pid
                    let a = crate::outside::attach(self, who, s.peer_pid.unwrap_or(0))
                        .await
                        .at(p.tier);
                    let identity = a.who.id().unwrap_or_default().to_owned();
                    s.attach = Some(a);
                    Ok(json!(AttachAnswer { identity }))
                }
                Err(e) => Err(e),
            },
            // what a caller is served: computed now, from the one owner
            Params::ToolsSurface(p) => Ok(json!(verk::surface::answer(&p))),
            // the gateway's
            Params::Spend(p) => arm!(self.gate.spend(&caller, p).await.map(|r| json!(r))),
            Params::GatewayRegister(p) => {
                let before = self.gate.keys_held();
                let peer = s.peer_pid;
                let r = arm!(self.gate.register(p, peer, self).await.map(|r| json!(r)));
                self.keys_changed(&before);
                r
            }
            Params::GatewayUnregister(p) => {
                arm!(self.gate.unregister(&p.token.0).await.map(|b| json!(b)))
            }
            Params::GatewayKeys(p) => self.gate.protects_keys().map(|()| {
                let before = self.gate.keys_held();
                self.gate.take_keys(p.keys);
                self.keys_changed(&before);
                json!(true)
            }),
            Params::GatewayRevokeKey(p) => {
                let before = self.gate.keys_held();
                let had = self.gate.revoke_key(p.provider.as_str());
                self.keys_changed(&before);
                Ok(json!(had))
            }
            Params::GatewayEditorToken(_) => {
                let peer = s.peer_pid;
                arm!(self.gate.editor_token(peer).await.map(|r| json!(r)))
            }
            Params::GatewayKeysHeld(_) => Ok(json!(self.gate.keys_held())),
            Params::GatewaySetBudget(p) => arm!(self.gate.set_budget(p).await.map(|b| json!(b))),
            Params::ConfigSettings(p) => arm!(self.config_settings(p).await.map(|r| json!(r))),
            Params::ConfigSettingsConfirm(p) => {
                arm!(self.config_settings_confirm(p).await.map(|r| json!(r)))
            }
            Params::ConfigStyle(p) => arm!(self.config_style(p).await.map(|r| json!(r))),
            Params::AgentsTrustFolder(p) => arm!(self.trust_folder(p).await.map(|r| json!(r))),
            Params::AgentsRulesPropose(p) | Params::AgentsRulesTry(p) => {
                arm!(self.rules_read(p).await.map(|r| json!(r)))
            }
            Params::AgentsRulesCard(p) => arm!(self.rules_card(&caller, p).await.map(|r| json!(r))),
            Params::AgentsRulesAdd(p) => arm!(self.rules_add(&caller, p).await.map(|r| json!(r))),
            Params::AgentsRulesList(p) => arm!(self.rules_list(p).await.map(|r| json!(r))),
            Params::AgentsRulesRemove(p) => {
                arm!(self.rules_remove(&caller, p).await.map(|r| json!(r)))
            }
            Params::AgentsRulesRestore(p) => {
                arm!(self.rules_restore(&caller, p).await.map(|r| json!(r)))
            }
            Params::SettingsGet(p) => arm!(self.settings_get(p).await.map(|r| json!(r))),
            Params::SettingsSet(p) => arm!(self.settings_set(p).await.map(|r| json!(r))),
            Params::ConfigChanged(_) => arm!({
                self.refresh_settings().await;
                Ok(json!(true))
            }),
            Params::EnvSet(p) => {
                let vars = p
                    .env
                    .into_inner()
                    .into_iter()
                    .map(|v| (v.name.as_str().to_owned(), v.value.into_inner()))
                    .collect();
                let applied = self.shell_env.set(vars, &self.provider_key_envs());
                if !applied.is_empty() {
                    self.core.shell_moved.send_modify(|n| *n += 1);
                }
                Ok(json!(EnvSetResult { applied }))
            }
            // the agents' settings tools: the editor's answers (crate::settings::agents)
            Params::SettingsConfirm(p) => {
                let (tx, ok) = (i64::try_from(p.tx).unwrap_or(i64::MAX), p.ok);
                let error = p.error.as_ref().map(|e| e.to_string());
                let r = arm!(crate::graph::settings_confirm(&self.writer, &caller, p).await);
                if r.is_ok() {
                    self.editors.confirmed(tx, ok, error);
                }
                r
            }
            Params::SettingsExplained(p) => {
                let rows = p
                    .settings
                    .into_inner()
                    .into_iter()
                    .map(|o| Value::Object(o.into_inner()))
                    .collect();
                Ok(json!(self.editors.explained(p.req, rows)))
            }
            // the agent API of the UI: the editor's answer to an agent's ui-call (kall::editors)
            Params::UiAnswered(p) => {
                let answer = if p.ok {
                    Ok(p.result
                        .map_or(Value::Null, |o| Value::Object(o.into_inner())))
                } else {
                    Err(p.error.unwrap_or_default())
                };
                Ok(json!(self.editors.ui_answered(s.conn, p.req, answer)))
            }
            // the Explorer's listing of one folder, with its watch (crate::explorer::list)
            Params::ExplorerList(p) => arm!(
                crate::explorer::list(self.explorer.clone(), caller.conn_id, p)
                    .await
                    .map(|r| json!(r))
            ),
            // whether files are private, asked fresh of the deny list and of git (crate::private)
            Params::FilesPrivate(p) => {
                arm!(crate::private::private(self, p).await.map(|r| json!(r)))
            }
            // the pair door: the editor's answers to pair-apply, pair-reconcile and pair-read (crate::pair::door)
            Params::PairAnswer(p) => Ok(json!(self.pair.answer(s.conn, p))),
            Params::PairReadAnswer(p) => Ok(json!(self.pair.read_answer(s.conn, p))),
            // the files this editor has open (crate::pair::open_set)
            Params::PairOpen(p) => {
                let file = opened(&p.file).await;
                Ok(json!(self.pair.open_ev(OpenEv::Open {
                    conn: s.conn,
                    file,
                    kind: p.kind,
                })))
            }
            Params::PairClosed(p) => {
                let file = opened(&p.file).await;
                Ok(json!(
                    self.pair.open_ev(OpenEv::Closed { conn: s.conn, file })
                ))
            }
            Params::PairOpenSet(p) => {
                let mut files = Vec::with_capacity(p.files.len());
                for o in &p.files {
                    files.push((opened(&o.file).await, o.kind));
                }
                Ok(json!(self.pair.open_ev(OpenEv::Set {
                    conn: s.conn,
                    files,
                })))
            }
            // hub-built rows (`view/*`)
            // a terminal's view (`term:<id>`): its worker keeps the rows, versions and acknowledgements
            Params::ViewEnv(p) if crate::term::methods::view_id(&p.view).is_some() => {
                let id = crate::term::methods::view_id(&p.view).unwrap_or_default();
                Ok(json!(self.core.terms.env(id, p.epoch, p.rows_in_sja)))
            }
            Params::ViewResync(p) if crate::term::methods::view_id(&p.view).is_some() => {
                let id = crate::term::methods::view_id(&p.view).unwrap_or_default();
                Ok(json!(
                    self.core
                        .terms
                        .send(id, &glugg::proto::In::Resync { model: p.model })
                ))
            }
            Params::ViewAck(p) if crate::term::methods::view_id(&p.view).is_some() => {
                let id = crate::term::methods::view_id(&p.view).unwrap_or_default();
                let msg = glugg::proto::In::Ack { version: p.version };
                Ok(json!(self.core.terms.send(id, &msg)))
            }
            p @ (Params::TermOpen(_)
            | Params::TermConfig(_)
            | Params::TermKey(_)
            | Params::TermText(_)
            | Params::TermPaste(_)
            | Params::TermFocus(_)
            | Params::TermClipboardReply(_)
            | Params::TermVisible(_)
            | Params::TermMouse(_)
            | Params::TermResize(_)
            | Params::TermScroll(_)
            | Params::TermFetch(_)
            | Params::TermSearch(_)
            | Params::TermTextRange(_)
            | Params::TermClose(_)
            | Params::TermList(_)
            | Params::TermSessionEnd(_)
            | Params::TermAttach(_)) => {
                let conn = s.conn;
                // kept with a terminal that `term/open` starts, and with one that the call writes into
                let by_agent = self.origin(s).agent_behind();
                arm!(crate::term::methods::serve(&self.core.terms, conn, by_agent, p).await)
            }
            Params::OrchEvidence(p) => {
                arm!(
                    crate::orch::evidence::list(self, &caller, p)
                        .await
                        .map(|b| json!(b))
                )
            }
            // hub-built rows are switched off: only a terminal has a view now
            Params::ViewEnv(p) => Err(not_a_view(&p.view)),
            Params::ViewResync(p) => Err(not_a_view(&p.view)),
            Params::ViewAck(p) => Err(not_a_view(&p.view)),
            Params::FoldsSave(p) => {
                arm!(
                    crate::editor::anchors::save(self, &caller, p)
                        .await
                        .map(|b| json!(b))
                )
            }
            Params::FoldsLoad(p) => {
                arm!(
                    crate::editor::anchors::load(self, &caller, p)
                        .await
                        .map(|r| json!(r))
                )
            }
            // the git commands of source control (git_actions)
            Params::GitStage(p) => arm!(
                laekr::git_actions::stage(&self.shell_env, p)
                    .await
                    .map(|b| json!(b))
            ),
            Params::GitUnstage(p) => arm!(
                laekr::git_actions::unstage(&self.shell_env, p)
                    .await
                    .map(|b| json!(b))
            ),
            Params::GitDiscard(p) => {
                arm!(crate::review::discard(self, p).await.map(|b| json!(b)))
            }
            Params::GitCommit(p) => arm!(
                laekr::git_actions::commit(&self.shell_env, p)
                    .await
                    .map(|r| json!(r))
            ),
            Params::GitUndoCommit(p) => {
                arm!(
                    laekr::git_actions::undo_commit(&self.shell_env, p)
                        .await
                        .map(|b| json!(b))
                )
            }
            Params::GitRemote(p) => {
                let root = p.root.as_str().to_owned();
                arm!(
                    laekr::git_actions::remote(self, &caller, p, Some(self.writing(&root)))
                        .await
                        .map(|r| json!(r))
                )
            }
            Params::GitRemoteStop(p) => laekr::git_actions::remote_stop(self, p).map(|b| json!(b)),
            Params::GitBranches(p) => arm!(laekr::git_actions::branches(p).await.map(|r| json!(r))),
            // git does not say which files these wrote: each change in the repository is unsure
            Params::GitCheckout(p) => {
                let _writing = self.writing(p.root.as_str());
                arm!(
                    laekr::git_actions::checkout(&self.shell_env, p)
                        .await
                        .map(|b| json!(b))
                )
            }
            Params::GitStash(p) => {
                let _writing = self.writing(p.root.as_str());
                arm!(
                    laekr::git_actions::stash(&self.shell_env, p)
                        .await
                        .map(|b| json!(b))
                )
            }
            Params::GitDeleteBranch(p) => {
                arm!(
                    laekr::git_actions::delete_branch(&self.shell_env, p)
                        .await
                        .map(|b| json!(b))
                )
            }
            // the agent core's (`agents/*`, `job/*`, `exec/*`, …)
            // the jobs service's rows: the dispatcher forwards them before it asks the front
            Params::ExecStart(_)
            | Params::ExecBump(_)
            | Params::ExecGet(_)
            | Params::ExecList(_)
            | Params::ExecStop(_)
            | Params::ExecLog(_)
            | Params::ExecLogSubscribe(_)
            | Params::ExecLogUnsubscribe(_)
            | Params::JobsProjectAdd(_)
            | Params::JobsProjectList(_)
            | Params::JobsProjectRemove(_)
            | Params::JobsAllow(_)
            | Params::JobsMove(_)
            | Params::JobsForce(_)
            | Params::JobsPause(_)
            | Params::JobsResume(_)
            | Params::JobsPriority(_)
            | Params::JobsProjectSend(_)
            | Params::RunnersList(_)
            | Params::RunnersProbeHost(_)
            | Params::RunnersAdd(_)
            | Params::RunnersCheck(_)
            | Params::RunnersBench(_)
            | Params::RunnersUpgrade(_)
            | Params::RunnersSet(_)
            | Params::RunnersDisk(_)
            | Params::RunnersDiskWhy(_)
            | Params::RunnersNet(_)
            | Params::RunnersReclaim(_)
            | Params::RunnersPin(_)
            | Params::RunnersTelemetrySubscribe(_)
            | Params::RunnersTelemetryRange(_)
            | Params::RunnersFeature(_)
            | Params::RunnersUnbench(_)
            | Params::RunnersPause(_)
            | Params::RunnersResume(_)
            | Params::RunnersRemove(_)
            | Params::JobsCheck(_)
            | Params::JobsCheckState(_)
            | Params::JobsChecks(_)
            | Params::JobsStatus(_)
            | Params::JobsReads(_)
            | Params::JobsWhy(_)
            | Params::JobsTests(_)
            | Params::JobsTestsSubscribe(_)
            | Params::JobsTestsUnsubscribe(_)
            | Params::JobsHistory(_)
            | Params::JobsDisk(_)
            | Params::JobsPeaks(_)
            | Params::JobsPin(_)
            | Params::JobsArtifacts(_)
            | Params::JobsRetire(_)
            | Params::JobsGreen(_)
            | Params::JobsOutput(_)
            | Params::JobsRecordsPrune(_)
            | Params::JobsRecordsForget(_)
            | Params::RunnersGraph(_)
            | Params::RunnersWhy(_)
            | Params::RunnersUses(_)
            | Params::RunnersSwitch(_)
            | Params::RunnersAudit(_) => unserved(method),
            p @ (Params::AgentsList(_)
            | Params::AgentsRows(_)
            | Params::AgentsProfiles(_)
            | Params::AgentsForget(_)
            | Params::ReviewFilesOf(_)
            | Params::ReviewFile(_)
            | Params::ReviewKeep(_)
            | Params::ReviewUnkeep(_)
            | Params::ReviewUndo(_)
            | Params::ReviewTakeBack(_)
            | Params::ReviewKeptTexts(_)
            | Params::ReviewKeptText(_)
            | Params::UndoCard(_)
            | Params::UndoStart(_)
            | Params::UndoStop(_)
            | Params::UndoContinue(_)
            | Params::UndoState(_)
            | Params::UndoRunsOf(_)
            | Params::UndoSeen(_)
            | Params::UndoTurns(_)
            | Params::UndoTold(_)
            | Params::UndoUntell(_)
            | Params::AgentsConversationList(_)
            | Params::AgentsConversationDelete(_)
            | Params::AgentsConversationClean(_)
            | Params::AgentsTalkOpen(_)
            | Params::AgentsTalkPage(_)
            | Params::AgentsTalkBlock(_)
            | Params::AgentsTalkClose(_)
            | Params::AgentsTalkFocus(_)
            | Params::AgentsStart(_)
            | Params::AgentsGet(_)
            | Params::AgentsSend(_)
            | Params::AgentsStop(_)
            | Params::AgentsKill(_)
            | Params::AgentsPermission(_)
            | Params::AgentsDo(_)
            | Params::AgentsMove(_)
            | Params::AgentsRole(_)
            | Params::AgentsSlice(_)
            | Params::AgentsEntriesSubscribe(_)
            | Params::AgentsEntriesUnsubscribe(_)
            | Params::AgentsToolInput(_)
            | Params::AgentsToolOutput(_)
            | Params::AgentsPause(_)
            | Params::AgentsBackgroundCancel(_)
            | Params::AgentsBackgroundOutput(_)
            | Params::AgentsContextDrop(_)
            | Params::AgentsContextPin(_)
            | Params::AgentsCompactPreview(_)
            | Params::AgentsConfig(_)
            | Params::AgentsExplain(_)
            | Params::AgentsHuddleStart(_)
            | Params::AgentsHuddleGet(_)
            | Params::AgentsGrants(_)
            | Params::AgentsGrantsRevoke(_)
            | Params::AgentsWheelTake(_)
            | Params::AgentsWheelGive(_)
            | Params::AgentsWheelSaved(_)
            | Params::AgentsPair(_)
            | Params::AgentsFollow(_)
            | Params::AgentsUnfollow(_)
            | Params::AgentsProbe(_)
            | Params::AgentsHookSession(_)
            | Params::AgentsHookCall(_)
            | Params::AgentsIdCheck(_)
            | Params::MessagesRetract(_)
            | Params::JobPropose(_)
            | Params::JobStartTask(_)
            | Params::JobApprove(_)
            | Params::JobOrder(_)
            | Params::JobBlock(_)
            | Params::JobUnblock(_)
            | Params::JobStop(_)
            | Params::JobStatus(_)
            | Params::JobCard(_)
            | Params::JobReply(_)
            | Params::JobDismiss(_)
            | Params::JobReassign(_)
            | Params::JobResume(_)
            | Params::MatrixGet(_)
            | Params::MatrixCheck(_)
            | Params::PresenceSet(_)
            | Params::PlansGet(_)
            | Params::PlansWrite(_)
            | Params::ReportsGet(_)
            | Params::DecisionsEffects(_)
            | Params::DecisionsAccept(_)
            | Params::BriefBuild(_)
            | Params::BriefSet(_)
            | Params::TimelineGet(_)
            | Params::BudgetGet(_)
            | Params::BudgetTreePage(_)
            | Params::BudgetSet(_)
            | Params::BudgetRaise(_)
            | Params::PaceGet(_)
            | Params::ForecastGet(_)
            | Params::ForecastPlan(_)
            | Params::ForecastStart(_)
            | Params::ForecastSession(_)
            | Params::ForecastAccuracy(_)
            | Params::SayStart(_)
            | Params::SayRevise(_)
            | Params::SayEnd(_)
            | Params::RecordsImport(_)
            | Params::PastSearch(_)
            | Params::PastOpen(_)
            | Params::PastResume(_)
            | Params::PastRescan(_)
            | Params::PastStatus(_)
            | Params::RecordsStatus(_)
            | Params::RecordsConflict(_)
            | Params::RecordsResolve(_)
            | Params::RecordsWrite(_)
            | Params::RecordsRead(_)
            | Params::RecordsForgetRoot(_)
            | Params::RecordsAdopt(_)
            | Params::RecordsMirrors(_)
            | Params::RecordsSaved(_)
            | Params::RecordsWriteRefusal(_)
            | Params::RecordsClaim(_)
            | Params::RecordsRelease(_)
            | Params::RecordsEdited(_)
            | Params::QueueList(_)
            | Params::QueueWrite(_)
            | Params::LanesList(_)
            | Params::LanesBrief(_)
            | Params::FlakesList(_)
            | Params::FlakesWrite(_)
            | Params::RecordsMirrorKind(_)
            | Params::MemoryWriteOp(_)
            | Params::MemoryReadOp(_)
            | Params::OutsideBind(_)
            | Params::OutsideUnbind(_)
            | Params::OutsideBindings(_)
            | Params::MachinesReport(_)
            | Params::MachinesMove(_)
            | Params::CommentsAdd(_)
            | Params::CommentsReply(_)
            | Params::CommentsList(_)
            | Params::CommentsResolve(_)
            | Params::MachinesList(_)
            | Params::HistoryRevertPreview(_)
            | Params::HistoryRevertApply(_)
            | Params::HistoryFork(_)
            | Params::HistoryForkDrop(_)
            | Params::HistoryCompare(_)
            | Params::HistoryBlame(_)
            | Params::HistoryMarks(_)
            | Params::HistoryForgetText(_)
            | Params::HistoryHunks(_)
            | Params::GitBlame(_)
            | Params::GitBlameLine(_)
            | Params::HistoryLinePositions(_)
            | Params::HistoryEolFit(_)
            | Params::GitStageHunk(_)
            | Params::HistoryHunksHead(_)
            | Params::HistoryTake(_)
            | Params::HistoryRedo(_)
            | Params::HistoryOpHunks(_)
            | Params::HistoryProvenance(_)
            | Params::HistoryRevertHunk(_)
            | Params::PluginsList(_)
            | Params::PluginsApprove(_)
            | Params::PluginsDisable(_)
            | Params::RunnersKeys(_)
            | Params::RunnersKeysHeld(_)
            | Params::WorkConclusions(_)
            | Params::ReviewEffects(_)
            | Params::AgentsPresenceSubscribe(_)
            | Params::AgentsPresenceGet(_)
            | Params::AgentsBufferWatch(_)
            | Params::AgentsBufferUnwatch(_)
            | Params::WorkTargetSet(_)
            | Params::WorkFiles(_)
            | Params::WorkHunks(_)
            | Params::WorkFileAt(_)
            | Params::AgentsResume(_)) => arm!(
                crate::agent_core::serve(self, &caller, p)
                    .await
                    .unwrap_or_else(|_| unserved(method))
            ),
            // the language servers (`lsp/*`, `servers/*`)
            p @ (Params::LspDefinition(_)
            | Params::LspReferences(_)
            | Params::LspHover(_)
            | Params::LspCompletion(_)
            | Params::LspResolve(_)
            | Params::LspSignature(_)
            | Params::LspDiagnostics(_)
            | Params::LspFormat(_)
            | Params::LspActions(_)
            | Params::LspHold(_)
            | Params::ServersList(_)
            | Params::ServersStart(_)
            | Params::ServersStop(_)) => {
                // the arm's future takes what it names: the number, not the session
                let (conn, replaced) = (s.conn, s.replaced.clone());
                arm!(
                    crate::language_servers::serve(self, conn, replaced, p)
                        .await
                        .unwrap_or_else(|_| unserved(method))
                )
            }
            // the language packs (`packs/*`)
            p @ (Params::PacksList(_)
            | Params::PacksAdd(_)
            | Params::PacksInstall(_)
            | Params::PacksRemove(_)
            | Params::PacksMissing(_)) => arm!(
                crate::packs::serve(self, p)
                    .await
                    .unwrap_or_else(|_| unserved(method))
            ),
            // Hrafn's (`search/*`)
            p @ (Params::SearchQuery(_)
            | Params::SearchStatus(_)
            | Params::SearchIndex(_)
            | Params::SearchEmbedders(_)
            | Params::SearchEmbedRetry(_)
            | Params::SearchModelDownload(_)
            | Params::SearchModelImport(_)
            | Params::SearchSymbolAt(_)
            | Params::SearchSymbols(_)
            | Params::SearchOutline(_)
            | Params::SearchWhy(_)
            | Params::SearchRead(_)
            | Params::SearchMap(_)
            | Params::SearchUsages(_)
            | Params::SearchCommits(_)
            | Params::SearchCommit(_)
            | Params::SearchRecent(_)
            | Params::SearchSavedList(_)
            | Params::SearchSavedPut(_)
            | Params::SearchSavedDelete(_)
            | Params::SearchSavedShare(_)
            | Params::SearchScopeBases(_)
            | Params::SearchFiles(_)
            | Params::SearchExport(_)
            | Params::SearchImport(_)
            | Params::SearchList(_)
            | Params::SearchPause(_)
            | Params::SearchExtraGpus(_)
            | Params::SearchBypassDeny(_)
            | Params::SearchResume(_)
            | Params::SearchStop(_)
            | Params::SearchDelete(_)
            | Params::SearchForgetPin(_)
            | Params::SearchPacksReload(_)
            | Params::EmbedServeStart(_)
            | Params::EmbedServeStop(_)
            | Params::EmbedServeToken(_)
            | Params::SearchTyping(_)) => arm!(
                index::serve(self, p)
                    .await
                    .unwrap_or_else(|_| unserved(method))
            ),
            // debugging (`debug/*`)
            p @ (Params::DebugConfigs(_)
            | Params::DebugStart(_)
            | Params::DebugControl(_)
            | Params::DebugSelect(_)
            | Params::DebugInstall(_)
            | Params::DebugSource(_)
            | Params::DebugBreakpointLocations(_)
            | Params::DebugCompletions(_)
            | Params::DebugDisassemble(_)
            | Params::DebugHotReload(_)
            | Params::DebugReadMemory(_)
            | Params::DebugWriteMemory(_)
            | Params::DebugBreakpoints(_)
            | Params::DebugRunToCursor(_)) => arm!(
                crate::debug::wire::serve(self, &caller, p)
                    .await
                    .unwrap_or_else(|_| unserved(method))
            ),
            // what-if forks (`debug/fork*`, `debug/compare`)
            p @ (Params::DebugFork(_)
            | Params::DebugForkRun(_)
            | Params::DebugForkDrop(_)
            | Params::DebugCompare(_)) => arm!(crate::debug::fork_wire::serve(self, p).await),
            // recorded runs and probes (`debug/run*`, `debug/probe/op`)
            p @ (Params::DebugProbeOp(_)
            | Params::DebugRunsList(_)
            | Params::DebugRunGet(_)
            | Params::DebugRunStop(_)
            | Params::DebugRunPin(_)
            | Params::DebugRunExport(_)
            | Params::DebugRunImport(_)) => arm!(
                crate::debug::runs_wire::serve(self, &caller, p)
                    .await
                    .unwrap_or_else(|_| unserved(method))
            ),
            // bisect over the edit history (`debug/bisect*`)
            p @ (Params::DebugBisect(_)
            | Params::DebugBisectCancel(_)
            | Params::DebugBisectNarrow(_)
            | Params::DebugBisectStates(_)) => arm!(
                crate::debug::bisect_wire::serve(self, &caller, p)
                    .await
                    .unwrap_or_else(|_| unserved(method))
            ),
            // where a value came from (`debug/origin`)
            p @ Params::DebugOrigin(_) => arm!(
                crate::debug::origin_wire::serve(self, &caller, p)
                    .await
                    .unwrap_or_else(|_| unserved(method))
            ),
            // the Jupyter notebooks (`notebook/*`)
            p @ (Params::NotebookOpen(_)
            | Params::NotebookSync(_)
            | Params::NotebookExecute(_)
            | Params::NotebookSave(_)
            | Params::NotebookKernels(_)
            | Params::NotebookStart(_)
            | Params::NotebookRestart(_)
            | Params::NotebookShutdown(_)
            | Params::NotebookInterrupt(_)
            | Params::NotebookInput(_)
            | Params::NotebookTail(_)
            | Params::NotebookOutput(_)
            | Params::NotebookLog(_)
            | Params::NotebookClear(_)
            | Params::NotebookClose(_)) => arm!(
                crate::notebook::rpc::serve(self, &caller, p)
                    .await
                    .unwrap_or_else(|_| unserved(method))
            ),
            // the streams (`streams/*`): the agent core's `serve` has their arms
            p @ (Params::StreamsOpen(_)
            | Params::StreamsFork(_)
            | Params::StreamsMerge(_)
            | Params::StreamsList(_)
            | Params::StreamsStatus(_)
            | Params::StreamsEvents(_)
            | Params::StreamsText(_)
            | Params::StreamsUndo(_)
            | Params::StreamsResolve(_)
            | Params::StreamsJournal(_)
            | Params::StreamsSettingsSet(_)
            | Params::StreamsSettings(_)
            | Params::StreamsEdit(_)
            | Params::ChangeEdit(_)
            | Params::ChangePatch(_)
            | Params::ChangeReplace(_)
            | Params::ChangeRename(_)
            | Params::ChangeImports(_)
            | Params::ChangeSignature(_)
            | Params::ChangeMove(_)
            | Params::TxCheck(_)
            | Params::TxCommit(_)
            | Params::TxDiscard(_)
            | Params::TxRebase(_)
            | Params::TxStatus(_)
            | Params::TxHolds(_)
            | Params::AgentsCanAnswer(_)) => arm!(
                crate::agent_core::serve(self, &caller, p)
                    .await
                    .unwrap_or_else(|_| unserved(method))
            ),
            // the heap graph (`debug/heap`, `debug/heap/close`)
            p @ (Params::DebugHeap(_) | Params::DebugHeapClose(_)) => {
                arm!(
                    crate::debug::heap_wire::serve(self, &caller, p)
                        .await
                        .unwrap_or_else(|_| unserved(method))
                )
            }
            // the Extensions view's catalog (`extensions/*`)
            p @ (Params::ExtensionsSearch(_)
            | Params::ExtensionsDetails(_)
            | Params::ExtensionsModules(_)
            | Params::ExtensionsRecommended(_)) => {
                arm!(
                    crate::extensions::methods::serve(self, &caller, p)
                        .await
                        .unwrap_or_else(|_| unserved(method))
                )
            }
            // the graph store's (`graph/*`, `tasks/*`); a settled card too (an access card becomes a grant)
            p @ (Params::GraphPutParsed(_)
            | Params::GraphRecord(_)
            | Params::GraphEntity(_)
            | Params::GraphNeighbors(_)
            | Params::GraphPath(_)
            | Params::GraphHistory(_)
            | Params::GraphRevert(_)
            | Params::GraphExcise(_)
            | Params::GraphGrants(_)
            | Params::GraphProposed(_)
            | Params::GraphSql(_)
            | Params::GraphExport(_)
            | Params::GraphImport(_)
            | Params::GraphBackup(_)
            | Params::GraphCompact(_)
            | Params::GraphScrub(_)
            | Params::GraphSettings(_)
            | Params::GraphPrivacy(_)
            | Params::SettingsRecord(_)
            | Params::CardsSettle(_)
            | Params::TasksReady(_)
            | Params::TasksFind(_)
            | Params::TasksOutline(_)
            | Params::TasksWrite(_)
            | Params::TasksApprove(_)) => {
                // a card's answer that moves a mirror tells it (`mirror-state`), broadcast once the method answered
                let told: Arc<Mutex<Vec<(String, Value)>>> = Arc::default();
                let emit: stjorn::records::worker::Emit = {
                    let told = told.clone();
                    Arc::new(move |name: &str, body| {
                        saman::lock(&told).push((name.to_owned(), body))
                    })
                };
                let of_deny_list = matches!(p, Params::GraphPrivacy(_));
                let answer = crate::graph::serve(
                    &self.writer,
                    &self.tools,
                    stjorn::graph::Moves {
                        emit: Some(&emit),
                        lane: Some(self.core.records.lane()),
                    },
                    self.dirs.get(),
                    &self.settings,
                    &caller,
                    p,
                )
                .await
                .unwrap_or_else(|_| unserved(method));
                // the user's answer comes when what they keep out is out of the open projects
                if of_deny_list && answer.is_ok() {
                    self.search.deny_followed().await;
                }
                for (name, body) in std::mem::take(&mut *saman::lock(&told)) {
                    self.broadcast(&name, body);
                }
                arm!(answer)
            }
            // the coordination writes
            p @ (Params::MessagesSend(_)
            | Params::MessagesMark(_)
            | Params::EventsAdd(_)
            | Params::ReviewMark(_)) => arm!(
                coord::serve(&self.writer, &caller, p)
                    .await
                    .unwrap_or_else(|_| unserved(method))
            ),
        };
        if let (Some(card), Ok(_)) = (settled, &result) {
            Box::pin(async {
                self.core.agents.card_settled(card).await;
                if let Some(me) = self.tool_hub.front() {
                    self.core.huddles.card_settled(&me, card).await;
                }
                self.core.plugins.card_settled(card);
                if let Some(me) = self.tool_hub.front() {
                    crate::work::machines::card_settled(&me, card).await;
                }
            })
            .await;
        }
        if let Err(e) = &result
            && e.code != ErrorCode::Internal
        {
            self.refused(s.conn, s.class, Some(method.name), e);
        }
        if let Some(id) = id {
            out.push(answer_line_off(s.conn, Some(method.name), id, result, ignored).await);
        }
        // after the answer is queued: what a large call freed goes back, and no caller waits for that
        crate::service_child::give_back_if_grown().await;
        if let Some(line) = need_keys.and_then(|data| event_line("gateway/need-keys", data)) {
            out.push(line);
        }
        for line in settings_notices
            .into_iter()
            .filter_map(|data| event_line("notice", data))
        {
            out.push(line);
        }
        if stop || restart {
            // the answer first, then the stop
            out.flushed(SHUTDOWN_FLUSH).await;
            if restart {
                self.ask_restart();
            } else {
                self.stop.ask(false);
            }
        }
    }
}

/// The answer for METHOD when the part it is routed to handed its params back: a routing mistake, never the
/// caller's.
fn unserved(method: &Method) -> Result<Value, Error> {
    tracing::error!(method = method.name, "a method reached no handler");
    Err(internal(format!("{} reached no handler", method.name)))
}

/// A `settings/get` or `settings/set` the settings refused (an unknown key, a value that does not decode, a key a
/// repository may not set): the caller's, with the settings' own words.
fn settings_refused(e: villa::Error) -> Error {
    Error::new(ErrorCode::InvalidParams, e.message().to_owned())
}

/// The blocking call itself failed.
fn settings_internal(e: impl std::fmt::Display) -> Error {
    internal(e.to_string())
}

/// The refusal of a `view/*` method for VIEW that is not a terminal's: the hub builds no other rows.
fn not_a_view(view: &str) -> Error {
    Error::new(
        ErrorCode::InvalidParams,
        format!("no view {view}: the hub builds the rows of terminals only"),
    )
    .with_path("view")
}

/// The file an editor names as open, resolved as the pair door resolves a write's path (a link to it is the file).
async fn opened(file: &runstav::types::AbsPath) -> PathBuf {
    eitri::fs::canonicalize_async(file.as_str())
        .await
        .unwrap_or_else(|_| PathBuf::from(file.as_str()))
}

/// EVENT with DATA as the line a subscriber gets: `kall`'s.
pub(crate) use kall::event_line;

/// Seconds since the epoch, on the hub's clock.
fn now() -> u64 {
    crate::clock::wall()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn internal(message: String) -> Error {
    Error::new(ErrorCode::Internal, message)
}

/// An answer whose lower bound ([`lower_bound`]) is over this is serialized on a blocking thread
/// ([`answer_line_off`]): the escape scan of megabytes is no work for a connection's worker.
const OFF_PLANE_BYTES: u64 = 1 << 20;

/// What an answer becomes before its serialization: a line made already (an error, or an answer whose lower bound is
/// over the limit), or the parts of the whole answer with its lower bound.
enum Plan {
    Line(Arc<str>),
    Whole(Box<Parts>, u64),
}

/// The parts of an answer's envelope, cut already: [`whole_line`], the one writer of the envelope, makes the
/// `wire::Answer` of them (on the caller's thread or on a blocking one).
struct Parts {
    id: Id,
    result: Value,
    ignored: Vec<String>,
    truncated: Vec<runstav::cap::Truncated>,
}

/// The answer line for ID of METHOD: the result with the dropped keys, or the error; an answer over
/// [`MAX_HUB_LINE`] becomes the error `too-large` with its size, the limit and the params of the method that ask for
/// less (never a cut line, never `internal`). An answer whose strings alone are over the limit is refused before it
/// is serialized: its `bytes` is that lower bound. For a caller on a connection's task: [`answer_line_off`].
pub(crate) fn answer_line(
    conn: u64,
    method: Option<&str>,
    id: Id,
    result: Result<Value, Error>,
    ignored: Vec<String>,
) -> Arc<str> {
    match plan(conn, method, id, result, ignored) {
        Plan::Line(line) => line,
        Plan::Whole(a, _) => whole_line(conn, method, *a),
    }
}

/// [`answer_line`] for a caller on the control plane (a connection's task): a large answer (its lower bound over
/// [`OFF_PLANE_BYTES`]) is serialized and measured on a blocking thread, so the worker goes on with its other tasks
/// (the c46 gate: "a hub stalled: late 303 ms; saman-worker in conn" for an answer of 17 MB).
pub(crate) async fn answer_line_off(
    conn: u64,
    method: Option<&str>,
    id: Id,
    result: Result<Value, Error>,
    ignored: Vec<String>,
) -> Arc<str> {
    match plan(conn, method, id, result, ignored) {
        Plan::Line(line) => line,
        Plan::Whole(a, bound) if bound > OFF_PLANE_BYTES => {
            let (m, id) = (method.map(str::to_string), a.id.clone());
            // the hub's one way to a blocking thread (its clock: a test's barrier waits for it)
            let made = crate::clock::blocking(move |_| whole_line(conn, m.as_deref(), *a)).await;
            match made {
                Ok(line) => line,
                Err(e) => error_line(
                    conn,
                    method,
                    id,
                    internal(format!("the answer was not written: {}", e.message())),
                ),
            }
        }
        Plan::Whole(a, _) => whole_line(conn, method, *a),
    }
}

/// The cut, the lower bound and the refusal that needs no serialization.
fn plan(
    conn: u64,
    method: Option<&str>,
    id: Id,
    result: Result<Value, Error>,
    ignored: Vec<String>,
) -> Plan {
    match result {
        Err(error) => Plan::Line(error_line(conn, method, id, error)),
        Ok(mut result) => {
            let truncated = kall::cut_result(method, &mut result);
            let bound = lower_bound(&result);
            if bound > MAX_HUB_LINE as u64 {
                Plan::Line(too_large_line(conn, method, id, bound))
            } else {
                Plan::Whole(
                    Box::new(Parts {
                        id,
                        result,
                        ignored,
                        truncated,
                    }),
                    bound,
                )
            }
        }
    }
}

/// The least length of V as JSON: its strings and keys with their quotes, one byte for every other node. The cost is
/// one step per node, never per byte of a string.
fn lower_bound(v: &Value) -> u64 {
    let mut total = 0u64;
    let mut stack = vec![v];
    while let Some(v) = stack.pop() {
        let here = match v {
            Value::String(s) => s.len() as u64 + 2,
            Value::Array(items) => {
                stack.extend(items);
                2
            }
            Value::Object(map) => {
                let mut keys = 2u64;
                for (k, x) in map {
                    keys = keys.saturating_add(k.len() as u64 + 3);
                    stack.push(x);
                }
                keys
            }
            _ => 1,
        };
        total = total.saturating_add(here);
    }
    total
}

/// The whole answer of P serialized and measured: over [`MAX_HUB_LINE`] it is `too-large` with its exact size. The
/// one place that writes an answer's envelope (`xtask` `hub_cap_walker`).
fn whole_line(conn: u64, method: Option<&str>, p: Parts) -> Arc<str> {
    let Parts {
        id,
        result,
        ignored,
        truncated,
    } = p;
    let text = serde_json::to_string(&Answer {
        id: id.clone(),
        result,
        ignored,
        truncated,
    })
    .expect("an answer serializes");
    #[cfg(test)]
    saman::lock(&tests::WHOLE).push((std::thread::current().id(), text.len()));
    if text.len() > MAX_HUB_LINE {
        too_large_line(conn, method, id, text.len() as u64)
    } else {
        format!("{text}\n").into()
    }
}

/// The error ERROR on ID (an error over the limit is `too-large` too).
fn error_line(conn: u64, method: Option<&str>, id: Id, error: Error) -> Arc<str> {
    let text = serde_json::to_string(&ErrorAnswer {
        id: id.clone(),
        error,
    })
    .expect("an error serializes");
    if text.len() > MAX_HUB_LINE {
        too_large_line(conn, method, id, text.len() as u64)
    } else {
        format!("{text}\n").into()
    }
}

/// The `too-large` error on ID for an answer of METHOD that is BYTES long (at least BYTES, where the lower bound
/// decided).
fn too_large_line(conn: u64, method: Option<&str>, id: Id, bytes: u64) -> Arc<str> {
    tracing::warn!(
        conn,
        method,
        bytes,
        "an answer over the hub's line limit was replaced"
    );
    let text = serde_json::to_string(&ErrorAnswer {
        id,
        error: Error::too_large(
            method,
            bytes,
            MAX_HUB_LINE as u64,
            method.map(registry::narrowing_params).unwrap_or_default(),
        ),
    })
    .expect("an error serializes");
    format!("{text}\n").into()
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::hello::Socket;
    use runstav::registry::Class;

    fn front(b: &saman::Blocking, dir: &std::path::Path) -> Front {
        let mut f = Front::new(
            Cap::generate().unwrap(),
            dir.join("hub-x.sock"),
            WorkDb::spawn(dir.join("work.db")).unwrap(),
            norn::store::CoordDb::spawn(b, dir.join("work.db")),
        );
        // the front's paths, state and programs are the test folder's: nothing of the machine's (the browser check
        // looks for a browser and keeps its result in the state folder)
        f.shell_env = stofn::shell_env::ShellEnv::isolated(dir);
        f
    }

    /// [`front`] for an async test: made on a blocking thread.
    pub(super) async fn front_on(dir: &std::path::Path) -> Front {
        let dir = dir.to_path_buf();
        let f = crate::clock::blocking(move |b| front(b, &dir))
            .await
            .unwrap();
        f.start_owners();
        f
    }

    // a front dropped without `end` is a leak: it panics in tests (its drop never blocks: it logs and asks the hub to stop)
    #[test]
    #[should_panic(expected = "the front was dropped without `end()`")]
    fn a_front_dropped_without_end_panics() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            drop(front(b, dir.path()));
        })
        .unwrap();
    }

    // an owner of the front's tree that does not end cleanly fails the front's end
    #[test]
    #[should_panic(
        expected = "the front's owners did not end cleanly: test-front/test:bad: failed"
    )]
    fn a_front_whose_owner_does_not_end_cleanly_fails_its_end() {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let f = front_on(dir.path()).await;
            f.tree.add(
                saman::tree::Spec::new("test:bad", saman::tree::Kind::Task),
                || {
                    Box::pin(async {
                        saman::tree::End::Failed(villa::Kind::Internal, "it would not end".into())
                    })
                },
            );
            f.end(&saman::Cancel::new()).await;
        })
    }

    // the front's start brings every owner of turns of its parts up before a request can reach them (a request to a part
    // whose owner never started is refused as unavailable), and the front's end ends each of them clean
    #[test]
    fn the_fronts_start_runs_the_owner_of_every_part_and_its_end_ends_them() {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let at = dir.path().to_path_buf();
            // with the graph store: the records' owners start only with its deny list
            let f = crate::clock::blocking(move |b| {
                eitri::fs::create_dir_all(b, at.join("hub")).unwrap();
                crate::runner::effects::tests::graph_front_in(b, &at)
            })
            .await
            .unwrap();
            f.start_owners();
            let ends = f.end(&saman::Cancel::new()).await;
            for part in [
                "gateway-registrations",
                "sessions-turns",
                "settings-turns",
                "records-reads",
                "records-mirrors",
                "predict-checks",
            ] {
                let end = ends
                    .iter()
                    .find(|(name, _)| name.contains(part))
                    .unwrap_or_else(|| panic!("no owner {part} in the front's tree"));
                assert!(end.1.is_clean(), "{part}: {}", end.1);
            }
        })
    }

    pub(super) fn answers(out: &Outbox) -> Vec<Value> {
        out.take_lines()
            .iter()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }

    #[test]
    fn status_has_the_fronts_keys_and_fits_the_registry() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let f = front(b, dir.path());
            opened(&f);
            let v = serde_json::to_value(f.status(b)).unwrap();
            assert_eq!(v["pid"], std::process::id());
            assert_eq!(
                v["socket"],
                dir.path().join("hub-x.sock").to_string_lossy().as_ref()
            );
            assert_eq!(
                (
                    v["proto"].clone(),
                    v["proto_min"].clone(),
                    v["records"].clone()
                ),
                (json!(1), json!(1), json!(2))
            );
            assert_eq!(v["schema"], 0);
            assert_eq!(v["drgnx_version"], commit());
            assert_eq!(v["runtime"]["commit"], commit());
            assert_eq!(v["refusals"], json!({"count": 0, "last": []}));
            assert_eq!(v["job_agents"], JOB_AGENTS);
            // the store's writer made the file (the schema's tables) when it opened: its WAL is there
            let mut store = v["store"].clone();
            assert!(store["wal_bytes"].is_u64(), "{store}");
            store.as_object_mut().unwrap().remove("wal_bytes");
            assert_eq!(
                store,
                json!({"schema": 0, "writer": "ready", "writes": 0, "batches": 0, "replays": 0})
            );
            assert_eq!(v["mcp"], json!({"sessions": 0, "outside": 0}));
            assert!(v.get("read_only").is_none(), "{v}");
            let started = v["started"].as_str().unwrap();
            assert!(started.len() == 20 && started.ends_with('Z'), "{started}");
            let m = registry::find("status").unwrap();
            assert_eq!((m.check_result)(&v).unwrap(), v);
            saman::block_on_current(f.end_now());
        })
        .unwrap();
    }

    #[test]
    fn a_store_that_did_not_open_is_not_ready_and_never_read_only() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            // work.db under a file: the writer's rule cannot make it
            let blocker = dir.path().join("blocker");
            eitri::replace_file(b, &blocker, b"").unwrap();
            let work = blocker.join("work.db");
            let f = Front::new(
                Cap::generate().unwrap(),
                dir.path().join("hub-x.sock"),
                WorkDb::spawn(work.clone()).unwrap(),
                norn::store::CoordDb::spawn(b, work),
            );
            opened(&f);
            for schema in [6, 99] {
                f.set_schema(schema);
                let v = serde_json::to_value(f.status(b)).unwrap();
                assert_eq!(v["schema"], json!(schema));
                assert_eq!(v["store"]["writer"], json!("not-ready"), "{v}");
                assert!(v.get("read_only").is_none(), "{v}");
            }
            saman::block_on_current(f.end_now());
        })
        .unwrap();
    }

    /// Waits until the front's store has left `Opening` (its open, or its opening rule, has answered).
    fn opened(f: &Front) {
        let w = f.writer.db.graph_writer().unwrap();
        skuld::wait_until("the store has left Opening", 30, || {
            (w.state() != urdr::StoreState::Opening).then_some(())
        });
    }

    #[test]
    fn subscribe_adds_the_connection_to_the_broadcast() {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let f = front_on(dir.path()).await;
            let mut s = Session::new(f.next_conn(), Socket::Main);
            s.class = Class::User;
            let (a, b) = (Arc::new(Outbox::new(s.conn)), Arc::new(Outbox::new(99)));
            f.broadcast("events", json!({"n": 0}));
            f.line(&mut s, &a, r#"{"id":1,"method":"subscribe"}"#).await;
            assert_eq!(answers(&a), vec![json!({"id": 1, "result": true})]);
            f.broadcast("events", json!({"n": 1}));
            assert_eq!(
                answers(&a),
                vec![json!({"event": "events", "data": {"n": 1}})]
            );
            assert!(answers(&b).is_empty(), "b never subscribed");
            f.gone(s.conn);
            f.broadcast("events", json!({"n": 2}));
            assert!(answers(&a).is_empty(), "a is gone");
            f.end_now().await;
        })
    }

    /// A child the supervisor puts down reaches the subscribers as one `notice` event (the hub's sink, installed once).
    #[test]
    fn a_child_that_is_down_reaches_the_subscribers_as_a_notice() {
        use saman::supervise::{INTENSITY, Policy, Supervised};
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let f = Arc::new(front_on(dir.path()).await);
            crate::server::install_child_notice_sink(&f);
            let mut s = Session::new(f.next_conn(), Socket::Main);
            s.class = Class::User;
            let a = Arc::new(Outbox::new(s.conn));
            f.line(&mut s, &a, r#"{"id":1,"method":"subscribe"}"#).await;
            assert_eq!(answers(&a), vec![json!({"id": 1, "result": true})]);
            let mut child = Supervised::new(
                "t-front-child",
                Policy::on_spawn(saman::supervise::Restart::Transient),
            );
            for _ in 0..=INTENSITY + 1 {
                child.started();
                child.ended(false);
            }
            let heard = answers(&a);
            assert_eq!(heard.len(), 1, "one notice: {heard:?}");
            assert_eq!(heard[0]["event"], "notice");
            assert_eq!(heard[0]["data"]["key"], "child-down:t-front-child");
            assert_eq!(heard[0]["data"]["source"], "hub");
            f.end_now().await;
        })
    }

    #[test]
    fn the_front_serves_ping_events_env_jobs_and_shutdown() {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let f = front_on(dir.path()).await;
            let mut s = Session::new(f.next_conn(), Socket::Main);
            s.class = Class::User;
            let out = Arc::new(Outbox::new(s.conn));
            f.line(&mut s, &out, r#"{"id":1,"method":"ping"}"#).await;
            f.line(
                &mut s,
                &out,
                r#"{"id":2,"method":"events/since","params":{"since":3}}"#,
            )
            .await;
            f.line(
                &mut s,
                &out,
                r#"{"id":3,"method":"env/set","params":{"env":[]}}"#,
            )
            .await;
            f.line(&mut s, &out, r#"{"method":"ping"}"#).await;
            f.line(&mut s, &out, r#"{"id":5,"method":"job/status"}"#)
                .await;
            assert_eq!(
                answers(&out),
                vec![
                    json!({"id": 1, "result": {"pid": std::process::id()}}),
                    json!({"id": 2, "result": {"since": 3, "last": 3, "events": []}}),
                    json!({"id": 3, "result": {"applied": []}}),
                    json!({"id": 5, "result": {"jobs": []}}),
                ]
            );
            // shutdown: answered, then the hub is asked to stop
            let stop = f.stopped();
            tokio::pin!(stop);
            // one look at the stop, not a wait that ends by a clock: the answers above came before any stop was asked
            let pending = std::future::poll_fn(|cx| {
                std::task::Poll::Ready(std::future::Future::poll(stop.as_mut(), cx).is_pending())
            })
            .await;
            assert!(pending, "nothing asked to stop yet");
            f.line(&mut s, &out, r#"{"id":4,"method":"shutdown"}"#)
                .await;
            assert_eq!(answers(&out), vec![json!({"id": 4, "result": true})]);
            stund::real::timeout(Duration::from_secs(5), stop)
                .await
                .unwrap();
            f.end_now().await;
        })
    }

    #[test]
    fn restart_answers_true_then_ends_the_hub_with_75() {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let f = front_on(dir.path()).await;
            let mut s = Session::new(f.next_conn(), Socket::Main);
            s.class = Class::User;
            let out = Arc::new(Outbox::new(s.conn));
            f.line(&mut s, &out, r#"{"id":1,"method":"restart"}"#).await;
            assert_eq!(answers(&out), vec![json!({"id": 1, "result": true})]);
            let how = stund::real::timeout(Duration::from_secs(5), f.stopped())
                .await
                .unwrap();
            assert_eq!(how, Exit::Restart);
            // a plain shutdown is still a plain stop (the next front opens once this one has ended, as a restart does)
            f.end_now().await;
            let g = front_on(dir.path()).await;
            g.line(&mut s, &out, r#"{"id":2,"method":"shutdown"}"#)
                .await;
            assert_eq!(
                stund::real::timeout(Duration::from_secs(5), g.stopped())
                    .await
                    .unwrap(),
                Exit::Stopped
            );
            g.end_now().await;
        })
    }

    /// Every method that takes empty params reaches its handler: the routing `match` hands no part a method it does
    /// not serve (a part hands such params back, and the answer would be "reached no handler").
    #[test]
    fn every_method_reaches_its_handler() {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let f = front_on(dir.path()).await;
            let mut s = Session::new(f.next_conn(), Socket::Main);
            s.class = Class::User;
            let out = Arc::new(Outbox::new(s.conn));
            let mut tried = Vec::new();
            for m in registry::registry() {
                // the stops have a test of their own; a method that needs params is refused before any handler
                if ["shutdown", "restart"].contains(&m.name) || (m.decode)(&json!({})).is_err() {
                    continue;
                }
                tried.push(m.name);
                let line = json!({"id": 1, "method": m.name, "params": {}}).to_string();
                stund::real::timeout(Duration::from_secs(10), f.line(&mut s, &out, &line))
                    .await
                    .unwrap_or_else(|_| panic!("{} was not answered within 10 s", m.name));
                for a in answers(&out) {
                    let message = a["error"]["message"].as_str().unwrap_or_default();
                    assert!(!message.contains("reached no handler"), "{}: {a}", m.name);
                }
            }
            // each part is reached: the front's own, the agent core's, the store's and the coordination notice
            for name in ["ping", "agents/list", "graph/backup", "coord/notify"] {
                assert!(tried.contains(&name), "{name} not tried: {tried:?}");
            }
            f.end_now().await;
        })
    }

    /// The stack the guard below serves every method on.  A hub's tokio workers have 2 MiB, and a debug build gives
    /// each `.await` in a dispatcher's `match` a stack slot of its own (the slots do not overlap): the agent core's
    /// router once had 700 KB of frame, and a request nested under the connection's task overflowed the worker.  A
    /// dispatcher that builds its arms' futures in its own frame again outgrows this stack and fails here, not in a
    /// user's hub.
    const DISPATCH_STACK: usize = 512 * 1024;

    /// Every method with empty params is served by the front on a thread with a deliberately small stack
    /// ([`DISPATCH_STACK`]): each dispatcher on the way (the front's, the agent core's, the search, debug, graph and
    /// coordination servers) runs with its whole frame on it.
    #[test]
    fn every_method_is_served_within_a_small_stack() {
        saman::entry(|b2| {
            saman::join(
                b2,
                saman::spawn_thread_with_stack("small-stack", Some(DISPATCH_STACK), |_b| {
                    saman::block_on_current(async {
                        let dir = tempfile::tempdir().unwrap();
                        let f = front_on(dir.path()).await;
                        let mut s = Session::new(f.next_conn(), Socket::Main);
                        s.class = Class::User;
                        let out = Arc::new(Outbox::new(s.conn));
                        let mut tried = Vec::new();
                        for m in registry::registry() {
                            if ["shutdown", "restart"].contains(&m.name)
                                || (m.decode)(&json!({})).is_err()
                            {
                                continue;
                            }
                            tried.push(m.name);
                            let line = json!({"id": 1, "method": m.name, "params": {}}).to_string();
                            stund::real::timeout(
                                Duration::from_secs(10),
                                f.line(&mut s, &out, &line),
                            )
                            .await
                            .unwrap_or_else(|_| panic!("{} was not answered within 10 s", m.name));
                            answers(&out);
                        }
                        // the dispatchers on the way: the front's, the agent core's, the store's, the coordination notice
                        for name in ["ping", "agents/list", "graph/backup", "coord/notify"] {
                            assert!(tried.contains(&name), "{name} not tried: {tried:?}");
                        }
                        f.end_now().await;
                    });
                })
                .unwrap(),
            )
            .unwrap();
        })
        .unwrap();
    }

    #[test]
    fn status_has_the_gateways_numbers_and_no_backend() {
        saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let f = front(b, dir.path());
        let v = serde_json::to_value(f.status(b)).unwrap();
        assert!(v.get("backend").is_none(), "{v}");
        // the gateway's numbers are the front's own, counted since start; the Lisp hub's keys are gone; a front no
        // one hardened (`serve` does, review m2) refuses keys and says so
        assert_eq!(
            v["gateway"],
            json!({"registrations": 0, "requests": 0, "errors": 0, "fallbacks": 0, "bytes_in": 0,
                   "bytes_out": 0, "providers": 0, "keys_held": [], "warnings": [],
                   "keys_refused": "the hub was not hardened"})
        );
        assert!(
            v.get("gateway_port").is_none() && v.get("registrations").is_none(),
            "{v}"
        );
        let m = registry::find("status").unwrap();
        assert_eq!((m.check_result)(&v).unwrap(), v);
        saman::block_on_current(f.end_now());
    }).unwrap();
    }

    /// `status.pressure` is what the bus holds: no fact, no entry; a store's newest `store-pressure/<folder>/<file>`
    /// change is one entry with its state, its reason and the age of its move; a fact of any other store is not one.
    #[test]
    fn status_pressure_is_the_newest_pressure_fact_on_the_bus() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let f = front(b, dir.path());
            assert!(f.status(b).pressure.is_empty(), "no store moved yet");
            let bus = f.bus.bus();
            let owner = straumr::Volatile::new(bus, "store-pressure/code/ab12.db", "i".into());
            let other = straumr::Volatile::new(bus, "machines", "i".into());
            let at_ms = stund::wall()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX));
            let moved = |state: &str, why: Option<&str>| straumr::Delta::Pressure {
                store: "code/ab12.db".into(),
                state: state.into(),
                why: why.map(str::to_owned),
                at_ms,
            };
            owner.transition(moved("elevated", Some("commits take 400 ms")));
            other.transition(straumr::Delta::Machines {
                names: Default::default(),
            });
            let got = f.status(b).pressure;
            assert_eq!(got.len(), 1, "{got:?}");
            assert_eq!(got[0].store, "code/ab12.db");
            assert_eq!(got[0].state, "elevated");
            assert_eq!(got[0].why.as_deref(), Some("commits take 400 ms"));
            // a later move replaces the earlier one: the status says the newest
            owner.transition(moved("normal", None));
            let got = f.status(b).pressure;
            assert_eq!((got.len(), got[0].state.as_str()), (1, "normal"), "{got:?}");
            saman::block_on_current(f.end_now());
        })
        .unwrap();
    }

    #[test]
    fn attach_is_the_peers_parent_and_hands_the_connection_on() {
        saman::entry(|b| {
            saman::block_on_current(async move {
                let dir = tempfile::tempdir().unwrap();
                let f = front_on(dir.path()).await;
                // the peer is a child of this process (a test runner may itself be pid 1's child, or pid 1)
                let mut peer = crate::proc::Command::new("sleep")
                    .arg("60")
                    .spawn(
                        b,
                        crate::proc::Io::Inherit,
                        crate::proc::Io::Inherit,
                        crate::proc::Io::Inherit,
                    )
                    .unwrap();
                let attach = r#"{"id":1,"method":"mcp/attach","params":{"kind":"claude"}}"#;
                let mut s = Session::new(f.next_conn(), Socket::Main);
                s.peer_pid = Some(peer.id() as i32);
                s.cwd = Some(PathBuf::from("/w"));
                let out = Arc::new(Outbox::new(s.conn));
                f.line(&mut s, &out, attach).await;
                let a = answers(&out);
                let id = a[0]["result"]["identity"].as_str().unwrap_or_default();
                let hash = norn::identity::start_hash(
                    crate::peer::parent_of(peer.id() as i32)
                        .unwrap()
                        .start
                        .unwrap(),
                );
                assert_eq!(
                    id,
                    format!("ext:claude:{}-{hash}", std::process::id()),
                    "{a:?}"
                );
                let who = &s
                    .attach
                    .as_ref()
                    .expect("the connection is handed to MCP")
                    .who;
                assert_eq!(
                    (who.id(), who.home(), who.job()),
                    (Some(id), Some(std::path::Path::new("/w")), None)
                );
                // a user connection never attaches, and a kind is the bin/drgnx rule
                let mut u = Session::new(f.next_conn(), Socket::Main);
                u.class = Class::User;
                u.peer_pid = s.peer_pid;
                f.line(&mut u, &out, attach).await;
                let bad = r#"{"id":2,"method":"mcp/attach","params":{"kind":"Claude"}}"#;
                let mut t = Session::new(f.next_conn(), Socket::Main);
                t.peer_pid = s.peer_pid;
                f.line(&mut t, &out, bad).await;
                let a = answers(&out);
                assert_eq!(a[0]["error"]["code"], "not-allowed", "{a:?}");
                assert_eq!(
                    (a[1]["error"]["code"].clone(), a[1]["error"]["path"].clone()),
                    (json!("invalid-params"), json!("kind"))
                );
                assert!(u.attach.is_none() && t.attach.is_none());
                peer.kill().unwrap();
                peer.wait().unwrap();
                f.end_now().await;
            })
        })
        .unwrap();
    }

    /// `mcp/search-attach` is gone: the method is none, and the answer says so.
    #[test]
    fn the_search_attach_method_is_none() {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let f = front_on(dir.path()).await;
            let mut u = Session::new(f.next_conn(), Socket::Main);
            u.class = Class::User;
            let out = Arc::new(Outbox::new(u.conn));
            let line = json!({"id": 1, "method": "mcp/search-attach", "params": {"root": "/w/p"}});
            f.line(&mut u, &out, &line.to_string()).await;
            let a = answers(&out);
            assert!(a[0].get("result").is_none(), "{a:?}");
            assert!(a[0]["error"]["code"].is_string(), "{a:?}");
            assert!(u.take_handoff().is_none(), "nothing is handed on");
            f.end_now().await;
        });
    }

    #[test]
    fn a_hello_is_answered_and_sets_the_session() {
        saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let f = front_on(dir.path()).await;
            let mut s = Session::new(f.next_conn(), Socket::Main);
            s.hub_nonce = runstav::proof::nonce().unwrap();
            let nonce = runstav::proof::nonce().unwrap();
            let p = runstav::proof::client_proof(&f.cap, &s.hub_nonce, &nonce);
            let out = Arc::new(Outbox::new(s.conn));
            let line = json!({"id": 1, "method": "hello", "params": {"proto": 1, "nonce": nonce, "proof": p}});
            f.line(&mut s, &out, &line.to_string()).await;
            let a = answers(&out);
            assert_eq!(a[0]["result"]["class"], "user", "{a:?}");
            assert_eq!(s.class, Class::User);
            // a wrong proof is a refusal: counted
            let mut t = Session::new(f.next_conn(), Socket::Main);
            t.hub_nonce = runstav::proof::nonce().unwrap();
            f.line(&mut t, &out, &line.to_string()).await;
            assert_eq!(answers(&out)[0]["error"]["code"], "not-allowed");
            assert_eq!(f.status(b).refusals.map(|r| r.count), Some(1));
            f.end_now().await;
        })
    }).unwrap();
    }

    #[test]
    fn the_hubs_end_closes_a_connection_handed_to_mcp() {
        saman::block_on_current(async move {
            use tokio::io::AsyncReadExt;
            let dir = tempfile::tempdir().unwrap();
            let f = Arc::new(front_on(dir.path()).await);
            // a connection `mcp/attach` handed on: no longer in the front's registry, served as MCP
            let (hub_side, mut bridge) = tokio::net::UnixStream::pair().unwrap();
            let (r, w) = hub_side.into_split();
            let who = norn::identity::Identity::outside("claude", std::process::id(), None, None)
                .unwrap();
            let served = {
                let f = f.clone();
                crate::clock::spawn_untracked(module_path!(), async move {
                    f.mcp
                        .serve_outside(who, None, verk::ToolTier::default(), r, w)
                        .await
                })
            };
            f.end_connections().await;
            // the bridge reads its end of file at the hub's end, not at the process's exit (the bound is only the failure)
            let mut buf = [0u8; 64];
            let n = stund::real::timeout(Duration::from_secs(10), bridge.read(&mut buf))
                .await
                .expect("the hub's end closes the bridge's connection")
                .unwrap();
            assert_eq!(n, 0, "{:?}", &buf[..n]);
            served.await.unwrap();
            assert_eq!(f.mcp.status().outside, 0);
            f.end_now().await;
        })
    }

    /// The `Params` variants `Front::line` (in FRONT, its source) hands to the handler it calls as CALL: the
    /// `p @ (Params::A(_) | …)` group whose arm calls it.
    fn routed<'a>(front: &'a str, call: &str) -> Vec<&'a str> {
        let at = front
            .find(call)
            .unwrap_or_else(|| panic!("front.rs calls no {call}"));
        let group = front[..at]
            .rfind("p @ (")
            .unwrap_or_else(|| panic!("no group before {call}"));
        variants(&front[group..at])
    }

    /// Each `Params::NAME` TEXT names, in order.
    fn variants(text: &str) -> Vec<&str> {
        text.match_indices("Params::")
            .map(|(i, m)| {
                let rest = &text[i + m.len()..];
                let end = rest
                    .find(|c: char| !c.is_ascii_alphanumeric())
                    .unwrap_or(rest.len());
                &rest[..end]
            })
            .collect()
    }

    /// The variants of ROUTED that the `serve` in HANDLER (a module's source) has no arm for: they would reach no
    /// handler at run time.
    fn unarmed<'a>(routed: &[&'a str], handler: &str) -> Vec<&'a str> {
        let start = handler
            .find("pub async fn serve(")
            .expect("the module has its serve");
        let body = &handler[start..];
        let body = &body[..body.find("\n}\n").unwrap_or(body.len())];
        routed
            .iter()
            .copied()
            .filter(|v| !body.contains(&format!("Params::{v}(")))
            .collect()
    }

    #[test]
    fn every_method_the_front_hands_on_has_an_arm_where_it_goes() {
        let front = include_str!("front.rs");
        let (front, _) = front
            .split_once("#[cfg(test)]\npub(super) mod tests")
            .expect("front.rs has its tests");
        let handlers = [
            ("crate::agent_core::serve(", include_str!("agent_core.rs")),
            (
                "crate::graph::serve(",
                include_str!("../../stjorn/src/graph.rs"),
            ),
            ("coord::serve(&self.writer", include_str!("coord.rs")),
        ];
        let mut all = Vec::new();
        for (call, src) in handlers {
            let routed = routed(front, call);
            assert!(routed.len() > 3, "{call}: {routed:?}");
            assert_eq!(unarmed(&routed, src), Vec::<&str>::new(), "{call}");
            all.extend(routed);
        }
        // every method of the registry decodes to a variant `line` names (its match is exhaustive: the compiler
        // checks the rest)
        for v in Params::VARIANTS {
            assert!(
                all.contains(v) || front.contains(&format!("Params::{v}(")),
                "{v}"
            );
        }
        // the check bites: a variant routed to a handler with no arm for it
        let doctored =
            "pub async fn serve(\n    Ok(match p {\n        Params::A(p) => 1,\n    })\n}\n";
        assert_eq!(unarmed(&["A", "B"], doctored), ["B"]);
    }

    /// [14a] an answer over the limit is the typed error `too-large` on its id: its size, the limit and the params of
    /// the method that ask for less; never `internal`, never a cut line
    #[test]
    fn an_answer_over_the_limit_is_a_too_large_error_that_names_the_way_out() {
        let big = Value::String("x".repeat(MAX_HUB_LINE + 10));
        let line = answer_line(1, Some("exec/log"), Id::Num(9), Ok(big), vec![]);
        assert!(
            line.ends_with('\n') && line.len() < 4096,
            "{} bytes",
            line.len()
        );
        let v: Value = serde_json::from_str(&line).expect("one JSON object");
        assert_eq!(v["id"], 9);
        assert_eq!(v["error"]["code"], "too-large", "{line}");
        let data = &v["error"]["data"];
        assert_eq!(data["method"], "exec/log");
        assert_eq!(data["limit"], MAX_HUB_LINE);
        assert!(
            data["bytes"].as_u64().unwrap() > MAX_HUB_LINE as u64,
            "{line}"
        );
        let narrow = data["narrow"].as_array().expect("a list");
        assert!(narrow.contains(&json!("max_bytes")), "{line}");
        // an answer inside the limit goes as it is
        let ok = answer_line(1, Some("exec/log"), Id::Num(9), Ok(json!({"a": 1})), vec![]);
        assert_eq!(&*ok, "{\"id\":9,\"result\":{\"a\":1}}\n");
    }

    /// [14b] an answer passes the one walker (`kall::cut_result`): a list over the cap of its schema (`tasks/find`'s
    /// `tasks` holds at most 200) arrives cut, and the envelope's `truncated` says where and how many were left out
    #[test]
    fn an_answer_with_a_list_over_its_cap_arrives_cut_and_says_so() {
        let tasks: Vec<Value> = (0..203)
            .map(|i| json!({"id": format!("task:{i}")}))
            .collect();
        let line = answer_line(
            1,
            Some("tasks/find"),
            Id::Num(4),
            Ok(json!({"tasks": tasks})),
            vec![],
        );
        let v: Value = serde_json::from_str(&line).expect("one JSON object");
        assert_eq!(
            v["result"]["tasks"].as_array().map(Vec::len),
            Some(200),
            "{line}"
        );
        assert_eq!(
            v["truncated"],
            json!([{"path": ".tasks", "left": 3}]),
            "{line}"
        );
        let whole = answer_line(
            1,
            Some("tasks/find"),
            Id::Num(5),
            Ok(json!({"tasks": [{"id": "task:1"}]})),
            vec![],
        );
        assert!(!whole.contains("truncated"), "{whole}");
    }

    /// Each whole answer [`answer_line`] serialized: the thread it ran on and the text's length (the tests below read
    /// their own).
    pub(super) static WHOLE: std::sync::Mutex<Vec<(std::thread::ThreadId, usize)>> =
        std::sync::Mutex::new(Vec::new());

    /// The lengths of the whole answers serialized on thread ON.
    fn whole_on(on: std::thread::ThreadId) -> Vec<usize> {
        saman::lock(&WHOLE)
            .iter()
            .filter(|(t, _)| *t == on)
            .map(|(_, n)| *n)
            .collect()
    }

    /// [D] pure (the c46 gate: "a hub stalled: late 303 ms; saman-worker in conn", an answer of 17 MB serialized on
    /// the connection's worker and then measured) An answer whose strings alone are over the limit is `too-large` with
    /// no serialization of it: `bytes` is that lower bound ("at least")
    #[test]
    fn an_answer_whose_strings_are_over_the_limit_is_refused_unserialized() {
        let big = Value::String("x".repeat(MAX_HUB_LINE + 11));
        let line = answer_line(1, Some("exec/log"), Id::Num(3), Ok(big), vec![]);
        let v: Value = serde_json::from_str(&line).expect("one JSON object");
        assert_eq!(v["error"]["code"], "too-large", "{line}");
        assert!(
            v["error"]["data"]["bytes"].as_u64().unwrap() >= (MAX_HUB_LINE + 11) as u64,
            "{line}"
        );
        let me = std::thread::current().id();
        assert!(
            whole_on(me).iter().all(|n| *n <= MAX_HUB_LINE),
            "the over-limit answer was serialized: {:?}",
            whole_on(me)
        );
    }

    /// [D] pure (the c46 gate) A large answer under the limit (over about 1 MiB of strings) is serialized on a blocking
    /// thread, never on the connection's worker; it goes whole
    #[test]
    fn a_large_answer_is_serialized_off_the_connections_worker() {
        saman::entry(|_b| {
            let rt = saman::Executor::new(2).unwrap();
            let n = (2 << 20) + 7;
            let (line, me) = rt.drive(async move {
                let me = std::thread::current().id();
                let big = Value::String("y".repeat(n));
                let line = answer_line_off(1, Some("exec/log"), Id::Num(4), Ok(big), vec![]).await;
                (line, me)
            });
            let v: Value = serde_json::from_str(&line).expect("one JSON object");
            assert_eq!(v["result"].as_str().map(str::len), Some(n));
            assert!(
                whole_on(me).iter().all(|len| *len < n),
                "serialized on the caller's thread: {:?}",
                whole_on(me)
            );
        })
        .unwrap();
    }
}
