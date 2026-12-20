//! The spatial blocks (Task 14): a split whose sides scroll together through the alignment's anchor pairs, a stack
//! whose children sit at free positions on layers of their own (a move is a property change, never a raster), and a
//! canvas whose shapes present objects and which redraws only when what it read changed.
//! test-pattern: open a document, run a frame, then move, scroll or write and read the commits and the counters.

use crate::common;

use std::cell::Cell;
use std::rc::Rc;

use bod::CommandId;
use common::{File, at, content_prims, engine, file, frame, win};
use glitnir::layer::LayerKind;
use glitnir::path::Path;
use glitnir::prim::Prim;
use greidi::accesskit::{NodeId, Role as AkRole, TreeId};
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
    saman::entry(|b| {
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
        frame(b, &mut docs, &mut e, &mut w, 1.0, &[i]);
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
    })
    .unwrap();
}

#[test]
fn moving_a_stack_child_is_compose_only() {
    saman::entry(|b| {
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
        let first = frame(b, &mut docs, &mut e, &mut w, 1.0, &[i]);
        let floating = first
            .iter()
            .find(|c| c.kind == LayerKind::Floating)
            .expect("the placed child has no layer of its own");
        let (id, was) = (floating.id, floating.props.pos);
        let pos = held.get().expect("the named state");
        e.write(Origin::User, |wr| pos.set(wr, (60.0, 20.0)));
        let moved = frame(b, &mut docs, &mut e, &mut w, 1.0, &[i]);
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
    })
    .unwrap();
}

#[test]
fn a_canvas_shape_has_the_types_commands() {
    saman::entry(|b| {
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
        frame(b, &mut docs, &mut e, &mut w, 1.0, &[i]);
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
    })
    .unwrap();
}

#[test]
fn a_canvas_redraws_only_when_its_reads_change() {
    saman::entry(|b| {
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
        frame(b, &mut docs, &mut e, &mut w, 1.0, &[i]);
        let runs = e.stats().runs;
        frame(b, &mut docs, &mut e, &mut w, 1.0, &[i]);
        assert_eq!(e.stats().runs, runs, "an unchanged canvas drew again");
        e.write(Origin::Model, |wr| {
            f.update(wr, |v| v.dir = "crates".into())
        });
        let quiet = frame(b, &mut docs, &mut e, &mut w, 1.0, &[i]);
        assert!(
            quiet.iter().all(|c| c.damage.is_empty()),
            "a field the canvas never read damaged it"
        );
        e.write(Origin::Model, |wr| {
            f.update(wr, |v| v.name = "library.rs".into())
        });
        let drawn = frame(b, &mut docs, &mut e, &mut w, 1.0, &[i]);
        assert!(
            e.stats().runs > runs,
            "a read field changed and nothing drew"
        );
        assert!(
            drawn.iter().any(|c| !c.damage.is_empty()),
            "the redraw damaged nothing"
        );
    })
    .unwrap();
}

#[test]
fn canvas_needs_its_label() {
    let t = trybuild::TestCases::new();
    t.compile_fail("tests/compile/canvas_without_label.rs");
}

#[test]
fn a_canvas_draws_paths_and_text() {
    saman::entry(|b| {
        let (_sb, mut e) = engine();
        let mut w = win("dark");
        let mut docs = Documents::new();
        docs.register("shapes", |ui, _| {
            ui.canvas("Shapes", |_r, pen| {
                pen.path(&Path::polygon(&[(0.0, 0.0), (20.0, 0.0), (10.0, 20.0)]));
                pen.text((Lp(30.0), Lp(5.0)), "label");
            })
            .height(Lp(50.0));
            Ok(())
        });
        let i = docs
            .open(&mut e, "shapes", Args::new(), at(400.0, 300.0))
            .expect("open");
        let prims = content_prims(&frame(b, &mut docs, &mut e, &mut w, 1.0, &[i]));
        let path = prims.iter().find_map(|p| match p {
            Prim::Path { path, .. } => Some(glitnir::path::bounds(path)),
            _ => None,
        });
        assert_eq!(
            path.map(|r| (r.x, r.y, r.w, r.h)),
            Some((0, 0, 20, 20)),
            "the path was not drawn where the pen put it"
        );
        assert!(
            prims.iter().any(
                |p| matches!(p, Prim::Text { run, .. } if run.x >= 30 && !run.glyphs.is_empty())
            ),
            "the text was not drawn"
        );
    })
    .unwrap();
}

