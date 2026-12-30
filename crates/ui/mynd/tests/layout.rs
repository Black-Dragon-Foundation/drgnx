//! Layout (`mynd::layout`): tracks drop blocks by their order, widths flow down and heights up, a fixed pane is a
//! relayout boundary, pixels are rounded edges, lists keep their anchor, and the measure cache keys on what it measures.
//! test-pattern: open a document, run a frame, read where blocks were placed and what the frame counted.

use crate::common;

use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;

use common::{File, at, engine, files, frame, win};
use glitnir::prim::Prim;
use kvardi::{Lp, Px, Scale};
use mynd::{Anchor, Args, BlockId, Documents, LpRect, Size, Wheel};
use tafl::{InstanceKey, Origin, Splice};

fn slab(e: &mut tafl::Engine) -> tafl::SlabId {
    e.slab(InstanceKey {
        doc: "test".into(),
        path: Vec::<u32>::new().into(),
    })
}

/// A shared slot a document writes a block id into.
fn slot() -> Rc<Cell<Option<BlockId>>> {
    Rc::new(Cell::new(None))
}

#[test]
fn drop_order_by_pixels() {
    saman::entry(|b2| {
        // the status-bar sample: a fixed 200 lp segment and three of 350 lp, dropped 1, 2, 3 when the bar is too narrow
        let (_sb, mut e) = engine();
        let mut w = win("dark");
        let ids = Rc::new(Cell::new([None::<BlockId>; 4]));
        let mut docs = Documents::new();
        let out = ids.clone();
        docs.register("bar", move |ui, _| {
            let mut got = [None; 4];
            ui.row(|ui| {
                got[0] = Some(ui.label("main").width(Lp(200.0)).id());
                for (k, rank) in [(1, 1), (2, 2), (3, 3)] {
                    got[k] = Some(ui.label("seg").width(Lp(350.0)).drop_order(rank).id());
                }
            });
            out.set(got);
            Ok(())
        });
        for (width, hidden) in [(1300.0, 0), (1200.0, 1), (800.0, 2), (500.0, 3)] {
            let i = docs
                .open(&mut e, "bar", Args::new(), at(width, 24.0))
                .expect("open");
            frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]);
            let got = ids.get();
            let shown: Vec<bool> = got
                .iter()
                .map(|b| b.and_then(|b| docs.placed(b)).is_some())
                .collect();
            let expect: Vec<bool> = (0..4).map(|k| k == 0 || k > hidden).collect();
            assert_eq!(shown, expect, "at {width} lp");
            docs.close(&mut e, i);
        }
    })
    .unwrap();
}

#[test]
fn widths_flow_down_heights_flow_up() {
    saman::entry(|b| {
        let (_sb, mut e) = engine();
        let mut w = win("dark");
        let ids = Rc::new(Cell::new([None::<BlockId>; 2]));
        let mut docs = Documents::new();
        let out = ids.clone();
        docs.register("tracks", move |ui, _| {
            let row = ui
                .row(|ui| {
                    ui.label("fixed").width(Lp(100.0));
                    let col = ui
                        .column(|ui| {
                            ui.label("a").height(Lp(20.0));
                            ui.label("b").height(Lp(20.0));
                        })
                        .width(Size::Fill(1.0))
                        .id();
                    out.set([None, Some(col)]);
                })
                .width(Lp(300.0))
                .id();
            let [_, col] = out.get();
            out.set([Some(row), col]);
            Ok(())
        });
        let i = docs
            .open(&mut e, "tracks", Args::new(), at(800.0, 600.0))
            .expect("open");
        frame(b, &mut docs, &mut e, &mut w, 1.0, &[i]);
        let [row, col] = ids.get();
        let (row, col) = (row.expect("row"), col.expect("column"));
        let c = docs.placed(col).map(|p| p.rect);
        assert_eq!(c.map(|r| (r.x, r.w)), Some((Lp(100.0), Lp(200.0))));
        assert_eq!(c.map(|r| r.h), Some(Lp(40.0)), "the column's height");
        assert_eq!(
            docs.placed(row).map(|p| p.rect.h),
            Some(Lp(40.0)),
            "the row's height"
        );
    })
    .unwrap();
}

// Proves: a column with steps has the blocks of the room that it is given, in the first frame and after each change of
// the place, and no frame is needed in between.
#[test]
fn a_room_shows_the_blocks_of_the_size_that_it_is_given() {
    saman::entry(|b| {
        let (_sb, mut e) = engine();
        let mut w = win("dark");
        let mut docs = Documents::new();
        docs.register("tile", |ui, _| {
            ui.room(&[420.0, 720.0], &[300.0], |ui, room| {
                ui.when(
                    move |r| room.get(r).0 == 0,
                    |ui| {
                        ui.label("narrow");
                    },
                );
                ui.when(
                    move |r| room.get(r).0 == 2,
                    |ui| {
                        ui.label("wide");
                    },
                );
                ui.when(
                    move |r| room.get(r).1 == 1,
                    |ui| {
                        ui.label("high");
                    },
                );
            })
            .width(Size::Fill(1.0))
            .height(Size::Fill(1.0));
            Ok(())
        });
        for (width, height, says) in [
            (800.0, 600.0, "wide high"),
            (720.0, 299.0, "wide"),
            (719.0, 300.0, "high"),
            (400.0, 300.0, "narrow high"),
        ] {
            let i = docs
                .open(&mut e, "tile", Args::new(), at(width, height))
                .expect("open");
            frame(b, &mut docs, &mut e, &mut w, 1.0, &[i]);
            let root = docs.root(i).expect("a root");
            assert_eq!(docs.text(&mut e, root), says, "at {width} by {height}");
            docs.close(&mut e, i);
        }
    })
    .unwrap();
}

