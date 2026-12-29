//! A text that a view shows as two texts in one (`Documents::show_picture`).
//! test-pattern: a file in the sandbox's HOME in a view with line numbers; show a picture, run a frame, and read the lines
//! with a ground, the marks on the scroll bar and what was drawn.

use crate::common;
use crate::view::{document, editor, line_h};

use common::{content_prims, engine, frame, win};
use glitnir::prim::Prim;
use kvardi::Lp;
use mot::Token;
use mynd::Documents;
use skjal::history::{Kind, Picture};

// Proves: each line that goes or comes has its ground, over the width of the view, and a mark on the scroll bar for each
// place; high contrast has its own two grounds.
#[test]
fn a_picture_has_a_ground_on_each_line_that_differs_and_a_mark_for_each_place() {
    saman::entry(|b| {
        for (theme, out, new) in [
            ("dark", Token::ErrorTint, Token::OkTint),
            ("high-contrast", Token::DelBg, Token::AddBg),
        ] {
            let (sb, mut e) = engine();
            let mut w = win(theme);
            let mut docs = Documents::new();
            // so many lines that the view scrolls: a text that fits has no bar
            let rest = "same\n".repeat(100);
            let was = format!("one\nTWO\nthree\nfour\n{rest}");
            let picture = Picture::of(format!("one\ntwo\nthree\n{rest}"), was);
            let both = format!("one\ntwo\nTWO\nthree\nfour\n{rest}");
            assert_eq!(picture.text, both);
            let doc = docs.open_text(document(b, &sb, "a.txt", &picture.text));
            let (i, v) = editor(&mut docs, &mut e, doc, 800.0, 600.0, |ui, v| {
                ui.view(v).line_numbers().width(Lp(800.0)).height(Lp(600.0));
            });
            docs.show_picture(&mut e, v, &picture, "before");
            let commits = frame(b, &mut docs, &mut e, &mut w, 1.0, &[i]);
            let block = docs.find(docs.root(i).expect("the root"), "view")[0];
            let (lines, marks) = docs.picture_lines(block);
            let kinds: Vec<(usize, Kind)> = lines.iter().map(|(l, kind, _)| (*l, *kind)).collect();
            assert_eq!(kinds, [(1, Kind::Out), (2, Kind::In), (4, Kind::In)]);
            assert!(lines.iter().all(|(.., r)| r.w.0 >= 780.0), "{lines:?}");
            assert_eq!(marks.len(), 2, "{theme}");
            let prims = content_prims(&commits);
            for ground in [out, new] {
                let argb = w.theme.colour(ground).to_argb();
                let has = |p: &Prim| matches!(p, Prim::Quad { fill, .. } if *fill == argb);
                assert!(prims.iter().any(has), "{theme}: no {ground:?}");
            }
            // where a question can stand: under the lines of its place, and nowhere while they are out of sight
            let high = line_h(b, &w) as f32;
            let place = docs.lines_place(v, &(1..3)).expect("a place");
            assert_eq!((place.y.0, place.h.0), (high, 2.0 * high));
        }
    })
    .unwrap();
}
