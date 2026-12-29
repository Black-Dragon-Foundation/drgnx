//! The builder (`mynd::Ui`): a document runs once per instance, `when` builds and drops its children with their
//! cells, and a list builds only the rows in view and one screen of overscan.
//! test-pattern: open a document on an engine, write its states, sync, and count what was built.

use crate::common;

use std::cell::Cell;
use std::rc::Rc;

use common::{at, engine, files};
use mynd::{Args, BlockId, Documents};
use tafl::{InstanceKey, Origin};

#[test]
fn a_document_function_runs_once_per_instance() {
    let (_sb, mut e) = engine();
    let slab = e.slab(InstanceKey {
        doc: "test".into(),
        path: Vec::<u32>::new().into(),
    });
    let n = e.state(slab, 0u32);
    let runs = Rc::new(Cell::new(0u32));
    let mut docs = Documents::new();
    let r = runs.clone();
    docs.register("count", move |ui, _| {
        r.set(r.get() + 1);
        ui.text(move |rd| format!("n = {}", n.get(rd)));
        Ok(())
    });
    let i = docs
        .open(&mut e, "count", Args::new(), at(400.0, 300.0))
        .expect("open");
    for k in 1..=100 {
        e.write(Origin::User, |w| n.set(w, k));
        docs.sync(&mut e);
    }
    assert_eq!(runs.get(), 1, "the document's function ran again");
    let root = docs.root(i);
    assert!(root.is_some(), "the instance has no root");
    assert_eq!(docs.text(&mut e, root.unwrap()), "n = 100");
}

#[test]
fn when_builds_on_true_and_drops_on_false() {
    let (_sb, mut e) = engine();
    let slab = e.slab(InstanceKey {
        doc: "test".into(),
        path: Vec::<u32>::new().into(),
    });
    let show = e.state(slab, false);
    let mut docs = Documents::new();
    docs.register("maybe", move |ui, _| {
        ui.label("always");
        ui.when(
            move |r| show.get(r),
            |ui| {
                ui.text(|_| "a".to_string());
                ui.text(|_| "b".to_string());
                ui.state("kept", 0u32);
            },
        );
        Ok(())
    });
    let i = docs
        .open(&mut e, "maybe", Args::new(), at(400.0, 300.0))
        .expect("open");
    let root = docs.root(i);
    assert!(root.is_some(), "the instance has no root");
    let root = root.unwrap();
    docs.sync(&mut e);
    let (cells, blocks) = (e.stats().cells, docs.blocks());
    assert_eq!(docs.find(root, "text").len(), 1, "only `always` is built");

    e.write(Origin::User, |w| show.set(w, true));
    docs.sync(&mut e);
    assert_eq!(docs.find(root, "text").len(), 3, "true builds the branch");
    assert!(e.stats().cells > cells, "the branch has cells of its own");
    assert_eq!(docs.text(&mut e, root), "always a b");

    e.write(Origin::User, |w| show.set(w, false));
    docs.sync(&mut e);
    assert_eq!(docs.find(root, "text").len(), 1, "false drops the branch");
    assert_eq!(e.stats().cells, cells, "the branch's slab was not freed");
    assert_eq!(docs.blocks(), blocks);
}

#[test]
fn each_materialises_only_visible_items() {
    let (_sb, mut e) = engine();
    let (l, _) = files(&mut e, 1_000_000);
    let list = Rc::new(Cell::new(None::<BlockId>));
    let mut docs = Documents::new();
    let slot = list.clone();
    docs.register("files", move |ui, a| {
        let l = a.list::<common::File>(0)?;
        let b = ui.list(l, |ui, f| {
            ui.text(move |r| f.name(r).to_string());
        });
        slot.set(Some(b.id()));
        Ok(())
    });
    docs.open(&mut e, "files", Args::new().with_list(l), at(400.0, 1040.0))
        .expect("open");
    let b = list.get().expect("the list block");
    // 40 rows in view from the top: they and one screen below are built
    docs.set_window(&mut e, b, 0, 40);
    docs.sync(&mut e);
    assert_eq!(docs.find(b, "item").len(), 80);
    // scrolled to row 1000: one screen above, the 40 in view, one screen below
    docs.set_window(&mut e, b, 1000, 40);
    docs.sync(&mut e);
    let items = docs.find(b, "item");
    assert_eq!(items.len(), 120);
    assert!(
        docs.text(&mut e, items[0]).starts_with("file-960.rs"),
        "the first built row is {:?}",
        docs.text(&mut e, items[0])
    );
    // 120 items of two blocks each (the item and its text), the list and the root
    assert!(
        docs.blocks() <= 242,
        "{} blocks for 1M items",
        docs.blocks()
    );
}

#[test]
fn a_document_embeds_another_by_name() {
    let (_sb, mut e) = engine();
    let slab = e.slab(InstanceKey {
        doc: "test".into(),
        path: Vec::<u32>::new().into(),
    });
    let n = e.state(slab, 1u32);
    let mut docs = Documents::new();
    docs.register("inner", move |ui, _| {
        ui.label("inner");
        ui.text(move |r| format!("n = {}", n.get(r)));
        Ok(())
    });
    docs.register("outer", |ui, _| {
        ui.label("outer");
        ui.embed("inner")?;
        Ok(())
    });
    let i = docs
        .open(&mut e, "outer", Args::new(), at(400.0, 300.0))
        .expect("open");
    let root = docs.root(i).expect("the instance has a root");
    assert_eq!(docs.text(&mut e, root), "outer inner n = 1");
    // the embedded document's formulas are the host's: a write shows at the next sync
    e.write(Origin::User, |w| n.set(w, 2));
    docs.sync(&mut e);
    assert_eq!(docs.text(&mut e, root), "outer inner n = 2");
}

#[test]
fn a_missing_document_is_an_error_and_a_document_that_embeds_itself_stops() {
    let (_sb, mut e) = engine();
    let mut docs = Documents::new();
    docs.register("lonely", |ui, _| ui.embed("nobody"));
    let err = docs
        .open(&mut e, "lonely", Args::new(), at(400.0, 300.0))
        .expect_err("a missing document does not open");
    assert_eq!(err.kind(), villa::Kind::NotFound);
    docs.register("loop", |ui, _| ui.embed("loop"));
    let err = docs
        .open(&mut e, "loop", Args::new(), at(400.0, 300.0))
        .expect_err("a document that embeds itself does not open");
    assert_eq!(err.kind(), villa::Kind::Invalid);
}