#[test]
fn a_when_in_a_row_lays_its_blocks_along_the_row() {
    saman::entry(|b| {
        let (_sb, mut e) = engine();
        let mut w = win("dark");
        let ids = Rc::new(Cell::new([None::<BlockId>; 3]));
        let mut docs = Documents::new();
        let out = ids.clone();
        docs.register("row", move |ui, _| {
            let got = Rc::new(Cell::new([None::<BlockId>; 3]));
            let inner = got.clone();
            let first = ui.row(|ui| {
                let inner = inner.clone();
                ui.when(
                    |_| true,
                    move |ui| {
                        let a = ui.label("a").id();
                        let b = ui.label("b").id();
                        inner.set([None, Some(a), Some(b)]);
                    },
                );
            });
            let first = first.id();
            out.set([Some(first), got.get()[1], got.get()[2]]);
            Ok(())
        });
        let i = docs
            .open(&mut e, "row", Args::new(), at(800.0, 600.0))
            .expect("open");
        frame(b, &mut docs, &mut e, &mut w, 1.0, &[i]);
        let boxes = docs.boxes(docs.root(i).expect("a root"));
        let at_text = |t: &str| {
            boxes
                .iter()
                .find(|x| x.text == t)
                .map(|x| x.rect)
                .expect("placed")
        };
        let (a, b) = (at_text("a"), at_text("b"));
        assert_eq!(a.y, b.y, "one line");
        assert!(b.x.0 >= a.x.0 + a.w.0, "side by side: {a:?} {b:?}");
    })
    .unwrap();
}

/// The boxes of a document that shows BUILD's blocks, by their texts.
fn rects(build: impl Fn(&mut mynd::Ui) + 'static) -> std::collections::HashMap<String, LpRect> {
    saman::entry(|b| {
        let (_sb, mut e) = engine();
        let mut w = win("dark");
        let mut docs = Documents::new();
        docs.register("one", move |ui, _| {
            build(ui);
            Ok(())
        });
        let i = docs
            .open(&mut e, "one", Args::new(), at(800.0, 600.0))
            .expect("open");
        frame(b, &mut docs, &mut e, &mut w, 1.0, &[i]);
        docs.boxes(docs.root(i).expect("a root"))
            .into_iter()
            .map(|x| (x.text, x.rect))
            .collect()
    })
    .unwrap()
}

#[test]
fn a_when_in_a_column_takes_the_gap_of_the_column() {
    let at = rects(|ui| {
        ui.column(|ui| {
            ui.label("a").height(Lp(20.0));
            ui.when(
                |_| true,
                |ui| {
                    ui.label("b").height(Lp(20.0));
                    ui.label("c").height(Lp(20.0));
                },
            );
        })
        .gap(Lp(8.0));
    });
    assert_eq!(
        (at["a"].y, at["b"].y, at["c"].y),
        (Lp(0.0), Lp(28.0), Lp(56.0))
    );
}

#[test]
fn a_fill_inside_a_when_takes_the_room_of_the_row() {
    let at = rects(|ui| {
        ui.row(|ui| {
            ui.when(
                |_| true,
                |ui| {
                    ui.label("long").width(Size::Fill(1.0));
                    ui.label("end").width(Lp(20.0));
                },
            );
        })
        .width(Lp(200.0))
        .gap(Lp(8.0));
    });
    assert_eq!((at["long"].w, at["end"].x), (Lp(172.0), Lp(180.0)));
}

#[test]
fn each_in_a_row_lays_its_items_along_the_row_with_its_gap() {
    saman::entry(|b| {
        let (_sb, mut e) = engine();
        let mut w = win("dark");
        let (l, _) = files(&mut e, 2);
        let mut docs = Documents::new();
        docs.register("one", move |ui, _| {
            ui.row(|ui| {
                ui.each(l, |ui, _| {
                    ui.label("item").width(Lp(30.0));
                });
            })
            .gap(Lp(8.0));
            Ok(())
        });
        let i = docs
            .open(&mut e, "one", Args::new(), at(800.0, 600.0))
            .expect("open");
        frame(b, &mut docs, &mut e, &mut w, 1.0, &[i]);
        let xs: Vec<f32> = docs
            .boxes(docs.root(i).expect("a root"))
            .iter()
            .filter(|x| x.text == "item")
            .map(|x| x.rect.x.0)
            .collect();
        assert_eq!(xs, [0.0, 38.0]);
    })
    .unwrap();
}

