//! A text that a view shows at its cursors before it is in the document (`Documents::show_preview`): it is drawn, and
//! nothing else has it.
//! test-pattern: a file in the sandbox's HOME in a view with line numbers; show a preview, run a frame, and read the rows
//! the view drew, the document and the counters.

use crate::common;
use crate::view::{a_turn, document, editor, line_h, lines, text_of, text_runs};

use std::sync::Arc;

use common::{engine, frame, win};
use kvardi::Lp;
use mynd::view::ViewModel;
use mynd::{BlockId, Documents, InstanceId, Obj};
use skra::{DocId, WriterId};
use tafl::Engine;
use vefr::Edit;

const OTHER: WriterId = WriterId([2; 16]);

/// The view blocks of instance I, in their order.
fn blocks(docs: &Documents, i: InstanceId) -> Vec<BlockId> {
    docs.find(docs.root(i).expect("the root"), "view")
}

/// The text of the rows that view block B drew.
fn rows(docs: &Documents, b: BlockId) -> Vec<String> {
    let rows = docs.view_rows(b).into_iter();
    rows.map(|(_, text, _)| text).collect()
}

/// A file of TEXT in a view with line numbers, 800 by 600, with the user's cursors at CURSORS (line, column), drawn once.
fn opened(
    b: &saman::Blocking,
    sb: &raun::Sandbox,
    (docs, e, w): (&mut Documents, &mut Engine, &mut common::Win),
    text: &str,
    cursors: &[(usize, usize)],
) -> (DocId, InstanceId, Obj<ViewModel>) {
    let doc = docs.open_text(document(b, sb, "a.txt", text));
    let (i, v) = editor(docs, e, doc, 800.0, 600.0, |ui, v| {
        ui.view(v).line_numbers().width(Lp(800.0)).height(Lp(600.0));
    });
    let at: Vec<_> = cursors.iter().map(|c| [*c, *c]).collect();
    docs.place_cursors(e, v, &at);
    frame(b, docs, e, w, 1.0, &[i]);
    (doc, i, v)
}

#[test]
fn a_preview_is_drawn_at_the_cursor_and_no_text_and_no_other_view_has_it() {
    saman::entry(|b2| {
        let (sb, mut e) = engine();
        let mut w = win("dark");
        let mut docs = Documents::new();
        let doc = docs.open_text(document(b2, &sb, "a.txt", "a\n\nb\n"));
        let other = docs.open_view(&mut e, doc).expect("a second view");
        let (i, v) = editor(&mut docs, &mut e, doc, 800.0, 600.0, move |ui, v| {
            ui.row(|ui| {
                ui.view(v).width(Lp(400.0)).height(Lp(600.0));
                ui.view(other).width(Lp(400.0)).height(Lp(600.0));
            });
        });
        docs.place_cursors(&mut e, v, &[[(1, 0), (1, 0)]]);
        frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]);
        let written = docs.edits_written();
        docs.show_preview(&mut e, v, ("X\nY", None), "text")
            .expect("the preview");
        frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]);
        let [one, two] = blocks(&docs, i)[..] else {
            panic!("not two views");
        };
        assert_eq!(rows(&docs, one), ["a", "X", "Y", "b", ""]);
        assert_eq!(docs.preview_rows(one).len(), 2);
        assert_eq!(rows(&docs, two), ["a", "", "b", ""]);
        assert_eq!(docs.preview_rows(two).len(), 0);
        assert_eq!(text_of(&docs, doc), "a\n\nb\n");
        assert_eq!(docs.edits_written(), written);
        docs.end_preview(&mut e, v);
        frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]);
        assert_eq!(rows(&docs, one), ["a", "", "b", ""]);
        assert_eq!(docs.preview_rows(one).len(), 0);
    })
    .unwrap();
}

#[test]
fn a_preview_of_2000_lines_shows_what_fits_and_says_the_rest() {
    saman::entry(|b2| {
        let (sb, mut e) = engine();
        let mut w = win("dark");
        let mut docs = Documents::new();
        let (_, i, v) = opened(b2, &sb, (&mut docs, &mut e, &mut w), &lines(100), &[(2, 0)]);
        let text: Vec<String> = (1..=2_000).map(|n| format!("new {n}")).collect();
        docs.show_preview(&mut e, v, (&text.join("\n"), None), "text")
            .expect("the preview");
        frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]);
        let block = blocks(&docs, i)[0];
        let half = usize::try_from(600 / line_h(b2, &w)).expect("rows") / 2;
        assert_eq!(docs.preview_rows(block).len(), half);
        let shown = rows(&docs, block);
        assert_eq!(shown[2..4], ["new 1", "new 2"]);
        let said = format!("1,{} more lines", 1_000 - (half - 2) - 1);
        assert_eq!(shown[half], said);
        assert_eq!(shown[half + 1], "new 2000line 2");
        assert_eq!(shown[half + 2], "line 3");
    })
    .unwrap();
}

