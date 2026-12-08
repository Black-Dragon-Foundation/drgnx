//! Kvedja (*kveðja*, a greeting): the command-line client of the hub (docs/develop/hub.md, "Crates of the hub").
//!
//! What a command does to reach the hub, without the hub's own code: the one hub per data dir (`lock`), the blocking
//! client that says `hello` and checks the hub's proof (`client`) and the control socket's client (`control`).
//! `ratatoskr` re-exports each module under its old path, so every `crate::client::…` there still holds. The commands
//! themselves (`cli`, the `*_cli` files, `supervise`, `update`) follow in later steps of the plan.

pub mod client;
pub mod control;
pub mod lock;
