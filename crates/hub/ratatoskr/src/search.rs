//! Hrafn in the hub: the index, the engine, the sources and the caches live in `muninn` (re-exported here); the
//! `search/*` and `embed/*` method handlers (`methods`, the hub's [`Hub`]) and the MCP server (`mcp`) stay, since they
//! read the front.

pub use muninn::search::*;

pub mod mcp;
pub mod methods;
pub mod models_disk;

pub use methods::Hub;