#[test]
fn a_change_elsewhere_moves_a_preview_and_one_at_its_place_is_told_once() {
    saman::entry(|b2| {
        let (sb, mut e) = engine();
        let mut w = win("dark");
        let mut docs = Documents::new();
        let (_, i, v) = opened(b2, &sb, (&mut docs, &mut e, &mut w), "a\n\nb\n", &[(1, 0)]);
        docs.show_preview(&mut e, v, ("X\nY", None), "text")
            .expect("the preview");
        let block = blocks(&docs, i)[0];
        let mut put = |docs: &mut Documents, e: &mut Engine, at: usize, ins: &str| {
            let ins = ins.to_owned();
            docs.edit(b2, e, v, OTHER, Edit { at, del: 0, ins })
                .expect("the edit");
            frame(b2, docs, e, &mut w, 1.0, &[i]);
        };
        put(&mut docs, &mut e, 0, "z\n");
        assert_eq!(rows(&docs, block), ["z", "a", "X", "Y", "b", ""]);
        assert!(!docs.preview_touched(v), "it was at another place");
        put(&mut docs, &mut e, 4, "here");
        assert!(docs.preview_touched(v), "it was at the place");
        assert!(!docs.preview_touched(v), "told two times");
        assert_eq!(rows(&docs, block)[2], "X");
    })
    .unwrap();
}

// Proves: the marks of the lines that came in from the disk go down with their lines when a preview is above them, and
// stay on them.
#[test]
fn the_marks_of_lines_from_the_disk_stay_on_their_lines_beside_a_preview() {
    // the cursor, the text, and the rows of the block of two lines and of the bar
    let all = [
        ((2, 0), "X\nY\n", (5, 12)),
        ((2, 3), "X\nY", (4, 11)),
        ((7, 0), "X\nY\n", (3, 12)),
        ((20, 0), "X\nY\n", (3, 10)),
    ];
    saman::entry(|b2| {
        for (cursor, new, (block_at, bar_at)) in all {
            let (sb, mut e) = engine();
            let mut w = win("dark");
            let mut docs = Documents::new();
            let parts = (&mut docs, &mut e, &mut w);
            let (doc, i, v) = opened(b2, &sb, parts, &lines(100), &[cursor]);
            let mine = Edit {
                at: 0,
                del: 0,
                ins: "my ".into(),
            };
            docs.edit(b2, &mut e, v, OTHER, mine).expect("typing");
            let now = lines(100)
                .replace("line 3\nline 4\n", "LINE 3\nLINE 4\n")
                .replace("line 10\n", "")
                .replace("line 80\n", "LINE 80\n");
            let began = docs.text_doc(doc, |d| d.disk()).expect("the document");
            let found = skjal::OnDisk::of(skjal::Found::of(now.as_bytes()));
            docs.store().look(b2, doc, began, &found).expect("the look");
            docs.show_preview(&mut e, v, (new, None), "text")
                .expect("the preview");
            frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]);
            let lh = line_h(b2, &w) as f32;
            let (came, marks) = docs.from_disk(blocks(&docs, i)[0]);
            let places: Vec<(f32, f32)> = came.iter().map(|r| (r.y.0, r.h.0)).collect();
            let (block_at, bar_at) = (block_at as f32 * lh, bar_at as f32 * lh);
            let want = [(block_at, 2.0 * lh), (bar_at - 1.0, 2.0)];
            assert_eq!(places, want, "{cursor:?}");
            assert_eq!(marks.len(), 3, "{cursor:?}");
        }
    })
    .unwrap();
}

#[test]
fn a_press_beside_a_preview_puts_the_cursor_at_the_char_that_is_seen() {
    saman::entry(|b2| {
        let (sb, mut e) = engine();
        let mut w = win("dark");
        let mut docs = Documents::new();
        let (_, i, v) = opened(
            b2,
            &sb,
            (&mut docs, &mut e, &mut w),
            "a\n\nb\nc\n",
            &[(1, 0)],
        );
        let lh = line_h(b2, &w) as f32;
        let press = |row: f32| (Lp(53.0), Lp(row * lh + 5.0));
        docs.show_preview(&mut e, v, ("X\nY\nZ", None), "text")
            .expect("the preview");
        frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]);
        // the rows are a, X, Y, Z, b, c
        docs.click_focus(&mut e, 1, press(4.0));
        assert_eq!(docs.view_cursor(v), Some((2, 0)), "the row of b");
        docs.click_focus(&mut e, 1, press(2.0));
        assert_eq!(docs.view_cursor(v), Some((1, 0)), "a row of the preview");
    })
    .unwrap();
}

