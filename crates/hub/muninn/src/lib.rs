//! Muninn, the hub's memory (`docs/develop/hub.md`, "Crates of the hub"):
//!
//! - [`search`]: Hrafn in the hub: where models live, the consents and the download, the engine and the embed worker,
//!   the vector caches, each project's index, its tiers, sources and gates, and the battery rule;
//! - [`embed`], [`chain`], [`embed_direct`]: the entity embedder and its chain, and a direct call to a vector server;
//! - [`embed_serve`]: this machine's vector server (`embed serve`); [`eval_cli`]: `search eval`;
//! - [`parse_worker`]: Hrafn's parse worker in the sandbox.
//! - [`workbench`]: the text of a file and the hash of its lines, for the reads by handle;
//! - [`host`]: what the search service asks of the hub; [`index`]: what the hub asks of its search;
//!   [`far`]: both when the search is a process of its own; [`process`]: that process.
//!
//! The `search/*` and `embed/*` method handlers are here too ([`search::methods`]); the MCP backend and the calls to the
//! running hub (`search`, `embed serve`) stay in `ratatoskr`. The index reads nothing of the edit history: the project's
//! own watcher tells it of each change.

// the hub's paths the moved files use
use dromi as sandbox;
use eykt::clock;
use hattr as settings;
use stofn::proc;
#[cfg(test)]
use vitni::runtime_db;
mod gateway {
    pub use vitni::kv::kv_del;
    #[cfg(test)]
    pub use vitni::kv::{kv_get, kv_set};
}

pub mod anchored;
pub mod chain;
pub mod embed;
pub mod embed_direct;
pub mod embed_serve;
pub mod eval_cli;
pub mod far;
pub mod host;
pub mod index;
pub mod infill;
pub mod parse_worker;
mod platform;
pub mod process;
pub mod search;
pub mod workbench;
