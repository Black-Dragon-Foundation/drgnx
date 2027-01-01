//! Debugging (docs/develop/debugging.md): the hub owns each debug session, speaking the Debug Adapter Protocol to the
//! adapter through `vor`.
//!
//! - [`adapters`]: the adapter table (the extensions' `adapters`, data only), finding an adapter, its command line.
//! - [`launch`]: launch.json (JSONC), the picker's order, platform sections, `${…}` variables, inputs.
//! - [`session`]: one session's life: the launch sequence, stops and their epochs, controls, the stop sequence.
//! - [`Debug`] (here): the hub's sessions: starting them through a [`Launcher`], children from `startDebugging`,
//!   restarts, `runInTerminal` in a drgnx terminal, the `debug-state` / `debug-frame` / `debug-terminal` events, and
//!   stopping (children before their parent; every session at the hub's end).
//! - [`launchers`]: how an adapter is reached (started on stdio or a port, or a server the user runs).
//! - [`marks`]: what the editor's marks are made of (the breakpoints' gutter among them).
//! - The method handlers: `wire` (`debug/*`), `agent` (the agents' debugger tools), `bisect_wire`, `fork_wire`,
//!   `heap_wire`, `origin_wire`, `runs_wire`.  They ask the hub through [`host::Host`] and never name its front.
//!
//! **The breakpoint stores have one writer.** The hub's one [`Debug`] (made once, when the hub binds its debug methods)
//! is the only writer of its store folder (`debug-breakpoints` in the state directory): no other code writes a file
//! there. The folder is read once, by the load [`Debug::with_store`] starts (an owner of the hub's stop tree); after it,
//! every root's store is in memory, a root with no file gets an empty one with no read, and each change is saved by
//! the root's ordered writer, outside the lock. Until the load ends the async calls wait for it and the sync ones are
//! refused ([`Loading`]); none blocks.

// The hub's old paths, kept inside the crate so the moved files read as before.
use dromi as sandbox;
use eykt::{clock, disk};
use stofn::proc;
mod timeline {
    pub use eykt::snapshot;
}

pub mod adapters;
pub mod agent;
pub mod bisect;
pub mod bisect_card;
pub mod bisect_wire;
pub mod blocked;
pub mod breakpoints;
pub mod compare;
pub mod console;
pub mod fork;
pub mod fork_hub;
pub mod fork_mux;
pub mod fork_seal;
pub mod fork_wire;
pub mod heap;
pub mod heap_layout;
pub mod heap_wire;
pub mod host;
pub mod hot_reload;
pub mod inline;
pub mod install;
pub mod launch;
pub mod launchers;
pub mod lsp_command;
pub mod marks;
mod onrunner;
pub mod origin;
pub mod origin_wire;
#[cfg(target_os = "linux")]
pub mod private_view;
pub use stofn::ports;
mod platform;
#[cfg(target_os = "linux")]
pub use platform::agyguard;
pub use platform::runkey;
pub mod probes;
pub mod record;
pub mod runfile;
pub mod runs_wire;
pub mod session;
pub mod strip;
pub mod tasks;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_adapters;
#[cfg(test)]
mod tests_agent;
#[cfg(all(test, target_os = "linux"))]
#[path = "platform/tests_agyguard.rs"]
mod tests_agyguard;
#[cfg(test)]
mod tests_bisect;
#[cfg(test)]
mod tests_bisect_wire;
#[cfg(test)]
mod tests_blocked;
#[cfg(test)]
#[path = "platform/tests_blocked_live.rs"]
mod tests_blocked_live;
#[cfg(test)]
mod tests_breakpoints;
#[cfg(test)]
mod tests_console;
#[cfg(test)]
mod tests_console_hub;
#[cfg(test)]
mod tests_fork;
#[cfg(test)]
mod tests_fork_hub;
#[cfg(test)]
#[path = "platform/tests_fork_live.rs"]
mod tests_fork_live;
#[cfg(test)]
mod tests_fork_seal;
#[cfg(test)]
mod tests_heap;
#[cfg(test)]
mod tests_heap_layout;
#[cfg(test)]
mod tests_host;
#[cfg(test)]
mod tests_install;
#[cfg(all(test, target_os = "macos"))]
mod tests_keychain;
#[cfg(test)]
mod tests_launch;
#[cfg(test)]
mod tests_live_adapters;
#[cfg(test)]
mod tests_lsp_command;
#[cfg(test)]
mod tests_origin;
#[cfg(test)]
mod tests_ports;
#[cfg(test)]
mod tests_probes;
#[cfg(test)]
mod tests_record;
#[cfg(test)]
mod tests_record_sealed;
#[cfg(test)]
mod tests_registry;
#[cfg(all(test, target_os = "linux"))]
#[path = "platform/tests_runkey.rs"]
mod tests_runkey;
#[cfg(test)]
mod tests_tasks;
pub mod view_wire;
pub mod wire;

use breakpoints::Store;
use serde_json::{Value, json};
use session::{End, Handle, Op, Proc, Start, Stop, Update};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use tokio::sync::{mpsc, watch};

/// `ratatoskr debug-mock SCRIPT.json` (test-hooks builds): the mock adapter on stdio; exit 1 with the reason on stderr
/// when the script fails, 2 when it cannot be read.
#[cfg(feature = "test-hooks")]
pub fn mock_main(b2: &saman::Blocking, script: &std::ffi::OsStr) -> std::process::ExitCode {
    use std::process::ExitCode;
    let shown = std::path::Path::new(script).display().to_string();
    let script: vor::mock::Script = match eitri::fs::read(b2, script)
        .map_err(|e| e.to_string())
        .and_then(|b| serde_json::from_slice(&b).map_err(|e| e.to_string()))
    {
        Ok(s) => s,
        Err(e) => {
            annall::err_line(&format!("debug-mock: {shown}: {e}"));
            return ExitCode::from(2);
        }
    };
    let rt = match saman::Executor::new(1) {
        Ok(r) => r,
        Err(e) => {
            annall::err_line(&format!("debug-mock: no runtime: {e}"));
            return ExitCode::from(2);
        }
    };
    // inside the runtime: the mock starts its tasks at once
    let r = rt.drive(async {
        vor::mock::Mock::start(script, tokio::io::stdin(), tokio::io::stdout())
            .finish()
            .await
    });
    match r {
        Ok(_) => ExitCode::SUCCESS,
        Err(e) => {
            annall::err_line(&format!("debug-mock: {e}"));
            ExitCode::from(1)
        }
    }
}

/// A boxed future, for the traits below.
pub type BoxFut<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Where the events go (the editors' connections), and what became of an event sent to one: `kall`'s.
pub use kall::{Delivery, Sink};

/// A connected adapter: its connection, what it sends on its own, and its process.
pub struct Connected {
    pub client: vor::Client,
    pub incoming: mpsc::UnboundedReceiver<vor::Incoming>,
    pub proc: Box<dyn Proc>,
}

/// How a session's adapter is reached: started (stdio, or TCP on a port it was given) or connected to.
pub trait Launcher: Send + Sync {
    /// A new adapter for a session.
    fn connect(&self) -> BoxFut<'_, villa::Result<Connected>>;
    /// The adapter for a child session (`startDebugging`): for a TCP adapter a second connection to the same port,
    /// otherwise a new adapter.
    fn child(&self) -> BoxFut<'_, villa::Result<Connected>> {
        self.connect()
    }
    /// The launch arguments completed from what the adapter's server knows (`lsp-command`); the same by default.
    fn fill(&self, arguments: Value) -> BoxFut<'_, villa::Result<Value>> {
        Box::pin(async move { Ok(arguments) })
    }
    /// The request a session's first start sends: a launcher that starts the program beside the adapter
    /// (`debug::blocked`: debugpy attached and listening for it) puts its own in place of the configuration's
    /// `launch`; the same by default.
    fn own_start(&self, _start: &mut Start) {}
}

/// A terminal `runInTerminal` opened: its id, its view and its program's pid.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Opened {
    pub term: String,
    pub view: String,
    pub pid: i64,
    /// The editor session it belongs to.
    pub editor: Option<String>,
}

/// Terminal DATA (`term`, `view`, `editor`, …) for connection CONN's editor to show (`debug-terminal`): to CONN when
/// it takes events, else to every editor, `editor` saying which one it is for (a start comes on a connection that
/// takes none).
pub fn show_terminal(sink: &dyn Sink, conn: u64, data: Value) {
    if !sink.send(conn, "debug-terminal", data.clone()) {
        sink.broadcast("debug-terminal", data, None);
    }
}

/// The program `runInTerminal` asks for, in a drgnx terminal.
pub trait Terminals: Send + Sync {
    /// Open a terminal for connection CONN running ARGS in CWD with ENV added.
    fn open(
        &self,
        conn: u64,
        cwd: String,
        args: Vec<String>,
        env: Vec<(String, String)>,
    ) -> BoxFut<'_, villa::Result<Opened>>;

