//! MCP hosting (docs/develop/hub.md, "Sessions and their sockets"; design §5.8, K3): the coordination tools
//! (`verk`) on a socket per session, and on the main socket for an outside agent's bridge.
//!
//! - **The socket is the identity.** `mcp/session` mints `mcp.sock` in the session's directory
//!   (`runstav::paths::session_dir`, Gleipnir 13b's: one directory per session, beside its agent `hub.sock` when it
//!   has one). Whoever connects to it is that session's agent: [`Row::identity`], never a tool argument or an
//!   environment variable.
//! - **Its tools** (call 16): the tracker and graph tools (21 tools in all) unless the session's task
//!   (`data.tracker_tools`) or else its profile (`tools.tracker` of `mcp/session`) turns them off (16); the profile
//!   is the identity's too, for grants by `profile:NAME`.  Both are kept in the row.
//! - **Recorded before bound** (design §3.3): the row is in `runtime.db` (`msession`) before the socket exists; a
//!   bind that fails takes the row back.
//! - **A connection:** the peer uid checked (as on every socket), at most [`MAX_CONNECTIONS`] at once (the next is
//!   closed and logged), no challenge: the first byte is MCP (`mimir::serve`).
//! - **Owners:** a session belongs to a pid and its start time.  It is closed when that process is gone (a zombie
//!   counts as gone; a later process with the pid is another one) the moment it ends (its pidfd, `watch_owner`: an
//!   event, no look on an interval), and at start the rows of live owners are bound again (a bridge redials the same path) and the others dropped with their directories.
//! - **Closing:** the socket, the connections, the directory (unless the session's agent `hub.sock` is still in it,
//!   which 13b's stop removes) and the row.  A stop unbinds the sockets and keeps the rows.
//! - **The gateway's socket** (Task 22): `gateway/register` with a session's `sid` binds `gateway.sock` in its
//!   directory (0600, once per session; [`Sessions::gateway_socket`]); it closes with the session, its tokens with it
//!   ([`crate::gateway`]).
//! - **Outside agents:** `mcp/attach` on the main socket ([`outside`]): `ext:KIND:PID-HASH` from the bridge's parent
//!   process ([`crate::peer`]); the connection then carries MCP ([`Sessions::serve_outside`]).

use crate::conn::peer_allowed;
use crate::front::Front;
use crate::hello::Session;
use crate::peer;
use einherjar::host::{Served, ServerDown, ServerUp};
use mimir::{Limits, ServerInfo, Tool};
use norn::identity::Identity;
use runstav::methods::hub::McpStatus;
use runstav::methods::mcp::{SessionAnswer, SessionParams};
use runstav::paths::{self, Env};
use runstav::wire::{Error, ErrorCode};
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::UnixListener;
use tokio_util::sync::CancellationToken;
use verk::surface::{Caller, Loaded};
use verk::{Coord, Ctx, ToolTier};

/// The connections one session socket serves at once.
pub const MAX_CONNECTIONS: usize = 4;

/// A minted session id: this many lowercase hex digits.
const SID_HEX: usize = 12;

/// The coordination tools, shared by every connection.
pub type ToolList = Arc<[Box<dyn Tool<Ctx>>]>;

/// A tool as the hub's own process serves it: when its call ends, the free pages go back if the call left the process
/// much larger ([`crate::service_child::give_back_if_grown`]).
struct GiveBack<C>(Box<dyn Tool<C>>);

impl<C: Send + Sync + 'static> Tool<C> for GiveBack<C> {
    fn name(&self) -> &str {
        self.0.name()
    }
    fn description(&self) -> &str {
        self.0.description()
    }
    fn input_schema(&self) -> serde_json::Value {
        self.0.input_schema()
    }
    fn output_schema(&self) -> Option<serde_json::Value> {
        self.0.output_schema()
    }
    fn always_load(&self) -> bool {
        self.0.always_load()
    }
    fn check(&self, args: &serde_json::Value) -> Result<(), mimir::ArgsError> {
        self.0.check(args)
    }
    fn call<'a>(
        &'a self,
        ctx: &'a C,
        args: serde_json::Value,
    ) -> mimir::BoxFuture<'a, mimir::ToolResult> {
        Box::pin(async move {
            let result = self.0.call(ctx, args).await;
            crate::service_child::give_back_if_grown().await;
            result
        })
    }
}

/// A tool on a session's socket: before its call, the hub's `before-tool` hooks ([`verk::Hub::before_tool`]:
/// they may refuse it, or change its arguments, which its schema then checks again); once its call ends, the hub
/// reads what it wrote ([`verk::Hub::after_tool`]), then it answers.
struct AfterTool(Box<dyn Tool<Ctx>>);

impl Tool<Ctx> for AfterTool {
    fn name(&self) -> &str {
        self.0.name()
    }
    fn description(&self) -> &str {
        self.0.description()
    }
    fn input_schema(&self) -> serde_json::Value {
        self.0.input_schema()
    }
    fn output_schema(&self) -> Option<serde_json::Value> {
        self.0.output_schema()
    }
    fn always_load(&self) -> bool {
        self.0.always_load()
    }
    fn check(&self, args: &serde_json::Value) -> Result<(), mimir::ArgsError> {
        self.0.check(args)
    }
    fn call<'a>(
        &'a self,
        ctx: &'a Ctx,
        args: serde_json::Value,
    ) -> mimir::BoxFuture<'a, mimir::ToolResult> {
        Box::pin(async move {
            // while recording, the call as the agent made it goes into its session's stream (an outside agent's MCP
            // calls never cross the ACP pipe), a call a hook refuses too: the replayer makes it again and the
            // replayed hub's hooks decide again
            let recorded = crate::recording::is_recording().then(|| args.clone());
            let note = |r: &mimir::ToolResult| {
                if let (Some(args), Identity::Session { sid, .. }) = (&recorded, &ctx.1) {
                    // recorded as the agent calls it (the tool and its `{op, args}`, the call the replayer's mock sends
                    // as it is), not as the body
                    let (called, arguments) = match verk::table::row_of(self.0.name()) {
                        Some(row) if !row.op.is_empty() && row.name != row.tool => (
                            row.tool.to_owned(),
                            serde_json::json!({"op": row.op, "args": args}),
                        ),
                        _ => (self.0.name().to_owned(), args.clone()),
                    };
                    crate::recording::mcp(sid, &called, &arguments, r);
                }
            };
            let mut args = args;
            let stages = match &ctx.1 {
                Identity::Session { sid, .. } => Some(crate::stages::Stages::new(
                    "tool call",
                    format!("{sid} {}", self.0.name()),
                )),
                _ => None,
            };
            let at = |stage| {
                if let Some(s) = &stages {
                    s.at(stage);
                }
            };
            if let Identity::Session { sid, .. } = &ctx.1 {
                let asked = args.clone();
                match ctx
                    .0
                    .hub()
                    .before_tool(sid, "drgnx", self.0.name(), args)
                    .await
                {
                    Ok(a) => args = a,
                    Err(fail) => {
                        let r = mimir::ToolResult::Err(fail);
                        note(&r);
                        return r;
                    }
                }
                if args != asked
                    && let Err(e) = self.0.check(&args)
                {
                    let r = mimir::ToolResult::Err(mimir::Fail::refused(format!(
                        "drgnx refused {}: a hook's change does not fit its arguments: {e}",
                        self.0.name()
                    )));
                    note(&r);
                    return r;
                }
            }
            at("the before-tool hooks");
            let r = self.0.call(ctx, args).await;
            at("the call");
            note(&r);
            if let Identity::Session { sid, .. } = &ctx.1 {
                ctx.0.hub().after_tool(sid, self.0.name()).await;
                at("its writes linked (after-tool)");
            }
            r
        })
    }
}

/// What one connection of a coordination socket is served. Nothing is stored here but the two things that have one
/// writer each: the caller's state (`state`, written by the session table or the bridge's seat, and announced on the
/// channel itself) and the rare tools the connection loaded ([`Loaded`], written by `tools op=load`). The tools, the
/// refusals and the notice that the list changed are computed from them at each request by the one owner of what a
/// caller is served ([`verk::surface`], rendered by [`verk::facade`]).
struct Offer {
    state: tokio::sync::watch::Receiver<Caller>,
    /// Waits for the state to change (one task at a time asks).
    waiter: tokio::sync::Mutex<tokio::sync::watch::Receiver<Caller>>,
    loaded: Arc<Loaded>,
    /// A hub session: its tools run behind [`AfterTool`], and a hooked (Codex) one has `before_tool` too.
    session: Option<Hooks>,
    /// An outside bridge: its front and identity, for the id of the agent that makes each call ([`crate::agent_ids`]).
    outside: Option<(std::sync::Weak<Front>, Identity)>,
}

/// What a hub session's tools run behind.
#[derive(Clone)]
struct Hooks {
    /// The hub's `before_tool` tool, for a session whose agent hooks it.
    before_tool: Option<std::sync::Weak<Front>>,
}

impl Offer {
    fn new(state: tokio::sync::watch::Receiver<Caller>, session: Option<Hooks>) -> Offer {
        Offer {
            waiter: tokio::sync::Mutex::new(state.clone()),
            state,
            loaded: Arc::default(),
            session,
            outside: None,
        }
    }

    /// This offer of the outside bridge WHO, on FRONT.
    fn of_outside(mut self, front: Option<std::sync::Weak<Front>>, who: Identity) -> Offer {
        self.outside = front.map(|f| (f, who));
        self
    }
}

impl mimir::Provider<Ctx> for Offer {
    fn tools(&self) -> ToolList {
        let caller = self.state.borrow().clone();
        let given_back = |t| Box::new(GiveBack(t)) as Box<dyn Tool<Ctx>>;
        verk::facade::list_for(&caller, &self.loaded, |bodies| match &self.session {
            None => bodies.into_iter().map(given_back).collect(),
            Some(hooks) => {
                let mut list: Vec<Box<dyn Tool<Ctx>>> = bodies
                    .into_iter()
                    .map(|t| given_back(Box::new(AfterTool(t))))
                    .collect();
                if let Some(front) = hooks.before_tool.clone() {
                    list.push(Box::new(crate::agents::before_tool_tool::BeforeTool {
                        front,
                    }));
                }
                list
            }
        })
    }

    fn refuse(&self, name: &str, args: &serde_json::Value) -> Option<mimir::Fail> {
        let caller = self.state.borrow().clone();
        verk::facade::refusal_for(&caller, &self.loaded, name, args)
    }

    fn before<'a>(
        &'a self,
        name: &'a str,
        args: &'a serde_json::Value,
        meta: Option<&'a serde_json::Value>,
    ) -> mimir::BoxFuture<'a, ()> {
        Box::pin(async move {
            if let Some((front, who)) = &self.outside
                && let Some(front) = front.upgrade()
            {
                crate::agent_ids::call_arrives(&front, who, name, args, meta).await;
            }
        })
    }

    fn changed(&self) -> mimir::BoxFuture<'_, bool> {
        // The wait runs on a copy of the waiter, so no lock is held across it; a change the wait saw is marked seen on
        // the waiter itself after. A wait the server dropped (a line came) marks nothing, so the next wait ends at once
        // and the server finds the list as it was: never a change lost.
        Box::pin(async move {
            let mut copy = self.waiter.lock().await.clone();
            if copy.changed().await.is_err() {
                return false;
            }
            self.waiter.lock().await.borrow_and_update();
            true
        })
    }
}

/// A session as `runtime.db` keeps it.
#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub sid: String,
    pub agent: String,
    pub job: Option<String>,
    pub task: Option<String>,
    pub cwd: Option<String>,
    pub owner: u32,
    /// `draugr::start_time` of the owner when the session was minted.
    pub owner_start: u64,
    pub at: f64,
    /// The drgnx profile the agent runs as (grants by `profile:NAME`).
    pub profile: Option<String>,
    /// The profile's tracker tools on or off (`None`: the profile says nothing).
    pub tracker: Option<bool>,
    /// The session also has a `search.sock` (the MCP `search` tool, pinned to its `cwd`).
    pub search: bool,
    /// The session started with enabled abilities and has a `plugins.sock`: the key of that plugin set
    /// ([`crate::plugins::Plugins::set_key`]).
    pub plugins: Option<String>,
}

impl Row {
    /// Who the socket's tools act as.  A session minted without a `cwd` has `/`, which the report tools refuse as too
    /// wide.
    pub fn identity(&self) -> Identity {
        Identity::Session {
            agent: self.agent.clone(),
            sid: self.sid.clone(),
            profile: self.profile.clone(),
            job: self.job.clone(),
            task: self.task.clone(),
            home: PathBuf::from(self.cwd.as_deref().unwrap_or("/")),
        }
    }