#[test]
fn a_cut_text_gives_up_width_so_the_row_holds_it() {
    saman::entry(|b| {
        let (_sb, mut e) = engine();
        let mut w = win("dark");
        let mut docs = Documents::new();
        docs.register("cut", move |ui, _| {
            ui.row(|ui| {
                ui.label("a name far too long for a row of one hundred and twenty")
                    .cut();
                ui.spacer();
                ui.label("M").width(Lp(20.0));
            })
            .width(Lp(120.0));
            Ok(())
        });
        let i = docs
            .open(&mut e, "cut", Args::new(), at(800.0, 600.0))
            .expect("open");
        frame(b, &mut docs, &mut e, &mut w, 1.0, &[i]);
        let boxes = docs.boxes(docs.root(i).expect("a root"));
        let mark = boxes.iter().find(|x| x.text == "M").expect("the mark");
        let name = boxes
            .iter()
            .find(|x| x.text.starts_with("a name"))
            .expect("the name");
        assert!(name.rect.x.0 + name.rect.w.0 <= mark.rect.x.0);
        assert!(mark.rect.x.0 + mark.rect.w.0 <= 120.0, "the mark stays in");
    })
    .unwrap();
}

/// The tabs of a strip WIDE wide, each a name and its button: where the names and the buttons are.
fn tabs_at(
    b: &saman::Blocking,
    wide: f32,
    names: &'static [&'static str],
) -> Vec<(String, LpRect)> {
    let (_sb, mut e) = engine();
    let mut w = win("dark");
    let mut docs = Documents::new();
    docs.register("tabs", move |ui, _| {
        ui.row(|ui| {
            for name in names.iter().copied() {
                ui.column(|ui| {
                    ui.row(|ui| {
                        ui.label(name).cut();
                        ui.label("x").width(Lp(18.0));
                    });
                })
                .share(1.0 / names.len() as f32)
                .at_most(Lp(260.0));
            }
        })
        .gap(Lp(2.0));
        Ok(())
    });
    let i = docs
        .open(&mut e, "tabs", Args::new(), at(wide, 300.0))
        .expect("open");
    frame(b, &mut docs, &mut e, &mut w, 1.0, &[i]);
    let boxes = docs.boxes(docs.root(i).expect("a root"));
    let all = boxes.iter().map(|x| (x.text.clone(), x.rect));
    all.filter(|x| !x.0.is_empty()).collect()
}

#[test]
fn tabs_have_a_most_width_and_share_a_row_that_is_too_narrow() {
    const LONG: &str = "a name that is much too long for any tab that a person wants to see.rs";
    saman::entry(|b| {
        let right = |r: LpRect| r.x.0 + r.w.0;
        let all = tabs_at(b, 1000.0, &["a.rs", LONG]);
        let [a, ax, l, lx] = &all[..] else {
            panic!("two names and two buttons: {all:?}");
        };
        assert_eq!(a.1.x, Lp(0.0));
        assert_eq!(ax.1.x.0, a.1.w.0, "a short tab is as wide as its name");
        assert!((right(lx.1) - (right(ax.1) + 2.0 + 260.0)).abs() < 0.01);
        assert!(right(l.1) <= lx.1.x.0);

        // no tab goes, and no button
        let all = tabs_at(b, 300.0, &[LONG, "a.rs", LONG]);
        assert_eq!(all.len(), 6, "{all:?}");
        for pair in all.chunks(2) {
            assert_eq!(pair[1].1.w, Lp(18.0));
            assert!(pair[0].1.w.0 > 0.0 && right(pair[0].1) <= pair[1].1.x.0);
        }
        assert!(right(all[5].1) <= 300.01, "{all:?}");
    })
    .unwrap();
}

// Proves: a text that fills its row keeps its words when the text after it has only a share, and that one is cut; with
// room for both, both are whole.
#[test]
fn a_text_that_fills_keeps_its_words_beside_one_with_a_share() {
    const MORE: &str = "claude for the team that looks after the store";
    saman::entry(|b| {
        let row_at = |wide: f32| {
            let (_sb, mut e) = engine();
            let mut w = win("dark");
            let mut docs = Documents::new();
            docs.register("row", |ui, _| {
                ui.row(|ui| {
                    ui.row(|ui| {
                        ui.label("Claude").width(Size::Fill(1.0)).cut();
                    })
                    .width(Size::Fill(1.0));
                    ui.label(MORE).share(0.6);
                });
                Ok(())
            });
            let i = docs
                .open(&mut e, "row", Args::new(), at(wide, 300.0))
                .expect("open");
            frame(b, &mut docs, &mut e, &mut w, 1.0, &[i]);
            let boxes = docs.boxes(docs.root(i).expect("a root"));
            let of = |t: &str| boxes.iter().find(|x| x.text == t).expect("a text").rect.w.0;
            (of("Claude"), of(MORE))
        };
        let (name, whole) = row_at(1000.0);
        assert!((name + whole - 1000.0).abs() < 0.01, "{name} {whole}");
        let narrow = whole + 10.0;
        let (name, more) = row_at(narrow);
        assert!((more - narrow * 0.6).abs() < 0.01, "{more} of {narrow}");
        assert!((name - narrow * 0.4).abs() < 0.01, "{name} of {narrow}");
    })
    .unwrap();
}

