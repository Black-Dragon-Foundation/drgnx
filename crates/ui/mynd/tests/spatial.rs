//! The spatial blocks (Task 14): a split whose sides scroll together through the alignment's anchor pairs, a stack
//! whose children sit at free positions on layers of their own (a move is a property change, never a raster), and a
//! canvas whose shapes present objects and which redraws only when what it read changed.
//! test-pattern: open a document, run a frame, then move, scroll or write and read the commits and the counters.

mod common;

use std::cell::Cell;
use std::rc::Rc;

use bod::CommandId;
use common::{File, at, engine, file, frame, win};
use glitnir::layer::LayerKind;
use kvardi::Lp;
use mynd::spatial::Pair;
use mynd::{Args, Button, Commands, Documents, Obj, PointerEv, Present, Rd, Ui};
use tafl::{Engine, List, Origin, Splice, State};

impl Present for File {
    fn present(ui: &mut Ui, it: Obj<Self>) {
        ui.text(move |r| it.name(r).to_string());
    }
    fn commands(c: &mut Commands<Self>) {
        c.default("file.open").add("file.rename");
    }
}

tafl::model! {
    /// A hunk of a diff: where it starts on the old side and on the new side (logical px from each side's top).
    pub struct Hunk { pub old: f64, pub new: f64 }
}

impl Pair for Hunk {
    fn pair(it: Obj<Self>, r: &Rd) -> (Lp, Lp) {
        (Lp(it.old(r) as f32), Lp(it.new(r) as f32))
    }
}

/// The hunks PAIRS as a collection.
fn hunks(e: &mut Engine, pairs: &[(f64, f64)]) -> List<Hunk> {
    let l = e.list::<Hunk>();
    e.write(Origin::Model, |w| {
        let items = pairs
            .iter()
            .map(|&(old, new)| w.insert(Hunk { old, new }).model_ref())
            .collect();
        l.splice(w, Splice::Insert { after: None, items });
    });
    l
}

#[test]
fn scrolling_one_side_of_a_split_moves_the_other_through_the_hunks() {
    let (_sb, mut e) = engine();
    let mut w = win("dark");
    let align = hunks(&mut e, &[(0.0, 0.0), (100.0, 300.0), (200.0, 320.0)]);
    let mut docs = Documents::new();
    docs.register("diff", move |ui, _| {
        ui.split(align, |ui| {
            ui.column(|ui| {
                ui.label("old");
            });
            ui.column(|ui| {
                ui.label("new");
            });
        });
        Ok(())
    });
    let i = docs
        .open(&mut e, "diff", Args::new(), at(800.0, 400.0))
        .expect("open");
    frame(&mut docs, &mut e, &mut w, 1.0, &[i]);
    let root = docs.root(i).expect("the root");
    let split = docs
        .find(root, "split")
        .first()
        .copied()
        .expect("no split block was built");
    // half-way through the first hunk on the old side is half-way through it on the new side
    docs.scroll_split(&mut e, split, 0, Lp(50.0));
    assert_eq!(docs.split_scroll(split), Some((Lp(50.0), Lp(150.0))));
    // past the second anchor: half-way to the third
    docs.scroll_split(&mut e, split, 0, Lp(150.0));
    assert_eq!(docs.split_scroll(split), Some((Lp(150.0), Lp(310.0))));
    // the new side leads the other way
    docs.scroll_split(&mut e, split, 1, Lp(310.0));
    assert_eq!(docs.split_scroll(split), Some((Lp(150.0), Lp(310.0))));
}

