//! Muninn, the hub's memory (`docs/develop/hub.md`, "Crates of the hub"):
//!
//! - [`search`]: Hrafn in the hub: where models live, the consents and the download, the engine and the embed worker,
//!   the vector caches, each project's index, its tiers, sources and gates, and the battery rule;
//! - [`embed`], [`chain`], [`embed_direct`]: the entity embedder and its chain, and a direct call to a vector server;
//! - [`embed_serve`]: this machine's vector server (`embed serve`); [`eval_cli`]: `search eval`;
//! - [`parse_worker`]: Hrafn's parse worker in the sandbox.
//!
//! The `search/*` and `embed/*` method handlers, the MCP server, `search` and `embed serve`'s calls to the running hub
//! stay in `ratatoskr` (they read the front or start the hub); it reaches this crate under the old paths. What the
//! index reads of the edit history comes in through [`search::project::FileVersion`].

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
#[cfg(test)]
mod server {
    pub use vitni::coord::SCHEMA_TICK;
}

pub mod chain;
pub mod embed;
pub mod embed_direct;
pub mod embed_serve;
pub mod eval_cli;
pub mod host;
pub mod parse_worker;
pub mod search;