#[test]
fn a_text_with_a_most_width_breaks_at_the_row_that_is_narrower() {
    const WORDS: &str =
        "If the file comes back, it opens here at the same place, and nothing of it is lost.";
    saman::entry(|b| {
        let words_at = |wide: f32| {
            let (_sb, mut e) = engine();
            let mut w = win("dark");
            let mut docs = Documents::new();
            docs.register("page", |ui, _| {
                ui.row(|ui| {
                    ui.column(|ui| {
                        ui.label(WORDS).wrap();
                    })
                    .at_most(Lp(260.0));
                });
                Ok(())
            });
            let i = docs
                .open(&mut e, "page", Args::new(), at(wide, 300.0))
                .expect("open");
            frame(b, &mut docs, &mut e, &mut w, 1.0, &[i]);
            let boxes = docs.boxes(docs.root(i).expect("a root"));
            let words = boxes.iter().find(|x| x.text == WORDS);
            words.expect("the words").rect
        };
        let (wide, thin) = (words_at(1000.0), words_at(120.0));
        assert!(wide.w.0 <= 260.01, "{wide:?}");
        assert!(thin.w.0 <= 120.01, "{thin:?}");
        assert!(thin.h.0 > wide.h.0, "more lines: {thin:?} {wide:?}");
    })
    .unwrap();
}

// Proves: code that wraps keeps its blanks (an indent is a part of a change that the user allows), and prose does not.
#[test]
fn code_that_wraps_keeps_its_blanks_and_prose_does_not() {
    saman::entry(|b| {
        let high = |style: mynd::Style| {
            let words = format!("a{}b", " ".repeat(60));
            let (_sb, mut e) = engine();
            let mut w = win("dark");
            let mut docs = Documents::new();
            let text = words.clone();
            docs.register("page", move |ui, _| {
                ui.label(&text)
                    .style(style)
                    .wrap()
                    .width(mynd::Size::Fill(1.0));
                Ok(())
            });
            let i = docs
                .open(&mut e, "page", Args::new(), at(200.0, 300.0))
                .expect("open");
            frame(b, &mut docs, &mut e, &mut w, 1.0, &[i]);
            let boxes = docs.boxes(docs.root(i).expect("a root"));
            let one = boxes.iter().find(|x| x.text == words);
            one.expect("the words").rect.h.0
        };
        let (code, prose) = (high(mynd::Style::SmallCode), high(mynd::Style::Label));
        assert!(
            code > 1.5 * prose,
            "two lines of code, one of prose: {code} {prose}"
        );
    })
    .unwrap();
}

// Proves: the second part of a row stands beside the name, and the others at the end. In a narrow row the one that may go
// is gone first, then the name is cut, and 60 px stay free.
#[test]
fn a_row_with_free_room_keeps_it_at_every_width() {
    saman::entry(|b| {
        let at_width = |wide: f32| {
            let (_sb, mut e) = engine();
            let mut w = win("dark");
            let mut docs = Documents::new();
            docs.register("head", |ui, _| {
                ui.row(|ui| {
                    ui.row(|ui| {
                        ui.label("a project with a name of many words")
                            .cut()
                            .at_most(Lp(160.0));
                        ui.label("v").width(Lp(14.0));
                    })
                    .tag("name");
                    ui.row(|_| {})
                        .width(Lp(26.0))
                        .height(Lp(26.0))
                        .tag("beside");
                    ui.label("2 agents").width(Lp(80.0)).drop_order(1);
                    ui.when(
                        |_| false,
                        |ui| {
                            ui.label("never");
                        },
                    );
                    ui.label("end").width(Lp(80.0));
                })
                .gap(Lp(10.0))
                .height(Lp(38.0))
                .centre()
                .free_room();
                Ok(())
            });
            let i = docs
                .open(&mut e, "head", Args::new(), at(wide, 38.0))
                .expect("open");
            frame(b, &mut docs, &mut e, &mut w, 1.0, &[i]);
            let root = docs.root(i).expect("a root");
            let rect = |tag: &str| {
                let block = docs.tagged(1, tag).first().copied().expect("the tag");
                docs.placed(block).expect("placed").rect
            };
            let (name, beside) = (rect("name"), rect("beside"));
            let boxes = docs.boxes(root);
            let part = |t: &str| boxes.iter().find(|x| x.text == t).map(|x| x.rect);
            let end = part("end").expect("the end");
            assert_eq!(end.x.0 + end.w.0, wide, "the end stays at the end");
            assert_eq!(beside.x.0, name.x.0 + name.w.0 + 10.0, "at {wide}");
            assert_eq!((beside.y.0, beside.w.0, beside.h.0), (6.0, 26.0, 26.0));
            let agents = part("2 agents");
            let next = agents.unwrap_or(end).x.0 - 10.0;
            assert!(next - (beside.x.0 + 26.0) >= 60.0, "at {wide}");
            (name.w.0, agents.map(|a| a.x.0))
        };
        // the name has its most width, and both parts at the end need 450 px
        assert_eq!(at_width(1440.0), (174.0, Some(1440.0 - 170.0)));
        assert_eq!(at_width(450.0), (174.0, Some(450.0 - 170.0)));
        assert_eq!(at_width(449.0), (174.0, None));
        assert_eq!(at_width(300.0), (300.0 - 90.0 - 10.0 - 26.0 - 60.0, None));
    })
    .unwrap();
}