#[test]
fn each_presented_shape_is_a_child_node_of_its_canvas() {
    saman::entry(|b2| {
        let (_sb, mut e) = engine();
        let mut w = win("dark");
        let (a, b) = (file(&mut e, "a.rs"), file(&mut e, "b.rs"));
        let mut docs = Documents::new();
        docs.present::<File>();
        docs.register("graph", move |ui, _| {
            ui.canvas("Graph", move |_r, pen| {
                pen.circle((Lp(20.0), Lp(20.0)), Lp(10.0))
                    .present(a)
                    .label("a.rs");
                pen.rect((Lp(40.0), Lp(0.0)), (Lp(5.0), Lp(5.0)));
                pen.circle((Lp(80.0), Lp(20.0)), Lp(10.0))
                    .present(b)
                    .label("b.rs");
            })
            .height(Lp(60.0));
            Ok(())
        });
        let i = docs
            .open(&mut e, "graph", Args::new(), at(400.0, 300.0))
            .expect("open");
        frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]);
        let mut t = greidi::Tree::detached(1, true);
        docs.meaning(&mut e, &mut t);
        let canvas = docs
            .key_of(docs.find(docs.root(i).expect("the root"), "canvas")[0])
            .expect("the canvas's key");
        let node = t
            .node(TreeId::ROOT, NodeId(canvas.item(0)))
            .expect("the canvas's node");
        let kids: Vec<(AkRole, String)> = node
            .children()
            .iter()
            .filter_map(|k| t.node(TreeId::ROOT, *k))
            .map(|n| (n.role(), n.label().unwrap_or_default().to_string()))
            .collect();
        assert_eq!(
            kids,
            vec![
                (AkRole::Button, "a.rs".to_string()),
                (AkRole::Button, "b.rs".to_string())
            ],
            "the presented shapes are not the canvas's children"
        );
    })
    .unwrap();
}