    /// Let terminal TERM's task run (its wrapper waits for a line, so this waits from before it can end) and give its
    /// exit status (the first command end with one, or its program's exit; none when it is gone) and, when that is not
    /// 0, its text.
    fn run_task(&self, term: String) -> BoxFut<'_, (Option<i32>, String)> {
        let _only_when_used_elsewhere = &term;
        Box::pin(async { (None, String::new()) })
    }
}

/// The phase a session shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Starting,
    Running,
    Stopped,
}

impl Phase {
    fn name(self) -> &'static str {
        match self {
            Phase::Starting => "starting",
            Phase::Running => "running",
            Phase::Stopped => "stopped",
        }
    }
}

struct Entry {
    handle: Handle,
    name: String,
    parent: Option<String>,
    /// The connection that started it (or its root's): the editor that opens files on a stop.
    conn: u64,
    root: String,
    start: Start,
    launcher: Arc<dyn Launcher>,
    phase: Phase,
    reason: Option<String>,
    caps: Value,
    stop: Option<Stop>,
    /// Closed (`true`) once the session has ended.
    ended: watch::Receiver<bool>,
}

#[derive(Default)]
struct State {
    sessions: BTreeMap<String, Entry>,
    next: u64,
    /// The hub is stopping: no new session.
    shut: bool,
}

struct Inner {
    sink: Arc<dyn Sink>,
    terms: Arc<dyn Terminals>,
    state: Mutex<State>,
    /// Each project's breakpoints, by the hash of its root (the name of its file). The whole folder is read once, by the
    /// load the constructor starts ([`Debug::with_store`]); a root with no file gets an empty store with no read. No
    /// call reads or awaits while it holds this lock, and a store's save only queues its snapshot ([`Store`]).
    stores: Arc<Mutex<BTreeMap<u64, Store>>>,
    /// Where the stores are saved (none: memory only).
    store_dir: Option<PathBuf>,
    /// Whether the start's load of the stores ended: the async calls wait for it (no lock held), the sync ones are
    /// refused until then ([`Loading`]).
    loaded: watch::Receiver<bool>,
    /// The recorded runs and the probes (none: nothing is recorded).
    rec: OnceLock<Arc<record::Records>>,
    /// Told the roots of the live sessions each time they change (a session starts or ends; a recording starts with
    /// its session): the hub gives the agents there the debugger's tools.
    on_state: OnceLock<StateHook>,
    /// Gives a file's lines as the editor's buffer positions (the edit history's mirror), so the breakpoints sent to
    /// the editor carry them (`editor::marks`): none set (tests), none sent.
    lines: OnceLock<LinesHook>,
    /// The inline values' parse cache and each session's last values.
    inline: inline::Inline,
    /// The hub's parser set holder, once the hub gives it ([`Debug::on_parsers`]); until then every file reads as text.
    parsers: OnceLock<Arc<hrafn::chunk::Parsers>>,
    /// The open heap graphs (`debug/heap`), read again at each new stop of their session.
    heaps: heap_wire::Heaps,
    /// Told of every change of a session's state or stop, or of breakpoints (the Run and Debug views).
    listeners: Mutex<Vec<Listener>>,
    /// Each session's console output waiting to be sent (`debug-output`), and the sessions whose batch is due.
    consoles: Mutex<HashMap<String, console::Console>>,
    /// What the consoles have sent, for a view that opens later (`debug/console`).
    kept: Mutex<console::Kept>,
    armed: Mutex<HashSet<String>>,
}

/// The set of the grammars `DRGNX_PACK_LOCK` and `DRGNX_PACK_GRAMMARS` name (a test run's libraries), with no fetched
/// pack: for the tests and the benches. Panics when they are not set.
pub fn test_set(b: &saman::Blocking) -> Arc<hrafn::chunk::ParserSet> {
    Arc::new(test_parser_set(b))
}

/// The holder of [`test_set`]'s grammars, for a [`Debug`] under test ([`Debug::on_parsers`]).
pub fn test_parsers(b: &saman::Blocking) -> Arc<hrafn::chunk::Parsers> {
    Arc::new(hrafn::chunk::Parsers::new(test_parser_set(b)))
}

fn test_parser_set(b: &saman::Blocking) -> hrafn::chunk::ParserSet {
    let lock = PathBuf::from(stig::var_os("DRGNX_PACK_LOCK").expect("DRGNX_PACK_LOCK"));
    let grammars = PathBuf::from(stig::var_os("DRGNX_PACK_GRAMMARS").expect("DRGNX_PACK_GRAMMARS"));
    hrafn::chunk::ParserSet::of_grammars(
        skald::registry::Grammars::load_lock(b, &lock, &grammars).expect("the tests' grammars"),
    )
}

/// A function told that a session or breakpoint changed.
pub type Listener = Arc<dyn Fn() + Send + Sync>;

/// One session as the views read it: its id, name, phase, stop, capabilities and adapter type.
#[derive(Clone, Debug)]
pub struct Snap {
    pub id: String,
    pub name: String,
    pub state: &'static str,
    pub stop: Option<Stop>,
    pub caps: Value,
    pub adapter: String,
    /// The session is attached to a program that it did not start.
    pub attach: bool,
}

/// What [`Debug::on_state`] calls.
pub type StateHook = Arc<dyn Fn(Vec<String>) + Send + Sync>;

/// What [`Debug::on_lines`] calls: the lines of a file (an absolute path) as the editor's buffer positions, none when
/// no buffer of it is tracked or it is over the marks' limit. Async: the hub reads the streams' store and the disk for it.
pub type LinesHook = Arc<
    dyn Fn(String) -> std::pin::Pin<Box<dyn Future<Output = Option<crate::marks::Lines>> + Send>>
        + Send
        + Sync,
>;

/// The hub's debug sessions.
#[derive(Clone)]
pub struct Debug {
    inner: Arc<Inner>,
}

fn lock(m: &Mutex<State>) -> MutexGuard<'_, State> {
    saman::lock(m)
}

/// A sync call that needs the breakpoint stores before the start's load of them ended: refused, never waited for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Loading;

/// A root's function breakpoints, and each file's breakpoints as the gutter has them ([`Debug::bp_lists`]).
pub type BpLists = (Vec<Value>, Vec<(String, Vec<Value>)>);

impl std::fmt::Display for Loading {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the breakpoints are still loading")
    }
}

impl From<Loading> for villa::Error {
    fn from(l: Loading) -> villa::Error {
        villa::Error::unavailable(l.to_string())
    }
}

/// The key of ROOT's store: the hash its file is named by.
fn root_key(root: &str) -> u64 {
    xxhash_rust::xxh3::xxh3_64(root.as_bytes())
}

/// Every store saved in DIR, by its key (the file's stem, 16 hex digits), each read as [`Store::open`] reads it (a
/// damaged one is moved aside). A file of another name is not a store.
fn load_stores(b: &saman::Blocking, dir: &std::path::Path) -> BTreeMap<u64, Store> {
    let mut out = BTreeMap::new();
    let Ok(entries) = eitri::fs::read_dir(b, dir) else {
        return out;
    };
    for e in entries.filter_map(Result::ok) {
        let path = e.path();
        let key = path
            .extension()
            .is_some_and(|x| x == "json")
            .then(|| path.file_stem().and_then(|s| s.to_str()))
            .flatten()
            .filter(|s| s.len() == 16)
            .and_then(|s| u64::from_str_radix(s, 16).ok());
        if let Some(key) = key {
            out.insert(key, Store::open(b, Some(path)));
        }
    }
    out
}

impl Debug {
    /// The sessions, with the breakpoints in memory only.
    pub fn new(sink: Arc<dyn Sink>, terms: Arc<dyn Terminals>) -> Debug {
        let (_, loaded) = watch::channel(true);
        Debug::make(sink, terms, None, loaded)
    }

    /// The sessions, with each project's breakpoints saved in STORE_DIR (one file per root). The folder is read once,
    /// now, on a thread of its own (an owner of TREE, so a hub that ends during the load ends it): the constructor
    /// starts the load and does not wait for it. `Debug` is the only writer of STORE_DIR (the one-writer rule): a file
    /// the load did not find can come only from this `Debug`'s own saves.
    pub fn with_store(
        sink: Arc<dyn Sink>,
        terms: Arc<dyn Terminals>,
        store_dir: PathBuf,
        tree: &saman::tree::Tree,
    ) -> Debug {
        let (done, loaded) = watch::channel(false);
        let d = Debug::make(sink, terms, Some(store_dir.clone()), loaded);
        let stores = d.inner.stores.clone();
        let load = saman::spawn_thread("debug:breakpoints-load", move |b| {
            let found = load_stores(b, &store_dir);
            saman::lock(&stores).extend(found);
            // no receiver: the Debug is gone, and nothing waits for the load
            annall::done(done.send(true), "the breakpoints' load");
        });
        match load {
            Ok(thread) => tree.blocking(
                saman::tree::Spec::new("debug-breakpoints-load", saman::tree::Kind::Thread),
                move |b| {
                    if saman::join(b, thread).is_err() {
                        tracing::warn!(target: "drgnx::debug", "the breakpoints' load panicked");
                    }
                },
            ),
            // no thread: the stores start empty, and the files stay for the next start
            Err(e) => {
                tracing::warn!(target: "drgnx::debug", "the breakpoints' load did not start: {e}");
            }
        }
        d
    }