/// The strip of the pictures in a pane WIDE wide: where its icon, its words and its buttons are, and its height.
fn strip_at(b: &saman::Blocking, wide: f32, name: &'static str) -> (Vec<(String, LpRect)>, f32) {
    strip_of(b, wide, move |ui| {
        ui.label("!").width(Lp(14.0));
        ui.row(|ui| {
            ui.label(name).share(0.45);
            ui.label("is different on");
            ui.label("feature/of-the-new-branch.").cut();
            ui.label("The unsaved text is from main.").drop_order(1);
        })
        .gap(Lp(4.0));
        for words in ["Compare", "Keep my text", "Show the file"] {
            ui.command_button("test.none").small().words(words);
        }
    })
}

/// [`strip_at`] for a strip of the PARTS.
fn strip_of(
    b: &saman::Blocking,
    wide: f32,
    parts: impl Fn(&mut mynd::Ui) + 'static,
) -> (Vec<(String, LpRect)>, f32) {
    let (all, high, _) = strip_drawn(b, wide, 1.0, parts);
    (all, high)
}

/// [`strip_of`] at the scale OUTPUT, and how many runs of text the frame drew.
fn strip_drawn(
    b: &saman::Blocking,
    wide: f32,
    output: f32,
    parts: impl Fn(&mut mynd::Ui) + 'static,
) -> (Vec<(String, LpRect)>, f32, usize) {
    let (_sb, mut e) = engine();
    let mut w = win("dark");
    let mut docs = Documents::new();
    let strip = slot();
    let out = strip.clone();
    docs.register("strip", move |ui, _| {
        let it = ui.strip(|ui| parts(ui));
        out.set(Some(it.id()));
        Ok(())
    });
    let i = docs
        .open(&mut e, "strip", Args::new(), at(wide, 300.0))
        .expect("open");
    let prims = common::content_prims(&frame(b, &mut docs, &mut e, &mut w, output, &[i]));
    let boxes = docs.boxes(docs.root(i).expect("a root"));
    let all = boxes.iter().map(|x| (x.text.clone(), x.rect));
    let high = docs.placed(strip.get().expect("a strip")).expect("placed");
    let is_text = |p: &&Prim| matches!(p, Prim::Text { .. });
    let runs = prims.iter().filter(is_text).count();
    (
        all.filter(|x| !x.0.is_empty()).collect(),
        high.rect.h.0,
        runs,
    )
}

/// Words of several lines have room over and under them in a strip, also where they stand beside all of it.
#[test]
fn the_words_of_a_strip_do_not_touch_its_edges() {
    saman::entry(|b| {
        let (all, high) = strip_of(b, 900.0, |ui| {
            ui.label("!").width(Lp(14.0));
            ui.rich(&[(mynd::Ink::Plain, "one\ntwo\nthree".to_owned())])
                .wrap();
        });
        let words = box_of(&all, "one").expect("the words");
        assert!(words.h.0 > 40.0, "three lines: {words:?}");
        assert_eq!((words.y.0, high), (6.0, words.h.0 + 12.0));
    })
    .unwrap();
}

