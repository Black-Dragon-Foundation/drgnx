//! The kit's parts: their sizes, what the pointer does to them and what a disabled one does.
//! test-pattern: open a document of kit parts, run a frame, read the boxes.

use crate::common;

use common::{at, content_prims, engine, frame, win};
use glitnir::prim::Prim;
use kvardi::Lp;
use mynd::kit::{Tone, size};
use mynd::{Args, BoxFact, Documents};

/// The boxes of a document that shows BUILD's parts.
fn boxes(build: impl Fn(&mut mynd::Ui) + 'static) -> Vec<BoxFact> {
    saman::entry(|b| {
        let (_sb, mut e) = engine();
        let mut w = win("dark");
        let mut docs = Documents::new();
        docs.register("one", move |ui, _| {
            build(ui);
            Ok(())
        });
        let i = docs
            .open(&mut e, "one", Args::new(), at(400.0, 600.0))
            .expect("open");
        frame(b, &mut docs, &mut e, &mut w, 1.0, &[i]);
        docs.boxes(docs.root(i).expect("a root"))
    })
    .unwrap()
}

fn text<'a>(all: &'a [BoxFact], t: &str) -> &'a BoxFact {
    all.iter()
        .find(|x| x.text == t)
        .unwrap_or_else(|| panic!("no {t}"))
}

/// The heights of the boxes of kind "row", in order.
fn rows(all: &[BoxFact]) -> Vec<f32> {
    all.iter()
        .filter(|x| x.kind == "row")
        .map(|x| x.rect.h.0)
        .collect()
}

#[test]
fn the_rows_and_heads_of_the_kit_have_the_sizes_of_the_table() {
    let all = boxes(|ui| {
        ui.tree_row(|ui| {
            ui.label("t");
        });
        ui.list_row(|ui| {
            ui.label("l");
        });
        ui.menu_row(|ui| {
            ui.label("m");
        });
        ui.pane_head(|ui| {
            ui.label("h");
        });
        ui.section_title("s");
    });
    assert_eq!(
        rows(&all),
        [
            size::TREE_ROW,
            size::LIST_ROW,
            size::MENU_ROW,
            size::HEAD,
            size::SECTION
        ]
    );
}

#[test]
fn a_tree_row_indents_its_depth_and_keeps_the_chevrons_column_of_a_file() {
    let all = boxes(|ui| {
        for (depth, open, name) in [(0, 1, "dir"), (0, 0, "file"), (1, 0, "deep")] {
            ui.tree_row(move |ui| {
                ui.tree_indent(move |_| depth);
                ui.tree_chevron(move |_| open);
                ui.label(name);
            });
        }
    });
    let x = |t: &str| text(&all, t).rect.x.0;
    assert_eq!(x("dir"), x("file"));
    assert_eq!(x("deep") - x("file"), size::INDENT);
    assert_eq!(x("dir"), size::TREE_PAD + size::CHEVRON + size::TREE_GAP);
}

#[test]
fn a_notice_wraps_its_text_and_grows() {
    let all = boxes(|ui| {
        ui.notice("info", Tone::Info, |_| "a long reason ".repeat(12));
    });
    let t = text(&all, &"a long reason ".repeat(12));
    assert!(t.rect.h.0 > 20.0, "one line: {:?}", t.rect);
}

#[test]
fn the_pointer_over_a_row_marks_it_and_a_disabled_one_runs_nothing() {
    saman::entry(|b| {
        let (_sb, mut e) = engine();
        let mut w = win("dark");
        let mut docs = Documents::new();
        docs.register("one", |ui, _| {
            ui.list_row(|ui| {
                ui.label("on");
            })
            .press("a.run", None);
            ui.list_row(|ui| {
                ui.label("off");
            })
            .press("a.run", None)
            .disabled();
            Ok(())
        });
        let i = docs
            .open(&mut e, "one", Args::new(), at(400.0, 600.0))
            .expect("open");
        frame(b, &mut docs, &mut e, &mut w, 1.0, &[i]);
        let on = (Lp(50.0), Lp(size::LIST_ROW / 2.0));
        let off = (Lp(50.0), Lp(size::LIST_ROW * 1.5));
        assert!(docs.hover(1, Some(on)), "the pointer came onto a row");
        assert!(!docs.hover(1, Some(on)), "nothing changed");
        assert!(docs.hover(1, None), "the pointer left");
        assert!(docs.press_at(1, on).is_some());
        assert!(docs.press_at(1, off).is_none());
    })
    .unwrap();
}

#[test]
fn a_cut_text_ends_in_an_ellipsis_only_when_it_does_not_fit() {
    const LONG: &str = "a_name_far_too_long_for_a_row_of_a_hundred_pixels.rs";
    const SHORT: [&str; 6] = ["assets", "docs", "src", "lib.rs", "main.rs", "README.md"];
    saman::entry(|b| {
        let (_sb, mut e) = engine();
        let mut w = win("dark");
        let mut docs = Documents::new();
        docs.register("one", |ui, _| {
            ui.row(|ui| {
                ui.label(LONG).cut();
            })
            .width(Lp(100.0));
            for name in SHORT {
                ui.row(|ui| {
                    ui.label(name).cut();
                });
            }
            Ok(())
        });
        let i = docs
            .open(&mut e, "one", Args::new(), at(400.0, 600.0))
            .expect("open");
        let prims = content_prims(&frame(b, &mut docs, &mut e, &mut w, 1.0, &[i]));
        let drawn: Vec<usize> = prims
            .iter()
            .filter_map(|p| match p {
                Prim::Text { run, .. } => Some(run.glyphs.len()),
                _ => None,
            })
            .collect();
        assert!(drawn[0] < LONG.len(), "cut by the clip: {drawn:?}");
        // a short name is whole: one glyph for each of its letters
        assert_eq!(drawn[1..], SHORT.map(str::len), "a name that fits is cut");
    })
    .unwrap();
}
