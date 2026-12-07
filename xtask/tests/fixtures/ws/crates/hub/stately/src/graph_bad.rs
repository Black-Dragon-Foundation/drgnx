use urdr::graph::{entity, link};

pub fn bad(tx: &mut Tx) {
    entity::create(tx, EntityNew { kind: "task".into() }).unwrap();
    link::add(tx, 1, "parent_of", 2).unwrap();
}