/// A text that wraps is drawn in the lines that the layout gave it room for, at each scale: with none more, its last word
/// would lie over what is below.
#[test]
fn a_text_that_wraps_is_drawn_in_the_lines_of_the_layout_at_each_scale() {
    saman::entry(|b| {
        let names = [
            "gateway.rs",
            "main.rs",
            "a.rs",
            "reply_queue.rs",
            "Cargo.toml",
            "companion-window.rs",
        ];
        let warnings = [
            "The two texts cannot be joined. Your text would replace the whole file.",
            "It is not text now. Your text would replace the whole file.",
        ];
        let mut wrong = Vec::new();
        for output in [1.0, 1.25, 1.5, 1.75, 2.0] {
            for name in names {
                for warns in warnings {
                    // all on one line, the buttons below, and lines of its own
                    for wide in [1400.0, 760.0, 420.0, 300.0] {
                        let (all, _, runs) = strip_drawn(b, wide, output, move |ui| {
                            ui.label("!").width(Lp(14.0));
                            ui.row(|ui| {
                                ui.label(name);
                                ui.label("changed on disk.");
                            })
                            .gap(Lp(4.0));
                            ui.label(warns).wrap();
                            for words in ["See both", "Keep all of mine"] {
                                ui.command_button("test.none").small().words(words);
                            }
                        });
                        let of = |words: &str| box_of(&all, words).expect("a box");
                        let lines = (of(warns).h.0 / of(name).h.0).round() as usize;
                        // the mark, the name, the words after it and the two buttons are one run each
                        if runs != 5 + lines {
                            wrong.push(format!(
                                "{name} at {output}, {wide} wide: {} lines drawn, {lines} laid out",
                                runs.saturating_sub(5)
                            ));
                        }
                    }
                }
            }
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    })
    .unwrap();
}

/// The box of the text that starts with WORDS.
fn box_of(all: &[(String, LpRect)], words: &str) -> Option<LpRect> {
    all.iter().find(|x| x.0.starts_with(words)).map(|x| x.1)
}

#[test]
fn a_strip_is_one_line_while_all_of_it_fits_and_never_cuts_a_button() {
    saman::entry(|b| {
        let name = "gateway.rs";
        let right = |r: LpRect| r.x.0 + r.w.0;
        let (all, high) = strip_at(b, 1000.0, name);
        assert_eq!(high, 34.0);
        assert_eq!(box_of(&all, "!").map(|r| r.x), Some(Lp(12.0)));
        assert_eq!(box_of(&all, name).map(|r| r.x), Some(Lp(34.0)));
        let last = box_of(&all, "Show the file").expect("the last button");
        assert!((right(last) - 988.0).abs() < 0.01, "at the right: {last:?}");
        assert_eq!((last.y, last.h), (Lp(6.0), Lp(22.0)));
        assert!(box_of(&all, "The unsaved").is_some());

        // the buttons go below the words, which are whole
        let (all, high) = strip_at(b, 620.0, name);
        let words = box_of(&all, name).expect("the name");
        let first = box_of(&all, "Compare").expect("the first button");
        assert_eq!((first.x, words.y), (Lp(12.0), Lp(6.0)));
        assert_eq!(first.y.0, 6.0 + words.h.0 + 4.0);
        assert_eq!(high, first.y.0 + 22.0 + 6.0);
        assert!(box_of(&all, "The unsaved").is_some());

        // then the second sentence goes, and then the branch gives up width, not the short name
        let (all, _) = strip_at(b, 300.0, name);
        assert!(box_of(&all, "The unsaved").is_none());
        assert_eq!(box_of(&all, name).map(|r| r.w), Some(words.w));
        let branch = box_of(&all, "feature/").expect("the branch");
        assert!(right(branch) <= 288.01, "{branch:?}");
        let whole = ["Compare", "Keep my text", "Show the file"].map(|w| box_of(&all, w).expect(w));
        assert!(whole.iter().all(|r| right(*r) <= 288.0), "{whole:?}");

        // a button that has no room on the second line gets a third
        let (all, high) = strip_at(b, 180.0, name);
        let ys =
            ["Compare", "Keep my text", "Show the file"].map(|w| box_of(&all, w).expect(w).y.0);
        assert!(ys[2] > ys[0] && high == ys[2] + 28.0, "{ys:?} in {high}");
    })
    .unwrap();
}

#[test]
fn a_long_name_has_at_most_its_share_of_a_strip_that_is_too_narrow() {
    saman::entry(|b| {
        let name = "companion-window-header-and-footer-layout-for-split-groups.rs";
        let (all, _) = strip_at(b, 500.0, name);
        // 500 less the room at the ends, the icon and its gap
        let share = (500.0 - 24.0 - 22.0) * 0.45;
        let has = box_of(&all, "companion").expect("the name");
        assert!((has.w.0 - share).abs() < 0.01, "{has:?} of {share}");
        let (all, high) = strip_at(b, 1600.0, name);
        assert_eq!(high, 34.0);
        assert!(box_of(&all, "companion").expect("the name").w.0 > share);
    })
    .unwrap();
}

/// A sentence that warns of a choice is there in each width: on the one line, else on lines of its own, never cut.
#[test]
fn a_text_after_the_words_of_a_strip_gets_a_line_of_its_own_and_never_goes() {
    saman::entry(|b| {
        let warns = "The two texts cannot be joined. Your text would replace the whole file.";
        let at = |wide: f32| {
            let (all, high) = strip_of(b, wide, move |ui| {
                ui.label("!").width(Lp(14.0));
                ui.row(|ui| {
                    ui.label("gateway.rs").share(0.45);
                    ui.label("changed on disk.");
                })
                .gap(Lp(4.0));
                ui.label(warns).wrap();
                for words in ["See both", "Keep all of mine"] {
                    ui.command_button("test.none").small().words(words);
                }
            });
            let of =
                |words: &str| box_of(&all, words).unwrap_or_else(|| panic!("{words}: {all:?}"));
            (of("gateway.rs"), of("The two texts"), of("See both"), high)
        };
        let (name, warning, button, high) = at(1400.0);
        assert_eq!(high, 34.0);
        assert_eq!(warning.y, name.y);
        assert!(button.x.0 > warning.x.0 + warning.w.0);
        let (one, line) = (warning.x.0 + warning.w.0, warning.h.0);
        // the two sentences fit and the buttons do not: these go below, and the words stay on one line
        let (name, warning, button, high) = at(one + 12.5);
        assert_eq!((warning.y, warning.h.0), (name.y, line));
        assert_eq!(button.y.0, name.y.0 + name.h.0 + 4.0);
        assert_eq!(high, button.y.0 + 28.0);
        // one line of its own, then more, with the buttons below
        let own = one - warning.x.0 + name.x.0;
        for (wide, most) in [(own + 12.5, 1.0), (300.0, 3.0)] {
            let (name, warning, button, high) = at(wide);
            assert_eq!(warning.x, name.x, "{wide}");
            assert_eq!(warning.y.0, name.y.0 + name.h.0 + 4.0, "{wide}");
            let lines = (warning.h.0 / line).round();
            assert!(lines <= most && (most == 1.0 || lines > 1.0), "{warning:?}");
            assert!(warning.x.0 + warning.w.0 <= wide - 11.99, "{warning:?}");
            assert_eq!(button.y.0, warning.y.0 + warning.h.0 + 4.0, "{wide}");
            assert_eq!(high, button.y.0 + 28.0, "{wide}");
        }
    })
    .unwrap();
}
#[test]
fn a_change_inside_a_fixed_pane_lays_out_nothing_outside() {
    saman::entry(|b2| {
        let (_sb, mut e) = engine();
        let s = slab(&mut e);
        let n = e.state(s, 0u32);
        let mut w = win("dark");
        let ids = Rc::new(Cell::new([None::<BlockId>; 3]));
        let mut docs = Documents::new();
        let out = ids.clone();
        docs.register("panes", move |ui, _| {
            let mut got = [None; 3];
            ui.row(|ui| {
                got[0] = Some(
                    ui.card(mynd::Level::Raised, |ui| {
                        got[1] = Some(ui.text(move |r| format!("n = {}", n.get(r))).id());
                    })
                    .width(Lp(200.0))
                    .height(Lp(100.0))
                    .id(),
                );
                got[2] = Some(
                    ui.card(mynd::Level::Raised, |ui| {
                        ui.label("still");
                    })
                    .width(Lp(200.0))
                    .height(Lp(100.0))
                    .id(),
                );
            });
            out.set(got);
            Ok(())
        });
        let i = docs
            .open(&mut e, "panes", Args::new(), at(800.0, 600.0))
            .expect("open");
        frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]);
        let [_, text, other] = ids.get().map(|b| b.expect("a block"));
        let (t0, o0) = (docs.layouts_of(text), docs.layouts_of(other));
        assert!(t0 > 0, "the text was never laid out");
        e.write(Origin::User, |wr| n.set(wr, 7));
        frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]);
        assert!(
            docs.layouts_of(text) > t0,
            "the changed text was not laid out"
        );
        assert_eq!(
            docs.layouts_of(other),
            o0,
            "a pane outside the change was laid out"
        );
    })
    .unwrap();
}