    fn make(
        sink: Arc<dyn Sink>,
        terms: Arc<dyn Terminals>,
        store_dir: Option<PathBuf>,
        loaded: watch::Receiver<bool>,
    ) -> Debug {
        Debug {
            inner: Arc::new(Inner {
                sink,
                terms,
                state: Mutex::new(State::default()),
                stores: Arc::default(),
                store_dir,
                loaded,
                rec: OnceLock::new(),
                on_state: OnceLock::new(),
                lines: OnceLock::new(),
                inline: inline::Inline::new(),
                parsers: OnceLock::new(),
                heaps: heap_wire::Heaps::default(),
                listeners: Mutex::new(Vec::new()),
                consoles: Mutex::new(HashMap::new()),
                kept: Mutex::default(),
                armed: Mutex::new(HashSet::new()),
            }),
        }
    }

    /// Call HOOK with the live sessions' roots whenever they change (once; a later hook is ignored).
    pub fn on_state(&self, hook: StateHook) {
        annall::done(self.inner.on_state.set(hook), "mod");
    }

    /// Parse with the set PARSERS holds from now on (once; a later holder is ignored): inline values and the origin of a
    /// frame's file read the set in use at each stop.
    pub fn on_parsers(&self, parsers: Arc<hrafn::chunk::Parsers>) {
        annall::done(self.inner.parsers.set(parsers), "mod");
    }

    /// The parser set in use now: the hub's, or the text-only one before it gave its holder.
    fn parser_set(&self) -> Arc<hrafn::chunk::ParserSet> {
        match self.inner.parsers.get() {
            Some(p) => p.current(),
            None => Arc::new(hrafn::chunk::ParserSet::text_only()),
        }
    }

    /// The snapshot of the languages in use now, from the same holder: the debugger's adapters, helper scripts and probe
    /// texts come from it.
    pub(crate) fn languages(&self) -> Arc<skald::builtin::Languages> {
        self.parser_set().kinds().languages().clone()
    }

    /// Use HOOK to put the editor's buffer positions on the breakpoints sent for a file (once; a later hook is ignored).
    pub fn on_lines(&self, hook: LinesHook) {
        annall::done(self.inner.lines.set(hook), "mod");
    }

    /// Give each breakpoint of V (PATH's view) the buffer positions of its line when the editor holds PATH's text.
    async fn place_bps(&self, path: &str, v: &mut Value) {
        let Some(hook) = self.inner.lines.get().cloned() else {
            return;
        };
        if let Some(lines) = hook(path.to_owned()).await {
            crate::marks::place_breakpoints(v, &lines);
        }
    }

    /// The roots that debug: a live session's, or a recorded run's.
    pub fn debugged_roots(&self, b: &saman::Blocking) -> Vec<String> {
        let mut roots: Vec<String> = lock(&self.inner.state)
            .sessions
            .values()
            .map(|e| e.root.clone())
            .collect();
        if let Some(rec) = self.records() {
            roots.extend(rec.list(b, "").into_iter().map(|m| m.root));
        }
        roots.sort();
        roots.dedup();
        roots
    }

    /// Record every session from now on, as OPTS says (once; later calls answer the first records).
    pub fn record_into(&self, opts: record::Opts) -> Arc<record::Records> {
        self.inner
            .rec
            .get_or_init(|| record::Records::new(opts, self.inner.sink.clone()))
            .clone()
    }

    /// The open heap graphs.
    pub fn heaps(&self) -> &heap_wire::Heaps {
        &self.inner.heaps
    }

    /// EVENT with DATA to the editor on connection CONN.
    pub fn send_to(&self, conn: u64, event: &str, data: Value) {
        self.inner.sink.send(conn, event, data);
    }

    /// The recorded runs, when sessions are recorded.
    pub fn records(&self) -> Option<Arc<record::Records>> {
        self.inner.rec.get().cloned()
    }

    /// PATH's probes as `SourceBreakpoint`s for a session of ADAPTER_ID in ROOT with CAPS (null: not known yet, the
    /// adapter is taken to have logpoints and `breakpoints::fit` drops them if not), past the lines BPS take.
    /// The probes are read on the FS class: a class that refuses (full) sends none this time.
    async fn probe_bps(
        &self,
        root: &str,
        path: &str,
        adapter_id: &str,
        caps: &Value,
        bps: &[Value],
    ) -> Vec<Value> {
        let Some(rec) = self.records() else {
            return vec![];
        };
        let taken: Vec<u32> = bps
            .iter()
            .filter_map(|b| b.get("line").and_then(Value::as_u64))
            .filter_map(|l| u32::try_from(l).ok())
            .collect();
        let caps = if caps.is_null() {
            json!({"supportsLogPoints": true})
        } else {
            caps.clone()
        };
        let texts = probes::texts(&adapters::Table::of(&self.languages()), adapter_id);
        let (root, path) = (root.to_owned(), path.to_owned());
        saman::blocking::FS
            .run("debug:probes", move |b| {
                rec.probes(b, &root, |p| p.source_bps(&path, &texts, &caps, &taken))
            })
            .await
            .unwrap_or_else(|e| {
                tracing::warn!(target: "drgnx::debug", "the probes were not read: {e}");
                vec![]
            })
    }

    /// ROOT's probes on PATH changed: its sessions get PATH's breakpoints again.
    pub async fn probes_changed(&self, root: &str, path: &str) {
        for id in self.sessions_in(root) {
            self.resend(&id, path).await;
        }
    }

    /// ROOT's breakpoint ID is agent session AGENT's (D4): the editors see it ringed.
    pub async fn mark_breakpoint(&self, root: &str, id: u64, agent: &str) {
        if let Some(path) = self.store_on(root, |s| s.mark(id, agent)).await {
            self.publish_bps(root, &path).await;
        }
    }

    /// The agent session ROOT's breakpoint ID is of (none: the user's, or no such breakpoint).
    pub async fn breakpoint_owner(&self, root: &str, id: u64) -> Option<String> {
        self.store_on(root, |s| s.owner(id)).await
    }

    /// The path of ROOT's breakpoint ID, once the start's load ended (a lookup during the load waits for it: "none"
    /// is never the answer of a store that is not read yet).
    pub async fn breakpoint_path(&self, root: &str, id: u64) -> Option<String> {
        self.store_on(root, |s| s.path_of(id)).await
    }

    /// ROOT's breakpoint at PATH, LINE and COLUMN (characters), once the start's load ended, as
    /// [`Debug::breakpoint_path`].
    pub async fn breakpoint_at(
        &self,
        root: &str,
        path: &str,
        line: u32,
        column: Option<u32>,
    ) -> Option<u64> {
        self.store_on(root, |s| s.at(path, line, column)).await
    }

    /// F on ROOT's breakpoint store, once the start's load ended (else [`Loading`]: refused, never waited for). It never
    /// reads a file: a root the load did not find gets an empty store, saved to its file from its first change.
    pub fn store<R>(&self, root: &str, f: impl FnOnce(&mut Store) -> R) -> Result<R, Loading> {
        if !self.is_loaded() {
            return Err(Loading);
        }
        let mut stores = saman::lock(&self.inner.stores);
        let s = stores.entry(root_key(root)).or_insert_with(|| {
            let file = self
                .inner
                .store_dir
                .as_ref()
                .map(|d| d.join(format!("{:016x}.json", root_key(root))));
            Store::empty(file)
        });
        let sink = self.inner.sink.clone();
        s.on_failed(move |message| {
            sink.broadcast("debug-notice", json!({"message": message}), None);
        });
        Ok(f(s))
    }

    /// [`Debug::store`] for an async caller: the start's load is waited for first, with no lock held.
    async fn store_on<R>(&self, root: &str, f: impl FnOnce(&mut Store) -> R) -> R {
        self.loaded().await;
        match self.store(root, f) {
            Ok(r) => r,
            Err(Loading) => unreachable!("the load ended before the store is asked"),
        }
    }

    /// Whether the start's load of the stores ended (a load whose thread did not start or ended without a word is over
    /// too: its stores are what it read).
    fn is_loaded(&self) -> bool {
        *self.inner.loaded.borrow() || self.inner.loaded.has_changed().is_err()
    }

    /// The start's load of the breakpoint stores ended (at once when it has).
    pub async fn loaded(&self) {
        let mut rx = self.inner.loaded.clone();
        if rx.wait_for(|l| *l).await.is_err() {
            tracing::debug!(target: "drgnx::debug", "the breakpoints' load ended without a word");
        }
    }