    /// The entity id of the session's task: a tracker task's own id, a job task's `task:JOB#N` (its `task` that, or
    /// `N` with the job).
    pub fn task_entity(&self) -> Option<String> {
        let task = self.task.as_deref()?;
        if task.starts_with("task:") {
            Some(task.to_owned())
        } else if task.contains('#') {
            Some(norn::write::tasks::entity_id(task))
        } else {
            let job = self.job.as_deref()?;
            Some(norn::write::tasks::entity_id(&format!("{job}#{task}")))
        }
    }
}

/// `msession.tools` of TRACKER (the profile's setting), SEARCH (the session has a `search.sock`) and PLUGINS (the
/// session has a `plugins.sock`: its plugin set's key).
fn tools_text(tracker: Option<bool>, search: bool, plugins: Option<&str>) -> Option<String> {
    let mut v = serde_json::Map::new();
    if let Some(t) = tracker {
        v.insert("tracker".into(), serde_json::json!(t));
    }
    if search {
        v.insert("search".into(), serde_json::json!(true));
    }
    if let Some(p) = plugins {
        v.insert("plugins".into(), serde_json::json!(p));
    }
    (!v.is_empty()).then(|| serde_json::Value::Object(v).to_string())
}

/// What a session's `msession.tools` TEXT says.
type ToolsOf = (Option<bool>, bool, Option<String>);

/// TEXT of `msession.tools` as the profile's tracker setting (anything else: none), whether the session has a
/// `search.sock`, and its plugin set's key when it has a `plugins.sock`.
fn tools_of(text: Option<String>) -> ToolsOf {
    let Some(v) = text.and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok()) else {
        return (None, false, None);
    };
    (
        v.get("tracker").and_then(serde_json::Value::as_bool),
        v.get("search").and_then(serde_json::Value::as_bool) == Some(true),
        v.get("plugins")
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned),
    )
}

/// Where sessions live: the hub's environment and main socket (for `session_dir`) and `runtime.db`.
struct Store {
    env: Env,
    socket: PathBuf,
    db: urdr::Handle,
}

/// A session whose socket is bound.
struct Live {
    row: Row,
    dir: PathBuf,
    path: PathBuf,
    /// Ends its accept loop and its connections (and the gateway socket's).
    cancel: CancellationToken,
    /// What its `mcp.sock` serves, as plain data: the one place a session's role, tracker, debugger and manager state
    /// live. Its writers are the open, [`Sessions::debug_seen`] (the debugger's tools come with the session or when its
    /// project begins to debug, and stay until it ends: an agent mid-investigation never loses them between two calls)
    /// and [`Sessions::manager_tools`]; each change is announced on the channel itself, to every connection.
    caller: tokio::sync::watch::Sender<Caller>,
    /// Its `gateway.sock`, once a registration asked for it.
    gateway: Option<PathBuf>,
    /// Set once its `gateway.sock` is bound and served (never under the table's lock): one bind for a session; a second
    /// ask waits for the first, and no other session's call, the publisher or a read of the table waits for it.
    gateway_once: Arc<tokio::sync::OnceCell<()>>,
    /// Its `search.sock`, when the row has one.
    search: Option<PathBuf>,
    /// Its `plugins.sock`, when the row has one and its columns are known.
    plugins: Option<PathBuf>,
    /// The plugin set it started with (empty: none), and whether the set that runs for it now differs.
    started_set: String,
    changed: Arc<AtomicBool>,
}

/// A live outside bridge the hub follows: where it works, and what it is served (as plain data, announced on the channel
/// when the debugger's tools come).
struct OutsideLive {
    /// The bridge's identity (`ext:KIND:PID-HASH`), for its binding read again ([`Sessions::outside_refresh`]).
    id: Option<String>,
    home: Option<PathBuf>,
    /// A bound `full` bridge without the debugger's tools: they come when its project begins to debug.
    awaits_debug: bool,
    caller: tokio::sync::watch::Sender<Caller>,
}

/// The live outside bridges, by a number of their own.
type OutsideTable = Arc<Mutex<BTreeMap<u64, OutsideLive>>>;

/// A live outside bridge's place among the ones the hub follows ([`Sessions::outside_watch`]): dropped when its
/// connection ends, which takes it off the table.
pub(crate) struct OutsideSeat {
    n: u64,
    table: OutsideTable,
}

impl Drop for OutsideSeat {
    fn drop(&mut self) {
        saman::lock(&self.table).remove(&self.n);
    }
}

/// The front's MCP hosting.
pub struct Sessions {
    uid: u32,
    tools: Arc<Coord>,
    /// The outside bridges connected now, each with its state ([`Sessions::debug_seen`] gives a `full` one the debugger).
    outside_live: OutsideTable,
    outside_next: std::sync::atomic::AtomicU64,
    store: OnceLock<Store>,
    /// The bound sockets. A session's role is not kept here: each bind reads it from the session's `asession` row
    /// ([`Sessions::recorded_who`]), the one record of who a session is (F6).
    live: Mutex<BTreeMap<String, Live>>,
    /// Codex sessions whose hooks subscribe to a kind: their socket also serves `before_tool`, which Codex's managed
    /// hook calls ([`crate::agents::before_tool_tool`]).
    before_tool: Mutex<BTreeSet<String>>,
    /// Outside bridges connected now.
    outside: Arc<AtomicUsize>,
    /// The hub ends: every outside bridge's connection closes ([`Sessions::end_outside`]).
    outside_end: CancellationToken,
    /// One open or close at a time: a row and its socket change together, as one turn of this owner ([`Sessions::start`]
    /// starts it; before that a turn is refused). A turn that was queued runs to its end when its caller is dropped.
    turns: saman::ordered::Ordered,
    /// The front (for the `agents.mcp` setting and the questions a `search.sock` answers), once bound.
    front: OnceLock<std::sync::Weak<Front>>,
    /// The owner of every socket's accept loop in the hub's stop tree, given at construction.
    sockets: crate::clock::Shots,
    /// The tools of a `search.sock`.
    search_tools: OnceLock<Arc<[Box<dyn Tool<crate::search_mcp::SearchCtx>>]>>,
    /// The agent sessions whose process the hub waits for now (`crate::workbench`): one wait for each, whatever
    /// the number of bridges the agent has.
    pub(crate) agent_watch: Arc<Mutex<BTreeSet<String>>>,
    /// The marks of the agent hook that wait for their calls ([`crate::agent_marks`]).
    pub(crate) marks: Mutex<crate::agent_marks::Marks>,
    /// The id of this run of the hub: a process with no start time is known as one only while it runs.
    pub(crate) boot: String,
}

/// The front's hold on its [`Sessions`]: the moves that are one turn of the owner (`open`, `close`, `manager_tools`) take
/// the shared handle, so the einherjar host trait is implemented here, on the handle.
#[derive(Clone)]
pub struct McpHandle(pub(crate) Arc<Sessions>);

impl McpHandle {
    pub fn new(sessions: Sessions) -> McpHandle {
        McpHandle(Arc::new(sessions))
    }
}

impl std::ops::Deref for McpHandle {
    type Target = Arc<Sessions>;

    fn deref(&self) -> &Arc<Sessions> {
        &self.0
    }
}

/// An `mcp/session` (or the front's work before it) slower than this, in real time, logs how long each stage took.
pub const SLOW_OPEN: Duration = Duration::from_secs(1);

/// The stages of one `mcp/session`, timed in real time; logged (a warning) when it ends, by any path, after more than
/// [`SLOW_OPEN`]: where a late answer spent its time is then in the hub's log.  One that is still running after
/// [`SLOW_OPEN`] says so at that time, with the last stage it finished: a request that never ends leaves its place.
struct Stages {
    start: stund::real::Instant,
    last: stund::real::Instant,
    done: Vec<(&'static str, u128)>,
    /// What the late notice reads: the last stage finished, and whether the open has ended.
    place: Arc<StagePlace>,
}

/// Where an `mcp/session` is: shared with the task that tells of one that runs late.
#[derive(Default)]
struct StagePlace {
    after: Mutex<&'static str>,
    ended: std::sync::atomic::AtomicBool,
}

impl StagePlace {
    /// The late notice's text, or none when the open ended.
    fn late(&self) -> Option<String> {
        (!self.ended.load(Ordering::SeqCst)).then(|| {
            let after = *saman::lock(&self.after);
            format!(
                "mcp/session has run over {} ms and waits after the stage {:?} (the next one: {})",
                SLOW_OPEN.as_millis(),
                after,
                next_stage(after)
            )
        })
    }
}

/// The stage that follows STAGE in `open_with`.
fn next_stage(stage: &str) -> &'static str {
    match stage {
        "" => "the owner's start time",
        "owner" => "the serial lock",
        "serial lock" => "the session's directory",
        "directory" => "the row in runtime.db",
        "runtime.db" => "the socket's bind",
        "bind" => "the tool list",
        "tools" => "the listener",
        _ => "the end",
    }
}

impl Stages {
    /// DB: runtime.db's handle, whose thread's current request a late notice names (the open's steps queue behind it).
    fn new(db: Option<urdr::Handle>) -> Stages {
        let now = crate::clock::real_now();
        let place = Arc::new(StagePlace::default());
        let p = place.clone();
        crate::clock::spawn("sessions:slow-open", async move {
            annall::done(
                crate::clock::real_timeout(SLOW_OPEN, std::future::pending::<()>()).await,
                "crate::clock::real_timeout",
            );
            if let Some(text) = p.late() {
                let store = match db.as_ref().and_then(urdr::Handle::running) {
                    Some((at, age)) => format!(
                        "; runtime.db's thread runs the request from {at} for {} ms",
                        age.as_millis()
                    ),
                    None => "; runtime.db's thread is idle".to_owned(),
                };
                let queued = db.as_ref().map_or(0, urdr::Handle::queued);
                tracing::warn!("{text}{store}, {queued} queued");
            }
        });
        Stages {
            start: now,
            last: now,
            done: Vec::new(),
            place,
        }
    }

    /// Stage WHAT ended now.
    fn mark(&mut self, what: &'static str) {
        let now = crate::clock::real_now();
        self.done.push((what, (now - self.last).as_millis()));
        self.last = now;
        *saman::lock(&self.place.after) = what;
    }
}

impl Drop for Stages {
    fn drop(&mut self) {
        self.place.ended.store(true, Ordering::SeqCst);
        let total = self.start.elapsed();
        if total > SLOW_OPEN {
            let stages: Vec<String> = self
                .done
                .iter()
                .map(|(w, ms)| format!("{w} {ms} ms"))
                .collect();
            tracing::warn!(
                ms = total.as_millis() as u64,
                "mcp/session took {} ms: {}",
                total.as_millis(),
                stages.join(", ")
            );
        }
    }
}

/// Counts one connection while it lives.
struct Counted(Arc<AtomicUsize>);

impl Counted {
    fn new(n: &Arc<AtomicUsize>) -> Counted {
        n.fetch_add(1, Ordering::SeqCst);
        Counted(n.clone())
    }
}

impl Drop for Counted {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

fn error(code: ErrorCode, message: impl ToString, path: Option<&str>) -> Error {
    Error::new(code, message.to_string()).with_path_opt(path.map(str::to_owned))
}

fn internal(message: impl ToString) -> Error {
    error(ErrorCode::Internal, message, None)
}

fn invalid(path: &str, message: impl ToString) -> Error {
    error(ErrorCode::InvalidParams, message, Some(path))
}

/// Seconds since the epoch.
fn now() -> f64 {
    crate::clock::wall_secs()
}

/// Whether ROW's owner still runs: its pid, with the start time the row recorded (a reused pid is another process).
pub fn owner_alive(b: &saman::Blocking, row: &Row) -> bool {
    i32::try_from(row.owner)
        .ok()
        .and_then(|pid| peer::owner_start(b, pid))
        .is_some_and(|start| start == row.owner_start)
}

pub use stofn::socket::{bind_socket, bind_socket_async};

/// A session's directory gone with what is in it, unless its agent `hub.sock` is still there (13b's: the stop
/// removes it).
fn remove_dir(b: &saman::Blocking, dir: &Path) {
    if eitri::fs::symlink_metadata(b, dir.join(paths::SESSION_HUB_SOCKET)).is_ok() {
        return;
    }
    match eitri::fs::remove_dir_all(b, dir) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => {
            tracing::warn!("cannot remove {}: {e}", dir.display());
        }
        _ => {}
    }
}

