//! Jupyter notebooks in the hub live in `bok`; this module re-exports it, so every `crate::notebook::…` path still
//! holds.  [`rpc`] (the `notebook/*` methods, each a call on the hub's notebooks) stays here with the other handlers.
//! The `notebook/views*` rows were switched off and are deleted.

pub use bok::*;

pub mod rpc;