    /// Every breakpoint store's saves queued so far have landed (or failed).
    pub async fn written(&self) {
        let disks: Vec<_> = saman::lock(&self.inner.stores)
            .values()
            .filter_map(Store::disk)
            .collect();
        for d in disks {
            d.written().await;
        }
    }

    /// The project session ID debugs.
    pub fn root_of(&self, id: &str) -> Option<String> {
        lock(&self.inner.state)
            .sessions
            .get(id)
            .map(|e| e.root.clone())
    }

    /// Tell the editors PATH's breakpoints in ROOT.
    async fn publish_bps(&self, root: &str, path: &str) {
        let mut v = self.store_on(root, |s| s.view(path)).await;
        v["root"] = json!(root);
        self.place_bps(path, &mut v).await;
        self.inner.sink.broadcast("debug-breakpoints", v, None);
        self.changed();
    }

    /// An `output` event's BODY into ID's console: sent at once past [`console::BATCH_BYTES`], else with what comes in
    /// the next [`console::BATCH`].
    fn console_output(&self, id: &str, body: &Value) {
        let ansi = lock(&self.inner.state).sessions.get(id).is_some_and(|e| {
            e.caps.get("supportsANSIStyling").and_then(Value::as_bool) == Some(true)
        });
        let full = {
            let mut c = saman::lock(&self.inner.consoles);
            let con = c.entry(id.to_owned()).or_default();
            con.set_time(wall_ms());
            con.output(body, ansi);
            con.full()
        };
        if full {
            self.console_flush(id, false);
        } else if saman::lock(&self.inner.armed).insert(id.to_owned()) {
            let d = self.clone();
            let id = id.to_owned();
            crate::clock::spawn("debug:console", async move {
                crate::clock::sleep(console::BATCH).await;
                d.console_flush(&id, false);
            });
        }
    }

    /// Send ID's console batch (`debug-output {session, lines, skipped?}`) to every editor; END: the session is over
    /// (its last line goes without its newline, and its console with it).
    pub fn console_flush(&self, id: &str, end: bool) {
        saman::lock(&self.inner.armed).remove(id);
        let batch = {
            let mut c = saman::lock(&self.inner.consoles);
            let b = c.get_mut(id).and_then(|con| con.take(end));
            if end {
                c.remove(id);
            }
            b
        };
        if let Some(mut b) = batch {
            self.keep_output(id, &b);
            b["session"] = json!(id);
            self.inner.sink.broadcast("debug-output", b, None);
        }
    }

    fn keep_output(&self, id: &str, batch: &Value) {
        if let Some(lines) = batch["lines"].as_array() {
            saman::lock(&self.inner.kept).add(id, lines);
        }
    }

    /// At most MAX lines of ID's console from number SINCE, and the number after the last one.
    pub fn console_since(&self, id: &str, since: u64, max: usize) -> (Vec<(u64, Value)>, u64) {
        saman::lock(&self.inner.kept).since(id, since, max)
    }

    /// TEXT in ID's console in CATEGORY, sent at once (a task's failure after the session ended).
    pub fn console_say(&self, id: &str, text: &str, category: &str) {
        let batch = {
            let mut con = console::Console::default();
            con.set_time(wall_ms());
            con.say(text, category, None);
            con.take(true)
        };
        if let Some(mut b) = batch {
            self.keep_output(id, &b);
            b["session"] = json!(id);
            self.inner.sink.broadcast("debug-output", b, None);
        }
    }

    /// Tell F of every change of a session or a breakpoint from now on.
    pub fn on_change(&self, f: Listener) {
        saman::lock(&self.inner.listeners).push(f);
    }

    fn changed(&self) {
        let ls = saman::lock(&self.inner.listeners).clone();
        for f in ls {
            f();
        }
    }

    /// ROOT's sessions (children too), in id order.
    pub fn snapshot(&self, root: &str) -> Vec<Snap> {
        lock(&self.inner.state)
            .sessions
            .iter()
            .filter(|(_, e)| e.root == root)
            .map(|(id, e)| Snap {
                id: id.clone(),
                name: e.name.clone(),
                state: e.phase.name(),
                stop: e.stop.clone(),
                caps: e.caps.clone(),
                adapter: e.start.adapter_id.clone(),
                attach: e.start.request == session::Request::Attach,
            })
            .collect()
    }

    /// ROOT's function breakpoints, and each file's breakpoints as the gutter has them (files in path order).
    pub fn bp_lists(&self, root: &str) -> Result<BpLists, Loading> {
        self.store(root, |s| {
            let files = s
                .paths()
                .into_iter()
                .filter_map(|p| {
                    let v = s.view(&p);
                    let list = v["breakpoints"].as_array().cloned().unwrap_or_default();
                    (!list.is_empty()).then_some((p, list))
                })
                .collect();
            (s.functions(), files)
        })
    }

    /// ROOT's sessions' data breakpoints: (session, the store's view of one).
    pub fn data_lists(&self, root: &str) -> Result<Vec<(String, Value)>, Loading> {
        self.store(root, |s| s.data_view())
    }

    /// The exception filters on for adapters of type ADAPTER with CAPS in ROOT.
    pub fn filters_on(
        &self,
        root: &str,
        adapter: &str,
        caps: &Value,
    ) -> Result<Vec<String>, Loading> {
        self.store(root, |s| s.filters(adapter, caps))
    }

    /// ROOT's watch expressions, in order.
    pub fn watches(&self, root: &str) -> Result<Vec<String>, Loading> {
        self.store(root, |s| s.watches())
    }

    /// ROOT's watch expressions are now LIST (kept with its breakpoints).
    pub fn set_watches(&self, root: &str, list: Vec<String>) -> Result<(), Loading> {
        self.store(root, |s| s.set_watches(list))?;
        self.changed();
        Ok(())
    }

    /// The conditions of the exception filters of adapters of type ADAPTER in ROOT, by filter.
    pub fn filter_conditions(
        &self,
        root: &str,
        adapter: &str,
    ) -> Result<std::collections::BTreeMap<String, String>, Loading> {
        self.store(root, |s| s.filter_conditions(adapter))
    }

    /// The exception filter FILTER of adapters of type ADAPTER in ROOT turned ON or off: kept for the type, and sent
    /// to its sessions at once.
    pub async fn set_filter(&self, root: &str, adapter: &str, filter: &str, on: bool) {
        let mut list = self.filters_now(root, adapter).await;
        list.retain(|f| f != filter);
        if on {
            list.push(filter.to_owned());
        }
        self.store_on(root, |s| s.set_filters(adapter, list.clone()))
            .await;
        self.send_filters(root, adapter, &list).await;
    }

    /// FILTER of adapters of type ADAPTER in ROOT stops only where CONDITION is true (empty: always): kept for the
    /// type, and sent to its sessions at once.
    pub async fn set_filter_condition(
        &self,
        root: &str,
        adapter: &str,
        filter: &str,
        condition: &str,
    ) {
        self.store_on(root, |s| {
            s.set_filter_condition(adapter, filter, condition);
        })
        .await;
        let list = self.filters_now(root, adapter).await;
        self.send_filters(root, adapter, &list).await;
    }

    /// The exception filters on for adapters of type ADAPTER in ROOT, with a running one's defaults.
    async fn filters_now(&self, root: &str, adapter: &str) -> Vec<String> {
        let caps = self
            .snapshot(root)
            .into_iter()
            .find(|s| s.adapter == adapter)
            .map(|s| s.caps)
            .unwrap_or(Value::Null);
        self.store_on(root, |s| s.filters(adapter, &caps)).await
    }

    /// The sessions of ROOT with an adapter of type ADAPTER get the filters LIST.
    async fn send_filters(&self, root: &str, adapter: &str, list: &[String]) {
        let conditions = self.store_on(root, |s| s.filter_conditions(adapter)).await;
        for snap in self.snapshot(root) {
            if snap.adapter != adapter {
                continue;
            }
            let args = breakpoints::exception_args(list, &conditions, &snap.caps);
            if let Some(h) = self.handle(&snap.id)
                && let Err(e) = h.request("setExceptionBreakpoints", args).await
            {
                tracing::debug!(target: "drgnx::debug", "setExceptionBreakpoints: {e}");
            }
        }
        self.changed();
    }

    /// Every breakpoint of ROOT removed (REMOVE), or enabled or disabled (ENABLED): each file changed is published
    /// and sent to ROOT's sessions.
    /// Toggle All Breakpoints: every breakpoint of ROOT off when any is on, else all on; the state it leaves.
    pub async fn toggle_all_breakpoints(&self, root: &str) -> bool {
        let any_on = self
            .store_on(root, |s| {
                s.paths().iter().any(|p| {
                    s.view(p)["breakpoints"]
                        .as_array()
                        .is_some_and(|bs| bs.iter().any(|b| b["enabled"] == true))
                })
            })
            .await;
        self.all_breakpoints(root, false, !any_on).await;
        !any_on
    }

