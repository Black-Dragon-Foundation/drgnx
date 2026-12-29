//! Display items and damage (`mynd`'s frame): a change damages its item's old and new bounds only, an equal re-run
//! damages nothing, a hide and a show in one frame cancel, a shadow's reach is in the damage; the bar fit and the
//! ellipsis cut that tracks use.
//! test-pattern: run a frame, change one thing, run the next, and read the content layer's damage.

use crate::common;

use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;

use common::{at, content_damage, content_prims, engine, files, frame, scale, win};
use glitnir::geom::Rect;
use glitnir::layer::{LayerCommit, LayerKind};
use kvardi::{Lp, Px};
use mynd::layout::bar::{Center, Cut, Cutting, Fit, Placed, Seg, Spec, fit};
use mynd::{Args, BlockId, Documents, Level, Size};
use tafl::{InstanceKey, Origin};
use unicode_segmentation::UnicodeSegmentation;

fn slab(e: &mut tafl::Engine) -> tafl::SlabId {
    e.slab(InstanceKey {
        doc: "test".into(),
        path: Vec::<u32>::new().into(),
    })
}

/// The smallest rectangle holding RS.
fn extent(rs: &[Rect]) -> Rect {
    rs.iter().fold(Rect::default(), |a, r| a.bounds(r))
}

#[test]
fn a_keystroke_damages_one_row() {
    saman::entry(|b2| {
        let (_sb, mut e) = engine();
        let mut w = win("dark");
        let (l, objs) = files(&mut e, 10_000);
        let list = Rc::new(Cell::new(None::<BlockId>));
        let mut docs = Documents::new();
        let out = list.clone();
        docs.register("list", move |ui, a| {
            let l = a.list::<common::File>(0)?;
            let b = ui
                .list(l, |ui, f| {
                    ui.text(move |r| f.name(r).to_string());
                })
                .height(Size::Fill(1.0))
                .id();
            out.set(Some(b));
            Ok(())
        });
        let i = docs
            .open(&mut e, "list", Args::new().with_list(l), at(400.0, 600.0))
            .expect("open");
        let first = frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]);
        assert!(
            !content_damage(&first).is_empty(),
            "the first frame drew nothing"
        );
        let b = list.get().expect("the list");
        let row = docs
            .item_block(b, objs[3].key())
            .and_then(|x| docs.placed(x))
            .expect("row 3 is placed")
            .rect
            .to_px(&scale(1.0));
        e.write(Origin::User, |wr| {
            objs[3].update(wr, |f| f.name = Arc::from("file-3.rsx"));
        });
        let next = frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]);
        assert_eq!(content_damage(&next), vec![row]);
    })
    .unwrap();
}

#[test]
fn item_ids_are_stable_across_reruns() {
    saman::entry(|b| {
        let (_sb, mut e) = engine();
        let s = slab(&mut e);
        let n = e.state(s, 0u32);
        let mut w = win("dark");
        let mut docs = Documents::new();
        docs.register("parity", move |ui, _| {
            ui.card(Level::Raised, |ui| {
                ui.text(move |r| if n.get(r) % 2 == 0 { "even" } else { "odd" }.to_string());
            })
            .width(Lp(200.0))
            .height(Lp(80.0));
            Ok(())
        });
        let i = docs
            .open(&mut e, "parity", Args::new(), at(400.0, 300.0))
            .expect("open");
        let first = frame(b, &mut docs, &mut e, &mut w, 1.0, &[i]);
        let ids0: Vec<u64> = content_prims(&first).iter().map(|p| p.id()).collect();
        assert!(!ids0.is_empty(), "the frame has no items");
        e.write(Origin::User, |wr| n.set(wr, 2));
        let next = frame(b, &mut docs, &mut e, &mut w, 1.0, &[i]);
        assert_eq!(
            content_damage(&next),
            Vec::<Rect>::new(),
            "an equal re-run damaged"
        );
        let ids1: Vec<u64> = content_prims(&next).iter().map(|p| p.id()).collect();
        assert!(
            ids1.is_empty() || ids1 == ids0,
            "the ids changed: {ids0:?} {ids1:?}"
        );
    })
    .unwrap();
}

#[test]
fn a_hide_and_a_show_in_one_frame_cancel() {
    saman::entry(|b| {
        let (_sb, mut e) = engine();
        let s = slab(&mut e);
        let show = e.state(s, true);
        let mut w = win("dark");
        let mut docs = Documents::new();
        docs.register("blink", move |ui, _| {
            ui.when(
                move |r| show.get(r),
                |ui| {
                    ui.label("here");
                },
            );
            Ok(())
        });
        let i = docs
            .open(&mut e, "blink", Args::new(), at(400.0, 300.0))
            .expect("open");
        let first = frame(b, &mut docs, &mut e, &mut w, 1.0, &[i]);
        assert!(
            !content_damage(&first).is_empty(),
            "the first frame drew nothing"
        );
        e.write(Origin::User, |wr| show.set(wr, false));
        e.write(Origin::User, |wr| show.set(wr, true));
        let next = frame(b, &mut docs, &mut e, &mut w, 1.0, &[i]);
        assert_eq!(content_damage(&next), Vec::<Rect>::new());
    })
    .unwrap();
}

