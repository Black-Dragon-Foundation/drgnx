//! The settings the hub reads itself live in `hattr`; this module re-exports them, so every `crate::settings::…` path
//! still holds.  [`agents`] (the editors the agents' settings tools ask) stays here until it moves with the editors'
//! feed.

pub use hattr::*;

pub mod agents;
