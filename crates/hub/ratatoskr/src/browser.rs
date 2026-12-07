//! The browser an agent session gets lives in `kanna`; this module re-exports it, so every `crate::browser::…` path
//! still holds.  Two parts stay in the hub: [`check`] (`ratatoskr browser check`, which reads the sandbox and the
//! agents' launch) and [`web`] (each browser session's web proxy, with the sessions).

pub use kanna::*;

pub mod check;
pub mod web;