#[test]
fn dragging_a_canvas_shape_moves_its_layer_and_runs_move() {
    saman::entry(|b| {
        let (_sb, mut e) = engine();
        let mut w = win("dark");
        let f = file(&mut e, "main.rs");
        let moved = Rc::new(Cell::new(None::<(f32, f32)>));
        let out = moved.clone();
        let mut docs = Documents::new();
        docs.present::<File>();
        docs.move_command::<File>("file.move", move |_w, _f, (dx, dy)| {
            out.set(Some((dx.0, dy.0)));
            Ok(())
        });
        docs.register("graph", move |ui, _| {
            ui.canvas("Graph", move |_r, pen| {
                pen.circle((Lp(40.0), Lp(40.0)), Lp(10.0)).present(f);
            })
            .height(Lp(200.0));
            Ok(())
        });
        let i = docs
            .open(&mut e, "graph", Args::new(), at(400.0, 300.0))
            .expect("open");
        let before = frame(b, &mut docs, &mut e, &mut w, 1.0, &[i]);
        let floats = |c: &[glitnir::layer::LayerCommit]| {
            c.iter()
                .filter(|c| c.kind == LayerKind::Floating)
                .map(|c| c.id)
                .collect::<Vec<_>>()
        };
        let was = floats(&before);
        let button = Button::Primary;
        let mv = |docs: &mut Documents, e: &mut Engine, x: f32, y: f32| {
            docs.pointer(
                e,
                PointerEv::Move {
                    window: 1,
                    at: (Lp(x), Lp(y)),
                },
            );
        };
        docs.pointer(
            &mut e,
            PointerEv::Down {
                window: 1,
                at: (Lp(40.0), Lp(40.0)),
                button,
            },
        );
        mv(&mut docs, &mut e, 60.0, 70.0);
        let lifted = frame(b, &mut docs, &mut e, &mut w, 1.0, &[i]);
        let ghost = lifted
            .iter()
            .find(|c| c.kind == LayerKind::Floating && !was.contains(&c.id))
            .expect("the dragged shape is not on a layer of its own")
            .id;
        mv(&mut docs, &mut e, 80.0, 90.0);
        let dragged = frame(b, &mut docs, &mut e, &mut w, 1.0, &[i]);
        let c = dragged
            .iter()
            .find(|c| c.id == ghost)
            .expect("the dragged shape's layer");
        assert!(c.scene.is_none(), "the drag rastered the shape");
        assert!(c.damage.is_empty(), "the drag damaged the shape's layer");
        assert_eq!(
            c.props.pos,
            (kvardi::Px(40), kvardi::Px(50)),
            "the layer is not at the drag's offset"
        );
        for other in dragged.iter().filter(|c| c.id != ghost) {
            assert!(
                other.damage.is_empty(),
                "the drag damaged layer {:?}",
                other.id
            );
        }
        docs.pointer(
            &mut e,
            PointerEv::Up {
                window: 1,
                at: (Lp(80.0), Lp(90.0)),
                button,
            },
        );
        assert_eq!(
            moved.get(),
            Some((40.0, 50.0)),
            "the type's move did not run with the offset"
        );
    })
    .unwrap();
}

#[test]
fn a_minimap_is_a_layer_of_bars_and_its_viewport() {
    saman::entry(|b| {
        let (sb, mut e) = engine();
        let mut w = win("dark");
        let mut docs = Documents::new();
        let text: String = (0..1000).map(|i| format!("line {i}\n")).collect();
        let p = sb.home().join("map.txt");
        eitri::replace_file(b, &p, text.as_bytes()).expect("the file");
        let doc = docs.open_text(skjal::Document::open_file(b, &p, false).expect("open the file"));
        let v = docs.open_view(&mut e, doc).expect("the view");
        docs.register("map", move |ui, _| {
            ui.stack(|ui| {
                ui.view(v).width(Lp(800.0)).height(Lp(600.0));
                ui.minimap(v);
            });
            Ok(())
        });
        let i = docs
            .open(&mut e, "map", Args::new(), at(800.0, 600.0))
            .expect("open");
        let commits = frame(b, &mut docs, &mut e, &mut w, 1.0, &[i]);
        let quads = |c: &glitnir::layer::LayerCommit| -> Vec<glitnir::geom::Rect> {
            c.scene
                .iter()
                .flat_map(|s| s.layers.iter().flat_map(|l| l.prims.iter()))
                .filter_map(|p| match p {
                    Prim::Quad { rect, .. } => Some(*rect),
                    _ => None,
                })
                .collect()
        };
        let map = commits
            .iter()
            .filter(|c| c.kind == LayerKind::Floating)
            .map(quads)
            .max_by_key(Vec::len)
            .unwrap_or_default();
        let rows = (600.0 / mynd::spatial::MINIMAP_ROW) as usize;
        assert_eq!(
            map.len(),
            rows + 1,
            "the minimap is not a bar per row and the viewport"
        );
        let lh = w
            .fonts
            .metrics(b, stafr::Role::Code, &common::scale(1.0))
            .line_height
            .0;
        let shown = (600 + lh - 1) / lh;
        let band = map[map.len() - 1];
        assert_eq!(
            band.h,
            shown * mynd::spatial::MINIMAP_ROW as i32,
            "the viewport band is not the rows the view shows"
        );
        assert!(
            map[0].x >= 800 - mynd::spatial::MINIMAP_W as i32,
            "the minimap is not at the right edge"
        );
    })
    .unwrap();
}