#[test]
fn a_shadows_extent_is_in_the_damage() {
    saman::entry(|b2| {
        let (_sb, mut e) = engine();
        let s = slab(&mut e);
        let show = e.state(s, false);
        let card = Rc::new(Cell::new(None::<BlockId>));
        let mut w = win("dark");
        let mut docs = Documents::new();
        let out = card.clone();
        docs.register("pop", move |ui, _| {
            ui.label("top");
            let out = out.clone();
            ui.when(
                move |r| show.get(r),
                move |ui| {
                    let c = ui
                        .card(Level::Raised, |ui| {
                            ui.label("card");
                        })
                        .width(Lp(120.0))
                        .height(Lp(60.0))
                        .id();
                    out.set(Some(c));
                },
            );
            Ok(())
        });
        let i = docs
            .open(&mut e, "pop", Args::new(), at(400.0, 300.0))
            .expect("open");
        frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]);
        e.write(Origin::User, |wr| show.set(wr, true));
        let next = frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]);
        let c = card
            .get()
            .and_then(|b| docs.placed(b))
            .expect("the card is placed")
            .rect
            .to_px(&scale(1.0));
        let d = extent(&content_damage(&next));
        // the card's shadow falls below it: its reach is damaged, not just the card
        assert!(
            d.contains(Px(c.x), Px(c.y + c.h + 1)),
            "{d:?} misses below {c:?}"
        );
        assert!(
            d.h > c.h && d.w > c.w,
            "{d:?} is no bigger than the card {c:?}"
        );
    })
    .unwrap();
}

#[test]
fn an_overlay_card_is_a_floating_layer_of_its_own() {
    saman::entry(|b| {
        let (_sb, mut e) = engine();
        let s = slab(&mut e);
        let n = e.state(s, 0u32);
        let mut w = win("dark");
        let mut docs = Documents::new();
        docs.register("float", move |ui, _| {
            ui.text(move |r| format!("count {}", n.get(r)));
            ui.card(Level::Overlay, |ui| {
                ui.label("palette");
            })
            .width(Lp(160.0))
            .height(Lp(80.0));
            Ok(())
        });
        let i = docs
            .open(&mut e, "float", Args::new(), at(400.0, 300.0))
            .expect("open");
        let first = frame(b, &mut docs, &mut e, &mut w, 1.0, &[i]);
        let floating = |c: &[LayerCommit]| -> Vec<LayerCommit> {
            c.iter()
                .filter(|l| l.kind == LayerKind::Floating)
                .cloned()
                .collect()
        };
        let f0 = floating(&first);
        assert_eq!(f0.len(), 1, "the overlay card has no layer of its own");
        let card_ids: Vec<u64> = f0[0]
            .scene
            .iter()
            .flat_map(|s| s.layers.iter().flat_map(|l| l.prims.iter().map(|p| p.id())))
            .collect();
        assert!(!card_ids.is_empty(), "the floating layer draws nothing");
        assert!(
            content_prims(&first)
                .iter()
                .all(|p| !card_ids.contains(&p.id())),
            "the card is drawn into the content layer too"
        );
        e.write(Origin::User, |wr| n.set(wr, 1));
        let next = frame(b, &mut docs, &mut e, &mut w, 1.0, &[i]);
        assert!(
            !content_damage(&next).is_empty(),
            "the text did not damage its layer"
        );
        let f1 = floating(&next);
        assert_eq!(f1.len(), 1);
        assert_eq!(f1[0].id, f0[0].id, "the card's layer is the same layer");
        assert!(
            f1[0].damage.is_empty(),
            "a change under the card damaged the card's layer"
        );
    })
    .unwrap();
}

fn seg(drop: Option<i64>, width: i64) -> Seg {
    Seg {
        drop,
        width,
        cut: None,
    }
}

/// A status bar in pixels: the branch (cuttable: 12 px of room, eleven 8 px characters) and problems on the left; lsp
/// (dropped third), the position (never in the drop order) and eol (dropped first) on the right. 270 px whole.
fn pixels(width: i64) -> Spec {
    Spec {
        width,
        pad: 8,
        space: 4,
        left_sep: 2,
        right_sep: 2,
        ellipsis: 6,
        cut_min: 56,
        columns: false,
        left: vec![
            Seg {
                drop: None,
                width: 100,
                cut: Some(Cut {
                    extra: 12,
                    chars: vec![8; 11],
                }),
            },
            seg(None, 30),
        ],
        right: vec![seg(Some(3), 40), seg(None, 50), seg(Some(0), 20)],
        center: None,
    }
}

/// A terminal's bar: a 20-column branch alone, the ellipsis ELLIPSIS columns wide.
fn columns(width: i64, ellipsis: i64) -> Spec {
    Spec {
        width,
        pad: 1,
        space: 1,
        left_sep: 3,
        right_sep: 2,
        ellipsis,
        cut_min: 14,
        columns: true,
        left: vec![Seg {
            drop: None,
            width: 20,
            cut: Some(Cut {
                extra: 0,
                chars: vec![1; 20],
            }),
        }],
        right: vec![],
        center: None,
    }
}

