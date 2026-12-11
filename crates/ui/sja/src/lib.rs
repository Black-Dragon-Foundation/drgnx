//! Sjá, a hub-fed view's model.
//!
//! A hub-fed view's model (the descriptor, the nodes, the edges and the windowed lists, all computed by the hub) and the
//! wire patch that carries it. Nothing here knows what a node stands for: kinds, fields, links and classes are words
//! the descriptor and the hub give. `tafl::wire` turns a windowed list into splices; the UI's documents (`mynd`) own
//! everything a view's instance keeps (selection, focus, rows).
//!
//! See `README.md`.

pub mod model;
pub mod names;
pub mod wire;

pub use names::Id;