    pub async fn all_breakpoints(&self, root: &str, remove: bool, enabled: bool) {
        let ops: Vec<breakpoints::Op> = self
            .store_on(root, |s| {
                let mut ops = vec![];
                for p in s.paths() {
                    for b in s.view(&p)["breakpoints"]
                        .as_array()
                        .cloned()
                        .unwrap_or_default()
                    {
                        let Some(id) = b["id"].as_u64() else { continue };
                        ops.push(if remove {
                            breakpoints::Op::Remove { id }
                        } else {
                            breakpoints::Op::Edit {
                                id,
                                enabled: Some(enabled),
                                condition: None,
                                hit: None,
                                log: None,
                            }
                        });
                    }
                }
                if remove {
                    for f in s.functions() {
                        let name = f["name"].as_str().unwrap_or_default().to_owned();
                        ops.push(breakpoints::Op::RemoveFunction { name });
                    }
                }
                ops
            })
            .await;
        let mut paths = std::collections::BTreeSet::new();
        let mut functions = false;
        for op in ops {
            if let Some(c) = self.store_on(root, |s| s.apply(op)).await {
                if c.path.is_empty() {
                    functions = true;
                } else {
                    paths.insert(c.path);
                }
            }
        }
        for path in &paths {
            self.publish_bps(root, path).await;
        }
        for id in self.sessions_in(root) {
            for path in &paths {
                self.resend(&id, path).await;
            }
            if functions {
                self.resend_functions(&id).await;
            }
        }
        self.changed();
    }

    /// Send session ID PATH's breakpoints again (an edit, a Run to Cursor, one gone at a stop) and show its answer.
    async fn resend(&self, id: &str, path: &str) {
        let Some((h, root, caps, adapter)) = lock(&self.inner.state).sessions.get(id).map(|e| {
            (
                e.handle.clone(),
                e.root.clone(),
                e.caps.clone(),
                e.start.adapter_id.clone(),
            )
        }) else {
            return;
        };
        // not initialized yet: its configuration sends them
        if caps.is_null() {
            return;
        }
        let bps = self.store_on(&root, |s| s.send_list(id, path)).await;
        let mut sent = breakpoints::fit(&bps, &caps);
        // the probes after the user's breakpoints: `answer` takes the answers in the order sent
        sent.extend(self.probe_bps(&root, path, &adapter, &caps, &bps).await);
        let args = json!({"source": {"path": path}, "breakpoints": sent});
        match h.request("setBreakpoints", args).await {
            Ok(body) => {
                let got = body
                    .get("breakpoints")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                self.store_on(&root, |s| s.answer(id, path, &got)).await;
                self.publish_bps(&root, path).await;
            }
            Err(e) => tracing::debug!(target: "drgnx::debug", "setBreakpoints {path}: {e}"),
        }
    }

    async fn resend_functions(&self, id: &str) {
        let Some((h, root, caps)) = lock(&self.inner.state)
            .sessions
            .get(id)
            .map(|e| (e.handle.clone(), e.root.clone(), e.caps.clone()))
        else {
            return;
        };
        if caps
            .get("supportsFunctionBreakpoints")
            .and_then(Value::as_bool)
            != Some(true)
        {
            return;
        }
        let fns = self.store_on(&root, |s| s.functions()).await;
        let args = json!({"breakpoints": breakpoints::fit(&fns, &caps)});
        if let Err(e) = h.request("setFunctionBreakpoints", args).await {
            tracing::debug!(target: "drgnx::debug", "setFunctionBreakpoints: {e}");
        }
    }

    /// The sessions of ROOT, children too.
    fn sessions_in(&self, root: &str) -> Vec<String> {
        lock(&self.inner.state)
            .sessions
            .iter()
            .filter(|(_, e)| e.root == root)
            .map(|(id, _)| id.clone())
            .collect()
    }

    /// ROOT's breakpoints: OP applied (it reaches ROOT's sessions at once), then the view of the path it changed,
    /// else of PATH, with the function breakpoints.
    pub async fn breakpoints(
        &self,
        root: &str,
        op: Option<breakpoints::Op>,
        path: Option<&str>,
    ) -> Value {
        let change = match op {
            Some(op) => self.store_on(root, |s| s.apply(op)).await,
            None => None,
        };
        let shown = match &change {
            Some(c) if !c.path.is_empty() => c.path.clone(),
            _ => path.unwrap_or_default().to_owned(),
        };
        if let Some(c) = &change {
            if c.path.is_empty() {
                for id in self.sessions_in(root) {
                    self.resend_functions(&id).await;
                }
                self.changed();
            } else {
                // a removed trigger touches the files of what it triggered too
                let mut paths = self.store_on(root, |s| s.drain_touched()).await;
                if !paths.contains(&c.path) {
                    paths.push(c.path.clone());
                }
                for p in &paths {
                    self.publish_bps(root, p).await;
                }
                for id in self.sessions_in(root) {
                    for p in &paths {
                        self.resend(&id, p).await;
                    }
                }
            }
        }
        let mut v = self.store_on(root, |s| s.view(&shown)).await;
        v["root"] = json!(root);
        self.place_bps(&shown, &mut v).await;
        v["functions"] = json!(self.store_on(root, |s| s.functions()).await);
        if let Some(id) = change.and_then(|c| c.id) {
            v["added"] = json!(id);
        }
        v
    }

    /// Session ID watches variable NAME of container REFERENCE (Break on Value Change), for ACCESS (`write` when
    /// none, as VS Code sends it: an adapter's own default may stop on reads too): the adapter names it (`dataBreakpointInfo`), and the session's whole list is sent
    /// (`setDataBreakpoints`). The list as the view shows it.
    pub async fn add_data_breakpoint(
        &self,
        id: &str,
        reference: i64,
        name: &str,
        access: Option<String>,
    ) -> villa::Result<Vec<Value>> {
        let (h, root, caps) = self
            .data_target(id)
            .map_err(|e| villa::Error::invalid(e.to_string()))?;
        let info = h
            .request(
                "dataBreakpointInfo",
                json!({"variablesReference": reference, "name": name}),
            )
            .await?;
        let description = info["description"].as_str().unwrap_or(name).to_owned();
        let Some(data_id) = info["dataId"].as_str().map(str::to_owned) else {
            return Err(villa::Error::invalid(description));
        };
        let a = access.unwrap_or_else(|| "write".to_owned());
        if let Some(types) = info["accessTypes"].as_array()
            && !types.iter().any(|t| *t == a)
        {
            return Err(villa::Error::invalid(format!(
                "{description} cannot be watched for {a}"
            )));
        }
        let bp = breakpoints::DataBp {
            data_id,
            description,
            access_type: Some(a),
        };
        self.store_on(&root, |s| s.data_add(id, bp)).await;
        self.send_data(id, &h, &root, &caps).await;
        Ok(self.data_of_on(&root, id).await)
    }

    /// Session ID's data breakpoint DATA_ID removed and the list sent again; the list.
    pub async fn remove_data_breakpoint(
        &self,
        id: &str,
        data_id: &str,
    ) -> villa::Result<Vec<Value>> {
        let (h, root, caps) = self
            .data_target(id)
            .map_err(|e| villa::Error::invalid(e.to_string()))?;
        if self.store_on(&root, |s| s.data_remove(id, data_id)).await {
            self.send_data(id, &h, &root, &caps).await;
        }
        Ok(self.data_of_on(&root, id).await)
    }

    /// OP on session ID's instruction breakpoints (refused when its adapter has none), the session's whole list sent
    /// (`setInstructionBreakpoints`) and published (`debug-breakpoints` with the session, no path). The view.
    pub async fn instruction_breakpoints(
        &self,
        id: &str,
        op: Option<breakpoints::InstrOp>,
    ) -> villa::Result<Value> {
        let root = self
            .root_of(id)
            .ok_or_else(|| villa::Error::invalid(format!("no debug session {id}")))?;
        let takes = |caps: &Value| {
            let can = caps.get("supportsInstructionBreakpoints");
            can.and_then(Value::as_bool) == Some(true)
        };
        let Some(op) = op else {
            let mut v = self.instr_view(&root, id).await;
            if let Ok((_, caps)) = self.handle_caps(id) {
                v["supported"] = json!(takes(&caps));
            }
            return Ok(v);
        };
        let (h, caps) = self.handle_caps(id)?;
        if !takes(&caps) {
            return Err(villa::Error::invalid(
                "this adapter has no instruction breakpoints",
            ));
        }
        self.store_on(&root, |s| s.instr_op(id, op)).await?;
        let list = self.store_on(&root, |s| s.instr_list(id, &caps)).await;
        match h
            .request("setInstructionBreakpoints", json!({ "breakpoints": list }))
            .await
        {
            Ok(body) => {
                let got = body["breakpoints"].as_array().cloned().unwrap_or_default();
                self.store_on(&root, |s| s.instr_answer(id, &got)).await;
            }
            Err(e) => tracing::debug!(target: "drgnx::debug", "setInstructionBreakpoints: {e}"),
        }
        let v = self.instr_view(&root, id).await;
        self.inner
            .sink
            .broadcast("debug-breakpoints", v.clone(), None);
        self.changed();
        Ok(v)
    }

