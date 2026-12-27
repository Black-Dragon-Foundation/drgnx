//! The hover link (spec 9.9): a block built by a Luau document records the line of the call that built it; a point names
//! the line of the block under it, a line names its blocks, and the blocks of a link are drawn with a ring.
//! test-pattern: a module file in the sandbox's HOME with known lines; a Luau state loads it; the answers are read from
//! the documents, and the ring from the frame's prims.

use crate::common::{at, content_prims, engine, frame, win};
use glitnir::prim::Prim;
use kvardi::Lp;
use mynd::lua::{Lua, Trust};
use mynd::view::Deco;
use mynd::{Args, Documents, InstanceId, LinkLine, LpRect, Placement, Site};
use tafl::{Engine, Origin, Splice};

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

/// The markup pane: the module's text in a view beside the document, decorating LINKS as the hover link.
fn pane(
    b: &saman::Blocking,
    e: &mut Engine,
    docs: &mut Documents,
    module: &str,
    links: tafl::List<LinkLine>,
) -> (InstanceId, skra::DocId) {
    let text =
        skjal::Document::open_file(b, std::path::Path::new(module), false).expect("the source");
    let doc = docs.open_text(text);
    let v = docs.open_view(e, doc).expect("the view");
    docs.register("pane", move |ui, _| {
        ui.view(v)
            .width(Lp(400.0))
            .height(Lp(400.0))
            .decorate(links, Deco::Link);
        Ok(())
    });
    let i = docs
        .open(
            e,
            "pane",
            Args::new(),
            Placement {
                window: 1,
                rect: LpRect::new(Lp(500.0), Lp(0.0), Lp(400.0), Lp(400.0)),
            },
        )
        .expect("open the pane");
    (i, doc)
}

#[test]
fn a_hover_on_a_linked_block_decorates_its_source_line() {
    saman::entry(|b| {
        let (sb, mut e) = engine();
        let (mut docs, _l, module, lines_i) = open(b, &mut e, &sb);
        let links = e.list::<LinkLine>();
        let (pane_i, doc) = pane(b, &mut e, &mut docs, &module, links);
        let mut w = win("dark");
        let roots = [lines_i, pane_i];
        frame(b, &mut docs, &mut e, &mut w, 1.0, &roots);
        // nothing is linked over a point with no block of the module
        assert!(
            docs.hover_link(1, (Lp(900.0), Lp(900.0)), &module, doc)
                .is_none()
        );
        let line = docs
            .hover_link(1, (Lp(2.0), Lp(2.0)), &module, doc)
            .expect("the block at the top left was built by line 3 of the module");
        e.write(Origin::Model, |wr| {
            let item = wr.insert(line).model_ref();
            links.splice(
                wr,
                Splice::Insert {
                    after: None,
                    items: vec![item],
                },
            );
        });
        frame(b, &mut docs, &mut e, &mut w, 1.0, &roots);
        let root = docs.root(pane_i).expect("the pane's root");
        let view = docs.find(root, "view")[0];
        let decos = docs.view_decorations(view);
        assert_eq!(decos.len(), 1, "the line is not decorated: {decos:?}");
        assert_eq!(decos[0].0, Deco::Link);
        // line 3 of the module is the third row of the view
        let lh = w
            .fonts
            .metrics(b, stafr::Role::Code, &crate::common::scale(1.0))
            .line_height
            .0 as f32;
        assert_eq!(decos[0].1.y.0, 2.0 * lh, "the decoration is not on line 3");
    })
    .unwrap();
}