#[test]
fn each_cursor_that_shows_has_its_text_and_its_part() {
    saman::entry(|b2| {
        let (sb, mut e) = engine();
        let mut w = win("dark");
        let mut docs = Documents::new();
        let (_, i, v) = opened(
            b2,
            &sb,
            (&mut docs, &mut e, &mut w),
            &lines(100),
            &[(0, 0), (2, 4), (90, 0)],
        );
        let block = blocks(&docs, i)[0];
        docs.show_preview(&mut e, v, ("X", None), "text")
            .expect("the preview");
        frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]);
        assert_eq!(rows(&docs, block)[..3], ["Xline 0", "line 1", "lineX 2"]);
        assert_eq!(docs.preview_rows(block).len(), 2, "one is out of sight");
        let parts = ["A", "B", "C"].map(str::to_owned);
        docs.show_preview(&mut e, v, ("A\nB\nC", Some(&parts)), "text")
            .expect("the preview");
        frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]);
        assert_eq!(rows(&docs, block)[..3], ["Aline 0", "line 1", "lineB 2"]);
    })
    .unwrap();
}

// Proves: the word on each of several marked texts has its number.
#[test]
fn the_words_on_marked_texts_have_their_numbers() {
    saman::entry(|b2| {
        let (sb, mut e) = engine();
        let mut w = win("dark");
        let mut docs = Documents::new();
        let parts = (&mut docs, &mut e, &mut w);
        // no line of the text is as long as the word
        let (_, i, v) = opened(b2, &sb, parts, "a\nb\nc\nd\n", &[(0, 0), (2, 0)]);
        let texts = ["A", "B"].map(str::to_owned);
        let fg = w.theme.colour(mot::Token::Fg).to_argb();
        let mut words = |docs: &mut Documents, e: &mut Engine| -> Vec<Vec<usize>> {
            let prims = common::content_prims(&frame(b2, docs, e, &mut w, 1.0, &[i]));
            // the word is the last text that is drawn in its row
            let runs = prims.iter().filter_map(|p| match p {
                glitnir::prim::Prim::Text { run, .. } if run.color == fg => Some(run),
                _ => None,
            });
            let clusters =
                |r: &glitnir::text::TextRun| r.glyphs.iter().map(|g| g.cluster as usize).collect();
            runs.map(clusters)
                .filter(|g: &Vec<usize>| g.len() >= 7)
                .collect()
        };
        docs.show_preview(&mut e, v, ("A\nB", Some(&texts)), "text")
            .expect("the preview");
        let ends = |words: Vec<Vec<usize>>| -> Vec<usize> {
            words
                .iter()
                .filter_map(|g| g.iter().max().copied())
                .collect()
        };
        assert_eq!(ends(words(&mut docs, &mut e)), [6, 6]);
        docs.show_preview(&mut e, v, ("A\nB", Some(&texts)), "text")
            .expect("the preview");
        docs.number_preview(v);
        assert_eq!(ends(words(&mut docs, &mut e)), [8, 8]);
    })
    .unwrap();
}

#[test]
fn a_preview_takes_the_place_of_a_selection() {
    saman::entry(|b2| {
        let (sb, mut e) = engine();
        let mut w = win("dark");
        let mut docs = Documents::new();
        let (doc, i, v) = opened(
            b2,
            &sb,
            (&mut docs, &mut e, &mut w),
            "one two\nthree\n",
            &[(0, 0)],
        );
        docs.place_cursors(&mut e, v, &[[(0, 4), (1, 2)]]);
        docs.show_preview(&mut e, v, ("X", None), "text")
            .expect("the preview");
        frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]);
        assert_eq!(rows(&docs, blocks(&docs, i)[0]), ["one Xree", ""]);
        assert_eq!(text_of(&docs, doc), "one two\nthree\n");
    })
    .unwrap();
}