    async fn instr_view(&self, root: &str, id: &str) -> Value {
        let mut v = self.store_on(root, |s| s.instr_view(id)).await;
        v["root"] = json!(root);
        v
    }

    /// Session ID's data breakpoints as the view shows them (refused while the stores load).
    pub fn data_breakpoints(&self, id: &str) -> villa::Result<Vec<Value>> {
        let root = self
            .root_of(id)
            .ok_or_else(|| villa::Error::invalid(format!("no debug session {id}")))?;
        Ok(self.data_of(&root, id)?)
    }

    fn data_target(&self, id: &str) -> villa::Result<(Handle, String, Value)> {
        let (h, root, caps) = lock(&self.inner.state)
            .sessions
            .get(id)
            .map(|e| (e.handle.clone(), e.root.clone(), e.caps.clone()))
            .ok_or_else(|| villa::Error::invalid(format!("no debug session {id}")))?;
        if caps.get("supportsDataBreakpoints").and_then(Value::as_bool) != Some(true) {
            return Err(villa::Error::invalid(
                "this adapter has no data breakpoints",
            ));
        }
        Ok((h, root, caps))
    }

    async fn send_data(&self, id: &str, h: &Handle, root: &str, _caps: &Value) {
        let list = self.store_on(root, |s| s.data_list(id)).await;
        match h
            .request("setDataBreakpoints", json!({ "breakpoints": list }))
            .await
        {
            Ok(body) => {
                let got = body["breakpoints"].as_array().cloned().unwrap_or_default();
                self.store_on(root, |s| s.data_answer(id, &got)).await;
            }
            Err(e) => tracing::debug!(target: "drgnx::debug", "setDataBreakpoints: {e}"),
        }
        self.changed();
    }

    fn data_of(&self, root: &str, id: &str) -> Result<Vec<Value>, Loading> {
        Ok(Self::of_session(self.store(root, |s| s.data_view())?, id))
    }

    async fn data_of_on(&self, root: &str, id: &str) -> Vec<Value> {
        Self::of_session(self.store_on(root, |s| s.data_view()).await, id)
    }

    /// The views of LIST that are session ID's.
    fn of_session(list: Vec<(String, Value)>, id: &str) -> Vec<Value> {
        list.into_iter()
            .filter(|(s, _)| s == id)
            .map(|(_, v)| v)
            .collect()
    }

    /// Run to Cursor: session ID stops at PATH's LINE once (a breakpoint for it alone, gone at its next stop or end),
    /// continuing it when it is stopped.
    pub async fn run_to_cursor(&self, id: &str, path: &str, line: u32) -> villa::Result<()> {
        let root = self
            .root_of(id)
            .ok_or_else(|| villa::Error::invalid(format!("no debug session {id}")))?;
        self.store_on(&root, |s| s.add_temp(id, path, line)).await;
        self.resend(id, path).await;
        if let Some(stop) = self.stop_of(id) {
            self.control(
                id,
                Op::Continue {
                    thread: Some(stop.thread),
                },
            )
            .await?;
        }
        Ok(())
    }

    /// Start START for connection CONN in project ROOT through LAUNCHER; its id.
    pub async fn start(
        &self,
        conn: u64,
        root: &str,
        start: Start,
        launcher: Arc<dyn Launcher>,
    ) -> villa::Result<String> {
        self.start_with(conn, root, start, launcher, record::Launch::default())
            .await
    }

    /// [`Debug::start`], with what the launch adds to its recorded run.
    pub async fn start_with(
        &self,
        conn: u64,
        root: &str,
        start: Start,
        launcher: Arc<dyn Launcher>,
        launch: record::Launch,
    ) -> villa::Result<String> {
        self.start_as(conn, root, start, launcher, None, launch)
            .await
    }