#[test]
fn moving_a_stack_child_is_compose_only() {
    let (_sb, mut e) = engine();
    let mut w = win("dark");
    let held = Rc::new(Cell::new(None::<State<(f32, f32)>>));
    let out = held.clone();
    let mut docs = Documents::new();
    docs.register("stack", move |ui, _| {
        let pos = ui.state("pos", (10.0f32, 20.0f32));
        out.set(Some(pos));
        ui.stack(|ui| {
            ui.label("under");
            ui.place(
                move |r| {
                    let (x, y) = pos.get(r);
                    (Lp(x), Lp(y))
                },
                |ui| {
                    ui.label("over");
                },
            );
        });
        Ok(())
    });
    let i = docs
        .open(&mut e, "stack", Args::new(), at(400.0, 300.0))
        .expect("open");
    let first = frame(&mut docs, &mut e, &mut w, 1.0, &[i]);
    let floating = first
        .iter()
        .find(|c| c.kind == LayerKind::Floating)
        .expect("the placed child has no layer of its own");
    let (id, was) = (floating.id, floating.props.pos);
    let pos = held.get().expect("the named state");
    e.write(Origin::User, |wr| pos.set(wr, (60.0, 20.0)));
    let moved = frame(&mut docs, &mut e, &mut w, 1.0, &[i]);
    let c = moved
        .iter()
        .find(|c| c.id == id)
        .expect("the child's layer");
    assert!(c.scene.is_none(), "the move rastered the child");
    assert!(c.damage.is_empty(), "the move damaged the child");
    assert_ne!(c.props.pos, was, "the child did not move");
    for other in moved.iter().filter(|c| c.id != id) {
        assert!(
            other.damage.is_empty(),
            "the move damaged layer {:?}",
            other.id
        );
    }
}

#[test]
fn a_canvas_shape_has_the_types_commands() {
    let (_sb, mut e) = engine();
    let mut w = win("dark");
    let f = file(&mut e, "main.rs");
    let mut docs = Documents::new();
    docs.present::<File>();
    docs.register("graph", |ui, a| {
        let f = a.obj::<File>(0)?;
        ui.canvas("Commit graph", move |_r, pen| {
            pen.circle((Lp(40.0), Lp(40.0)), Lp(10.0)).present(f);
        })
        .height(Lp(100.0));
        Ok(())
    });
    let i = docs
        .open(&mut e, "graph", Args::new().with_obj(f), at(400.0, 300.0))
        .expect("open");
    frame(&mut docs, &mut e, &mut w, 1.0, &[i]);
    let (at, button) = ((Lp(40.0), Lp(40.0)), Button::Secondary);
    docs.pointer(
        &mut e,
        PointerEv::Down {
            window: 1,
            at,
            button,
        },
    );
    docs.pointer(
        &mut e,
        PointerEv::Up {
            window: 1,
            at,
            button,
        },
    );
    let m = docs.menu_open().cloned();
    assert_eq!(
        m.map(|m| (m.commands, m.args)),
        Some((
            vec![CommandId::from("file.open"), CommandId::from("file.rename")],
            vec![f.erase()]
        )),
        "the shape has no menu of its type"
    );
}

#[test]
fn a_canvas_redraws_only_when_its_reads_change() {
    let (_sb, mut e) = engine();
    let mut w = win("dark");
    let f = file(&mut e, "main.rs");
    let mut docs = Documents::new();
    docs.register("graph", |ui, a| {
        let f = a.obj::<File>(0)?;
        ui.canvas("Sizes", move |r, pen| {
            let n = f.name(r).len() as f32;
            pen.rect((Lp(0.0), Lp(0.0)), (Lp(n * 10.0), Lp(10.0)));
        })
        .height(Lp(20.0));
        Ok(())
    });
    let i = docs
        .open(&mut e, "graph", Args::new().with_obj(f), at(400.0, 300.0))
        .expect("open");
    frame(&mut docs, &mut e, &mut w, 1.0, &[i]);
    let runs = e.stats().runs;
    frame(&mut docs, &mut e, &mut w, 1.0, &[i]);
    assert_eq!(e.stats().runs, runs, "an unchanged canvas drew again");
    e.write(Origin::Model, |wr| {
        f.update(wr, |v| v.dir = "crates".into())
    });
    let quiet = frame(&mut docs, &mut e, &mut w, 1.0, &[i]);
    assert!(
        quiet.iter().all(|c| c.damage.is_empty()),
        "a field the canvas never read damaged it"
    );
    e.write(Origin::Model, |wr| {
        f.update(wr, |v| v.name = "library.rs".into())
    });
    let drawn = frame(&mut docs, &mut e, &mut w, 1.0, &[i]);
    assert!(
        e.stats().runs > runs,
        "a read field changed and nothing drew"
    );
    assert!(
        drawn.iter().any(|c| !c.damage.is_empty()),
        "the redraw damaged nothing"
    );
}

#[test]
fn canvas_needs_its_label() {
    let t = trybuild::TestCases::new();
    t.compile_fail("tests/compile/canvas_without_label.rs");
}