#[test]
fn px_rounds_half_up_and_sums_from_rounded_parts() {
    saman::entry(|b2| {
        // through kvardi: each edge rounds half away from zero, a part's width is the difference of its edges
        let r = LpRect::new(Lp(0.5), Lp(1.5), Lp(1.0), Lp(1.0)).to_px(&Scale::default());
        assert_eq!((r.x, r.y, r.w, r.h), (1, 2, 1, 1));
        let (_sb, mut e) = engine();
        let mut w = win("dark");
        let ids = Rc::new(Cell::new([None::<BlockId>; 4]));
        let mut docs = Documents::new();
        let out = ids.clone();
        docs.register("parts", move |ui, _| {
            let mut got = [None; 4];
            got[0] = Some(
                ui.row(|ui| {
                    for g in got.iter_mut().skip(1) {
                        *g = Some(ui.label("x").width(Lp(10.5)).id());
                    }
                })
                .width(Size::Fit)
                .id(),
            );
            out.set(got);
            Ok(())
        });
        let i = docs
            .open(&mut e, "parts", Args::new(), at(400.0, 100.0))
            .expect("open");
        frame(b2, &mut docs, &mut e, &mut w, 1.5, &[i]);
        let s = common::scale(1.5);
        let px: Vec<glitnir::geom::Rect> = ids
            .get()
            .map(|b| {
                docs.placed(b.expect("a block"))
                    .expect("placed")
                    .rect
                    .to_px(&s)
            })
            .to_vec();
        // 10.5 lp at 1.5 is 15.75 px: the edges are 0, 16, 32 (31.5 rounds up), 47
        assert_eq!(px[1].x, 0);
        assert_eq!(px[2].x, 16);
        assert_eq!(px[3].x, 32);
        assert_eq!(px[1].w + px[2].w + px[3].w, px[0].w);
        assert_eq!(Px(px[0].w), Lp(31.5).to_px(&s));
    })
    .unwrap();
}

/// A list of N files in a 400 by 600 pane; the list block's id goes into the slot.
fn list_doc(docs: &mut Documents, tall: Option<tafl::State<bool>>) -> Rc<Cell<Option<BlockId>>> {
    let out = slot();
    let o = out.clone();
    docs.register("list", move |ui, a| {
        let l = a.list::<File>(0)?;
        let b = ui
            .list(l, move |ui, f| {
                ui.column(|ui| {
                    ui.text(move |r| f.name(r).to_string());
                    if let Some(tall) = tall {
                        ui.when(
                            move |r| tall.get(r),
                            |ui| {
                                ui.label("more");
                            },
                        );
                    }
                });
            })
            .height(Size::Fill(1.0))
            .id();
        o.set(Some(b));
        Ok(())
    });
    out
}

#[test]
fn inserts_above_the_anchor_keep_it_still() {
    saman::entry(|b2| {
        let (_sb, mut e) = engine();
        let mut w = win("dark");
        let (l, objs) = files(&mut e, 1000);
        let mut docs = Documents::new();
        let list = list_doc(&mut docs, None);
        let i = docs
            .open(&mut e, "list", Args::new().with_list(l), at(400.0, 600.0))
            .expect("open");
        let b = list.get().expect("the list");
        let k = objs[500].key();
        docs.scroll_to(
            b,
            Anchor {
                key: k,
                offset: Lp(100.0),
            },
        );
        frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]);
        let y0 = docs
            .item_block(b, k)
            .and_then(|x| docs.placed(x))
            .map(|p| p.rect.y);
        assert!(y0.is_some(), "the anchor's row was not placed");
        e.write(Origin::Model, |wr| {
            let items = (0..100)
                .map(|n| {
                    wr.insert(File {
                        name: Arc::from(format!("new-{n}.rs")),
                        dir: Arc::from("src"),
                    })
                    .model_ref()
                })
                .collect();
            l.splice(wr, Splice::Insert { after: None, items });
        });
        frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]);
        let y1 = docs
            .item_block(b, k)
            .and_then(|x| docs.placed(x))
            .map(|p| p.rect.y);
        assert_eq!(y1, y0, "100 inserts above moved the anchor's row");
        assert_eq!(docs.anchor(b).map(|a| a.key), Some(k));
    })
    .unwrap();
}