#[test]
fn a_text_in_a_line_has_room_beside_it_and_whole_lines_have_the_width_of_the_view() {
    saman::entry(|b2| {
        let (sb, mut e) = engine();
        let mut w = win("dark");
        let mut docs = Documents::new();
        let (_, i, v) = opened(b2, &sb, (&mut docs, &mut e, &mut w), "ab\n\n", &[(0, 0)]);
        let block = blocks(&docs, i)[0];
        docs.show_preview(&mut e, v, ("X", None), "text")
            .expect("the preview");
        let commits = frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]);
        let fg = w.theme.colour(mot::Token::Fg).to_argb();
        // the text of the view starts at 53, and so does the cursor
        let letters: Vec<(i32, i32)> = text_runs(&commits)
            .into_iter()
            .filter(|r| r.0 == fg && r.1 >= 53)
            .map(|r| (r.1, r.2))
            .collect();
        let (x, wide) = letters[0];
        assert_eq!(x, 60, "{letters:?}");
        assert_eq!(letters[1].0, x + wide + 3, "{letters:?}");
        let edges = |band: &mynd::LpRect| {
            (
                band.x.0.round() as i32,
                (band.x.0 + band.w.0).round() as i32,
            )
        };
        assert_eq!(edges(&docs.preview_rows(block)[0]), (56, x + wide + 3));
        docs.place_cursors(&mut e, v, &[[(1, 0), (1, 0)]]);
        docs.show_preview(&mut e, v, ("X\nY", None), "text")
            .expect("the preview");
        frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]);
        for band in docs.preview_rows(block) {
            assert_eq!(edges(&band), (49, 800));
        }
    })
    .unwrap();
}

// Proves: the tint of a preview at the bottom of a card has the round corners of the card, and stays in its rows.
#[test]
fn the_tint_of_a_preview_stays_in_the_round_corner_of_its_card() {
    saman::entry(|b2| {
        let (sb, mut e) = engine();
        let mut w = win("dark");
        let mut docs = Documents::new();
        let doc = docs.open_text(document(b2, &sb, "a.txt", "a\n\n"));
        let high = (3 * line_h(b2, &w)) as f32;
        let (i, v) = editor(&mut docs, &mut e, doc, 800.0, 600.0, move |ui, v| {
            ui.card(mynd::Level::Raised, move |ui| {
                ui.view(v).line_numbers().width(Lp(400.0)).height(Lp(high));
            })
            .width(Lp(400.0));
        });
        docs.place_cursors(&mut e, v, &[[(1, 0), (1, 0)]]);
        docs.show_preview(&mut e, v, ("X\nY\nZ\nZ\nZ", None), "text")
            .expect("the preview");
        let prims = common::content_prims(&frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]));
        let tint = w.theme.colour(mot::Token::AccentTint).to_argb();
        let round = w.theme.metric(mot::Token::RCard).0;
        let mut clip = None;
        let mut seen = Vec::new();
        for p in &prims {
            match p {
                glitnir::prim::Prim::Clip { rect, .. } => clip = Some(*rect),
                glitnir::prim::Prim::Unclip { .. } => clip = None,
                glitnir::prim::Prim::Quad {
                    rect, radius, fill, ..
                } if *fill == tint => {
                    let shows = clip.map_or(*rect, |c| rect.intersect(&c));
                    seen.push((shows.y, shows.y + shows.h, *radius));
                }
                _ => {}
            }
        }
        let lh = line_h(b2, &w);
        assert_eq!(seen, [(lh, 2 * lh, 0.0), (2 * lh, 3 * lh, round)]);
    })
    .unwrap();
}