    /// Boxed: a session's updates start its children through here.
    fn start_as(
        &self,
        conn: u64,
        root: &str,
        start: Start,
        launcher: Arc<dyn Launcher>,
        parent: Option<String>,
        launch: record::Launch,
    ) -> BoxFut<'static, villa::Result<String>> {
        let me = self.clone();
        let root = root.to_owned();
        Box::pin(async move {
            me.start_boxed(conn, root, start, launcher, parent, launch)
                .await
        })
    }

    async fn start_boxed(
        self,
        conn: u64,
        root: String,
        mut start: Start,
        launcher: Arc<dyn Launcher>,
        parent: Option<String>,
        launch: record::Launch,
    ) -> villa::Result<String> {
        let id = {
            let mut st = lock(&self.inner.state);
            if st.shut {
                return Err(villa::Error::invalid("the hub is stopping"));
            }
            st.next += 1;
            format!("d{}", st.next)
        };
        self.fill(&root, &id, &mut start).await;
        if let Some(rec) = self.records() {
            match &parent {
                Some(p) => rec.attach(&id, p),
                None => {
                    rec.begin(&id, &root, &mut start, launch).await;
                }
            }
            self.add_probes(&root, &mut start).await;
        }
        let mut c = if parent.is_some() {
            launcher
                .child()
                .await
                .map_err(|e| villa::Error::invalid(e.to_string()))?
        } else {
            launcher
                .connect()
                .await
                .map_err(|e| villa::Error::invalid(e.to_string()))?
        };
        if parent.is_none() {
            match launcher.fill(std::mem::take(&mut start.arguments)).await {
                Ok(arguments) => start.arguments = arguments,
                Err(e) => {
                    // the adapter is running: it ends with the start
                    c.proc.signal(session::Sig::Kill);
                    c.proc.wait().await;
                    return Err(e);
                }
            }
        }
        let (tx, rx) = mpsc::unbounded_channel();
        let handle = session::spawn(start.clone(), c.client, c.incoming, c.proc, tx);
        let (ended_tx, ended) = watch::channel(false);
        {
            let mut st = lock(&self.inner.state);
            st.sessions.insert(
                id.clone(),
                Entry {
                    handle,
                    name: start.name.clone(),
                    parent,
                    conn,
                    root,
                    start,
                    launcher,
                    phase: Phase::Starting,
                    reason: None,
                    caps: Value::Null,
                    stop: None,
                    ended,
                },
            );
        }
        self.publish_state();
        let me = self.clone();
        let sid = id.clone();
        crate::clock::spawn("debug:updates", async move {
            me.updates(sid, rx).await;
            annall::done(ended_tx.send(true), "ended_tx send");
        });
        Ok(id)
    }

    /// START's breakpoints, functions and exception filters for session ID: ROOT's, as the store has them now.
    async fn fill(&self, root: &str, id: &str, start: &mut Start) {
        self.store_on(root, |s| {
            start.breakpoints = s
                .paths_for(id)
                .into_iter()
                .map(|path| session::SourceBps {
                    breakpoints: s.send_list(id, &path),
                    path,
                })
                .collect();
            start.functions = s.functions();
            start.exception_filters = s.chosen_filters(&start.adapter_id);
            start.exception_conditions = s.filter_conditions(&start.adapter_id);
        })
        .await;
    }

    /// START's breakpoints with ROOT's probes added (a path with only probes gets its own entry). The probes are read
    /// on the FS class: a class that refuses (full) adds none this time.
    async fn add_probes(&self, root: &str, start: &mut Start) {
        let Some(rec) = self.records() else { return };
        let (of, at) = (rec.clone(), root.to_owned());
        let paths = saman::blocking::FS
            .run("debug:probe-paths", move |b| {
                of.probes(b, &at, |p| p.paths())
            })
            .await
            .unwrap_or_else(|e| {
                tracing::warn!(target: "drgnx::debug", "the probes were not read: {e}");
                vec![]
            });
        for path in paths {
            if !start.breakpoints.iter().any(|s| s.path == path) {
                start.breakpoints.push(session::SourceBps {
                    path: path.clone(),
                    breakpoints: vec![],
                });
            }
        }
        for s in &mut start.breakpoints {
            let extra = self
                .probe_bps(
                    root,
                    &s.path,
                    &start.adapter_id,
                    &Value::Null,
                    &s.breakpoints,
                )
                .await;
            s.breakpoints.extend(extra);
        }
    }

    fn handle(&self, id: &str) -> Option<Handle> {
        lock(&self.inner.state)
            .sessions
            .get(id)
            .map(|e| e.handle.clone())
    }

    /// The sessions that have no parent, each with the root it was started in.
    pub fn session_roots(&self) -> Vec<(String, String)> {
        lock(&self.inner.state)
            .sessions
            .iter()
            .filter(|(_, e)| e.parent.is_none())
            .map(|(id, e)| (id.clone(), e.root.clone()))
            .collect()
    }

    /// The session ids, with their parents.
    pub fn list(&self) -> Vec<(String, Option<String>)> {
        lock(&self.inner.state)
            .sessions
            .iter()
            .map(|(id, e)| (id.clone(), e.parent.clone()))
            .collect()
    }

    /// The current stop of session ID.
    pub fn stop_of(&self, id: &str) -> Option<Stop> {
        lock(&self.inner.state)
            .sessions
            .get(id)
            .and_then(|e| e.stop.clone())
    }

    /// Session ID's adapter type (`initialize`'s `adapterID`).
    pub fn adapter_of(&self, id: &str) -> Option<String> {
        lock(&self.inner.state)
            .sessions
            .get(id)
            .map(|e| e.start.adapter_id.clone())
    }

    /// The handle of session ID, for the views' requests (variables, evaluate …).
    pub fn session(&self, id: &str) -> Option<Handle> {
        self.handle(id)
    }

    /// OP on session ID. A stop or disconnect stops its children first and resolves once all have ended.
    /// The text of SESSION's source REFERENCE (a frame with no file): `{text, mime?}`.
    /// Session ID's handle and its adapter's capabilities; refused while the adapter has not given them (the
    /// session is starting: the editors offer what needs them once `debug-state` shows them).
    pub fn handle_caps(&self, id: &str) -> villa::Result<(Handle, Value)> {
        let (h, caps) = lock(&self.inner.state)
            .sessions
            .get(id)
            .map(|e| (e.handle.clone(), e.caps.clone()))
            .ok_or_else(|| villa::Error::invalid(format!("no debug session {id}")))?;
        if caps.is_null() {
            return Err(villa::Error::invalid(format!(
                "debug session {id} is still starting"
            )));
        }
        Ok((h, caps))
    }

    /// Where on PATH's LINE session ID's adapter can stop, as `breakpointLocations` gives it (UTF-16 columns); none
    /// when the adapter cannot say.
    pub async fn breakpoint_locations(
        &self,
        id: &str,
        path: &str,
        line: u32,
    ) -> villa::Result<Vec<Value>> {
        let (h, caps) = self.handle_caps(id)?;
        if caps
            .get("supportsBreakpointLocationsRequest")
            .and_then(Value::as_bool)
            != Some(true)
        {
            return Ok(vec![]);
        }
        let b = h
            .request(
                "breakpointLocations",
                json!({"source": {"path": path}, "line": line}),
            )
            .await?;
        Ok(b.get("breakpoints")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default())
    }

    pub async fn source(&self, id: &str, reference: i64) -> villa::Result<Value> {
        let h = self
            .handle(id)
            .ok_or_else(|| villa::Error::invalid(format!("no debug session {id}")))?;
        let b = h
            .request(
                "source",
                json!({"sourceReference": reference, "source": {"sourceReference": reference}}),
            )
            .await?;
        let mut out = json!({"text": b.get("content").and_then(Value::as_str).unwrap_or("")});
        if let Some(m) = b.get("mimeType").filter(|m| m.is_string()) {
            out["mime"] = m.clone();
        }
        Ok(out)
    }

    pub async fn control(&self, id: &str, op: Op) -> villa::Result<()> {
        let h = self
            .handle(id)
            .ok_or_else(|| villa::Error::invalid(format!("no debug session {id}")))?;
        if let Some(rec) = self.records() {
            let (id, op) = (id.to_owned(), op.clone());
            rec.later("run step", move |_, r| r.op(&id, &op));
        }
        if matches!(op, Op::Stop { .. } | Op::Disconnect) {
            for child in self.children(id) {
                annall::done(
                    Box::pin(self.control(&child, op.clone())).await,
                    "debug control",
                );
            }
            match h.op(op).await {
                // it ended while its children stopped (js-debug ends its root session once the program is gone)
                Err(e) if e.kind() == villa::Kind::Cancelled => {}
                r => r?,
            }
            self.wait_end(id).await;
            return Ok(());
        }
        h.op(op).await
    }

    fn children(&self, id: &str) -> Vec<String> {
        lock(&self.inner.state)
            .sessions
            .iter()
            .filter(|(_, e)| e.parent.as_deref() == Some(id))
            .map(|(c, _)| c.clone())
            .collect()
    }

    /// Resolves once session ID has ended (at once if there is no such session).
    pub async fn wait_end(&self, id: &str) {
        let rx = lock(&self.inner.state)
            .sessions
            .get(id)
            .map(|e| e.ended.clone());
        if let Some(mut rx) = rx {
            annall::done(rx.wait_for(|e| *e).await, "mod");
        }
    }

    /// The hub is stopping: no new session, and every session stops (children first); resolves when all have ended.
    pub async fn shutdown(&self) {
        let roots: Vec<String> = {
            let mut st = lock(&self.inner.state);
            st.shut = true;
            st.sessions
                .iter()
                .filter(|(_, e)| e.parent.is_none())
                .map(|(id, _)| id.clone())
                .collect()
        };
        for id in roots {
            annall::done(
                self.control(
                    &id,
                    Op::Stop {
                        kill_debuggee: None,
                    },
                )
                .await,
                "mod",
            );
        }
    }

    fn publish_state(&self) {
        let sessions: Vec<Value> = lock(&self.inner.state)
            .sessions
            .iter()
            .map(|(id, e)| {
                json!({
                    "id": id,
                    "name": e.name,
                    "parent": e.parent,
                    "root": e.root,
                    "state": e.phase.name(),
                    "reason": e.reason,
                    "caps": e.caps,
                    // the toolbar's Disconnect in place of Stop
                    "attach": e.start.request == session::Request::Attach,
                })
            })
            .collect();
        if let Some(hook) = self.inner.on_state.get() {
            let mut roots: Vec<String> = sessions
                .iter()
                .filter_map(|s| s["root"].as_str().map(str::to_owned))
                .collect();
            roots.dedup();
            hook(roots);
        }
        self.inner
            .sink
            .broadcast("debug-state", json!({ "sessions": sessions }), None);
        self.changed();
    }

    async fn updates(&self, id: String, mut rx: mpsc::UnboundedReceiver<Update>) {
        while let Some(u) = rx.recv().await {
            match u {
                Update::Caps(c) => {
                    let root = lock(&self.inner.state).sessions.get_mut(&id).map(|e| {
                        e.caps = c.clone();
                        e.root.clone()
                    });
                    if let Some(root) = root {
                        self.store_on(&root, |s| s.set_caps(&id, c)).await;
                    }
                }
                Update::Running { all, thread } => {
                    let changed = {
                        let mut st = lock(&self.inner.state);
                        st.sessions.get_mut(&id).map(|e| {
                            let whole = all
                                || e.stop
                                    .as_ref()
                                    .map(|s| Some(s.thread) == thread)
                                    .unwrap_or(true);
                            if whole {
                                e.stop = None;
                                e.phase = Phase::Running;
                                e.reason = None;
                            }
                            whole
                        })
                    };
                    if changed == Some(true) {
                        self.publish_state();
                    }
                }
                Update::Stopped(stop) => {
                    let conn = {
                        let mut st = lock(&self.inner.state);
                        st.sessions.get_mut(&id).map(|e| {
                            e.phase = Phase::Stopped;
                            e.reason = Some(stop.reason.clone());
                            e.stop = Some(stop.clone());
                            e.conn
                        })
                    };
                    self.publish_state();
                    if let Some(rec) = self.records() {
                        let (id, stop) = (id.clone(), stop.clone());
                        rec.later("run stop", move |b, r| r.stop(b, &id, &stop));
                    }
                    if let Some(conn) = conn {
                        self.publish_frame(&id, conn, &stop);
                        // the frame's file is read from disk: on a blocking thread
                        let (me, set, sid, at) =
                            (self.clone(), self.parser_set(), id.clone(), stop.clone());
                        let values = crate::clock::blocking(move |b| {
                            me.inner.inline.at_stop(b, &set, &sid, &at)
                        })
                        .await;
                        match values {
                            Ok(v) => self.inner.sink.broadcast("debug-inline", v, None),
                            Err(e) => tracing::warn!(target: "drgnx::debug", "inline values: {e}"),
                        }
                    }
                    // the open heap graphs of this session are read again at the new stop
                    if self.inner.heaps.any_of(&id) {
                        let (me, id, epoch) = (self.clone(), id.clone(), stop.epoch);
                        crate::clock::spawn("debug:heap-at-stop", async move {
                            me.inner.heaps.at_stop(&me, &id, epoch).await;
                        });
                    }
                    // Run to Cursor's breakpoint goes at the next stop; the breakpoints the ones hit trigger are
                    // sent from now on
                    if let Some(root) = self.root_of(&id) {
                        let gone = self
                            .store_on(&root, |s| {
                                let mut paths = s.stopped(&id);
                                for p in s.hit(&id, &stop.hit) {
                                    if !paths.contains(&p) {
                                        paths.push(p);
                                    }
                                }
                                paths
                            })
                            .await;
                        if !gone.is_empty() {
                            let me = self.clone();
                            let sid = id.clone();
                            crate::clock::spawn("debug:run-to-cursor-gone", async move {
                                for path in gone {
                                    me.resend(&sid, &path).await;
                                }
                            });
                        }
                    }
                }
                Update::RunInTerminal { arguments, reply } => {
                    let conn = lock(&self.inner.state).sessions.get(&id).map(|e| e.conn);
                    let Some(conn) = conn else {
                        annall::done(
                            reply.send(Err(villa::Error::invalid("the session has ended"))),
                            "reply send",
                        );
                        continue;
                    };
                    let terms = self.inner.terms.clone();
                    let sink = self.inner.sink.clone();
                    let sid = id.clone();
                    crate::clock::spawn("debug:run-in-terminal", async move {
                        let (cwd, args, env) = terminal_args(&arguments);
                        match terms.open(conn, cwd, args, env).await {
                            Ok(o) => {
                                show_terminal(
                                    &*sink,
                                    conn,
                                    json!({"session": sid, "term": o.term, "view": o.view, "editor": o.editor}),
                                );
                                annall::done(reply.send(Ok(o.pid)), "reply send");
                            }
                            Err(e) => {
                                annall::done(reply.send(Err(e)), "reply send");
                            }
                        }
                    });
                }
                Update::StartDebugging { arguments, reply } => {
                    let parent = lock(&self.inner.state)
                        .sessions
                        .get(&id)
                        .map(|e| (e.conn, e.root.clone(), e.start.clone(), e.launcher.clone()));
                    let Some((conn, root, mut start, launcher)) = parent else {
                        annall::done(
                            reply.send(Err(villa::Error::invalid("the session has ended"))),
                            "reply send",
                        );
                        continue;
                    };
                    start.arguments = arguments
                        .get("configuration")
                        .cloned()
                        .unwrap_or_else(|| json!({}));
                    start.request =
                        if arguments.get("request").and_then(Value::as_str) == Some("attach") {
                            session::Request::Attach
                        } else {
                            session::Request::Launch
                        };
                    if let Some(n) = start.arguments.get("name").and_then(Value::as_str) {
                        start.name = n.to_owned();
                    }
                    // debugpy's child: its parent adapter's own listener
                    let launcher: Arc<dyn Launcher> =
                        match launch::child_server(&start.adapter_id, &arguments) {
                            Some(addr) => Arc::new(launchers::Server { addr }),
                            None => launcher,
                        };
                    let me = self.clone();
                    let pid = id.clone();
                    crate::clock::spawn("debug:child", async move {
                        let r = me
                            .start_as(
                                conn,
                                &root,
                                start,
                                launcher,
                                Some(pid),
                                record::Launch::default(),
                            )
                            .await;
                        annall::done(reply.send(r.map(|_| ())), "reply send");
                    });
                }
                Update::Breakpoints { path, breakpoints } => {
                    if let Some(root) = self.root_of(&id) {
                        self.store_on(&root, |s| s.answer(&id, &path, &breakpoints))
                            .await;
                        self.publish_bps(&root, &path).await;
                    }
                }
                Update::Event { event, body } => {
                    // a probe's hits are recorded and stay out of the console
                    let body = match (event.as_str(), self.records()) {
                        ("output", Some(rec)) => match rec.output(&id, &body) {
                            Some(b) => b,
                            None => continue,
                        },
                        _ => body,
                    };
                    if event == "output" {
                        self.console_output(&id, &body);
                    }
                    if event == "breakpoint"
                        && let Some(root) = self.root_of(&id)
                        && let Some(path) = self.store_on(&root, |s| s.event(&id, &body)).await
                    {
                        self.publish_bps(&root, &path).await;
                    }
                }
                Update::Configure { reply } => {
                    let entry = lock(&self.inner.state)
                        .sessions
                        .get(&id)
                        .map(|e| (e.root.clone(), e.start.clone()));
                    if let Some((root, mut start)) = entry {
                        self.fill(&root, &id, &mut start).await;
                        self.add_probes(&root, &mut start).await;
                        annall::done(reply.send(start), "reply send");
                    }
                }
                Update::Ended(end) => {
                    self.ended(&id, end).await;
                    return;
                }
            }
        }
    }

    async fn ended(&self, id: &str, end: End) {
        if let Some(rec) = self.records() {
            let (id, end) = (id.to_owned(), end.clone());
            rec.later("run end", move |b, r| r.end(b, &id, &end));
        }
        self.inner.inline.forget(id);
        let e = lock(&self.inner.state).sessions.remove(id);
        self.publish_state();
        // the console keeps what it printed: the line that waited for its newline goes too
        self.console_flush(id, true);
        let Some(e) = e else { return };
        // what it made of the breakpoints goes with it
        let paths = self
            .store_on(&e.root, |s| {
                let paths = s.sent_paths(id);
                s.ended(id);
                paths
            })
            .await;
        for path in paths {
            self.publish_bps(&e.root, &path).await;
        }
        self.inner.sink.broadcast(
            "debug-ended",
            json!({"session": id, "name": e.name, "reason": end.reason, "exit_code": end.exit_code}),
            None,
        );
        // a restart: the same configuration again (with `__restart` when the adapter gave one)
        if let Some(value) = end.restart
            && e.parent.is_none()
            && !lock(&self.inner.state).shut
        {
            let mut start = e.start.clone();
            start.restart_with(value);
            let me = self.clone();
            crate::clock::spawn("debug:restart", async move {
                annall::done(me.start(e.conn, &e.root, start, e.launcher).await, "mod");
            });
        }
    }

    fn publish_frame(&self, id: &str, conn: u64, stop: &Stop) {
        let Some(frame) = stop
            .frames
            .iter()
            .find(|f| f.get("id").and_then(Value::as_i64) == Some(stop.frame))
        else {
            return;
        };
        let source = frame.get("source").cloned().unwrap_or(Value::Null);
        let top = stop.frames.first().map(|f| f.get("id")) == Some(frame.get("id"));
        let mut data = json!({
            "session": id,
            "epoch": stop.epoch,
            "thread": stop.thread,
            "path": source.get("path"),
            "ref": source.get("sourceReference").filter(|r| r.as_i64().unwrap_or(0) > 0),
            "name": frame.get("name"),
            "source_name": source.get("name"),
            "line": frame.get("line"),
            "col": frame.get("column"),
            "instruction_pointer": frame.get("instructionPointerReference"),
            "top": top,
            "reason": stop.reason,
            "exception": (stop.reason == "exception").then(|| exception_card(stop)),
            "open": false,
        });
        // the editor that started the session opens the file; the others draw it where it is already shown
        self.inner
            .sink
            .broadcast("debug-frame", data.clone(), Some(conn));
        data["open"] = json!(true);
        self.inner.sink.send(conn, "debug-frame", data);
    }
}

