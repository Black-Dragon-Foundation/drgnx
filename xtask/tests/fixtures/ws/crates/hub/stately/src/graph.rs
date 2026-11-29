//! The graph's writer: raw writes are its own.

use urdr::graph::{entity, link};

pub fn born(tx: &mut Tx) {
    entity::create(tx, EntityNew { kind: "task".into() }).unwrap();
    link::add(tx, 1, "parent_of", 2).unwrap();
}
