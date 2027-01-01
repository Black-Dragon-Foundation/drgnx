//! Stofn: the foundation the hub's other crates stand on. The standards shim over `draugr`
//! ([`proc`]), the shell environment, and the helpers that need no clock: the wire errors, who a
//! prompt is from, who calls, what the matrix's gate decided ([`gate`]), a checkout's git folders, the running executable's path, a debug session's ports, a
//! connected peer's process ([`peer`]), a session socket's bind ([`socket`]), an arm of a dispatcher on the heap
//! ([`arm`](mod@arm)), the hub's exit codes ([`exit`]), the name and the signal of its dump ([`dump`]) and the archive
//! unpacker.  It depends on no crate above it (`standards.toml`, `[[layer]]`).

pub mod arm;
pub mod caller;
pub mod dump;
pub mod errors;
mod platform;
pub use platform::{exe, peer};
pub mod exit;
pub mod gate;
pub mod git;
pub mod gitdirs;
pub mod origin;
pub mod ports;
pub mod proc;
pub mod shape;
pub mod shell_env;
pub mod socket;
pub mod unpack;
pub mod user_env;
