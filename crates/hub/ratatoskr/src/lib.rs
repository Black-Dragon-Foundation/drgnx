//! Ratatoskr, drgnx's agent runtime: the hub protocol's server (docs/develop/hub.md, docs/develop/runtime.md).
//!
//! **What stays here** after the split (docs/develop/hub.md, "Crates of the hub"): the server and its connections
//! (`server`, `conn`, `hello`, `dispatch`, `sequencer`, `stall`), the front (`front`, with `front/hosts.rs`: the
//! `Host` of `stjorn`, `starf` and `einherjar` and their ports) and every method handler that takes it, the command
//! lines that still need the hub (`doctor`, `idle`'s watch, and in `main` `serve`, `status`, `restart`), the gateway, the sessions' MCP sockets
//! (`sessions`) and `mcp-bridge`, the streams the edit history is (`streams`), the work facts that read them
//! (`work::{edits, changes, target}`), the hubs of search, extensions, debug and notebooks, the
//! settings the hub serves, and the tests that build a front. Every other module lives in a split crate (`stofn`,
//! `eykt`, `vitni`, `hattr`, `kall`, `spegill`, `las`, `kanna`, `dromi`, `bok`, `muninn`, `skyggna`, `leidangr`,
//! `stjorn`, `starf`, `fylgja`, `einherjar`, and `kvedja`: the hub lock, the blocking client, the control socket's
//! client, `supervise`, `update`, `version`'s numbers and the command files) and is re-exported here under its old path; a
//! `pub use` below, or the re-export at the top of a module, names where its code is.
//!
//! - [`cli`]: the command line (`serve`, `ensure`, `stop`, `status`, `doctor`, `restart`, `version`, `methods`,
//!   `mcp-bridge`, `store`) and
//!   the exit codes.
//! - [`supervise`]: `ensure` (a transient systemd unit, launchd or a detached process) and `stop`.
//! - [`client`]: the blocking client those commands use (a raw ping, a proven user connection).
//! - [`idle`]: restart-when-idle: the binary on disk changed, restart between turns.
//! - [`doctor`]: `status`, `doctor --json` and `restart`.
//! - [`lock`]: one hub per data dir (an exclusive `flock`; a Lisp hub's lock directory respected).
//! - [`server`]: the start order (the store opened, or made, or migrated, before anything is served), the accept loops, signals, the parent watch, the schema tick and the stop.
//! - [`clock`]: the hub's timers and time readings; with `test-hooks`, the virtual clock `__test_advance` moves.
//! - `sequencer` (test-hooks): requests served one at a time in the client's `__seq` order, `__test_barrier`.
//! - [`conn`]: one connection: the peer-uid check, the challenge, lines, the writer queue that drops a stopped reader.
//! - [`hello`]: a connection's class and `hello` v1 (the challenge, the proofs both ways, at most once).
//! - [`dispatch`]: the contract's checks before any method runs, and the refusals.
//! - [`front`]: what connections share, and every method's handler (one `match` with no catch-all arm).
//! - [`store`]: `work.db`, read-only, on a thread of its own.
//! - [`coord`]: the front's writes to `work.db` (the editor's methods, `coord/*`), the `events` broadcast and the
//!   coordination tools' hub.
//! - [`graph`]: the graph store's methods the front serves: `graph/put-parsed` (the tracker scan's door) and
//!   `graph/record`.
//! - [`backup_timer`]: the nightly checked backup's schedule (03:00, or the first tick after a missed night).
//! - [`graph_cli`]: `ratatoskr graph …`, the store's commands from a terminal (export, import, backup, revert,
//!   excise, scrub, grants, sql, compact, proposed), a client of the running hub.
//! - [`job_cli`]: `ratatoskr job …`, plan runs from a terminal (propose, approve, status, stop, resume), a client of
//!   the running hub.
//! - [`jobs_cli`]: `ratatoskr jobs …`, the runners' jobs from a terminal (status, why, log, stop, check, run, pin,
//!   artifacts, pack, retire), a client of the running hub.
//! - [`machines_cli`]: `ratatoskr machines report …`, a machine's slots from jobq, a client of the running hub.
//! - [`agents_kit`] and [`agents_cli`]: `ratatoskr agents hook …` (the search-and-edit rule an agent CLI's shell hook
//!   asks) and `ratatoskr agents setup` (the MCP servers, the hook, the skills and the instructions block an agent CLI
//!   gets).
//! - [`runner_cli`]: `ratatoskr runner …`, the runners from a terminal, a client of the running hub.
//! - [`plugins`]: the installed plugins, the user's approval of their files by hash, which run for a project, and the
//!   approval cards; [`plugins_cli`]: `ratatoskr plugins …`, installing them from a terminal.
//! - [`work`]: the Work space's hub side (machines, shell reads).
//! - [`workbench`]: the agent workbench in the hub: the agent session that joins an agent CLI's hooks to its bridge
//!   (`hefill`).
//! - [`sessions`]: the coordination tools on a socket per session (the socket is the identity) and for outside
//!   agents' bridges (`mcp/session`, `mcp/session-close`, `mcp/attach`), kept in `runtime.db`.
//! - [`peer`]: the process behind a connection: its parent and start time, for an outside agent's identity; the
//!   process listening on a socket, `stop`'s only target.
//! - [`gateway`]: the gateway in the hub: registrations (hashes only) in `runtime.db`, keys in memory, the provider
//!   table, spend from `work.db`, the engine's events.
//! - [`bridge`]: `mcp-bridge`, an agent's stdio MCP server copied to a session's socket or, for an outside agent, to
//!   the main socket as `service`; it redials after a hub restart.
//! - [`recording`]: `DRGNX_RECORD` (the gateway's tap writes the run) and `DRGNX_REPLAY` (the providers answered by
//!   `ratatoskr-mock llm --replay`).
//! - [`log`]: tracing to `<state>/hub/log/hub-YYYY-MM-DD.jsonl` and warnings to stderr.
//! - [`runtime_db`]: `<state>/hub/runtime.db`, the hub's own recovery state.
//! - [`jobs_db`]: `<state>/hub/jobs.db`, the runners' own store (the job store, the artifacts, the queue's history).
//! - [`sandbox`]: Gleipnir as Ratatoskr uses it: the context of closed paths, the helper, the spawn, `sandbox run`.
//! - [`settings`]: the hub's settings (`hattr`: the shipped `defaults.toml` and the user's, machine's and projects'
//!   TOML files through `skipan`): the runtime settings only, their fallbacks, `status.settings`.
//! - [`settings_cli`]: `ratatoskr settings get|set`, the user's door to those files, a client of the running hub.
//! - [`shape`]: what a caller of each class may ask and see of `agents/list` and `spend`.
//! - [`shell_env`]: `env/set`: the login shell's variables, an overlay on the environment of what the hub starts.
//! - [`version`]: what `version --json` says.
//!
//! The agent core (agent system part 1; [`agent_core`] routes its methods to these):
//!
//! - [`agents`]: sessions in the hub (lifecycle, permissions, prompts, delivery, locks, the sandboxed launch).
//! - [`exec`]: jobs (`exec/*`), each a unit of its own in its starter's sandbox.
//! - [`runner`]: plan runs (`job/*`): the tick, git and the merge gate, clashes, plans and reports.
//! - [`matrix_gate`]: the permissions matrix checked on every action.
//! - [`timeline`]: every step timed, classified and anchored.
//! - [`budget`]: budgets in named units, nested; the subscriptions' pace.
//! - [`supervisor`]: stuck agents paused with a card.
//! - [`brief`]: briefs built from the graph.
//! - [`manager`]: the manager role.
//! - [`records`]: the records importer and their views.
//! - [`orch`]: orchestration in the hub: evidence and the gates on the plan runner.
//!
//! Runners (other machines that run jobs): [`runners`], the generated ssh config and the transport.
//!
//! The Extensions view: [`extensions`], the catalog of packages, modules and built-ins, searched in memory.

