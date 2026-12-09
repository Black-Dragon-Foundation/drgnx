//! Kvedja (*kveðja*, a greeting): the command-line client of the hub (docs/develop/hub.md, "Crates of the hub").
//!
//! What a command does to reach the hub, without the hub's own code: the one hub per data dir (`lock`), the blocking
//! client that says `hello` and checks the hub's proof (`client`) and the control socket's client (`control`).
//! `ratatoskr` re-exports each module under its old path, so every `crate::client::…` there still holds. Also here:
//! `supervise` (`ensure` and `stop`), `idle` (which file the restart-when-idle watch looks at) and `mcp` (the search
//! tools and their `Backend` trait; the hub's own backend stays in `ratatoskr`). The commands themselves (`cli`, the
//! `*_cli` files, `update`) follow in later steps of the plan.

pub mod client;
pub mod control;
pub mod idle;
pub mod lock;
pub mod mcp;
pub mod supervise;