/// A title row: the mark and the branch on the left (60 + 40), the controls on the right (90), a search box of 200
/// centred as if the right held 150, 10 apart from either side at least.
fn title_row(width: i64) -> Spec {
    Spec {
        width,
        pad: 0,
        space: 0,
        left_sep: 0,
        right_sep: 0,
        ellipsis: 0,
        cut_min: 0,
        columns: false,
        left: vec![seg(None, 60), seg(None, 40)],
        right: vec![seg(None, 90)],
        center: Some(Center {
            width: 200,
            gap: 10,
            room: 150,
        }),
    }
}

fn cut(keep: usize, ellipsis: bool, width: i64) -> Option<Cutting> {
    Some(Cutting {
        index: 0,
        keep,
        ellipsis,
        width,
    })
}

#[test]
fn the_cuttable_segment_is_cut_after_the_drop_order() {
    // (the case, the spec, what the fit keeps: left, right, the cut, the right run's width, the centre)
    type Case = (&'static str, Spec, Fit);
    let fit_of = |left: Vec<usize>, right: Vec<usize>, cut, right_width, center| Fit {
        left,
        right,
        cut,
        right_width,
        center,
    };
    let narrow_pixel = Spec {
        width: 10,
        pad: 0,
        space: 4,
        left_sep: 2,
        right_sep: 2,
        ellipsis: 6,
        cut_min: 56,
        columns: false,
        left: vec![Seg {
            drop: None,
            width: 30,
            cut: Some(Cut {
                extra: 12,
                chars: vec![9, 9],
            }),
        }],
        right: vec![],
        center: None,
    };
    let cases: Vec<Case> = vec![
        (
            "a bar that fits keeps everything",
            pixels(270),
            fit_of(vec![0, 1], vec![0, 1, 2], None, 114, None),
        ),
        (
            "the drop order goes first and stops once it fits",
            pixels(250),
            fit_of(vec![0, 1], vec![0, 1], None, 92, None),
        ),
        (
            "the branch is cut before another segment goes for it",
            pixels(200),
            fit_of(vec![0, 1], vec![1], cut(9, true, 90), 50, None),
        ),
        (
            "past the short branch the right run goes last first",
            pixels(120),
            fit_of(vec![0, 1], vec![], cut(4, true, 50), 0, None),
        ),
        (
            "then the left run goes and last the branch is cut to fit",
            pixels(60),
            fit_of(vec![0], vec![], cut(3, true, 42), 0, None),
        ),
        (
            "columns cut with the ellipsis while it fits",
            columns(10, 1),
            fit_of(vec![0], vec![], cut(7, true, 8), 0, None),
        ),
        (
            "columns cut without the ellipsis after",
            columns(4, 3),
            fit_of(vec![0], vec![], cut(2, false, 2), 0, None),
        ),
        (
            "a pixel cut that keeps no character is empty",
            narrow_pixel,
            fit_of(vec![0], vec![], cut(0, false, 0), 0, None),
        ),
        (
            "a centred segment sits between the runs",
            title_row(800),
            fit_of(
                vec![0, 1],
                vec![0],
                None,
                90,
                Some(Placed {
                    kept: true,
                    before: 175,
                    after: 235,
                }),
            ),
        ),
        (
            "a centred segment goes when it would touch them",
            title_row(400),
            fit_of(
                vec![0, 1],
                vec![0],
                None,
                90,
                Some(Placed {
                    kept: false,
                    before: 210,
                    after: 0,
                }),
            ),
        ),
    ];
    for (name, spec, want) in cases {
        assert_eq!(fit(&spec), want, "{name}");
    }
}

#[test]
fn an_ellipsis_cuts_between_grapheme_clusters() {
    saman::entry(|b| {
        let w = win("dark");
        let s = scale(1.0);
        // twenty decomposed "é" (e and a combining acute): a cut between the e and its accent splits a cluster
        let text = "e\u{301}".repeat(20);
        let whole = stafr::advance(b, &w.fonts, stafr::Role::Ui, &text, None, &s);
        let room = (whole / 2.0).round() as i32;
        let out = mynd::layout::text::ellipsize(b, &w.fonts, stafr::Role::Ui, &text, room, &s);
        assert!(
            out.ends_with(mynd::layout::text::ELLIPSIS),
            "{out:?} has no ellipsis"
        );
        let kept = out.trim_end_matches(mynd::layout::text::ELLIPSIS);
        assert!(!kept.is_empty(), "nothing was kept");
        assert!(
            kept.graphemes(true).all(|g| g == "e\u{301}"),
            "{kept:?} splits a cluster"
        );
        let drawn = stafr::advance(b, &w.fonts, stafr::Role::Ui, &out, None, &s);
        assert!(drawn <= room as f32, "{drawn} px is wider than {room}");
    })
    .unwrap();
}
