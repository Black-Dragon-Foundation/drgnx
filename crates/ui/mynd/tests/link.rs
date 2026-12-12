//! The hover link (spec 9.9): a block built by a Luau document records the line of the call that built it; a point names
//! the line of the block under it, a line names its blocks, and the blocks of a link are drawn with a ring.
//! test-pattern: a module file in the sandbox's HOME with known lines; a Luau state loads it; the answers are read from
//! the documents, and the ring from the frame's prims.

mod common;

use common::{at, content_prims, engine, frame, win};
use glitnir::prim::Prim;
use kvardi::Lp;
use mynd::lua::{Lua, Trust};
use mynd::{Args, Documents, InstanceId, Site};
use tafl::Engine;

/// Lines 3, 4 and 5 build blocks.
const SRC: &str = r#"local ui = require "drgnx.ui"
ui.doc("lines", function(ui)
  ui.label("one")
  ui.row(function(ui)
    ui.label("two")
  end)
end)
"#;

fn open(
    b: &saman::Blocking,
    e: &mut Engine,
    sb: &raun::Sandbox,
) -> (Documents, Lua, String, InstanceId) {
    let mut docs = Documents::new();
    let mut l = Lua::new(e, &mut docs, Trust::User).expect("the Luau state");
    let p = sb.home().join("lines.luau");
    eitri::replace_file(b, &p, SRC.as_bytes()).expect("the module's file");
    l.load(b, e, &mut docs, &p).expect("load");
    let i = docs
        .open(e, "lines", Args::new(), at(400.0, 300.0))
        .expect("open");
    (docs, l, p.display().to_string(), i)
}

fn rings(prims: &[Prim]) -> usize {
    prims
        .iter()
        .filter(|p| matches!(p, Prim::Ring { .. }))
        .count()
}

#[test]
fn a_luau_block_records_its_source_line() {
    saman::entry(|b| {
        let (sb, mut e) = engine();
        let (docs, _l, module, i) = open(b, &mut e, &sb);
        let root = docs.root(i).expect("root");
        let texts = docs.find(root, "text");
        let row = docs.find(root, "row")[0];
        let site = |line| {
            Some(Site {
                module: module.as_str().into(),
                line,
            })
        };
        assert_eq!(docs.site_of(texts[0]), site(3));
        assert_eq!(docs.site_of(row), site(4));
        assert_eq!(docs.site_of(texts[1]), site(5));
    })
    .unwrap();
}

#[test]
fn a_block_of_rust_code_has_no_source_line() {
    let (_sb, mut e) = engine();
    let mut docs = Documents::new();
    docs.register("rusty", |ui, _| {
        ui.label("fixed");
        Ok(())
    });
    let i = docs
        .open(&mut e, "rusty", Args::new(), at(200.0, 100.0))
        .expect("open");
    let root = docs.root(i).expect("root");
    let text = docs.find(root, "text")[0];
    assert_eq!(docs.site_of(text), None);
}

#[test]
fn a_point_names_its_line_and_a_line_names_its_blocks() {
    saman::entry(|b| {
        let (sb, mut e) = engine();
        let (mut docs, _l, module, i) = open(b, &mut e, &sb);
        let mut w = win("dark");
        frame(b, &mut docs, &mut e, &mut w, 1.0, &[i]);
        let at_top = docs
            .site_at(1, (Lp(2.0), Lp(2.0)))
            .expect("a block with a source line at the top left");
        assert_eq!(at_top.line, 3);
        assert_eq!(&*at_top.module, module.as_str());
        assert!(docs.site_at(1, (Lp(900.0), Lp(900.0))).is_none());
        let root = docs.root(i).expect("root");
        let texts = docs.find(root, "text");
        assert_eq!(docs.blocks_on(&module, 5), vec![texts[1]]);
        assert_eq!(docs.blocks_on(&module, 3), vec![texts[0]]);
        assert!(docs.blocks_on(&module, 1).is_empty());
        assert!(docs.blocks_on("other.luau", 3).is_empty());
    })
    .unwrap();
}

#[test]
fn a_linked_block_is_drawn_with_a_ring() {
    saman::entry(|b| {
        let (sb, mut e) = engine();
        // the same document twice: the first frame of each, one with a link and one without
        let (mut plain_docs, _l1, _m1, i1) = open(b, &mut e, &sb);
        let mut w = win("dark");
        let plain = rings(&content_prims(&frame(
            b,
            &mut plain_docs,
            &mut e,
            &mut w,
            1.0,
            &[i1],
        )));
        let (mut docs, _l2, module, i2) = open(b, &mut e, &sb);
        docs.link(docs.blocks_on(&module, 5));
        assert_eq!(docs.linked().len(), 1);
        let linked = rings(&content_prims(&frame(
            b,
            &mut docs,
            &mut e,
            &mut w,
            1.0,
            &[i2],
        )));
        assert_eq!(linked, plain + 1, "the linked block has one ring more");
        docs.link(Vec::new());
        assert!(docs.linked().is_empty());
    })
    .unwrap();
}
