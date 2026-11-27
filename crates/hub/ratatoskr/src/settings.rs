//! The settings the hub reads itself live in `hattr`; this module re-exports them, so every `crate::settings::…` path
//! still holds.  [`agents`] (the editors the agents' settings tools ask) lives in `kall`.

pub use hattr::*;

pub use kall::editors as agents;
