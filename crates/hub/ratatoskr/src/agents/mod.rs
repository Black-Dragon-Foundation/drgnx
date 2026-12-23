//! The agent sessions live in `einherjar` (re-exported here, so every `crate::agents::…` path still holds); what
//! goes with a session in `fylgja`.  Only the tests that build a front stay here ([`session`], [`handoff`], [`rewind`],
//! [`wake`], and the past sessions' rows).

pub use dromi::launch;
pub use einherjar::*;
pub use fylgja::{config, explain, grants, identity, queue, transcript, trust};
pub use kall::{attention, markdown, tool_output, wire};
pub use las as lock;

pub mod handoff;
#[cfg(test)]
mod past_tests;
pub mod rewind;
pub mod session;
pub mod wake;