// Proves: the first line of a preview that is too long ends in dots before the word on it, with room between them, at each
// scale; so does the text of the file after a preview in a line. The other lines go on to the edge.
#[test]
fn a_long_first_line_ends_in_dots_before_the_word() {
    saman::entry(|b2| {
        let (sb, mut e) = engine();
        let mut docs = Documents::new();
        let long = "x".repeat(300);
        for scale in [1.0, 2.0] {
            let mut w = win("dark");
            let file = format!("a{long}\n\nb\n");
            let (_, i, v) = opened(b2, &sb, (&mut docs, &mut e, &mut w), &file, &[(1, 0)]);
            for (at, text) in [
                ((1, 0), format!("{long}\n{long}")),
                ((1, 0), long.clone()),
                ((0, 1), "xy".to_owned()),
            ] {
                docs.place_cursors(&mut e, v, &[[at, at]]);
                docs.show_preview(&mut e, v, (&text, None), "text")
                    .expect("the preview");
                let prims =
                    common::content_prims(&frame(b2, &mut docs, &mut e, &mut w, scale, &[i]));
                let raised = w.theme.colour(mot::Token::Raised).to_argb();
                let fg = w.theme.colour(mot::Token::Fg).to_argb();
                let mut chips = prims.iter().filter_map(|p| match p {
                    glitnir::prim::Prim::Quad { rect, fill, .. } if *fill == raised => Some(*rect),
                    _ => None,
                });
                let chip = chips.next_back().expect("the word has a surface");
                let runs = prims.iter().filter_map(|p| match p {
                    glitnir::prim::Prim::Text { run, .. } if run.color == fg => Some(run),
                    _ => None,
                });
                let (first, others): (Vec<_>, Vec<_>) = runs
                    .filter(|r| r.x < chip.x)
                    .partition(|r| (chip.y..chip.y + chip.h).contains(&r.baseline));
                let end = |r: &&glitnir::text::TextRun| r.x + r.width();
                let last = first.iter().max_by_key(|r| end(r)).expect("the first line");
                let gap = chip.x - end(last);
                let px = |lp: f32| Lp(lp).to_px(&common::scale(scale)).0;
                assert!((px(10.0)..px(24.0)).contains(&gap), "{gap} at {scale}");
                let dots = last
                    .glyphs
                    .iter()
                    .max_by_key(|g| g.cluster)
                    .expect("a glyph");
                let same = last
                    .glyphs
                    .iter()
                    .filter(|g| stafr::glyph_of(&g.key) == stafr::glyph_of(&dots.key));
                assert_eq!(same.count(), 1, "no dots at the end");
                if text.contains('\n') {
                    assert!(others.iter().any(|r| end(r) > chip.x), "the second line");
                }
            }
        }
    })
    .unwrap();
}

#[test]
fn a_preview_has_the_colours_of_its_language() {
    saman::entry(|b2| {
        let (sb, mut e) = engine();
        let mut w = win("dark");
        let mut docs = Documents::new();
        let lock = stig::var("DRGNX_PACK_LOCK").expect("the check sets DRGNX_PACK_LOCK");
        let dir = stig::var("DRGNX_PACK_GRAMMARS").expect("the check sets DRGNX_PACK_GRAMMARS");
        let grammars = skald::registry::Grammars::load_lock(
            b2,
            std::path::Path::new(&lock),
            std::path::Path::new(&dir),
        )
        .expect("the pack job's grammars");
        saman::block_on_current(async {
            let (tx, rx) = std::sync::mpsc::channel();
            docs.set_highlighting(mynd::Highlighting {
                grammars: Arc::new(grammars),
                languages: skald::builtin::opened(),
                pool: saman::Handle::current().expect("the test's runtime is the pool"),
                limit: 1 << 20,
                wake: Arc::new(move || {
                    saman::delivered(tx.send(()), "the wake");
                }),
            });
            // the file itself is plain text: only the preview has a keyword
            let (_, i, v) = opened(b2, &sb, (&mut docs, &mut e, &mut w), "a\n\n", &[(1, 0)]);
            docs.show_preview(&mut e, v, ("fn main() {} // why", None), "rust")
                .expect("the preview");
            frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]);
            a_turn().await;
            assert!(rx.try_recv().is_ok(), "the parse never ended");
            let runs = text_runs(&frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]));
            let has = |t: mot::Token| {
                let ink = w.theme.colour(t).to_argb();
                runs.iter().any(|r| r.0 == ink)
            };
            assert!(has(mot::Token::Kw), "{runs:?}");
            // the colour of a comment is too weak on the tint
            let comment = (has(mot::Token::Comment), has(mot::Token::Faded));
            assert_eq!(comment, (false, true), "{runs:?}");
            // the last line has its colours too when lines are left out before it, also more than a preview keeps
            for n in [100, 1_000] {
                while rx.try_recv().is_ok() {}
                let text = "// c\n".repeat(n) + "fn main() {}";
                docs.show_preview(&mut e, v, (&text, None), "rust")
                    .expect("the preview");
                frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]);
                a_turn().await;
                assert!(rx.try_recv().is_ok(), "the parse never ended");
                let commits = frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]);
                let shown = rows(&docs, blocks(&docs, i)[0]);
                assert!(shown.iter().any(|r| r.ends_with("more lines")), "{shown:?}");
                let ink = w.theme.colour(mot::Token::Kw).to_argb();
                let keywords = text_runs(&commits).iter().filter(|r| r.0 == ink).count();
                assert_eq!(keywords, 1, "the last line of {n}");
            }
        });
    })
    .unwrap();
}
