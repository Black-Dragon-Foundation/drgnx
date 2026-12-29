//! Jupyter notebooks in the hub live in `bok`; this module re-exports it, so every `crate::notebook::…` path still
//! holds.  [`rpc`] (the `notebook/*` methods, each a call on the hub's notebooks) stays here with the other handlers.
//! `notebook/views*` are switched off (`notebook/REPLACED.md`).

pub use bok::*;

pub mod rpc;