pub mod abilities;
pub mod agent_core;
pub mod agents;
pub use kvedja::bridge;
pub use kvedja::{agents_cli, agents_kit, agents_run};
pub use stjorn::backup_timer;
pub mod brief;
pub mod browser;
pub mod budget;
pub mod bus;
pub use kvedja::cli;
pub use kvedja::client;
pub use muninn::chain;
pub mod clock;
pub mod conn;
pub mod control;
pub mod coord;
pub mod debug;
pub mod dispatch;
pub mod doctor;
pub use kvedja::door_cli;
pub mod editor;
pub mod embed;
pub mod eval;
pub use kvedja::embed_serve;
pub use muninn::embed_direct;
pub use muninn::eval_cli;
pub mod exec;
pub mod extensions;
pub mod forecast;
pub mod front;
pub use stofn::{proc, shell_env};
pub mod gateway;
pub mod git_actions;
pub use kvedja::graph_cli;
pub use stjorn::graph;
pub mod hello;
pub mod hub_disk;
pub mod reported_disk;
pub use stjorn::hook_points;
pub mod idle;
pub use annall::daily as log;
mod dirwatch;
pub use kvedja::job_cli;
pub use kvedja::jobs_cli;
pub use kvedja::jobs_log;
pub use kvedja::lock;
pub use kvedja::machines_cli;
pub use stjorn::manager;
pub mod matrix_gate;
pub mod memory;
pub mod notebook;
pub use stjorn::orch;
pub mod outside;
pub use einherjar::pair;
pub use kvedja::outside_cli;
pub use kvedja::packs_cli;
pub use kvedja::plugins_cli;
pub use kvedja::recording_cli;
pub use muninn::parse_worker;
pub use spegill as recording;
pub use stjorn::plugins;
pub use stofn::peer;
pub mod records;
pub mod retention;
pub mod runner;
pub use kvedja::runner_cli;
pub mod runners;
pub use dromi as sandbox;
pub use dromi::sandbox_settings;
pub use kvedja::store_cli;
pub use leidangr::jobs_db;
pub use vitni::runtime_db;
pub mod proc_record;
pub mod say;
pub mod search;
pub use kvedja::search_cli;
#[cfg(feature = "test-hooks")]
pub mod sequencer;
pub mod server;
pub mod sessions;
pub mod settings;
pub use kvedja::settings_cli;
pub use kvedja::setups_cli;
pub use stofn::shape;
pub mod stacks;
pub use kvedja::stacks_cli;
pub mod stages;
pub mod stall;
pub use stjorn::store;
pub mod streams;
pub use kvedja::supervise;
pub use stjorn::supervisor;
pub mod term;
pub mod timeline;
pub mod undo;
pub use kvedja::update;
pub mod version;
pub mod work;
pub mod workbench;

/// How the process ends (design 3.2): supervisors restart on 75 and never on 1, 2 or 3.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Exit {
    /// Asked to stop (SIGTERM, SIGINT, `shutdown`, the parent gone).
    Stopped = 0,
    /// Cannot start (SQLite too old, a directory that is not private, a socket that does not bind, ...).
    CannotStart = 1,
    /// A command line that does not parse.
    Usage = 2,
    /// Another hub serves this data dir (a Ratatoskr holding the lock, or a Lisp hub from before).
    AnotherHub = 3,
    /// A restart was asked for (an update, restart-when-idle).
    Restart = 75,
}
