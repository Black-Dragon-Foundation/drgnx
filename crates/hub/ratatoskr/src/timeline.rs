//! The timeline: in `starf::timeline` (docs/develop/hub.md, "Crates of the hub"); the step snapshots keep their old
//! path here ([`snapshot`]), and what a revert cannot undo keeps its tests that build a hub front ([`effects`]).

pub use starf::timeline::*;

pub mod effects;
pub mod snapshot;
