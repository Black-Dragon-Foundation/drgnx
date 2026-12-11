//! Debugging (docs/develop/debugging.md): the debugger is `skyggna`, re-exported here so every `crate::debug::…` path
//! holds; this module keeps the method handlers, which take the hub's front: [`wire`] (`debug/*`), [`agent`] (the
//! agents' debugger tools), [`bisect_wire`], [`fork_wire`], [`heap_wire`], [`origin_wire`], [`runs_wire`].

pub use skyggna::*;

pub mod agent;
pub mod bisect_wire;
pub mod fork_wire;
pub mod heap_wire;
pub mod origin_wire;
pub mod runs_disk;
pub mod runs_wire;
pub mod wire;

#[cfg(test)]
mod tests_agent;
#[cfg(test)]
mod tests_bisect_wire;
#[cfg(test)]
mod tests_fork_hub;
#[cfg(test)]
mod tests_inline;