#[test]
fn remeasure_keeps_the_anchor_fixed() {
    saman::entry(|b2| {
        let (_sb, mut e) = engine();
        let s = slab(&mut e);
        let tall = e.state(s, false);
        let mut w = win("dark");
        let (l, objs) = files(&mut e, 1000);
        let mut docs = Documents::new();
        let list = list_doc(&mut docs, Some(tall));
        let i = docs
            .open(&mut e, "list", Args::new().with_list(l), at(400.0, 600.0))
            .expect("open");
        let b = list.get().expect("the list");
        let k = objs[500].key();
        docs.scroll_to(
            b,
            Anchor {
                key: k,
                offset: Lp(100.0),
            },
        );
        frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]);
        let place = |docs: &Documents, k| {
            docs.item_block(b, k)
                .and_then(|x| docs.placed(x))
                .map(|p| p.rect)
        };
        let (a0, above0) = (place(&docs, k), place(&docs, objs[499].key()));
        assert!(a0.is_some() && above0.is_some(), "the rows were not placed");
        e.write(Origin::User, |wr| tall.set(wr, true));
        frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]);
        let (a1, above1) = (place(&docs, k), place(&docs, objs[499].key()));
        assert_eq!(
            a1.map(|r| r.y),
            a0.map(|r| r.y),
            "re-measuring moved the anchor's row"
        );
        assert!(
            above1.map(|r| r.h) > above0.map(|r| r.h),
            "the row above did not grow: {above0:?} {above1:?}"
        );
    })
    .unwrap();
}

#[test]
fn the_measure_cache_keys_on_version_width_and_scale() {
    saman::entry(|b| {
        let (_sb, mut e) = engine();
        let mut w = win("dark");
        let mut docs = Documents::new();
        docs.register("para", |ui, _| {
            ui.label("A paragraph of text to measure.");
            Ok(())
        });
        let i = docs
            .open(&mut e, "para", Args::new(), at(400.0, 100.0))
            .expect("open");
        frame(b, &mut docs, &mut e, &mut w, 1.0, &[i]);
        let m0 = docs.counters().measures;
        assert!(m0 > 0, "nothing was measured");
        frame(b, &mut docs, &mut e, &mut w, 1.0, &[i]);
        assert_eq!(
            docs.counters().measures,
            m0,
            "the same text, width and scale measured again"
        );
        frame(b, &mut docs, &mut e, &mut w, 2.0, &[i]);
        assert!(
            docs.counters().measures > m0,
            "a new scale was not measured"
        );
    })
    .unwrap();
}

#[test]
fn a_column_with_centre_puts_its_blocks_in_the_middle() {
    let at = rects(|ui| {
        ui.column(|ui| {
            ui.label("a").height(Lp(20.0)).width(Lp(100.0));
            ui.label("b").height(Lp(20.0)).width(Lp(60.0));
        })
        .width(Lp(400.0))
        .height(Lp(100.0))
        .centre();
    });
    assert_eq!(
        (at["a"].x, at["a"].y, at["b"].x, at["b"].y),
        (Lp(150.0), Lp(30.0), Lp(170.0), Lp(50.0))
    );
}

#[test]
fn a_wheel_at_the_end_of_a_list_moves_nothing() {
    saman::entry(|b2| {
        let (_sb, mut e) = engine();
        let mut w = win("dark");
        let (l, _) = files(&mut e, 1000);
        let mut docs = Documents::new();
        list_doc(&mut docs, None);
        let i = docs
            .open(&mut e, "list", Args::new().with_list(l), at(400.0, 600.0))
            .expect("open");
        let at = (Lp(10.0), Lp(10.0));
        frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]);
        assert!(docs.wheel(&mut e, 1, at, Wheel::Px(1.0e7)), "to the end");
        frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]);
        assert!(!docs.wheel(&mut e, 1, at, Wheel::Px(100.0)), "past the end");
    })
    .unwrap();
}

#[test]
fn a_list_given_no_height_does_not_move_under_the_wheel() {
    saman::entry(|b2| {
        let (_sb, mut e) = engine();
        let mut w = win("dark");
        let (l, _) = files(&mut e, 40);
        let mut docs = Documents::new();
        docs.register("whole", |ui, a| {
            let l = a.list::<File>(0)?;
            ui.list(l, |ui, f| {
                ui.text(move |r| f.name(r).to_string());
            });
            Ok(())
        });
        let i = docs
            .open(&mut e, "whole", Args::new().with_list(l), at(400.0, 600.0))
            .expect("open");
        frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]);
        let at = (Lp(10.0), Lp(10.0));
        assert!(!docs.wheel(&mut e, 1, at, Wheel::Px(100.0)));
    })
    .unwrap();
}
