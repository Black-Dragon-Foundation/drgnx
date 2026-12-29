//! The why-audit (`Documents::why`, spec 9.9): the chain of cells from a block back to the model fields it read, taken
//! from the graph that drew it.
//! test-pattern: open a document over one model object, ask for the chain of a block, read the chain's lines.

mod common;

use common::{File, at, engine, file, frame, win};
use kvardi::Lp;
use mynd::{Args, Documents, Obj, Present, Ui};
use tafl::Origin;

impl Present for File {
    fn present(ui: &mut Ui, it: Obj<Self>) {
        ui.text(move |r| it.name(r).to_string());
    }
}

fn one(docs: &mut Documents) {
    docs.present::<File>();
    docs.register("one", |ui, a| {
        ui.show(a.obj::<File>(0)?);
        Ok(())
    });
}

#[test]
fn why_lists_the_cells_back_to_the_model_field() {
    let (_sb, mut e) = engine();
    let f = file(&mut e, "main.rs");
    let mut docs = Documents::new();
    one(&mut docs);
    let i = docs
        .open(&mut e, "one", Args::new().with_obj(f), at(400.0, 300.0))
        .expect("open");
    let root = docs.root(i).expect("the root");
    let text = docs.find(root, "text")[0];
    let why = docs.why(&mut e, text).expect("the text block's chain");
    assert_eq!(why.kind, "text");
    assert!(why.reads("File.name"), "the chain: {why}");
    assert!(
        !why.reads("File.dir"),
        "the text never read the dir, yet the chain names it: {why}"
    );
    assert_eq!(
        why.lines[0].depth, 0,
        "the chain starts at the block's own cell"
    );
    // the chain follows the graph: a patch of a field the text never read changes nothing it names
    e.write(Origin::Model, |w| f.update(w, |v| v.dir = "crates".into()));
    let again = docs.why(&mut e, text).expect("the chain again");
    assert_eq!(again, why);
}

#[test]
fn a_block_of_fixed_text_has_no_cell() {
    let (_sb, mut e) = engine();
    let mut docs = Documents::new();
    docs.register("fixed", |ui, _| {
        ui.label("Explorer");
        Ok(())
    });
    let i = docs
        .open(&mut e, "fixed", Args::new(), at(200.0, 100.0))
        .expect("open");
    let root = docs.root(i).expect("the root");
    let text = docs.find(root, "text")[0];
    let why = docs.why(&mut e, text).expect("the chain");
    assert!(why.lines.is_empty(), "a fixed text read nothing: {why}");
}

#[test]
fn why_at_a_point_names_the_block_drawn_there() {
    saman::entry(|b| {
        let (_sb, mut e) = engine();
        let f = file(&mut e, "main.rs");
        let mut docs = Documents::new();
        one(&mut docs);
        let i = docs
            .open(&mut e, "one", Args::new().with_obj(f), at(400.0, 300.0))
            .expect("open");
        let mut w = win("dark");
        frame(b, &mut docs, &mut e, &mut w, 1.0, &[i]);
        let why = docs
            .why_at(&mut e, 1, (Lp(2.0), Lp(2.0)))
            .expect("a block at the top left");
        assert_eq!(why.kind, "text", "the innermost block there: {why}");
        assert!(why.reads("File.name"), "the chain: {why}");
        assert!(docs.why_at(&mut e, 1, (Lp(900.0), Lp(900.0))).is_none());
    })
    .unwrap();
}