/// An exception stop's card: `exceptionInfo`'s id, message, break mode, type and trace, else the stop's description.
fn exception_card(stop: &Stop) -> Value {
    let Some(info) = &stop.exception else {
        return json!({"message": stop.description});
    };
    let mut card = serde_json::Map::new();
    for (to, v) in [
        ("id", info.get("exceptionId")),
        ("message", info.get("description")),
        ("break_mode", info.get("breakMode")),
        ("type", info.pointer("/details/typeName")),
        ("trace", info.pointer("/details/stackTrace")),
    ] {
        if let Some(v) = v.filter(|v| !v.is_null()) {
            card.insert(to.into(), v.clone());
        }
    }
    if !card.contains_key("message") {
        card.insert("message".into(), json!(stop.description));
    }
    Value::Object(card)
}

/// `runInTerminal`'s cwd, args and env (null values unset nothing here: they are left out).
fn terminal_args(a: &Value) -> (String, Vec<String>, Vec<(String, String)>) {
    let cwd = a
        .get("cwd")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let args = a
        .get("args")
        .and_then(Value::as_array)
        .map(|v| {
            v.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    let env = a
        .get("env")
        .and_then(Value::as_object)
        .map(|m| {
            m.iter()
                .filter_map(|(k, v)| v.as_str().map(|v| (k.clone(), v.to_owned())))
                .collect()
        })
        .unwrap_or_default();
    (cwd, args, env)
}

/// DIR and its parents made, on the blocking pool (an async caller never blocks on the disk).
pub(crate) async fn make_dirs(dir: &std::path::Path) -> std::io::Result<()> {
    let dir = dir.to_path_buf();
    crate::clock::blocking(move |b| eitri::fs::create_dir_all(b, &dir))
        .await
        .map_err(std::io::Error::other)?
}

/// The hub's time of day in ms since the epoch (the console lines' `time`).
fn wall_ms() -> u64 {
    crate::clock::wall()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}
