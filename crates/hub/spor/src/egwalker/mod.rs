//! The Eg-walker engine for the text list: our own, after the paper (no code from another engine).
//!
//! - `graph`: the event graph (ids, parents, op positions and lengths; no text) and the walks on it: the start version of a
//!   merge, and the difference between two versions.
//! - `state`: the internal state of one merge: runs of chars in document order on the merge tree (`tree`), an index from
//!   a char id to its run, and the placement rule (the paper's YjsMod).
//! - `walk`: `transform` (the ops of one version, moved to the positions they have in another) and `locate` (where chars
//!   are at a version).
//!
//! Nothing is kept between merges except the graph: the state is a local value of one call.

mod graph;
#[cfg(test)]
mod old_state;
#[cfg(test)]
mod same;
mod state;
mod tree;
mod walk;

pub use graph::{CharId, Frontier, Graph, ListOp, Lv};
pub use walk::{Loc, Stats, XfOp};