/// [`remove_dir`] for an async caller: one run of the files class.
async fn remove_dir_async(dir: PathBuf) {
    annall::done(
        crate::clock::blocking(move |b| remove_dir(b, &dir)).await,
        "crate::clock::blocking",
    );
}

fn remove_socket(b: &saman::Blocking, path: &Path) {
    match eitri::fs::remove_file(b, path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => {
            tracing::warn!("cannot remove {}: {e}", path.display());
        }
        _ => {}
    }
}

async fn insert(db: &urdr::Handle, row: &Row) -> urdr::Result<()> {
    let r = row.clone();
    db.write(move |c| {
        c.execute(
            "insert into msession(sid, agent, job, task, cwd, owner, owner_start, at, profile, tools) \
             values (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            (
                r.sid,
                r.agent,
                r.job,
                r.task,
                r.cwd,
                i64::from(r.owner),
                i64::try_from(r.owner_start).unwrap_or(i64::MAX),
                r.at,
                r.profile,
                tools_text(r.tracker, r.search, r.plugins.as_deref()),
            ),
        )?;
        Ok(())
    })
    .await
}

async fn delete(db: &urdr::Handle, sid: &str) {
    let s = sid.to_owned();
    if let Err(e) = db
        .write(move |c| Ok(c.execute("delete from msession where sid = ?1", [s])?))
        .await
    {
        tracing::warn!(sid, "cannot remove a session from runtime.db: {e}");
    }
}

