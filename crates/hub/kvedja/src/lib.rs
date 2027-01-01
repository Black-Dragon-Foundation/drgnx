//! Kvedja (*kveðja*, a greeting): the command-line client of the hub (docs/develop/hub.md, "Crates of the hub").
//!
//! What a command does to reach the hub, without the hub's own code: the one hub per data dir (`lock`), the blocking
//! client that says `hello` and checks the hub's proof (`client`) and the control socket's client (`control`).
//! `holl` re-exports each module under its old path, so every `crate::client::…` there still holds. Also here:
//! `supervise` (`ensure` and `stop`), `idle` (which file the restart-when-idle watch looks at), `mcp` (the search
//! tools and their `Backend` trait; the hub's own backend stays in `holl`), `version` (the numbers `version`
//! prints; the build id is `holl`'s and is passed in), `update` and the command files (`*_cli`, `agents_kit`,
//! `agents_run`), `bridge` (`mcp-bridge`), `eval` (the token benchmark) and `cli` (the command line), with
//! `run_client`: it runs every command `kvedja` owns and gives the hub-side ones back to the binary.

pub mod agents_cli;
pub mod agents_kit;
pub mod agents_run;
pub mod agy_guard_cli;
pub mod bridge;
pub mod cli;
pub mod client;
pub mod control;
pub mod door_cli;
pub mod embed_serve;
pub mod eval;
pub mod folder;
pub mod graph_cli;
pub mod heap_cli;
pub mod idle;
pub mod job_cli;
pub mod jobs_cli;
pub mod jobs_log;
pub mod lock;
pub mod machines_cli;
pub mod mcp;
pub mod outside_cli;
pub mod packs_cli;
mod platform;
#[cfg(target_os = "linux")]
pub use platform::unit_end;
pub mod plugins_cli;
pub mod private_view_cli;
pub mod recording_cli;
pub mod route;
pub mod run;
pub mod runner_cli;
pub mod search_cli;
pub mod servers_cli;
pub mod services_cli;
pub mod settings_cli;
pub mod setups_cli;
pub mod stacks_cli;
pub mod stamp;
pub mod start_wait;
pub mod store_cli;
pub mod supervise;
pub mod transcripts_cli;
pub mod trust_cli;
pub mod update;
pub mod version;
pub mod workbench_cli;

pub use cli::parse;
pub use run::run_client;
