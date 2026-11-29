//! A second module of the graph's writers: it may make raw writes, but not of a kind another module writes.

use urdr::graph::entity;

pub fn born(tx: &mut Tx) {
    entity::create(tx, EntityNew { kind: "task".into() }).unwrap();
    entity::create(tx, EntityNew { kind: "note".into() }).unwrap();
}