async fn rows(db: &urdr::Handle) -> urdr::Result<Vec<Row>> {
    db.read(|c| {
        let mut st = c.prepare(
            "select sid, agent, job, task, cwd, owner, owner_start, at, profile, tools from msession order by at",
        )?;
        let rows = st
            .query_map([], |r| {
                let (tracker, search, plugins) = tools_of(r.get(9)?);
                Ok(Row {
                    sid: r.get(0)?,
                    agent: r.get(1)?,
                    job: r.get(2)?,
                    task: r.get(3)?,
                    cwd: r.get(4)?,
                    owner: u32::try_from(r.get::<_, i64>(5)?).unwrap_or(0),
                    owner_start: u64::try_from(r.get::<_, i64>(6)?).unwrap_or(0),
                    at: r.get(7)?,
                    profile: r.get(8)?,
                    tracker,
                    search,
                    plugins,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    })
    .await
}

/// Whether a session in CWD works on ROOT's project: one is inside the other (a worktree of the project, or the
/// project inside a session's folder).
fn related(cwd: &Path, root: &Path) -> bool {
    cwd.starts_with(root) || root.starts_with(cwd)
}

/// Whether a folder right under CWD is a repository of its own (it has a `.git`) with a launch configuration: CWD
/// holds the projects then, as an organisation's folder does.
fn holds_launch_project(b: &saman::Blocking, cwd: &Path, launch: impl Fn(&Path) -> bool) -> bool {
    let Ok(entries) = eitri::fs::read_dir(b, cwd) else {
        return false;
    };
    entries.flatten().map(|e| e.path()).any(|d| {
        launch(&d)
            && (eitri::fs::is_dir(b, d.join(".git")) || eitri::fs::is_file(b, d.join(".git")))
    })
}

/// Whether a session in CWD gets the debugger's tools ([`Sessions::debug_wanted`]), FRONT's debug sessions asked.
fn debug_wanted_at(b: &saman::Blocking, front: Option<&crate::front::Front>, cwd: &Path) -> bool {
    let launch = |d: &Path| eitri::fs::is_file(b, d.join(".vscode").join("launch.json"));
    if cwd.ancestors().any(launch) || holds_launch_project(b, cwd, launch) {
        return true;
    }
    let Some(front) = front else {
        return false;
    };
    front
        .debug
        .debugged_roots(b)
        .iter()
        .any(|r| related(cwd, Path::new(r)))
}

/// The tools a connection of a socket is served.
type Tools<C> = Arc<[Box<dyn Tool<C>>]>;

/// What a live socket serves a connection: a provider of its own, made when the connection comes, that makes the tools at
/// each request from the caller's state ([`Offer`]).
type Dynamic<C> = Arc<dyn Fn() -> Arc<dyn mimir::Provider<C>> + Send + Sync>;

/// LIST as the tools of every connection of a socket (for [`accept`]).
fn fixed<C: 'static>(
    list: Tools<C>,
) -> impl Fn() -> std::future::Ready<Tools<C>> + Send + Sync + 'static {
    move || std::future::ready(list.clone())
}

/// Accept on a session's socket until CANCEL: each connection serves the tools LIST makes for it (when it connects)
/// with CTX.
async fn accept<C, F, Fut>(
    listener: UnixListener,
    sid: String,
    ctx: Arc<C>,
    cancel: CancellationToken,
    uid: u32,
    list: F,
    live: Option<Dynamic<C>>,
) where
    C: Send + Sync + 'static,
    F: Fn() -> Fut + Send + Sync + 'static,
    Fut: std::future::Future<Output = Tools<C>> + Send,
{
    let list = Arc::new(list);
    let open = Arc::new(AtomicUsize::new(0));
    // the connections this loop accepted: owned by it, so the loop's end (its cancel, or the stop that drops it) ends
    // them with it, never left to run on
    let connections = crate::clock::Shots::unowned();
    loop {
        let stream = tokio::select! {
            () = cancel.cancelled() => return,
            a = listener.accept() => match a {
                Ok((s, _)) => s,
                Err(e) => {
                    // out of descriptors, for example: never a hot loop
                    tracing::warn!(sid, "accept failed: {e}");
                    // timer: deadline — one wait on an error path only (out of descriptors: no event says one is free), never an idle wake
                    crate::clock::sleep(Duration::from_millis(50)).await;
                    continue;
                }
            },
        };
        match stream.peer_cred() {
            Ok(c) if peer_allowed(c.uid(), uid) => {}
            Ok(c) => {
                tracing::warn!(
                    sid,
                    peer_pid = c.pid(),
                    peer_uid = c.uid(),
                    "refused a connection from another uid"
                );
                continue;
            }
            Err(e) => {
                tracing::warn!(sid, "refused a connection whose peer cannot be read: {e}");
                continue;
            }
        }
        if open.load(Ordering::SeqCst) >= MAX_CONNECTIONS {
            tracing::warn!(
                sid,
                "closed a connection to a session's mcp.sock: it serves at most {MAX_CONNECTIONS} at once"
            );
            continue;
        }
        let counted = Counted::new(&open);
        let (ctx, list, cancel, sid, live) = (
            ctx.clone(),
            list.clone(),
            cancel.clone(),
            sid.clone(),
            live.clone(),
        );
        connections.spawn("sessions:mcp-connection", async move {
            let _counted = counted;
            let (r, w) = stream.into_split();
            let served = async {
                match live {
                    // the tools as the caller's state makes them at each request; a change is told to the agent
                    Some(make) => {
                        mimir::serve_dynamic(
                            ctx,
                            make(),
                            ServerInfo::default(),
                            r,
                            w,
                            Limits::default(),
                        )
                        .await
                    }
                    None => {
                        let tools = list().await;
                        mimir::serve(ctx, tools, ServerInfo::default(), r, w, Limits::default())
                            .await
                    }
                }
            };
            tokio::select! {
                () = cancel.cancelled() => {}
                end = served => {
                    tracing::debug!(sid, ?end, "an MCP connection ended");
                }
            }
        });
    }
}

impl Sessions {
    /// No session yet, and none until [`Sessions::open_store`] gives it `runtime.db`. The sockets' accept loops are owned
    /// by TREE (the hub's stop tree).
    pub fn new(uid: u32, tools: Arc<Coord>, tree: &saman::tree::Tree) -> Sessions {
        Sessions {
            uid,
            tools,
            outside_live: OutsideTable::default(),
            outside_next: std::sync::atomic::AtomicU64::new(0),
            store: OnceLock::new(),
            live: Mutex::new(BTreeMap::new()),
            outside: Arc::new(AtomicUsize::new(0)),
            outside_end: CancellationToken::new(),
            turns: saman::ordered::Ordered::new("sessions-turns"),
            before_tool: Mutex::new(BTreeSet::new()),
            front: OnceLock::new(),
            sockets: crate::clock::Shots::new(tree, "session-sockets"),
            search_tools: OnceLock::new(),
            agent_watch: Arc::default(),
            marks: Mutex::default(),
            boot: runstav::proof::nonce()
                .unwrap_or_else(|_| format!("{}-{}", std::process::id(), now())),
        }
    }

    /// The owner of the opens and closes started in TREE, on the runtime the caller runs in, before the first one.
    pub fn start(&self, tree: &saman::tree::Tree) {
        self.turns.start(tree);
    }

    /// F as one turn: after every turn queued before it, before the next. The owner's end is an error.
    async fn turn<T, Fut>(
        self: &Arc<Self>,
        f: impl FnOnce(Arc<Sessions>) -> Fut + Send + 'static,
    ) -> Result<T, Error>
    where
        T: Send + 'static,
        Fut: std::future::Future<Output = Result<T, Error>> + Send + 'static,
    {
        let me = self.clone();
        self.turns
            .run(async move { f(me).await })
            .await
            .map_err(|e| internal(format!("the sessions' owner has ended: {e}")))?
    }

    /// Who session SID is, as its `asession` row says now: its role (a row with no role is a worker's), its profile and
    /// that profile's provider. None when it has no row (or no store is open yet). A row that cannot be read (a failed
    /// read, a role it does not know) gives the least role, a chat's, which changes no record (F6, decision 2). Read at
    /// each bind and at each tool call's role check, never kept: the row is the one record of who a session is, and a
    /// restart keeps it.
    pub async fn recorded_who(&self, sid: &str) -> Option<norn::matrix::Who> {
        let least = norn::matrix::Who {
            role: Some(norn::matrix::Role::Chat),
            agent: None,
            provider: None,
        };
        // no store open: the hub holds no session yet (no socket binds before it opens), so there is no row to read
        let store = self.store.get()?;
        let (role, profile) = match einherjar::session::store::recorded_who(&store.db, sid).await {
            Ok(row) => row?,
            Err(e) => {
                tracing::warn!(
                    sid,
                    "cannot read a session's row: it gets the least role: {e}"
                );
                return Some(least);
            }
        };
        let role = match role {
            None => norn::matrix::Role::Worker,
            Some(r) => match serde_json::from_value(serde_json::Value::String(r)) {
                Ok(role) => role,
                Err(e) => {
                    tracing::warn!(
                        sid,
                        "a session's row names no known role: it gets the least role: {e}"
                    );
                    return Some(least);
                }
            },
        };
        let provider = self
            .front
            .get()
            .and_then(std::sync::Weak::upgrade)
            .and_then(|f| f.settings.find_profile(&profile))
            .and_then(|p| p.ai);
        Some(norn::matrix::Who {
            role: Some(role),
            agent: Some(profile),
            provider,
        })
    }

    /// The key of the plugin set that runs for session SID now, when it has a row and abilities.
    async fn wants_plugins(&self, sid: &str) -> Option<String> {
        self.recorded_who(sid).await?;
        let front = self.front.get().and_then(std::sync::Weak::upgrade)?;
        let set = front
            .core
            .plugins
            .abilities_for(crate::abilities::project_of(&front, sid).as_deref());
        (!set.is_empty()).then(|| crate::plugins::Plugins::set_key(&set))
    }

    /// Session SID's `plugins.sock`, while it is bound.
    pub fn plugins_socket_of(&self, sid: &str) -> Option<PathBuf> {
        saman::lock(&self.live)
            .get(sid)
            .and_then(|l| l.plugins.clone())
    }

    /// Whether the plugins that run for session SID now differ from those it started with.
    pub fn plugins_changed(&self, sid: &str) -> bool {
        self.plugins_flag(sid).load(Ordering::SeqCst)
    }

    /// The flag [`Sessions::plugins_changed`] reads, for the session's snapshot (a fresh one for no such session).
    pub fn plugins_flag(&self, sid: &str) -> Arc<AtomicBool> {
        saman::lock(&self.live)
            .get(sid)
            .map_or_else(|| Arc::new(AtomicBool::new(false)), |l| l.changed.clone())
    }

    /// The plugins may have moved (an approval, a switch): every live session's flag is read again.
    pub fn plugins_refresh(&self) {
        let Some(front) = self.front.get().and_then(std::sync::Weak::upgrade) else {
            return;
        };
        for (sid, live) in saman::lock(&self.live).iter() {
            let set = front
                .core
                .plugins
                .abilities_for(crate::abilities::project_of(&front, sid).as_deref());
            let now = crate::plugins::Plugins::set_key(&set);
            live.changed
                .store(now != live.started_set, Ordering::SeqCst);
        }
    }

    /// The front, once it is in its `Arc`: a session gets a `search.sock` when `agents.mcp` holds `search`, and
    /// the socket's questions go to the front's search.
    pub fn bind_search(&self, front: &Arc<Front>) {
        annall::done(self.front.set(Arc::downgrade(front)), "sessions");
    }

    /// FUT, a socket's accept loop, as a task of the hub's stop tree (the loop's own end is its cancel token's, which
    /// [`Sessions::unbind_all`] gives).
    pub(crate) fn serve<F>(&self, name: &'static str, fut: F)
    where
        F: std::future::Future<Output = ()> + Send + 'static,
    {
        self.sockets.spawn(name, fut);
    }

    /// Whether a session started now with working folder CWD gets a `search.sock`: the setting holds `search` and the
    /// folder is one (a root `/` is no project).
    fn wants_search(&self, cwd: Option<&str>) -> bool {
        let Some(front) = self.front.get().and_then(std::sync::Weak::upgrade) else {
            return false;
        };
        cwd.is_some_and(|c| c != "/")
            && front
                .settings
                .current()
                .loaded
                .values
                .agents_mcp
                .iter()
                .any(|s| s == "search")
    }

    /// Session SID's `search.sock`, while it is bound.
    pub fn search_socket_of(&self, sid: &str) -> Option<PathBuf> {
        saman::lock(&self.live)
            .get(sid)
            .and_then(|l| l.search.clone())
    }

    /// Session SID is a Codex session with hooks: its next socket serves `before_tool` too.  Never behind the hook
    /// wrapper of the other tools: it runs the hooks itself, and never hooks itself.
    pub fn mark_before_tool(&self, sid: &str) {
        saman::lock(&self.before_tool).insert(sid.to_owned());
    }

    /// Sessions are kept in DB, their directories made for the hub's main SOCKET under ENV (once; at start).
    pub fn open_store(&self, env: Env, socket: PathBuf, db: urdr::Handle) {
        if self.store.set(Store { env, socket, db }).is_err() {
            tracing::warn!("the sessions' store was given twice: the first is kept");
        }
    }

    fn store(&self) -> Result<&Store, Error> {
        self.store
            .get()
            .ok_or_else(|| internal("runtime.db is not open: no session sockets"))
    }

    /// The front once it is bound ([`Sessions::bind_search`]), held weakly: what a task of the hub's start or of a watch
    /// reaches the records through.
    pub(crate) fn front_handle(&self) -> Option<std::sync::Weak<Front>> {
        self.front.get().cloned()
    }

    /// The hub's state folder, once the store is open (the counts of the marks are in it).
    pub(crate) fn state_dir(&self) -> Option<PathBuf> {
        self.store.get().map(|s| runstav::paths::state_dir(&s.env))
    }

    /// `runtime.db`'s handle, once the store is open (the agent workbench's sessions are in it).
    pub(crate) fn runtime_db(&self) -> Option<urdr::Handle> {
        self.store.get().map(|s| s.db.clone())
    }

    /// `status`'s `mcp`.
    pub fn status(&self) -> McpStatus {
        McpStatus {
            sessions: saman::lock(&self.live).len() as u64,
            outside: self.outside.load(Ordering::SeqCst) as u64,
        }
    }

    /// How many sessions are live, or none when the table is locked now: for the once-a-second publisher on a
    /// runtime worker, which never waits for a holder (a bind under the lock, a slow disk) and keeps its last count.
    pub fn sessions_now(&self) -> Option<usize> {
        match self.live.try_lock() {
            Ok(live) => Some(live.len()),
            Err(std::sync::TryLockError::Poisoned(p)) => Some(p.into_inner().len()),
            Err(std::sync::TryLockError::WouldBlock) => None,
        }
    }

    /// `mcp/session`.
    pub async fn open(self: &Arc<Self>, p: SessionParams) -> Result<SessionAnswer, Error> {
        self.open_with(p, bind_socket).await
    }

    /// [`Sessions::open`] with the socket bound by BIND, on a blocking thread (the tests look between the row and the
    /// bind).
    pub async fn open_with<B>(
        self: &Arc<Self>,
        p: SessionParams,
        bind: B,
    ) -> Result<SessionAnswer, Error>
    where
        B: FnOnce(&saman::Blocking, &Path) -> io::Result<std::os::unix::net::UnixListener>
            + Send
            + 'static,
    {
        let store = self.store()?;
        let agent = p.agent.as_str().to_owned();
        if agent.trim().eq_ignore_ascii_case("user") || !norn::identity::plain_id(&agent) {
            return Err(invalid(
                "agent",
                format!(
                    "not an agent's id (letters, digits and . _ : - only, at most 64; never user): {agent:?}"
                ),
            ));
        }
        let owner = i32::try_from(p.owner)
            .ok()
            .filter(|o| *o > 0)
            .ok_or_else(|| invalid("owner", "not a process id"))?;
        let mut stages = Stages::new(Some(store.db.clone()));
        let owner_start = saman::blocking::FS
            .run("owner-start", move |b| peer::owner_start(b, owner))
            .await
            .map_err(|e| internal(format!("the owner's start time: {e}")))?
            .ok_or_else(|| invalid("owner", format!("process {owner} is not running")))?;
        stages.mark("owner");
        self.turn(move |me| async move { me.opened(p, bind, stages, owner, owner_start).await })
            .await
    }

    /// The part of [`Sessions::open_with`] that is one turn: the row, the socket and the table change together.
    async fn opened<B>(
        &self,
        p: SessionParams,
        bind: B,
        mut stages: Stages,
        owner: i32,
        owner_start: u64,
    ) -> Result<SessionAnswer, Error>
    where
        B: FnOnce(&saman::Blocking, &Path) -> io::Result<std::os::unix::net::UnixListener>
            + Send
            + 'static,
    {
        let store = self.store()?;
        let agent = p.agent.as_str().to_owned();
        stages.mark("serial lock");
        let sid = match &p.sid {
            Some(s) => s.as_str().to_owned(),
            None => runstav::proof::nonce().map_err(|e| internal(format!("no session id: {e}")))?
                [..SID_HEX]
                .to_owned(),
        };
        let taken = saman::lock(&self.live).contains_key(&sid);
        if taken {
            return Err(invalid(
                "sid",
                format!("session {sid} has its mcp.sock already"),
            ));
        }
        let (env, socket, made) = (store.env.clone(), store.socket.clone(), sid.clone());
        let dir = crate::clock::blocking(move |b| paths::make_session_dir(b, &env, &socket, &made))
            .await
            .map_err(|e| internal(format!("session {sid}'s directory: {e}")))?
            .map_err(|e| internal(format!("session {sid}'s directory: {e}")))?;
        stages.mark("directory");
        let search = self.wants_search(p.cwd.as_ref().map(|c| c.as_str()));
        let row = Row {
            sid: sid.clone(),
            agent,
            job: p.job.map(|j| j.as_str().to_owned()),
            task: p.task.map(|t| t.as_str().to_owned()),
            cwd: p.cwd.map(|c| c.as_str().to_owned()),
            owner: owner as u32,
            owner_start,
            at: now(),
            profile: p.profile.map(|n| n.as_str().to_owned()),
            tracker: p.tools.map(|t| t.tracker),
            search,
            plugins: self.wants_plugins(&sid).await,
        };
        // recorded before bound: a hub that dies in between leaves a row whose socket the next start binds
        insert(&store.db, &row)
            .await
            .map_err(|e| internal(format!("cannot record session {sid} in runtime.db: {e}")))?;
        stages.mark("runtime.db");
        let path = dir.join(paths::SESSION_MCP_SOCKET);
        let at = path.clone();
        let bound = match crate::clock::blocking(move |b| bind(b, &at)).await {
            Ok(r) => r.and_then(UnixListener::from_std),
            Err(e) => Err(io::Error::other(e)),
        };
        let listener = match bound {
            Ok(l) => l,
            Err(e) => {
                delete(&store.db, &sid).await;
                if p.sid.is_none() {
                    remove_dir_async(dir.clone()).await;
                }
                return Err(internal(format!("cannot bind {}: {e}", path.display())));
            }
        };
        stages.mark("bind");
        let debug = self.debug_wanted(row.cwd.as_deref()).await;
        let caller = self.caller_for(&row, debug).await;
        stages.mark("tools");
        self.listen(row, dir, path.clone(), listener, caller).await;
        stages.mark("listen");
        Ok(SessionAnswer {
            sid,
            socket: path.to_string_lossy().into_owned(),
        })
    }

    /// Whether a session in CWD gets the debugger's tools: its project has a launch configuration (`.vscode/launch.json`
    /// in CWD, a folder above or a repository right under it), a live debug session or a recorded run.
    async fn debug_wanted(&self, cwd: Option<&str>) -> bool {
        let Some(cwd) = cwd.map(PathBuf::from) else {
            return false;
        };
        let front = self.front.get().and_then(std::sync::Weak::upgrade);
        // the launch files are looked for on disk: on a blocking thread
        crate::clock::blocking(move |b| debug_wanted_at(b, front.as_deref(), &cwd))
            .await
            .unwrap_or(false)
    }

    /// ROOTS debug now (a session started or ended there): the running sessions working on them that lack the
    /// debugger's tools get them, told to their agents at once (no restart). Tools are never taken back mid-session.
    pub async fn debug_seen(self: &Arc<Self>, roots: Vec<String>) {
        let seen = self
            .turn(move |me| async move {
                me.debug_seen_now(roots).await;
                Ok(())
            })
            .await;
        if let Err(e) = seen {
            tracing::warn!(
                "the debugger's tools were not told to the sessions: {}",
                e.message
            );
        }
    }

    async fn debug_seen_now(&self, roots: Vec<String>) {
        let rows: Vec<Row> = saman::lock(&self.live)
            .values()
            .filter(|l| {
                !l.caller.borrow().debug
                    && l.row
                        .cwd
                        .as_deref()
                        .is_some_and(|c| roots.iter().any(|r| related(Path::new(c), Path::new(r))))
            })
            .map(|l| l.row.clone())
            .collect();
        for row in rows {
            let caller = self.caller_for(&row, true).await;
            if let Some(l) = saman::lock(&self.live).get(&row.sid) {
                l.caller.send_replace(caller);
                tracing::info!(
                    sid = row.sid,
                    "the debugger's tools came to a running session"
                );
            }
        }
        // a bound `full` outside bridge working there gets them too, told to its client the same way
        for (n, l) in saman::lock(&self.outside_live).iter_mut() {
            let there = l
                .home
                .as_deref()
                .is_some_and(|h| roots.iter().any(|r| related(h, Path::new(r))));
            if l.awaits_debug && there {
                l.awaits_debug = false;
                l.caller.send_modify(|c| c.debug = true);
                tracing::info!(bridge = n, "the debugger's tools came to an outside bridge");
            }
        }
    }

    /// Session SID was made a manager after its socket opened (the socket is the session's, and stays through the
    /// swap that restarts it as one): its socket serves the manager tools now, told to its agent at once.
    pub async fn manager_tools(self: &Arc<Self>, sid: &str) {
        let sid = sid.to_owned();
        let told = self
            .turn(move |me| async move {
                me.manager_tools_now(&sid).await;
                Ok(())
            })
            .await;
        if let Err(e) = told {
            tracing::warn!(
                "the manager's tools were not told to the session: {}",
                e.message
            );
        }
    }

    async fn manager_tools_now(&self, sid: &str) {
        let role = self.recorded_who(sid).await.and_then(|w| w.role);
        let marked = role == Some(norn::matrix::Role::Manager);
        let (row, debug) = {
            let live = saman::lock(&self.live);
            match live.get(sid) {
                Some(l) if marked && l.caller.borrow().role != norn::matrix::Role::Manager => {
                    (l.row.clone(), l.caller.borrow().debug)
                }
                _ => return,
            }
        };
        let caller = self.caller_for(&row, debug).await;
        if let Some(l) = saman::lock(&self.live).get(sid) {
            l.caller.send_replace(caller);
            tracing::info!(sid, "the manager's tools came to a running session");
        }
    }

    /// What ROW's socket serves, as plain data (call 16): the tracker tools as its task says, else as its profile says,
    /// else on; the debugger's when DEBUG; the role's own tools (a manager's, a chat's pair tools). The role is the one
    /// the session's `asession` row says now; a socket with no session row is a worker's.
    async fn caller_for(&self, row: &Row, debug: bool) -> Caller {
        let task = match row.task_entity() {
            Some(id) => crate::graph::task_tools(&self.tools, id).await,
            None => None,
        };
        let sets = verk::ToolSets {
            debug,
            ..crate::graph::tool_sets(task, row.tracker)
        };
        let role = self
            .recorded_who(&row.sid)
            .await
            .and_then(|w| w.role)
            .unwrap_or(norn::matrix::Role::Worker);
        Caller::hub(role, sets)
    }

    /// Serve ROW's socket PATH (in DIR) from LISTENER, to what CALLER says it is served (its state, kept in the
    /// table's [`Live`] from here on).
    async fn listen(
        &self,
        row: Row,
        dir: PathBuf,
        path: PathBuf,
        listener: UnixListener,
        caller: Caller,
    ) {
        let cancel = CancellationToken::new();
        let (caller_tx, caller_rx) = tokio::sync::watch::channel(caller);
        let ctx: Arc<Ctx> = Arc::new((self.tools.clone(), row.identity()));
        // a Codex session whose hooks subscribe also has the hub's `before_tool`
        let hooks = Hooks {
            before_tool: saman::lock(&self.before_tool)
                .contains(&row.sid)
                .then(|| self.front.get().cloned())
                .flatten(),
        };
        let offer: Dynamic<Ctx> = Arc::new(move || {
            Arc::new(Offer::new(caller_rx.clone(), Some(hooks.clone())))
                as Arc<dyn mimir::Provider<Ctx>>
        });
        let none: ToolList = Vec::<Box<dyn Tool<Ctx>>>::new().into();
        self.serve(
            module_path!(),
            accept(
                listener,
                row.sid.clone(),
                ctx,
                cancel.clone(),
                self.uid,
                fixed(none),
                Some(offer),
            ),
        );
        let search = self.listen_search(&row, &dir, &cancel).await;
        let plugins = self.listen_plugins(&row, &dir, &cancel).await;
        tracing::info!(
            sid = row.sid,
            agent = row.agent,
            owner = row.owner,
            "the coordination tools on {}",
            path.display()
        );
        self.watch_owner(&row, &cancel);
        saman::lock(&self.live).insert(
            row.sid.clone(),
            Live {
                started_set: row.plugins.clone().unwrap_or_default(),
                row,
                dir,
                path,
                cancel,
                caller: caller_tx,
                gateway: None,
                gateway_once: Arc::default(),
                search,
                plugins,
                changed: Arc::new(AtomicBool::new(false)),
            },
        );
    }

    /// The session ROW ends when its owner process ends: the owner's exit is the event ([`draugr::exit::ended`]), so no
    /// task looks at the owner on an interval. Ends with the session (CANCEL) or the hub.
    fn watch_owner(&self, row: &Row, cancel: &CancellationToken) {
        let Some(front) = self.front.get().cloned() else {
            return;
        };
        let (sid, owner, start, cancel) =
            (row.sid.clone(), row.owner, row.owner_start, cancel.clone());
        self.serve("sessions:owner", async move {
            let Ok(pid) = i32::try_from(owner) else {
                return;
            };
            let gone = tokio::select! {
                () = cancel.cancelled() => return,
                gone = draugr::exit::ended(pid, Some(start)) => gone,
            };
            if let Err(e) = gone {
                tracing::warn!(sid, owner, "the session's owner cannot be watched: {e}");
                return;
            }
            if let Some(front) = front.upgrade() {
                front.mcp.close_all(&[sid], "its owner is gone").await;
            }
        });
    }

    /// ROW's `plugins.sock` in DIR, when the row has one and its columns are known: the abilities of the plugins that
    /// run for it, each connection offered the set as it is then.
    async fn listen_plugins(
        &self,
        row: &Row,
        dir: &Path,
        cancel: &CancellationToken,
    ) -> Option<PathBuf> {
        row.plugins.as_ref()?;
        let front = self.front.get()?.upgrade()?;
        let who = self.recorded_who(&row.sid).await?;
        let path = dir.join(paths::SESSION_PLUGINS_SOCKET);
        let listener = match bind_socket_async(&path).await {
            Ok(l) => l,
            Err(e) => {
                tracing::warn!(sid = row.sid, "cannot bind {}: {e}", path.display());
                return None;
            }
        };
        let ctx = Arc::new(crate::abilities::AbilityCtx::new(
            &front.host(),
            &row.sid,
            who.clone(),
        ));
        let (weak, sid) = (Arc::downgrade(&front), row.sid.clone());
        let list = move || {
            let (weak, sid, who) = (weak.clone(), sid.clone(), who.clone());
            async move {
                match weak.upgrade() {
                    Some(f) => crate::abilities::offered(&f, &sid, &who).await,
                    None => Vec::<Box<dyn Tool<crate::abilities::AbilityCtx>>>::new().into(),
                }
            }
        };
        self.serve(
            "sessions:plugins",
            accept(
                listener,
                row.sid.clone(),
                ctx,
                cancel.child_token(),
                self.uid,
                list,
                None,
            ),
        );
        tracing::info!(
            sid = row.sid,
            "the plugins' abilities on {}",
            path.display()
        );
        Some(path)
    }

    /// ROW's `search.sock` in DIR, when the row has one: the `search` tool pinned to the row's working folder.
    async fn listen_search(
        &self,
        row: &Row,
        dir: &Path,
        cancel: &CancellationToken,
    ) -> Option<PathBuf> {
        let (true, Some(cwd)) = (row.search, row.cwd.as_deref()) else {
            return None;
        };
        let front = self.front.get()?.clone();
        let path = dir.join(paths::SESSION_SEARCH_SOCKET);
        let listener = match bind_socket_async(&path).await {
            Ok(l) => l,
            Err(e) => {
                tracing::warn!(sid = row.sid, "cannot bind {}: {e}", path.display());
                return None;
            }
        };
        let ctx = Arc::new(crate::search_mcp::SearchCtx {
            root: PathBuf::from(cwd),
            home: None,
            backend: Arc::new(crate::search_mcp::HubBackend(front)),
            handles: None,
            session: None,
        });
        let list = self
            .search_tools
            .get_or_init(crate::search_mcp::tools)
            .clone();
        self.serve(
            "sessions:search",
            accept(
                listener,
                row.sid.clone(),
                ctx,
                cancel.child_token(),
                self.uid,
                fixed(list),
                None,
            ),
        );
        tracing::info!(sid = row.sid, "the search tool on {}", path.display());
        Some(path)
    }

    /// Session SID's `mcp.sock`, while it is bound.
    pub fn socket_of(&self, sid: &str) -> Option<PathBuf> {
        saman::lock(&self.live).get(sid).map(|l| l.path.clone())
    }

    /// The MCP servers the hub serves session SID, with each one's tool count where it is fixed (the plugins' abilities
    /// are offered per connection: no count), and the servers it should serve and does not (name, why).
    pub fn served(&self, sid: &str) -> Served {
        let live = saman::lock(&self.live);
        let Some(l) = live.get(sid) else {
            return Served {
                up: Vec::new(),
                failed: vec![ServerDown {
                    name: "drgnx".into(),
                    why: "the coordination tools are not bound: the session has none of the hub's tools"
                        .into(),
                }],
            };
        };
        // the tools it lists now, as the one owner of what a caller is served says
        let listed = verk::surface::Surface::of(&l.caller.borrow())
            .listed()
            .len();
        let server = |name: &str, tools| ServerUp {
            name: name.into(),
            tools,
        };
        let mut up = vec![server("drgnx", Some(listed))];
        if l.search.is_some() {
            up.push(server(
                "drgnx-search",
                self.search_tools.get().map(|t| t.len()),
            ));
        }
        if l.plugins.is_some() {
            up.push(server("drgnx-plugins", None));
        }
        Served {
            up,
            failed: Vec::new(),
        }
    }

    /// Whether session SID's socket is bound now.
    pub fn is_live(&self, sid: &str) -> bool {
        saman::lock(&self.live).contains_key(sid)
    }

    /// Session SID's `gateway.sock`: bound (0600) and handed to SERVE with a token that ends with the session, the
    /// first time; its path every time.  No such session is `invalid-params` (path `sid`).
    pub async fn gateway_socket(
        &self,
        sid: &str,
        serve: impl FnOnce(UnixListener, CancellationToken) + Send,
    ) -> Result<PathBuf, Error> {
        let none = || {
            invalid(
                "sid",
                format!("no session {sid} in this hub: mcp/session opens one"),
            )
        };
        // the table is held for a look only; the bind (a file removed, a socket made) and the serve step run outside it
        let (once, dir, cancel) = {
            let live = saman::lock(&self.live);
            let l = live.get(sid).ok_or_else(none)?;
            if let Some(path) = &l.gateway {
                return Ok(path.clone());
            }
            (
                l.gateway_once.clone(),
                l.dir.clone(),
                l.cancel.child_token(),
            )
        };
        // one bind for the session: a call that comes while the first binds waits for it, then finds its socket
        once.get_or_try_init(|| async {
            let path = dir.join(paths::SESSION_GATEWAY_SOCKET);
            let listener = bind_socket_async(&path)
                .await
                .map_err(|e| internal(format!("cannot bind {}: {e}", path.display())))?;
            serve(listener, cancel);
            tracing::info!(sid, "the gateway on {}", path.display());
            let kept = match saman::lock(&self.live).get_mut(sid) {
                Some(l) => {
                    l.gateway = Some(path.clone());
                    true
                }
                None => false,
            };
            if !kept {
                // the session ended meanwhile (its token is cancelled with it): its directory is gone
                annall::done(
                    crate::clock::blocking(move |b| remove_socket(b, &path)).await,
                    "crate::clock::blocking",
                );
                return Err(none());
            }
            Ok(())
        })
        .await?;
        saman::lock(&self.live)
            .get(sid)
            .and_then(|l| l.gateway.clone())
            .ok_or_else(none)
    }

    /// `mcp/session-close`: false when there is no such session.
    pub async fn close(self: &Arc<Self>, sid: &str) -> Result<bool, Error> {
        self.store()?;
        let sid = sid.to_owned();
        self.turn(move |me| async move {
            let store = me.store()?;
            Ok(me.end(store, &sid, "closed").await)
        })
        .await
    }

    /// SID's socket, connections, directory and row gone (WHY logged); false when it was not live.  The caller holds
    /// `serial`.
    async fn end(&self, store: &Store, sid: &str, why: &str) -> bool {
        let live = saman::lock(&self.live).remove(sid);
        saman::lock(&self.before_tool).remove(sid);
        let Some(live) = live else {
            return false;
        };
        // its sockets and directory are removed off the hub's workers (a removal that waits on the disk holds none)
        let socks: Vec<PathBuf> = std::iter::once(live.path.clone())
            .chain(live.gateway.clone())
            .chain(live.search.clone())
            .chain(live.plugins.clone())
            .collect();
        let dir = live.dir.clone();
        annall::done(
            crate::clock::blocking(move |b| {
                socks.iter().for_each(|s| remove_socket(b, s));
                remove_dir(b, &dir);
            })
            .await,
            "crate::clock::blocking",
        );
        delete(&store.db, sid).await;
        tracing::info!(
            sid,
            agent = live.row.agent,
            "a session's mcp.sock is gone: {why}"
        );
        // its extension suggestions lose its quote (a card no session stands behind is withdrawn)
        verk::extensions::session_ended(&self.tools, sid).await;
        // its connections last: a client that sees its connection close finds the socket, directory and row gone
        live.cancel.cancel();
        // the registrations bound to it go: told, not looked for on an interval
        if let Some(front) = self.front.get().and_then(std::sync::Weak::upgrade) {
            front.gate.session_ended();
        }
        true
    }

    /// Close the sessions OWNER owns, as if it had died (`__test_owner_gone`): how many.
    pub async fn owner_gone(self: &Arc<Self>, owner: u32) -> usize {
        let theirs: Vec<String> = saman::lock(&self.live)
            .iter()
            .filter(|(_, l)| l.row.owner == owner)
            .map(|(sid, _)| sid.clone())
            .collect();
        self.close_all(&theirs, "its owner is gone (test hook)")
            .await
    }

    async fn close_all(self: &Arc<Self>, sids: &[String], why: &str) -> usize {
        if self.store().is_err() {
            return 0;
        }
        let (sids, why) = (sids.to_vec(), why.to_owned());
        self.turn(move |me| async move {
            let store = me.store()?;
            let mut n = 0;
            for sid in &sids {
                n += usize::from(me.end(store, sid, &why).await);
            }
            Ok(n)
        })
        .await
        .unwrap_or(0)
    }

    /// At start, after the reaper and before serving: the rows of live owners bound again at their paths, the others
    /// dropped with their directories.
    pub async fn restore(self: &Arc<Self>) {
        let Ok(store) = self.store() else { return };
        let all = match rows(&store.db).await {
            Ok(r) => r,
            Err(e) => {
                tracing::warn!("cannot read runtime.db's sessions: {e}");
                return;
            }
        };
        let restored = self
            .turn(move |me| async move {
                me.restore_rows(all).await;
                Ok(())
            })
            .await;
        if let Err(e) = restored {
            tracing::warn!("the sessions were not restored: {}", e.message);
        }
        crate::workbench::restore(self).await;
    }

    async fn restore_rows(&self, all: Vec<Row>) {
        let Ok(store) = self.store() else { return };
        // the owners are looked up in /proc off the hub's workers; a lookup that failed to run keeps the row
        let looked = all.clone();
        let alive = crate::clock::blocking(move |b| {
            looked
                .iter()
                .map(|row| owner_alive(b, row))
                .collect::<Vec<bool>>()
        })
        .await
        .unwrap_or_default();
        for (i, row) in all.into_iter().enumerate() {
            if !alive.get(i).copied().unwrap_or(true) {
                if let Ok(dir) = paths::session_dir(&store.env, &store.socket, &row.sid) {
                    remove_dir_async(dir).await;
                }
                delete(&store.db, &row.sid).await;
                tracing::info!(
                    sid = row.sid,
                    owner = row.owner,
                    "dropped a session whose owner is gone"
                );
                continue;
            }
            let (env, socket, made) = (store.env.clone(), store.socket.clone(), row.sid.clone());
            let made_dir =
                crate::clock::blocking(move |b| paths::make_session_dir(b, &env, &socket, &made))
                    .await
                    .map_err(std::io::Error::other)
                    .and_then(|made| made);
            let bound = match made_dir {
                Ok(dir) => {
                    let path = dir.join(paths::SESSION_MCP_SOCKET);
                    bind_socket_async(&path).await.map(|l| (dir, path, l))
                }
                Err(e) => Err(e),
            };
            match bound {
                Ok((dir, path, listener)) => {
                    let debug = self.debug_wanted(row.cwd.as_deref()).await;
                    let caller = self.caller_for(&row, debug).await;
                    self.listen(row, dir, path, listener, caller).await
                }
                Err(e) => {
                    tracing::warn!(sid = row.sid, "cannot bind a session's mcp.sock again: {e}");
                    delete(&store.db, &row.sid).await;
                }
            }
        }
    }

    /// At the stop, under the lock: every socket unbound and its connections ended.  Rows and directories stay: the
    /// next start binds them again.
    pub async fn unbind_all(&self) {
        let socks = self.take_socks();
        annall::done(
            crate::clock::blocking(move |b| socks.iter().for_each(|s| remove_socket(b, s))).await,
            "crate::clock::blocking",
        );
    }

    /// [`Sessions::unbind_all`] with each socket removed by REMOVE (the tests look at the table during a removal).
    #[cfg(test)]
    fn unbind_all_with(&self, remove: impl Fn(&Path)) {
        self.take_socks().iter().for_each(|s| remove(s));
    }

    /// Every socket's connections ended, and the sockets' paths. The table is held for a look only: the stop runs on the
    /// main thread, which the stall watchdog does not see, and a removal that waits on the disk must not hold a worker
    /// that reads the table (the prune, the status).
    fn take_socks(&self) -> Vec<PathBuf> {
        saman::lock(&self.live)
            .values()
            .flat_map(|live| {
                live.cancel.cancel();
                std::iter::once(live.path.clone())
                    .chain(live.gateway.clone())
                    .chain(live.search.clone())
                    .chain(live.plugins.clone())
            })
            .collect()
    }

    /// An outside bridge's connection, after `mcp/attach`'s answer: the tools as WHO until it closes, or until the
    /// hub ends ([`Sessions::end_outside`]): then R and W are dropped, so the bridge reads its end of file.
    /// BOUND holds the bridge's place among the attached ones ([`crate::outside::Bound`]) while it is served.
    pub async fn serve_outside<R, W>(
        &self,
        who: Identity,
        bound: Option<crate::outside::BoundGuard>,
        tier: ToolTier,
        r: R,
        w: W,
    ) where
        R: AsyncRead + Unpin,
        W: AsyncWrite + Unpin,
    {
        let _counted = Counted::new(&self.outside);
        let _bound = bound;
        let id = who.id().unwrap_or_default().to_owned();
        tracing::info!(identity = id, "an outside agent's bridge attached");
        // the bridge's state: the debugger's tools come to a `full` bridge when its project begins to debug
        let (_seat, state) = self.outside_watch(&who, tier).await;
        crate::workbench::bridge_attached(self, &id).await;
        // the client sees the tools the owner of what a caller is served makes at each request (`work`, `memory`, `code`,
        // `tools`, …); `tools op=load` lists a rare tool, and the debugger's tools coming to the folder change the state:
        // either way the client is told the list changed
        let offer: Arc<dyn mimir::Provider<Ctx>> =
            Arc::new(Offer::new(state, None).of_outside(self.front_handle(), who.clone()));
        let ctx: Arc<Ctx> = Arc::new((self.tools.clone(), who));
        let serve =
            mimir::serve_dynamic(ctx, offer, ServerInfo::default(), r, w, Limits::default());
        tokio::select! {
            end = serve => tracing::info!(identity = id, ?end, "an outside agent's bridge ended"),
            () = self.outside_end.cancelled() => {
                tracing::info!(identity = id, "closed an outside agent's bridge: the hub ends");
            }
        }
        crate::workbench::bridge_ended(self, &id).await;
    }

    /// What an outside bridge WHO is served at TIER, as plain data: a bound one (its role as read at `mcp/attach`) has
    /// the plan and record tools of its tier, the debugger's only where DEBUG (its folder's project has something to
    /// debug, the hub sessions' rule; the user, 2026-12-05: option (c)); an unbound one has the core tools. The hub
    /// reads the binding again at each call of a tool that writes.
    fn outside_caller(who: &Identity, tier: ToolTier, debug: bool, manager: bool) -> Caller {
        if who.outside_role().is_none() {
            Caller::unbound()
        } else {
            Caller::bound(tier, debug).with_manager(manager)
        }
    }

    /// Whether the bridge WHO is served the manager's nine tools at its attach: bound as a manager, with the setting
    /// `agents.outside-manager` on. A role or setting that moves later is [`Sessions::outside_refresh`]'s.
    fn outside_manager_at_attach(&self, who: &Identity) -> bool {
        who.outside_role() == Some(norn::matrix::Role::Manager)
            && self
                .front
                .get()
                .and_then(std::sync::Weak::upgrade)
                .is_some_and(|f| f.settings.outside_manager())
    }

    /// A binding or the setting `agents.outside-manager` changed: each live bridge's list is made again from the binding
    /// now, and a bridge whose list moved is told (`tools/list_changed`, through its watch channel). Not awaited.
    pub fn outside_refresh(&self) {
        let Some(front) = self.front.get().and_then(std::sync::Weak::upgrade) else {
            return;
        };
        let f = front.clone();
        self.serve("outside-refresh", async move {
            f.mcp.outside_refresh_now().await;
        });
    }

    /// [`Sessions::outside_refresh`], done.
    pub(crate) async fn outside_refresh_now(&self) {
        let Some(front) = self.front.get().and_then(std::sync::Weak::upgrade) else {
            return;
        };
        let live: Vec<(u64, String)> = saman::lock(&self.outside_live)
            .iter()
            .filter_map(|(n, l)| l.id.clone().map(|id| (*n, id)))
            .collect();
        let on = front.settings.outside_manager();
        for (n, id) in live {
            let manager = on
                && matches!(
                    stjorn::outside::actor_for(&*front, &id).await,
                    Ok((_, norn::matrix::Role::Manager))
                );
            if let Some(l) = saman::lock(&self.outside_live).get(&n) {
                l.caller.send_if_modified(|c| {
                    let moved = c.kind == verk::surface::Kind::Bound && c.manager != manager;
                    if moved {
                        c.manager = manager;
                    }
                    moved
                });
            }
        }
    }

    /// [`Sessions::outside_caller`] for a bridge at TIER whose folder is looked at now (tests).
    #[cfg(test)]
    pub(crate) fn outside_caller_at(
        &self,
        b: &saman::Blocking,
        who: &Identity,
        tier: ToolTier,
    ) -> Caller {
        let front = self.front.get().and_then(std::sync::Weak::upgrade);
        let debug = tier == ToolTier::Full
            && who.outside_role().is_some()
            && who
                .home()
                .is_some_and(|home| debug_wanted_at(b, front.as_deref(), home));
        Self::outside_caller(who, tier, debug, self.outside_manager_at_attach(who))
    }

    /// A live outside bridge's seat: what WHO is served at TIER now, as a channel the hub changes when its project
    /// begins to debug ([`Sessions::debug_seen`]); the seat holds its place among the live bridges until it is dropped.
    pub(crate) async fn outside_watch(
        &self,
        who: &Identity,
        tier: ToolTier,
    ) -> (OutsideSeat, tokio::sync::watch::Receiver<Caller>) {
        let debug = tier == ToolTier::Full
            && who.outside_role().is_some()
            && self.debug_wanted(who.home().and_then(Path::to_str)).await;
        let awaits_debug = who.outside_role().is_some() && tier == ToolTier::Full && !debug;
        let manager = self.outside_manager_at_attach(who);
        let (tx, rx) = tokio::sync::watch::channel(Self::outside_caller(who, tier, debug, manager));
        let n = self.outside_next.fetch_add(1, Ordering::Relaxed);
        saman::lock(&self.outside_live).insert(
            n,
            OutsideLive {
                id: who.id().map(str::to_owned),
                home: who.home().map(Path::to_path_buf),
                awaits_debug,
                caller: tx,
            },
        );
        let seat = OutsideSeat {
            n,
            table: self.outside_live.clone(),
        };
        (seat, rx)
    }

    /// The tools' shared state (tests call a tool as a connection would).
    #[cfg(test)]
    pub(crate) fn coord(&self) -> Arc<Coord> {
        self.tools.clone()
    }

    /// The hub ends: every outside bridge's connection is closed, now and whenever one is handed on later.
    pub fn end_outside(&self) {
        self.outside_end.cancel();
    }
}

/// `mcp/attach {kind}` on connection S: the identity of the agent that started the bridge (the peer's parent),
/// `ext:KIND:PID-HASH`, its home the folder S's hello named.  Never from a claim.
pub fn outside(s: &Session, kind: &str) -> Result<Identity, Error> {
    let pid = s
        .peer_pid
        .ok_or_else(|| internal("the bridge's process cannot be read from its connection"))?;
    let parent = peer::parent_of(pid)
        .map_err(|e| internal(format!("the bridge's parent process cannot be read: {e}")))?;
    if parent.pid <= 1 {
        return Err(error(
            ErrorCode::NotAllowed,
            "an outside agent needs a parent process",
            None,
        ));
    }
    Identity::outside(kind, parent.pid, parent.start, s.cwd.clone())
        .map_err(|e| invalid("kind", e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::WorkDb;
    use runstav::proof::Cap;
    use serde_json::{Value, json};
    use std::os::unix::fs::PermissionsExt;

    /// A folder that holds repositories, one of them with a launch configuration, has something to debug.
    #[test]
    fn a_launch_configuration_of_a_repository_right_under_counts() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let vscode = dir.path().join("repo").join(".vscode");
            eitri::fs::create_dir_all(b, &vscode).unwrap();
            eitri::replace_file(b, &vscode.join("launch.json"), b"{}\n").unwrap();
            // a folder that is no repository of its own does not count
            assert!(!debug_wanted_at(b, None, dir.path()));
            eitri::fs::create_dir_all(b, dir.path().join("repo").join(".git")).unwrap();
            assert!(debug_wanted_at(b, None, dir.path()));
        })
        .unwrap();
    }

    /// A tool whose call leaves 96 MiB behind.
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    #[derive(Default)]
    struct Grows {
        held: std::sync::Mutex<Vec<Vec<u8>>>,
        /// The trims that the process had while the call ran.
        inside: std::sync::atomic::AtomicU64,
    }

    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    struct Shared(Arc<Grows>);

    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    impl Tool<()> for Shared {
        fn name(&self) -> &str {
            "grows"
        }
        fn description(&self) -> &str {
            "grows"
        }
        fn input_schema(&self) -> serde_json::Value {
            serde_json::json!({"type": "object"})
        }
        fn output_schema(&self) -> Option<serde_json::Value> {
            None
        }
        fn always_load(&self) -> bool {
            false
        }
        fn check(&self, _args: &serde_json::Value) -> Result<(), mimir::ArgsError> {
            Ok(())
        }
        fn call<'a>(
            &'a self,
            _ctx: &'a (),
            _args: serde_json::Value,
        ) -> mimir::BoxFuture<'a, mimir::ToolResult> {
            Box::pin(async move {
                *saman::lock(&self.0.held) = (0..24_576).map(|_| vec![1u8; 4096]).collect();
                self.0
                    .inside
                    .store(draugr::heap::trims(), std::sync::atomic::Ordering::Relaxed);
                mimir::ToolResult::Ok {
                    text: String::new(),
                    structured: None,
                }
            })
        }
    }

    /// The end of a tool's call gives back what it left the process larger by; nothing is given back while it runs.
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    #[test]
    fn the_end_of_a_tool_call_gives_back_what_it_grew_by() {
        saman::block_on_current(async {
            let grows = Arc::new(Grows::default());
            let tool = GiveBack(Box::new(Shared(grows.clone())));
            let before = draugr::heap::trims();
            tool.call(&(), serde_json::json!({})).await;
            assert_eq!(
                grows.inside.load(std::sync::atomic::Ordering::Relaxed),
                before
            );
            assert_eq!(draugr::heap::trims(), before + 1);
        })
    }

    struct Hub {
        dir: tempfile::TempDir,
        front: Front,
        env: Env,
        socket: PathBuf,
        db: urdr::Handle,
        _store: urdr::Store,
    }

    fn hub(b: &saman::Blocking) -> Hub {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("hub-x.sock");
        let (store, db) = crate::runtime_db::open(b, dir.path()).unwrap();
        let front = front(b, dir.path(), &socket);
        let env = Env::new(&[("TMPDIR", dir.path().to_str().unwrap())], front.uid);
        front
            .mcp
            .open_store(env.clone(), socket.clone(), db.clone());
        Hub {
            dir,
            front,
            env,
            socket,
            db,
            _store: store,
        }
    }

    /// [`hub`] for an async test: made on a blocking thread.
    async fn hub_on() -> Hub {
        let h = crate::clock::blocking(hub).await.unwrap();
        h.front.start_owners();
        h
    }

    fn front(b: &saman::Blocking, dir: &Path, socket: &Path) -> Front {
        Front::new(
            Cap::generate().unwrap(),
            socket.to_path_buf(),
            WorkDb::spawn(dir.join("work.db")).unwrap(),
            norn::store::CoordDb::spawn(b, dir.join("work.db")),
        )
    }

    fn params(v: Value) -> SessionParams {
        runstav::decode::typed::<SessionParams>(&v).unwrap().0
    }

    fn me() -> u32 {
        std::process::id()
    }

    fn mode(b: &saman::Blocking, p: &Path) -> u32 {
        eitri::fs::metadata(b, p).unwrap().permissions().mode() & 0o777
    }

    fn count(db: &Path, sql: &str) -> i64 {
        urdr::open_probe(db)
            .unwrap()
            .query_row(sql, [], |r| r.get(0))
            .unwrap()
    }

    #[test]
    fn the_row_is_written_before_the_bind() {
        saman::entry(|b2| {
            saman::block_on_current(async move {
                let h = hub_on().await;
                let db = h.dir.path().join("runtime.db");
                let at_bind = Arc::new(Mutex::new(None));
                let (seen, file) = (at_bind.clone(), db.clone());
                let a = h
                    .front
                    .mcp
                    .open_with(
                        params(
                            json!({"agent": "s-0000000a", "job": "j1", "cwd": "/w", "owner": me()}),
                        ),
                        move |b, path| {
                            let n = count(
                                &file,
                                "select count(*) from msession where agent = 's-0000000a'",
                            );
                            *saman::lock(&seen) = Some(n);
                            bind_socket(b, path)
                        },
                    )
                    .await
                    .unwrap();
                assert_eq!(
                    *saman::lock(&at_bind),
                    Some(1),
                    "the row is there when the socket is bound"
                );
                assert!(
                    a.sid.len() == SID_HEX
                        && a.sid
                            .bytes()
                            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
                    "{}",
                    a.sid
                );
                let path = PathBuf::from(&a.socket);
                assert_eq!(path.file_name().unwrap(), paths::SESSION_MCP_SOCKET);
                assert_eq!(
                    path.parent().unwrap(),
                    paths::session_dir(&h.env, &h.socket, &a.sid).unwrap()
                );
                assert_eq!(
                    (mode(b2, path.parent().unwrap()), mode(b2, &path)),
                    (0o700, 0o600)
                );
                assert_eq!(h.front.mcp.status().sessions, 1);
                // a bind that fails takes its row (and the directory it made) back
                let e = h
                    .front
                    .mcp
                    .open_with(params(json!({"agent": "s-b", "owner": me()})), |_b, _| {
                        Err(io::Error::other("no"))
                    })
                    .await
                    .unwrap_err();
                assert_eq!(e.code, ErrorCode::Internal);
                assert_eq!(count(&db, "select count(*) from msession"), 1);
                assert_eq!(h.front.mcp.status().sessions, 1);
                // what the socket's tools act as is the row's
                {
                    let live = saman::lock(&h.front.mcp.live);
                    assert_eq!(
                        live[&a.sid].row.identity(),
                        Identity::Session {
                            agent: "s-0000000a".into(),
                            sid: a.sid.clone(),
                            profile: None,
                            job: Some("j1".into()),
                            task: None,
                            home: PathBuf::from("/w"),
                        }
                    );
                }
                // a profile and its tool sets are kept with the row, and the profile is the identity's
                let p = h
                    .front
                    .mcp
                    .open(params(
                        json!({"agent": "s-c", "owner": me(), "job": "j2", "task": "3",
                                "profile": "p1", "tools": {"tracker": false}}),
                    ))
                    .await
                    .unwrap();
                let kept = rows(&h.db).await.unwrap();
                let row = kept.iter().find(|r| r.sid == p.sid).unwrap();
                assert_eq!(
                    (row.profile.as_deref(), row.tracker),
                    (Some("p1"), Some(false))
                );
                assert_eq!(row.task_entity().as_deref(), Some("task:j2#3"));
                assert!(matches!(
                    row.identity(),
                    Identity::Session { profile: Some(ref n), .. } if n == "p1"
                ));
                h.front.end_now().await;
            })
        })
        .unwrap();
    }

    #[test]
    fn a_bad_agent_or_owner_is_refused_before_anything_is_made() {
        saman::block_on_current(async move {
            let h = hub_on().await;
            for (v, at) in [
                (json!({"agent": "user", "owner": me()}), "agent"),
                (json!({"agent": "a]b", "owner": me()}), "agent"),
                (json!({"agent": "s-1", "owner": 0}), "owner"),
                (
                    json!({"agent": "s-1", "owner": u64::from(u32::MAX) + 1}),
                    "owner",
                ),
            ] {
                let e = h.front.mcp.open(params(v.clone())).await.unwrap_err();
                assert_eq!(
                    (e.code, e.path.as_deref()),
                    (ErrorCode::InvalidParams, Some(at)),
                    "{v}"
                );
            }
            assert_eq!(
                count(
                    &h.dir.path().join("runtime.db"),
                    "select count(*) from msession"
                ),
                0
            );
            h.front.end_now().await;
        })
    }

    #[test]
    fn a_reused_owner_pid_is_gone() {
        saman::entry(|b| {
            let row = |owner, owner_start| Row {
                sid: "s".into(),
                agent: "a".into(),
                job: None,
                task: None,
                cwd: None,
                owner,
                owner_start,
                at: 0.0,
                profile: None,
                tracker: None,
                search: false,
                plugins: None,
            };
            let start = draugr::start_time(b, me() as i32).unwrap();
            assert!(owner_alive(b, &row(me(), start)));
            assert!(
                !owner_alive(b, &row(me(), start + 1)),
                "the same pid with another start time is another process"
            );
            assert!(!owner_alive(b, &row(0, start)));
            // a process that ended: a zombie until it is reaped, then nothing; gone either way
            let mut child = crate::proc::Command::new("sleep")
                .arg("60")
                .spawn(
                    b,
                    crate::proc::Io::Inherit,
                    crate::proc::Io::Inherit,
                    crate::proc::Io::Inherit,
                )
                .unwrap();
            let pid = child.id();
            let start = draugr::start_time(b, pid as i32).unwrap();
            assert!(owner_alive(b, &row(pid, start)));
            child.kill().unwrap();
            // Wait for the child to have ended without reaping it (WNOWAIT): from then on it is a zombie.
            // SAFETY: waitid(2) on our own child, with a zeroed `siginfo_t` for it to fill in.
            let waited = unsafe {
                let mut info: libc::siginfo_t = std::mem::zeroed();
                libc::waitid(
                    libc::P_PID,
                    pid as libc::id_t,
                    &mut info,
                    libc::WEXITED | libc::WNOWAIT,
                )
            };
            assert_eq!(waited, 0, "{}", std::io::Error::last_os_error());
            assert!(peer::zombie(pid as i32), "ended, not reaped");
            assert!(!owner_alive(b, &row(pid, start)), "a zombie is gone");
            child.wait().unwrap();
            assert!(!owner_alive(b, &row(pid, start)));
        })
        .unwrap();
    }

    #[test]
    fn mcp_sock_goes_beside_an_existing_hub_sock() {
        saman::entry(|b2| {
            saman::block_on_current(async move {
                let h = hub_on().await;
                let dir = paths::make_session_dir(b2, &h.env, &h.socket, "s1").unwrap();
                let _agent = eitri::socket::listen_unix_async(dir.join(paths::SESSION_HUB_SOCKET))
                    .await
                    .unwrap();
                let a = h
                    .front
                    .mcp
                    .open(params(json!({"agent": "s-1", "sid": "s1", "owner": me()})))
                    .await
                    .unwrap();
                assert_eq!(
                    (a.sid.as_str(), PathBuf::from(&a.socket)),
                    ("s1", dir.join(paths::SESSION_MCP_SOCKET))
                );
                // one socket per session
                let e = h
                    .front
                    .mcp
                    .open(params(json!({"agent": "s-1", "sid": "s1", "owner": me()})))
                    .await
                    .unwrap_err();
                assert_eq!(e.path.as_deref(), Some("sid"));
                assert!(h.front.mcp.close("s1").await.unwrap());
                assert!(!eitri::fs::present_async(&dir.join(paths::SESSION_MCP_SOCKET)).await);
                assert!(
                    eitri::fs::present_async(&dir.join(paths::SESSION_HUB_SOCKET)).await,
                    "the agent socket's directory stays"
                );
                assert!(!h.front.mcp.close("s1").await.unwrap());
                // a session of its own: its directory goes with it
                let b = h
                    .front
                    .mcp
                    .open(params(json!({"agent": "s-2", "owner": me()})))
                    .await
                    .unwrap();
                let bdir = PathBuf::from(&b.socket).parent().unwrap().to_path_buf();
                assert!(h.front.mcp.close(&b.sid).await.unwrap());
                assert!(!eitri::fs::present_async(&bdir).await);
                assert_eq!(
                    count(
                        &h.dir.path().join("runtime.db"),
                        "select count(*) from msession"
                    ),
                    0
                );
                h.front.end_now().await;
            })
        })
        .unwrap();
    }

    // F6 (decision 2): a session whose record cannot be read gets the least role, a chat's: it changes no record
    #[test]
    fn a_session_whose_record_cannot_be_read_gets_the_least_role() {
        saman::block_on_current(async move {
            let Hub {
                dir: _dir,
                front,
                _store: store,
                ..
            } = hub_on().await;
            crate::clock::blocking(move |_b| store.shutdown())
                .await
                .unwrap();
            let who = front.mcp.recorded_who("s-1").await;
            assert_eq!(
                who.and_then(|w| w.role),
                Some(norn::matrix::Role::Chat),
                "a record that cannot be read is the least role"
            );
            front.end_now().await;
        })
    }

    // F6: a session's role is its record's (`asession`), read at each bind: a fresh session whose row says chat is
    // served as a chat from its first socket, with no mark and before its process is in the agents' table (a write
    // that lands before the launch's mark is judged by the record)
    #[test]
    fn a_session_is_served_by_its_recorded_role_from_its_first_bind() {
        saman::block_on_current(async move {
            let h = hub_on().await;
            einherjar::session::store::record(
                &h.db,
                einherjar::session::store::Record {
                    sid: "s-1".into(),
                    name: "mock-s1".into(),
                    profile: "mock".into(),
                    role: "chat".into(),
                    cwd: "/w".into(),
                    task: None,
                    job: None,
                    acp: String::new(),
                    enforced: false,
                    parent: None,
                    at: 1.0,
                },
            )
            .await
            .unwrap();
            let a = h
                .front
                .mcp
                .open(params(
                    json!({"agent": "s-1", "sid": "s-1", "cwd": "/w", "owner": me()}),
                ))
                .await
                .unwrap();
            let role = saman::lock(&h.front.mcp.live)
                .get(&a.sid)
                .map(|l| l.caller.borrow().role);
            assert_eq!(
                role,
                Some(norn::matrix::Role::Chat),
                "the socket serves the role its record says"
            );
            h.front.end_now().await;
        })
    }

    // [D] LINE-P3-P9-INTERPLAY-1: the before-tool mark goes with its session (a chat's role is its row's, not a mark)
    #[test]
    fn a_closed_sessions_marks_go_with_it() {
        saman::block_on_current(async move {
            let h = hub_on().await;
            let a = h
                .front
                .mcp
                .open(params(json!({"agent": "s-1", "owner": me()})))
                .await
                .unwrap();
            h.front.mcp.mark_before_tool(&a.sid);
            assert!(h.front.mcp.close(&a.sid).await.unwrap());
            assert!(!saman::lock(&h.front.mcp.before_tool).contains(&a.sid));
            h.front.end_now().await;
        })
    }

    // the publisher's count never waits for the table's lock: a holder makes it answer "none", at once
    #[test]
    fn the_session_count_does_not_wait_for_a_holder_of_the_table() {
        saman::block_on_current(async move {
            let h = hub_on().await;
            h.front
                .mcp
                .open(params(json!({"agent": "s-1", "owner": me()})))
                .await
                .unwrap();
            assert_eq!(h.front.mcp.sessions_now(), Some(1));
            let held = saman::lock(&h.front.mcp.live);
            assert_eq!(h.front.mcp.sessions_now(), None);
            drop(held);
            assert_eq!(h.front.mcp.sessions_now(), Some(1));
            h.front.end_now().await;
        })
    }

    // the hub's once-a-second publisher, with the session table held: its round ends at once and keeps the last count.
    // The round runs on a thread so a round that waits for the lock fails the test instead of hanging it.
    #[test]
    fn the_publisher_round_ends_while_the_session_table_is_held() {
        saman::entry(|b2| {
            saman::block_on_current(async move {
                let h = Arc::new(hub_on().await);
                h.front
                    .mcp
                    .open(params(json!({"agent": "s-1", "owner": me()})))
                    .await
                    .unwrap();
                let published = vaka::control::Published::new("test");
                let mut sessions = 0;
                crate::server::publish_once(&h.front, &published, &mut sessions);
                assert_eq!(
                    published
                        .sessions
                        .load(std::sync::atomic::Ordering::Relaxed),
                    1
                );
                // a thread of its own holds the table (it waits with no token: no step runs under the guard)
                let (held_tx, held_now) = std::sync::mpsc::channel::<()>();
                let (let_go, let_go_rx) = std::sync::mpsc::channel::<()>();
                let holder = {
                    let h = h.clone();
                    saman::spawn_thread("publisher-test-holder", move |_b| {
                        let table = saman::lock(&h.front.mcp.live);
                        saman::delivered(held_tx.send(()), "test: the table is held");
                        saman::delivered(saman::recv_held(&let_go_rx), "test: the table is let go");
                        drop(table);
                    })
                    .unwrap()
                };
                saman::recv(b2, &held_now).expect("the table was never held");
                let (done_tx, done) = std::sync::mpsc::channel::<usize>();
                let (hub, p) = (h.clone(), published.clone());
                let round = saman::spawn_thread("publisher-test-round", move |_b| {
                    crate::server::publish_once(&hub.front, &p, &mut sessions);
                    saman::delivered(done_tx.send(sessions), "test: the round ended");
                })
                .unwrap();
                // a bound on a failure only: the round ends at once when it does not wait
                let ended = saman::recv_timeout(b2, &done, std::time::Duration::from_secs(30));
                // the table is let go before any assert, so a failure does not leave a thread waiting
                saman::delivered(let_go.send(()), "test: the holder waits");
                saman::join(b2, holder).unwrap();
                assert_eq!(
                    ended.ok(),
                    Some(1),
                    "the round waited for the table's holder"
                );
                saman::join(b2, round).unwrap();
                assert_eq!(
                    published
                        .sessions
                        .load(std::sync::atomic::Ordering::Relaxed),
                    1
                );
                h.front.end_now().await;
            })
        })
        .unwrap();
    }

    // a session's gateway socket is bound and served outside the session table's lock: the table answers while the serve
    // step is held, and a second ask for the same session waits for the first and gets its path, served once. The two
    // asks run on threads, so a wait that never ends fails the test at its bound.
    #[test]
    fn the_gateway_socket_is_bound_outside_the_session_table() {
        saman::entry(|b2| {
            use std::sync::atomic::{AtomicUsize, Ordering};
            use std::time::Duration;
            saman::block_on_current(async move {
                let h = Arc::new(hub_on().await);
                let a = h
                    .front
                    .mcp
                    .open(params(json!({"agent": "s-1", "owner": me()})))
                    .await
                    .unwrap();
                let rt = tokio::runtime::Handle::current();
                let (in_serve_tx, in_serve) = std::sync::mpsc::channel::<()>();
                // the serve step waits for the gate, which this test opens when the second ask is made (a step that runs
                // in async code takes no token, so it waits with `recv_held`)
                let (open_gate, gate) = std::sync::mpsc::channel::<()>();
                let first = {
                    let (h, rt, sid) = (h.clone(), rt.clone(), a.sid.clone());
                    saman::spawn_thread("gateway-test-first", move |_b| {
                        rt.block_on(h.front.mcp.gateway_socket(&sid, move |_, _| {
                            saman::delivered(in_serve_tx.send(()), "test: in serve");
                            saman::delivered(saman::recv_held(&gate), "test: the gate opens");
                        }))
                        .ok()
                    })
                    .unwrap()
                };
                let in_step = saman::recv_timeout(b2, &in_serve, Duration::from_secs(30));
                // the table is asked while the serve step is held: a try, so a held table answers none and never waits
                let during = h.front.mcp.sessions_now();
                let served_again = Arc::new(AtomicUsize::new(0));
                let second = {
                    let (h, rt, sid, n) =
                        (h.clone(), rt.clone(), a.sid.clone(), served_again.clone());
                    saman::spawn_thread("gateway-test-second", move |_b| {
                        rt.block_on(h.front.mcp.gateway_socket(&sid, move |_, _| {
                            n.fetch_add(1, Ordering::AcqRel);
                        }))
                        .ok()
                    })
                    .unwrap()
                };
                saman::delivered(open_gate.send(()), "test: the serve step waits");
                let (one, two) = (
                    saman::join(b2, first).unwrap(),
                    saman::join(b2, second).unwrap(),
                );
                assert!(in_step.is_ok(), "the serve step was never reached");
                assert_eq!(during, Some(1), "the table was held across the serve step");
                assert!(one.is_some(), "the first ask got no socket");
                assert_eq!(one, two, "the second ask got another socket");
                assert_eq!(served_again.load(Ordering::Acquire), 0, "served twice");
                assert!(h.front.mcp.is_live(&a.sid));
                h.front.end_now().await;
            })
        })
        .unwrap();
    }

    // the stop removes each socket outside the session table's lock: the stop runs on the main thread, where the stall
    // watchdog sees no poll, and a removal that waits on the disk must never hold a worker that reads the table (the
    // prune, the status). Each removal looks at the table with a try, so a held table answers none and never waits.
    #[test]
    fn the_stop_removes_the_sockets_outside_the_session_table() {
        saman::entry(|b| {
            saman::block_on_current(async move {
                let h = hub_on().await;
                let a = h
                    .front
                    .mcp
                    .open(params(json!({"agent": "s-1", "owner": me()})))
                    .await
                    .unwrap();
                let seen = std::cell::RefCell::new(Vec::new());
                h.front.mcp.unbind_all_with(|p| {
                    seen.borrow_mut()
                        .push((p.to_owned(), h.front.mcp.sessions_now()));
                    remove_socket(b, p);
                });
                let seen = seen.into_inner();
                assert!(
                    seen.iter().any(|(p, _)| p.to_string_lossy() == a.socket),
                    "the session's socket was not removed: {seen:?}"
                );
                assert!(
                    seen.iter().all(|(_, n)| *n == Some(1)),
                    "a socket was removed while the table was held: {seen:?}"
                );
                assert!(!eitri::fs::present_async(&Path::new(&a.socket)).await);
                h.front.end_now().await;
            })
        })
        .unwrap();
    }

    #[test]
    fn a_restart_binds_live_owners_again_and_drops_the_rest() {
        saman::entry(|b2| {
            saman::block_on_current(async move {
                let h = hub_on().await;
                let a = h
                    .front
                    .mcp
                    .open(params(json!({"agent": "s-1", "owner": me()})))
                    .await
                    .unwrap();
                // a session whose owner was another process with this pid
                let gone = Row {
                    sid: "0123456789ab".into(),
                    agent: "s-2".into(),
                    job: None,
                    task: None,
                    cwd: None,
                    owner: me(),
                    owner_start: draugr::start_time(b2, me() as i32).unwrap() + 1,
                    at: 1.0,
                    profile: None,
                    tracker: None,
                    search: false,
                    plugins: None,
                };
                insert(&h.db, &gone).await.unwrap();
                let gone_dir = paths::make_session_dir(b2, &h.env, &h.socket, &gone.sid).unwrap();
                // the stop
                h.front.mcp.unbind_all().await;
                assert!(!eitri::fs::present_async(&Path::new(&a.socket)).await);
                h.front.end_now().await;
                // the next start
                let (d2, s2) = (h.dir.path().to_path_buf(), h.socket.clone());
                let next = crate::clock::blocking(move |b| front(b, &d2, &s2))
                    .await
                    .unwrap();
                next.start_owners();
                next.mcp
                    .open_store(h.env.clone(), h.socket.clone(), h.db.clone());
                next.mcp.restore().await;
                assert_eq!(next.mcp.status().sessions, 1);
                assert!(
                    eitri::fs::present_async(&Path::new(&a.socket)).await,
                    "bound again at its path"
                );
                assert!(!eitri::fs::present_async(&gone_dir).await);
                let sids: Vec<String> = rows(&h.db)
                    .await
                    .unwrap()
                    .into_iter()
                    .map(|r| r.sid)
                    .collect();
                assert_eq!(sids, std::slice::from_ref(&a.sid));
                // the socket answers MCP at once (no challenge)
                let c = tokio::net::UnixStream::connect(&a.socket).await.unwrap();
                let (r, mut w) = c.into_split();
                use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
                w.write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}\n")
                    .await
                    .unwrap();
                let mut line = String::new();
                tokio::io::BufReader::new(r)
                    .read_line(&mut line)
                    .await
                    .unwrap();
                let v: Value = serde_json::from_str(&line).unwrap();
                assert_eq!(v, json!({"jsonrpc": "2.0", "id": 1, "result": {}}));
                next.end_now().await;
            })
        })
        .unwrap();
    }
}

#[cfg(test)]
mod stage_tests {
    use super::*;

    /// An `mcp/session` that runs late says where it waits: after the last stage it finished, and which one is next;
    /// one that ended says nothing.
    #[test]
    fn a_late_open_names_the_stage_it_waits_in() {
        saman::block_on_current(async move {
            let mut st = Stages::new(None);
            assert!(st.place.late().unwrap().contains("the owner's start time"));
            st.mark("owner");
            st.mark("serial lock");
            st.mark("directory");
            st.mark("runtime.db");
            let text = st.place.late().unwrap();
            assert!(
                text.contains("\"runtime.db\"") && text.contains("the socket's bind"),
                "{text}"
            );
            let place = st.place.clone();
            drop(st);
            assert!(place.late().is_none(), "an open that ended says nothing");
        })
    }
}
