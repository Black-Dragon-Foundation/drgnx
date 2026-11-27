//! Entity vectors: the embedders, the chain and the rounds live in `muninn` (re-exported here). The rows that go
//! through the hub's gateway are here.

pub use muninn::embed::*;

#[cfg(test)]
mod gate_tests;
