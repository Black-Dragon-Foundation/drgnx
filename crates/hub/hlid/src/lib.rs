//! Hlid, the hub's model gateway (`docs/develop/hub.md`, "Crates of the hub").
//!
//! - [`gateway`]: the registrations, the keys, the provider table, the listeners and the spend;
//! - [`host`]: what the gateway asks of the hub.

pub mod gateway;
pub mod host;
