//! The view block (Task 13): a document's rows from skuggsja over the one document set `Documents` owns, decorations
//! mapped by anchors (background ones in the row, foreground ones on the view's overlay layer), the IME's preedit, the
//! accessible text runs, and excerpts as a view over several documents. Every edit goes through `Documents::edit`.
//! test-pattern: documents from files in the sandbox's HOME; open a view, run a frame, edit or move a cursor, run a
//! frame again and read the commits, the counters and what the view drew.

use crate::common;

use std::sync::Arc;
use std::time::Duration;

use bod::CommandId;
use common::{at, content_damage, content_prims, engine, frame, scale, win};
use glitnir::geom::Rect;
use glitnir::layer::LayerKind;
use glitnir::prim::Prim;
use greidi::accesskit::{NodeId, Role as AkRole, TreeId};
use kvardi::Lp;
use mot::Token;
use mynd::view::{Deco, Ghost, Motion, Ranged, TextPos, ViewModel};
use mynd::{
    Args, BlockId, Button, Commands, Documents, InstanceId, Obj, PointerEv, Present, Rd, ScrollBy,
    TextEv, Ui, Wheel, WindowFrame, WrapRule,
};
use skjal::{Document, ExcerptPos, Excerpts, Sel};
use skra::{DocId, WriterId};
use tafl::{Engine, List, Origin, Splice};
use vefr::{Bias, Edit};

const ME: WriterId = WriterId([1; 16]);
const ALICE: WriterId = WriterId([2; 16]);
const BOB: WriterId = WriterId([3; 16]);
const CAROL: WriterId = WriterId([4; 16]);

/// A document over a file NAME of TEXT in the sandbox's HOME.
pub(crate) fn document(
    b: &saman::Blocking,
    sb: &raun::Sandbox,
    name: &str,
    text: &str,
) -> Document {
    let p = sb.home().join(name);
    eitri::replace_file(b, &p, text.as_bytes()).expect("write the file");
    let mut d = Document::open_file(b, &p, false).expect("open the file");
    // as the app does it: whoever opens a file says which language it is
    if name.ends_with(".rs") {
        d.language = skjal::LanguageId("rust".into());
    }
    d
}

/// N lines, `line 0` …
pub(crate) fn lines(n: usize) -> String {
    (0..n).map(|i| format!("line {i}\n")).collect()
}

/// Document DOC opened in a view, shown by a document `editor` that fills a W×H pane; the instance and the view.
pub(crate) fn editor(
    docs: &mut Documents,
    e: &mut Engine,
    doc: DocId,
    w: f32,
    h: f32,
    build: impl Fn(&mut Ui, Obj<ViewModel>) + 'static,
) -> (InstanceId, Obj<ViewModel>) {
    let v = docs.open_view(e, doc).expect("open the view");
    docs.register("editor", move |ui, _| {
        build(ui, v);
        Ok(())
    });
    let i = docs
        .open(e, "editor", Args::new(), at(w, h))
        .expect("open the editor");
    (i, v)
}

fn plain(ui: &mut Ui, v: Obj<ViewModel>) {
    ui.view(v).width(Lp(800.0)).height(Lp(600.0));
}

/// The view block of instance I.
fn view_block(docs: &Documents, i: InstanceId) -> BlockId {
    let root = docs.root(i).expect("the root");
    docs.find(root, "view")
        .first()
        .copied()
        .or_else(|| docs.find(root, "excerpts").first().copied())
        .expect("no view block was built")
}

/// The code role's line height at scale 1, device px.
pub(crate) fn line_h(b: &saman::Blocking, w: &common::Win) -> i32 {
    w.fonts
        .metrics(b, stafr::Role::Code, &scale(1.0))
        .line_height
        .0
}

/// The chars where line N starts in DOC.
fn line_start(docs: &Documents, doc: DocId, n: usize) -> usize {
    docs.text_doc(doc, |d| d.buffer().line_chars(n))
        .expect("the document")
        .expect("the line")
        .start
}

pub(crate) fn text_of(docs: &Documents, doc: DocId) -> String {
    docs.text_doc(doc, |d| d.buffer().slice(0..d.buffer().len_chars()))
        .expect("the document")
}

/// Whether R lies inside the band of rows FIRST..=LAST (device px, the view at the window's top, line height LH).
fn within_rows(r: &Rect, first: i32, last: i32, lh: i32) -> bool {
    r.y >= first * lh && r.y + r.h <= (last + 1) * lh
}

#[test]
fn a_keystroke_in_100k_lines_damages_one_row() {
    saman::entry(|b2| {
        let (sb, mut e) = engine();
        let mut w = win("dark");
        let mut docs = Documents::new();
        let doc = docs.open_text(document(b2, &sb, "big.txt", &lines(100_000)));
        let (i, v) = editor(&mut docs, &mut e, doc, 800.0, 600.0, plain);
        let at5 = line_start(&docs, doc, 5);
        docs.set_cursors(
            &mut e,
            v,
            ME,
            &[Sel {
                anchor: at5,
                head: at5,
            }],
        )
        .expect("the cursor");
        frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]);
        let b = view_block(&docs, i);
        let (before, laid) = (docs.counters(), docs.layouts_of(b));
        docs.edit(
            b2,
            &mut e,
            v,
            ME,
            Edit {
                at: at5,
                del: 0,
                ins: "x".into(),
            },
        )
        .expect("the keystroke");
        let commits = frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]);
        let after = docs.counters();
        let lh = line_h(b2, &w);
        let damage = content_damage(&commits);
        assert!(!damage.is_empty(), "the keystroke damaged nothing");
        for r in &damage {
            assert!(
                within_rows(r, 5, 5, lh),
                "the keystroke damaged {r:?}, outside row 5"
            );
        }
        assert_eq!(
            after.measures - before.measures,
            1,
            "the keystroke shaped more than its row"
        );
        assert_eq!(
            docs.layouts_of(b),
            laid,
            "the keystroke laid the view out again"
        );
        assert!(
            text_of(&docs, doc).starts_with("line 0\nline 1\nline 2\nline 3\nline 4\nxline 5\n"),
            "the keystroke did not land in the document"
        );
    })
    .unwrap();
}

#[test]
fn a_cursor_blink_rasters_no_text() {
    saman::entry(|b2| {
        let (sb, mut e) = engine();
        let mut w = win("dark");
        let mut docs = Documents::new();
        let doc = docs.open_text(document(b2, &sb, "blink.txt", &lines(50)));
        let (i, v) = editor(&mut docs, &mut e, doc, 800.0, 600.0, plain);
        docs.set_user_writer(ME);
        docs.set_cursors(&mut e, v, ME, &[Sel { anchor: 3, head: 3 }])
            .expect("the cursor");
        frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]);
        let b = view_block(&docs, i);
        assert!(docs.set_focus(1, b), "a view does not take the focus");
        frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]);
        let on = docs.caret(b);
        assert!(on.is_some(), "a focused view shows no caret");
        let budget = Duration::from_millis(8);
        e.frame(&[], budget);
        sb.clock().advance(Duration::from_millis(530));
        e.frame(&[], budget);
        let blinked = frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]);
        assert_ne!(docs.caret(b), on, "the caret did not blink");
        assert!(
            content_damage(&blinked).is_empty(),
            "the blink damaged the text"
        );
        assert!(
            blinked
                .iter()
                .any(|c| c.kind == LayerKind::Floating && !c.damage.is_empty()),
            "the blink damaged no overlay"
        );
    })
    .unwrap();
}

/// While other keys have the window (the strip over the text, another pane) the cursor stays, and is a quiet one.
#[test]
fn a_cursor_without_the_keys_is_there_in_a_quiet_colour() {
    saman::entry(|b2| {
        let (sb, mut e) = engine();
        let mut w = win("dark");
        let mut docs = Documents::new();
        let doc = docs.open_text(document(b2, &sb, "quiet.txt", &lines(50)));
        let (i, v) = editor(&mut docs, &mut e, doc, 800.0, 600.0, |ui, v| {
            ui.view(v).line_numbers().width(Lp(800.0)).height(Lp(600.0));
        });
        docs.set_user_writer(ME);
        docs.set_cursors(&mut e, v, ME, &[Sel { anchor: 3, head: 3 }])
            .expect("the cursor");
        // the colours of what is as large as the cursor (2 by 17) on the layer over the text
        let inks = |commits: &[glitnir::layer::LayerCommit]| -> Vec<u32> {
            let over = commits.iter().filter(|c| c.kind == LayerKind::Floating);
            over.filter_map(|c| c.scene.as_ref())
                .flat_map(|s| s.layers.iter().flat_map(|l| l.prims.iter()))
                .filter_map(|p| match p {
                    Prim::Quad { rect, fill, .. } if (rect.w, rect.h) == (2, 17) => Some(*fill),
                    _ => None,
                })
                .collect()
        };
        let first = frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]);
        assert_eq!(inks(&first), [w.theme.colour(mot::Token::Subtle).to_argb()]);
        assert!(docs.set_focus(1, view_block(&docs, i)));
        let then = frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]);
        assert_eq!(inks(&then), [w.theme.colour(mot::Token::Fg).to_argb()]);
    })
    .unwrap();
}
#[test]
fn a_selection_change_damages_only_its_rows() {
    saman::entry(|b| {
        let (sb, mut e) = engine();
        let mut w = win("dark");
        let mut docs = Documents::new();
        let doc = docs.open_text(document(b, &sb, "sel.txt", &lines(1000)));
        let (i, v) = editor(&mut docs, &mut e, doc, 800.0, 600.0, plain);
        let row = |docs: &Documents, n: usize| {
            let s = line_start(docs, doc, n);
            Sel {
                anchor: s,
                head: s + 5,
            }
        };
        let ten = row(&docs, 10);
        docs.set_cursors(&mut e, v, ME, &[ten])
            .expect("the selection");
        frame(b, &mut docs, &mut e, &mut w, 1.0, &[i]);
        let twenty = row(&docs, 20);
        docs.set_cursors(&mut e, v, ME, &[twenty])
            .expect("the selection");
        let commits = frame(b, &mut docs, &mut e, &mut w, 1.0, &[i]);
        let lh = line_h(b, &w);
        let damage = content_damage(&commits);
        for r in &damage {
            assert!(
                within_rows(r, 10, 10, lh) || within_rows(r, 20, 20, lh),
                "the selection change damaged {r:?}, outside rows 10 and 20"
            );
        }
        assert!(
            damage.iter().any(|r| within_rows(r, 10, 10, lh)),
            "row 10 lost its selection undamaged"
        );
        assert!(
            damage.iter().any(|r| within_rows(r, 20, 20, lh)),
            "row 20 got its selection undamaged"
        );
    })
    .unwrap();
}

tafl::model! {
    /// A search match: a range of a document.
    pub struct Mark { pub from: TextPos, pub to: TextPos }
}

impl Ranged for Mark {
    fn range(it: Obj<Self>, r: &Rd) -> (TextPos, TextPos) {
        (it.from(r), it.to(r))
    }
}

/// The chars FROM..TO of DOC as a mark.
fn mark(docs: &Documents, doc: DocId, from: usize, to: usize) -> Mark {
    docs.text_doc(doc, |d| {
        let b = d.buffer();
        Mark {
            from: TextPos(b.anchor(from, Bias::Right)),
            to: TextPos(b.anchor(to, Bias::Left)),
        }
    })
    .expect("the document")
}

fn list_of<T: tafl::Model>(e: &mut Engine, items: Vec<T>) -> List<T> {
    let l = e.list::<T>();
    e.write(Origin::Model, |w| {
        let items = items.into_iter().map(|v| w.insert(v).model_ref()).collect();
        l.splice(w, Splice::Insert { after: None, items });
    });
    l
}

#[test]
fn an_edit_above_moves_decorations_by_anchor() {
    saman::entry(|b2| {
        let (sb, mut e) = engine();
        let mut w = win("dark");
        let mut docs = Documents::new();
        let doc = docs.open_text(document(b2, &sb, "deco.txt", &lines(100)));
        let s = line_start(&docs, doc, 20);
        let marks = list_of(&mut e, vec![mark(&docs, doc, s, s + 4)]);
        let (i, v) = editor(&mut docs, &mut e, doc, 800.0, 600.0, move |ui, v| {
            ui.view(v)
                .width(Lp(800.0))
                .height(Lp(600.0))
                .decorate(marks, Deco::Match);
        });
        frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]);
        let b = view_block(&docs, i);
        let was = docs.view_decorations(b);
        assert_eq!(was.len(), 1, "the match was not drawn: {was:?}");
        docs.edit(
            b2,
            &mut e,
            v,
            ME,
            Edit {
                at: 0,
                del: 0,
                ins: "\n\n".into(),
            },
        )
        .expect("the edit above");
        frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]);
        let now = docs.view_decorations(b);
        assert_eq!(now.len(), 1, "the match was lost: {now:?}");
        let lh = line_h(b2, &w) as f32;
        assert_eq!(
            now[0].1.y.0 - was[0].1.y.0,
            2.0 * lh,
            "the match did not move down two rows"
        );
        assert_eq!(
            (now[0].1.x, now[0].1.w),
            (was[0].1.x, was[0].1.w),
            "the match changed its columns"
        );
    })
    .unwrap();
}

// Proves: a match has the accent's hairline round it, and in high contrast a line under its letters and no hairline.
#[test]
fn a_match_has_a_hairline_or_in_high_contrast_a_line_under_it() {
    for theme in ["dark", "high-contrast"] {
        saman::entry(|b2| {
            let (sb, mut e) = engine();
            let mut w = win(theme);
            let mut docs = Documents::new();
            let doc = docs.open_text(document(b2, &sb, "deco.txt", &lines(9)));
            let s = line_start(&docs, doc, 2);
            let marks = list_of(&mut e, vec![mark(&docs, doc, s, s + 4)]);
            let (i, _) = editor(&mut docs, &mut e, doc, 800.0, 600.0, move |ui, v| {
                ui.view(v)
                    .width(Lp(800.0))
                    .height(Lp(600.0))
                    .decorate(marks, Deco::Match);
            });
            let prims = content_prims(&frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]));
            let c = |t: Token| w.theme.colour(t).to_argb();
            let wide = docs.view_decorations(view_block(&docs, i))[0].1.w.0 as i32;
            // the corners of a match in a text of the kit: 2 px, and the hairline outside of it
            for p in &prims {
                match p {
                    Prim::Quad { radius, fill, .. } if *fill == c(Token::AccentTint) => {
                        assert_eq!(*radius, 2.0, "{theme}");
                    }
                    Prim::Ring { radius, argb, .. } if *argb == c(Token::Accent) => {
                        assert_eq!(*radius, 3.0, "{theme}");
                    }
                    _ => {}
                }
            }
            let ring = prims
                .iter()
                .any(|p| matches!(p, Prim::Ring { argb, .. } if *argb == c(Token::Accent)));
            let line = prims.iter().any(|p| {
                matches!(p, Prim::Quad { rect, fill, .. }
                    if *fill == c(Token::Fg) && (rect.w, rect.h) == (wide, 2))
            });
            let hc = theme == "high-contrast";
            assert_eq!((ring, line), (!hc, hc), "{theme}");
        })
        .unwrap();
    }
}
#[test]
fn preedit_is_display_only_and_commits_one_edit() {
    saman::entry(|b2| {
        let (sb, mut e) = engine();
        let mut w = win("dark");
        let mut docs = Documents::new();
        let doc = docs.open_text(document(b2, &sb, "ime.txt", "hello\nworld\n"));
        let (i, v) = editor(&mut docs, &mut e, doc, 800.0, 600.0, plain);
        docs.set_user_writer(ME);
        docs.set_cursors(&mut e, v, ME, &[Sel { anchor: 0, head: 0 }])
            .expect("the cursor");
        frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]);
        let b = view_block(&docs, i);
        assert!(docs.set_focus(1, b), "a view does not take the focus");
        let version = |docs: &Documents| {
            docs.text_doc(doc, |d| d.buffer().local_version())
                .expect("the document")
        };
        let v0 = version(&docs);
        docs.text_input(
            b2,
            &mut e,
            1,
            TextEv::Preedit {
                text: "ni".into(),
                cursor: (2, 2),
            },
        );
        frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]);
        assert_eq!(version(&docs), v0, "the preedit edited the document");
        assert_eq!(text_of(&docs, doc), "hello\nworld\n");
        let rows = docs.view_rows(b);
        assert_eq!(
            rows.first().map(|r| r.1.as_str()),
            Some("nihello"),
            "the preedit is not shown in its row"
        );
        docs.text_input(b2, &mut e, 1, TextEv::Commit("\u{4f60}".into()));
        frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]);
        assert_eq!(version(&docs), v0 + 1, "the commit was not one edit");
        assert_eq!(text_of(&docs, doc), "\u{4f60}hello\nworld\n");
        assert_eq!(
            docs.view_rows(b).first().map(|r| r.1.clone()),
            Some("\u{4f60}hello".to_string())
        );
        assert_eq!(
            docs.cursors_of(v, ME).expect("the cursors"),
            vec![Sel { anchor: 1, head: 1 }],
            "the caret is not after the commit"
        );
    })
    .unwrap();
}

/// The nodes of T under NODE with role ROLE.
fn nodes_of(t: &greidi::Tree, node: NodeId, role: AkRole, out: &mut Vec<NodeId>) {
    let Some(n) = t.node(TreeId::ROOT, node) else {
        return;
    };
    if n.role() == role {
        out.push(node);
    }
    for k in n.children() {
        nodes_of(t, *k, role, out);
    }
}

#[test]
fn a11y_text_runs_split_at_255_and_window_500_lines() {
    saman::entry(|b| {
        let (sb, mut e) = engine();
        let mut w = win("dark");
        let mut docs = Documents::new();
        let mut text = lines(2000);
        let long = "x".repeat(600);
        // line 1000 is 600 chars long
        let at = text.match_indices('\n').nth(999).map_or(0, |(i, _)| i + 1);
        text.insert_str(at, &format!("{long}\n"));
        let doc = docs.open_text(document(b, &sb, "a11y.txt", &text));
        let (i, v) = editor(&mut docs, &mut e, doc, 800.0, 600.0, plain);
        let caret = line_start(&docs, doc, 1000) + 300;
        docs.set_cursors(
            &mut e,
            v,
            ME,
            &[Sel {
                anchor: caret,
                head: caret,
            }],
        )
        .expect("the cursor");
        docs.set_user_writer(ME);
        frame(b, &mut docs, &mut e, &mut w, 1.0, &[i]);
        let mut t = greidi::Tree::detached(1, true);
        docs.meaning(&mut e, &mut t);
        let root = t.root(TreeId::ROOT).expect("the tree's root");
        let mut fields = Vec::new();
        nodes_of(&t, root, AkRole::MultilineTextInput, &mut fields);
        assert_eq!(fields.len(), 1, "the view is not one multi-line text field");
        let field = t.node(TreeId::ROOT, fields[0]).expect("the field");
        let runs: Vec<String> = field
            .children()
            .iter()
            .filter_map(|k| t.node(TreeId::ROOT, *k))
            .filter(|n| n.role() == AkRole::TextRun)
            .map(|n| n.value().unwrap_or("").to_string())
            .collect();
        assert!(
            runs.iter().all(|r| r.chars().count() <= 255),
            "a run is over 255 chars"
        );
        let long_runs = runs.iter().filter(|r| r.starts_with('x')).count();
        assert_eq!(long_runs, 3, "the 600-char line is not three runs");
        // 500 lines around the caret: 499 short ones and the long one's three runs
        assert_eq!(
            runs.len(),
            499 + 3,
            "the runs are not a window of 500 lines"
        );
        assert!(
            field.text_selection().is_some(),
            "the caret is not the field's text selection"
        );
    })
    .unwrap();
}

#[test]
fn an_excerpt_view_is_a_view_over_excerpts() {
    saman::entry(|b2| {
        let (sb, mut e) = engine();
        let mut w = win("dark");
        let mut docs = Documents::new();
        let a = docs.open_text(document(b2, &sb, "a.txt", "a0\na1\na2\n"));
        let b = docs.open_text(document(b2, &sb, "b.txt", "b0\nb1\n"));
        let range = |docs: &Documents, d: DocId, from: usize, to: usize| {
            docs.text_doc(d, |doc| {
                let buf = doc.buffer();
                buf.anchor(from, Bias::Left)..buf.anchor(to, Bias::Right)
            })
            .expect("the document")
        };
        let mut x = Excerpts::new();
        x.push(a, range(&docs, a, 3, 5));
        x.push(b, range(&docs, b, 0, 2));
        let set = docs.open_excerpts(&mut e, x);
        docs.register("results", move |ui, _| {
            ui.excerpts(set).width(Lp(800.0)).height(Lp(400.0));
            Ok(())
        });
        let i = docs
            .open(&mut e, "results", Args::new(), at(800.0, 400.0))
            .expect("open");
        frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]);
        let blk = view_block(&docs, i);
        let rows: Vec<String> = docs.view_rows(blk).into_iter().map(|r| r.1).collect();
        assert_eq!(
            rows,
            vec!["a1".to_string(), "b0".to_string()],
            "the rows are not the two excerpts'"
        );
        docs.edit_excerpt(
            b2,
            &mut e,
            set,
            ExcerptPos(1),
            ME,
            Edit {
                at: 0,
                del: 0,
                ins: "X".into(),
            },
        )
        .expect("the edit in the excerpt");
        frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]);
        assert_eq!(
            text_of(&docs, b),
            "Xb0\nb1\n",
            "the edit did not land in its document"
        );
        assert_eq!(
            text_of(&docs, a),
            "a0\na1\na2\n",
            "the other document changed"
        );
        let rows: Vec<String> = docs.view_rows(blk).into_iter().map(|r| r.1).collect();
        assert_eq!(rows, vec!["a1".to_string(), "Xb0".to_string()]);
    })
    .unwrap();
}

tafl::model! {
    /// A diagnostic: a range and its message.
    pub struct Diagnostic { pub from: TextPos, pub to: TextPos, pub message: Arc<str> }
}

impl Ranged for Diagnostic {
    fn range(it: Obj<Self>, r: &Rd) -> (TextPos, TextPos) {
        (it.from(r), it.to(r))
    }
}

impl Present for Diagnostic {
    fn present(ui: &mut Ui, it: Obj<Self>) {
        ui.text(move |r| it.message(r).to_string());
    }
    fn commands(c: &mut Commands<Self>) {
        c.default("diagnostic.fix").add("diagnostic.explain");
    }
}

#[test]
fn a_diagnostic_decoration_has_its_types_menu() {
    saman::entry(|b2| {
        let (sb, mut e) = engine();
        let mut w = win("dark");
        let mut docs = Documents::new();
        docs.present::<Diagnostic>();
        let doc = docs.open_text(document(b2, &sb, "diag.rs", &lines(40)));
        let s = line_start(&docs, doc, 4);
        let m = mark(&docs, doc, s, s + 6);
        let diag = Diagnostic {
            from: m.from,
            to: m.to,
            message: Arc::from("unused variable"),
        };
        let set = list_of(&mut e, vec![diag]);
        let (i, _) = editor(&mut docs, &mut e, doc, 800.0, 600.0, move |ui, v| {
            ui.view(v)
                .width(Lp(800.0))
                .height(Lp(600.0))
                .decorate(set, Deco::Presented);
        });
        frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]);
        let b = view_block(&docs, i);
        let drawn = docs.view_decorations(b);
        let Some((_, r)) = drawn.iter().find(|d| d.0 == Deco::Presented) else {
            panic!("the diagnostic was not drawn: {drawn:?}");
        };
        let p = (Lp(r.x.0 + r.w.0 / 2.0), Lp(r.y.0 + r.h.0 / 2.0));
        let button = Button::Secondary;
        docs.pointer(
            &mut e,
            PointerEv::Down {
                window: 1,
                at: p,
                button,
            },
        );
        let got = docs.pointer(
            &mut e,
            PointerEv::Up {
                window: 1,
                at: p,
                button,
            },
        );
        let menu = match got {
            mynd::Handled::Offers(offer) => Some(offer.commands),
            _ => None,
        };
        assert_eq!(
            menu,
            Some(vec![
                CommandId::from("diagnostic.fix"),
                CommandId::from("diagnostic.explain")
            ]),
            "the decoration has no menu of its type"
        );
    })
    .unwrap();
}

#[test]
fn a_name_tag_goes_below_on_the_first_row_and_shifts_past_a_neighbour() {
    saman::entry(|b2| {
        let (sb, mut e) = engine();
        let mut w = win("dark");
        let mut docs = Documents::new();
        let doc = docs.open_text(document(b2, &sb, "tags.txt", &lines(40)));
        let (i, v) = editor(&mut docs, &mut e, doc, 800.0, 600.0, plain);
        docs.name_writer(ALICE, "alice");
        docs.name_writer(BOB, "bob");
        docs.name_writer(CAROL, "carol");
        let ten = line_start(&docs, doc, 10) + 2;
        for (who, at) in [(ALICE, 2), (BOB, 3), (CAROL, ten)] {
            docs.set_cursors(
                &mut e,
                v,
                who,
                &[Sel {
                    anchor: at,
                    head: at,
                }],
            )
            .expect("a cursor");
        }
        frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]);
        let b = view_block(&docs, i);
        let tags = docs.name_tags(b);
        let tag = |n: &str| {
            tags.iter()
                .find(|t| t.0 == n)
                .map(|t| t.1)
                .unwrap_or_else(|| panic!("no name tag for {n}: {tags:?}"))
        };
        let lh = line_h(b2, &w) as f32;
        let (alice, bob, carol) = (tag("alice"), tag("bob"), tag("carol"));
        assert!(
            alice.y.0 >= lh,
            "the first row's tag is not below it: {alice:?}"
        );
        assert!(
            bob.x.0 >= alice.x.0 + alice.w.0,
            "the neighbour's tag overlaps: {alice:?} {bob:?}"
        );
        assert!(
            carol.y.0 + carol.h.0 <= 10.0 * lh,
            "a later row's tag is not above it: {carol:?}"
        );
    })
    .unwrap();
}

#[test]
fn a_selection_highlight_is_inset_and_rounded() {
    saman::entry(|b| {
        let (sb, mut e) = engine();
        let mut w = win("dark");
        let mut docs = Documents::new();
        let doc = docs.open_text(document(b, &sb, "hl.txt", &lines(10)));
        let (i, v) = editor(&mut docs, &mut e, doc, 800.0, 600.0, plain);
        docs.set_user_writer(ME);
        let s = line_start(&docs, doc, 2);
        docs.set_cursors(
            &mut e,
            v,
            ME,
            &[Sel {
                anchor: s,
                head: s + 4,
            }],
        )
        .expect("the selection");
        let commits = frame(b, &mut docs, &mut e, &mut w, 1.0, &[i]);
        let sel = w.theme.colour(mot::Token::SelQuiet).to_argb();
        let radius = w.theme.metric(mot::Token::RChip).to_px_f32(&scale(1.0));
        let lh = line_h(b, &w);
        let quads: Vec<(Rect, f32)> = content_prims(&commits)
            .into_iter()
            .filter_map(|p| match p {
                Prim::Quad {
                    rect, radius, fill, ..
                } if fill == sel => Some((rect, radius)),
                _ => None,
            })
            .collect();
        assert_eq!(
            quads.len(),
            1,
            "the selection is not one highlight: {quads:?}"
        );
        let (r, rad) = quads[0];
        assert_eq!(rad, radius, "the highlight is not rounded as a chip");
        assert!(
            r.y > 2 * lh && r.y + r.h < 3 * lh,
            "the highlight is not inset in its row: {r:?}"
        );
        assert!(r.w > 0, "the highlight is empty");
    })
    .unwrap();
}

/// The text items of COMMITS: (colour, x, width).
pub(crate) fn text_runs(commits: &[glitnir::layer::LayerCommit]) -> Vec<(u32, i32, i32)> {
    content_prims(commits)
        .into_iter()
        .filter_map(|p| match p {
            Prim::Text { run, .. } => Some((run.color, run.x, run.width())),
            _ => None,
        })
        .collect()
}

#[test]
fn a_view_with_line_numbers_numbers_each_line_and_moves_the_text_right() {
    saman::entry(|b2| {
        let (sb, mut e) = engine();
        let mut w = win("dark");
        let mut docs = Documents::new();
        let doc = docs.open_text(document(b2, &sb, "a.txt", "ab\ncd\n"));
        let (i, _) = editor(&mut docs, &mut e, doc, 800.0, 600.0, |ui, v| {
            ui.view(v).line_numbers().width(Lp(800.0)).height(Lp(600.0));
        });
        let runs = text_runs(&frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]));
        let (fg, subtle) = (
            w.theme.colour(mot::Token::Fg).to_argb(),
            w.theme.colour(mot::Token::Subtle).to_argb(),
        );
        // the gutter of one digit is the look's: 5 px of bar and a 48 px column, its number 18 px before the text
        let numbers: Vec<i32> = runs
            .iter()
            .filter(|r| r.0 == subtle)
            .map(|r| r.1 + r.2)
            .collect();
        // the text can be typed in, so the empty line after the last newline is a line
        assert_eq!(numbers, [35, 35, 35], "{runs:?}");
        let text: Vec<i32> = runs.iter().filter(|r| r.0 == fg).map(|r| r.1).collect();
        assert_eq!(text, [53, 53], "{runs:?}");
        let rows = docs.view_rows(view_block(&docs, i));
        let rows: Vec<&str> = rows.iter().map(|(_, text, _)| text.as_str()).collect();
        assert_eq!(rows, ["ab", "cd", ""]);
    })
    .unwrap();
}

// Proves: when a view gets lower (a tile opens under it), a stopped line that showed in it still shows; one that was
// out of sight before does not move the view.
#[test]
fn a_stopped_line_stays_in_a_view_that_gets_lower() {
    saman::entry(|b2| {
        let (sb, mut e) = engine();
        let mut w = win("dark");
        let mut docs = Documents::new();
        let doc = docs.open_text(document(b2, &sb, "a.txt", &lines(80)));
        let (i, v) = editor(&mut docs, &mut e, doc, 800.0, 600.0, |ui, v| {
            ui.view(v).line_numbers().height(mynd::Size::Fill(1.0));
        });
        frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]);
        let lh = line_h(b2, &w) as usize;
        let stop = |line| mynd::Marks {
            stops: [(line, mynd::MarkStop::Here)].into(),
            ..Default::default()
        };
        // out of sight already: the view stays
        assert!(docs.set_marks([(doc, stop(70))].into()));
        frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]);
        docs.place(i, at(800.0, 400.0)).expect("lower");
        frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]);
        assert_eq!(docs.top_line(v), Some(0));
        // in sight, then under the fold of the lower view
        let line = 400 / lh;
        assert!(docs.set_marks([(doc, stop(line - 1))].into()));
        frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]);
        docs.place(i, at(800.0, 200.0)).expect("lower");
        frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]);
        let top = docs.top_line(v).expect("a top line");
        let at_line = line - 2;
        assert!(
            top > 0 && top <= at_line && at_line < top + 200 / lh,
            "{top}"
        );
    })
    .unwrap();
}

// Proves: a file with marks has a column of 18 px left of the change bar; a breakpoint and a stopped line are drawn in
// it, and a press there, and nowhere else, gives its line.
#[test]
fn a_file_with_marks_has_a_column_that_gives_the_line_of_a_press() {
    saman::entry(|b2| {
        let (sb, mut e) = engine();
        let mut w = win("dark");
        let mut docs = Documents::new();
        let doc = docs.open_text(document(b2, &sb, "a.txt", "ab\ncd\n"));
        let (i, v) = editor(&mut docs, &mut e, doc, 800.0, 600.0, |ui, v| {
            ui.view(v).line_numbers().width(Lp(800.0)).height(Lp(600.0));
        });
        frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]);
        let lh = line_h(b2, &w) as f32;
        let at = |x: f32, row: f32| (Lp(x), Lp(row * lh + lh / 2.0));
        assert!(docs.mark_at(1, at(5.0, 0.0)).is_none(), "no column yet");
        let marks = mynd::Marks {
            dots: [(1, mynd::MarkDot::Bound)].into(),
            stops: [(2, mynd::MarkStop::Here)].into(),
        };
        assert!(docs.set_marks([(doc, marks.clone())].into()));
        assert!(!docs.set_marks([(doc, marks)].into()), "the same marks");
        let prims = content_prims(&frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]));
        let red = w.theme.colour(Token::Error).to_argb();
        let dot = prims
            .iter()
            .find_map(|p| match p {
                Prim::Quad { rect, fill, .. } if *fill == red => Some(*rect),
                _ => None,
            })
            .expect("the dot");
        assert_eq!((dot.x, dot.w, dot.h), (4, 10, 10));
        let band = w.theme.colour(Token::WarnTint).to_argb();
        assert!(
            prims
                .iter()
                .any(|p| matches!(p, Prim::Quad { fill, .. } if *fill == band)),
            "the band of the stopped line"
        );
        assert_eq!(docs.mark_at(1, at(5.0, 0.0)), Some((v, 1)));
        assert_eq!(docs.mark_at(1, at(17.0, 1.0)), Some((v, 2)));
        assert!(docs.mark_at(1, at(18.0, 1.0)).is_none(), "the change bar");
        // a column with no mark shows a pale dot where the pointer is, and none when it leaves
        let none = mynd::Marks::default();
        assert!(docs.set_marks([(doc, none)].into()));
        let pale = red & 0x00ff_ffff | 97 << 24;
        for (over, dots) in [(at(5.0, 1.0), 1), (at(18.0, 1.0), 0)] {
            assert!(docs.hover(1, Some(over)), "nothing changed at {over:?}");
            let frame = frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]);
            let found = content_prims(&frame)
                .iter()
                .filter(|p| matches!(p, Prim::Quad { fill, .. } if *fill == pale))
                .count();
            assert_eq!(found, dots, "{over:?}");
        }
        // and the column goes with the marks
        assert!(docs.set_marks(std::collections::HashMap::new()));
        frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]);
        assert!(docs.mark_at(1, at(5.0, 0.0)).is_none());
    })
    .unwrap();
}

// Proves: the text of a part of a file has the file's numbers, and no cursor and no strong number while its view has not
// the focus.
#[test]
fn a_text_at_the_end_of_a_line_is_shown_and_is_no_part_of_the_document() {
    saman::entry(|b2| {
        let (sb, mut e) = engine();
        let mut w = win("dark");
        let mut docs = Documents::new();
        let doc = docs.open_text(document(b2, &sb, "a.txt", "ab\ncd"));
        let (i, v) = editor(&mut docs, &mut e, doc, 800.0, 600.0, plain);
        frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]);
        let ghost = |line, text: &str| Ghost {
            line,
            text: text.to_owned(),
            token: Token::Subtle,
        };
        assert!(docs.set_ghosts(v, "one", vec![ghost(0, "x = 1"), ghost(1, "y = 2")]));
        assert!(docs.set_ghosts(v, "two", vec![ghost(0, "z")]));
        assert!(!docs.set_ghosts(v, "two", vec![ghost(0, "z")]));
        frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]);
        let drawn = docs.ghosts(view_block(&docs, i));
        let words: Vec<&str> = drawn.iter().map(|g| g.0.as_str()).collect();
        assert_eq!(words, ["x = 1", "z", "y = 2"]);
        // one behind the other on the first line, and the second line's lower
        assert!(
            drawn[1].1.x.0 > drawn[0].1.x.0 + drawn[0].1.w.0,
            "{drawn:?}"
        );
        assert!(drawn[2].1.y.0 > drawn[0].1.y.0, "{drawn:?}");
        assert_eq!(text_of(&docs, doc), "ab\ncd");
        assert!(docs.set_ghosts(v, "one", Vec::new()));
        frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]);
        assert_eq!(docs.ghosts(view_block(&docs, i)).len(), 1);
    })
    .unwrap();
}

#[test]
fn a_part_of_a_file_has_the_numbers_of_the_file() {
    saman::entry(|b2| {
        let (sb, mut e) = engine();
        let mut w = win("dark");
        let mut docs = Documents::new();
        let doc = docs.open_text(document(b2, &sb, "a.txt", "ab\ncd"));
        let (i, _) = editor(&mut docs, &mut e, doc, 800.0, 600.0, |ui, v| {
            ui.view(v)
                .line_numbers_from(99_998)
                .read_only()
                .width(Lp(800.0))
                .height(Lp(600.0));
        });
        let runs = text_runs(&frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]));
        let (fg, subtle) = (
            w.theme.colour(mot::Token::Fg).to_argb(),
            w.theme.colour(mot::Token::Subtle).to_argb(),
        );
        let wide =
            |ink: u32| -> Vec<i32> { runs.iter().filter(|r| r.0 == ink).map(|r| r.2).collect() };
        let (numbers, text) = (wide(subtle), wide(fg));
        assert_eq!((numbers.len(), text.len()), (2, 2), "{runs:?}");
        // a number of five digits, and a text of two characters
        assert!(numbers.iter().all(|w| *w * 2 > text[0] * 4), "{runs:?}");
        let at_text = runs.iter().find(|r| r.0 == fg).map(|r| r.1);
        assert!(at_text > Some(53), "the gutter did not grow: {runs:?}");
    })
    .unwrap();
}

// Proves: the text of a part of a file has the smaller letters of the code in a list on the lines of a file, and a line
// that does not fit ends in three dots with no letter cut and its beginning there, also one from right to left. The text
// of a file has neither.
#[test]
fn a_part_of_a_file_has_smaller_letters_and_ends_a_long_line_in_dots() {
    saman::entry(|b2| {
        let (sb, mut e) = engine();
        let mut w = win("dark");
        let mut docs = Documents::new();
        let arabic = "\u{645}\u{631}\u{62d}\u{628}\u{627} ".repeat(40);
        let text = format!("xx\n{}\n{arabic}", "x".repeat(200));
        let doc = docs.open_text(document(b2, &sb, "a.txt", &text));
        let mut drawn = |part: bool| {
            let (i, _) = editor(&mut docs, &mut e, doc, 300.0, 600.0, move |ui, v| {
                let view = ui.view(v).width(Lp(300.0)).height(Lp(600.0));
                if part {
                    view.line_numbers_from(1).read_only();
                } else {
                    view.line_numbers();
                }
            });
            let fg = w.theme.colour(Token::Fg).to_argb();
            let prims = content_prims(&frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]));
            let runs = prims.into_iter().filter_map(|p| match p {
                Prim::Text { run, .. } if run.color == fg => Some(run),
                _ => None,
            });
            runs.collect::<Vec<_>>()
        };
        let (file, part) = (drawn(false), drawn(true));
        assert_eq!((file.len(), part.len()), (3, 3));
        // the text goes from 53 to the strip of the scroll bar
        let edge = 300 - 12;
        let end = |r: &glitnir::text::TextRun| r.x + r.width();
        assert!(end(&file[1]) > edge, "the line of a file is not cut");
        let sizes = |r: &glitnir::text::TextRun| r.glyphs[0].key.size_px;
        assert!(sizes(&part[0]) < sizes(&file[0]), "the letters");
        assert_eq!(
            part[1].baseline - part[0].baseline,
            file[1].baseline - file[0].baseline,
            "the height of a line"
        );
        for r in &part[1..] {
            assert!(end(r) <= edge, "a letter is cut at {}", end(r));
            assert!(end(r) > edge - 20, "it is too short: {}", end(r));
            assert!(r.glyphs.iter().any(|g| g.cluster == 0), "no beginning");
        }
        // the last sign of the text is no letter of its words, which are there again and again; the dots of an Arabic text
        // can have another font, so the glyph's number alone says nothing
        for r in &part[1..] {
            let glyph = |g: &glitnir::text::PlacedGlyph| stafr::glyph_of(&g.key);
            let last = r.glyphs.iter().max_by_key(|g| g.cluster).expect("a glyph");
            let same = r.glyphs.iter().filter(|g| glyph(g) == glyph(last)).count();
            assert_eq!(same, 1, "no dots at the end");
        }
    })
    .unwrap();
}

/// One turn of the current runtime: a task that waits runs before this returns.
pub(crate) async fn a_turn() {
    let mut turned = false;
    std::future::poll_fn(|cx| {
        if turned {
            return std::task::Poll::Ready(());
        }
        turned = true;
        cx.waker().wake_by_ref();
        std::task::Poll::Pending
    })
    .await;
}

#[test]
fn a_highlighted_view_keeps_a_keyword_in_its_colour_while_the_text_after_an_edit_is_parsed() {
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
        // the parses run on this thread's runtime: a turn of it ends one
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
            let doc = docs.open_text(document(b2, &sb, "a.rs", "fn main() {}\n"));
            let (i, v) = editor(&mut docs, &mut e, doc, 800.0, 600.0, plain);
            let kw = w.theme.colour(mot::Token::Kw).to_argb();
            let first = text_runs(&frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]));
            assert!(first.iter().all(|r| r.0 != kw), "{first:?}");
            a_turn().await;
            rx.try_recv().expect("the parse never ended");
            let coloured = text_runs(&frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]));
            assert!(coloured.iter().any(|r| r.0 == kw), "{coloured:?}");
            docs.edit(
                b2,
                &mut e,
                v,
                ME,
                Edit {
                    at: 0,
                    del: 0,
                    ins: "x".into(),
                },
            )
            .expect("the edit");
            // the parse is of the text before the edit: its colours stay on their words until the next one ends
            let word = |runs: &[(u32, i32, i32)]| {
                let run = runs.iter().find(|r| r.0 == kw);
                run.map(|r| (r.1, r.2))
            };
            let old = text_runs(&frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]));
            let (was, is) = (word(&coloured), word(&old));
            assert!(
                was.zip(is).is_some_and(|(a, b)| b.0 > a.0 && b.1 == a.1),
                "the keyword is not where it moved to: {coloured:?} {old:?}"
            );
        });
    })
    .unwrap();
}

/// A language that is removed and installed again while its file is open: the next frames are plain, then coloured,
/// with no restart.
#[test]
fn a_language_that_comes_and_goes_changes_the_colours_of_an_open_file() {
    saman::entry(|b2| {
        let (sb, mut e) = engine();
        let mut w = win("dark");
        let mut docs = Documents::new();
        let lock = stig::var("DRGNX_PACK_LOCK").expect("the check sets DRGNX_PACK_LOCK");
        let dir = stig::var("DRGNX_PACK_GRAMMARS").expect("the check sets DRGNX_PACK_GRAMMARS");
        let grammars = Arc::new(
            skald::registry::Grammars::load_lock(
                b2,
                std::path::Path::new(&lock),
                std::path::Path::new(&dir),
            )
            .expect("the pack job's grammars"),
        );
        saman::block_on_current(async {
            let (tx, rx) = std::sync::mpsc::channel();
            let wake: skuggsja::highlight::Wake = Arc::new(move || {
                saman::delivered(tx.send(()), "the wake");
            });
            let with = |languages| mynd::Highlighting {
                grammars: grammars.clone(),
                languages,
                pool: saman::Handle::current().expect("the test's runtime is the pool"),
                limit: 1 << 20,
                wake: wake.clone(),
            };
            let none = Arc::<skald::builtin::Languages>::default();
            docs.set_highlighting(with(none.clone()));
            let doc = docs.open_text(document(b2, &sb, "a.rs", "fn main() {}\n"));
            let (i, _) = editor(&mut docs, &mut e, doc, 800.0, 600.0, plain);
            let kw = w.theme.colour(mot::Token::Kw).to_argb();
            for round in 0..2 {
                let plain = text_runs(&frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]));
                assert!(plain.iter().all(|r| r.0 != kw), "{round}: {plain:?}");
                docs.set_highlighting(with(skald::builtin::opened()));
                frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]);
                a_turn().await;
                rx.try_recv().expect("the parse never ended");
                let coloured = text_runs(&frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]));
                assert!(coloured.iter().any(|r| r.0 == kw), "{round}: {coloured:?}");
                docs.set_highlighting(with(none.clone()));
            }
        });
    })
    .unwrap();
}

#[test]
fn a_text_that_is_read_again_keeps_its_colours_while_it_is_parsed() {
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
            let doc = docs.open_text(document(b2, &sb, "a.rs", "fn main() {}\n"));
            let (i, _) = editor(&mut docs, &mut e, doc, 800.0, 600.0, plain);
            let kw = w.theme.colour(mot::Token::Kw).to_argb();
            frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]);
            a_turn().await;
            rx.try_recv().expect("the parse never ended");
            frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]);
            let again = document(b2, &sb, "a.rs", "fn main() {}\nfn two() {}\n");
            docs.reload_text(&mut e, again);
            // drawn before the parse of the new text can end
            let kept = text_runs(&frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]));
            assert!(kept.iter().any(|r| r.0 == kw), "{kept:?}");
        });
    })
    .unwrap();
}

/// The column where End brings the cursor of view V, from the start of the text.
fn end_col(docs: &mut Documents, e: &mut Engine, v: Obj<ViewModel>) -> usize {
    docs.move_cursor(e, v, Motion::DocStart, false);
    docs.move_cursor(e, v, Motion::LineEnd, false);
    docs.view_cursor(v).expect("a cursor").1
}

#[test]
fn a_file_wraps_as_the_rule_says_for_its_language_and_as_the_user_turns_it() {
    saman::entry(|b2| {
        let (sb, mut e) = engine();
        let mut w = win("dark");
        let mut docs = Documents::new();
        docs.set_wrap_rule(WrapRule {
            all: false,
            languages: vec!["markdown".into()],
        });
        let long = "word ".repeat(100);
        let mut d = document(b2, &sb, "a.md", &long);
        d.language = skjal::LanguageId("markdown".into());
        let doc = docs.open_text(d);
        let (i, v) = editor(&mut docs, &mut e, doc, 400.0, 300.0, |ui, v| {
            ui.view(v).line_numbers().width(Lp(400.0)).height(Lp(300.0));
        });
        frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]);
        let row = end_col(&mut docs, &mut e, v);
        assert!(row < long.len(), "End stops at the row's end: {row}");
        assert_eq!(row % 5, 4, "a row ends after a word: {row}");
        docs.move_cursor(&mut e, v, Motion::LineEnd, false);
        assert_eq!(docs.view_cursor(v).map(|c| c.1), Some(long.len()));

        assert_eq!(docs.toggle_wrap(v), Some(false));
        frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]);
        assert_eq!(end_col(&mut docs, &mut e, v), long.len());
        assert_eq!(docs.toggle_wrap(v), Some(true));
        frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]);
        assert_eq!(end_col(&mut docs, &mut e, v), row);
    })
    .unwrap();
}

#[test]
fn two_views_of_one_file_wrap_each_at_its_own_width() {
    saman::entry(|b2| {
        let (sb, mut e) = engine();
        let mut w = win("dark");
        let mut docs = Documents::new();
        docs.set_wrap_rule(WrapRule {
            all: true,
            languages: Vec::new(),
        });
        let doc = docs.open_text(document(b2, &sb, "a.txt", &"word ".repeat(100)));
        let wide = docs.open_view(&mut e, doc).expect("a view");
        let (i, narrow) = editor(&mut docs, &mut e, doc, 800.0, 600.0, move |ui, v| {
            ui.view(v).width(Lp(300.0)).height(Lp(200.0));
            ui.view(wide).width(Lp(700.0)).height(Lp(200.0));
        });
        frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]);
        let narrow_end = end_col(&mut docs, &mut e, narrow);
        let wide_end = end_col(&mut docs, &mut e, wide);
        assert!(narrow_end < wide_end, "{narrow_end} {wide_end}");
        // one view stops to wrap, the other goes on
        assert_eq!(docs.toggle_wrap(narrow), Some(false));
        frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]);
        assert_eq!(end_col(&mut docs, &mut e, narrow), 500);
        assert_eq!(end_col(&mut docs, &mut e, wide), wide_end);
    })
    .unwrap();
}

// Catches: a column of marks that comes or goes and moves the line at the top of a wrapped view.
#[test]
fn the_line_at_the_top_stays_when_the_column_of_marks_comes_and_goes() {
    saman::entry(|b2| {
        let (sb, mut e) = engine();
        let mut w = win("dark");
        let mut docs = Documents::new();
        docs.set_wrap_rule(WrapRule {
            all: true,
            languages: Vec::new(),
        });
        let long = format!("{}\n", "word ".repeat(30)).repeat(60);
        let doc = docs.open_text(document(b2, &sb, "a.txt", &long));
        let (i, v) = editor(&mut docs, &mut e, doc, 400.0, 300.0, |ui, v| {
            ui.view(v).line_numbers().width(Lp(400.0)).height(Lp(300.0));
        });
        frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]);
        docs.scroll_to_line(v, 40);
        let marks = mynd::Marks {
            dots: [(1, mynd::MarkDot::Bound)].into(),
            stops: Default::default(),
        };
        let first_row = (Lp(5.0), Lp(line_h(b2, &w) as f32 / 2.0));
        for _ in 0..2 {
            assert!(docs.set_marks([(doc, marks.clone())].into()));
            frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]);
            assert_eq!(docs.mark_at(1, first_row), Some((v, 41)));
            assert!(docs.set_marks(Default::default()));
            frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]);
        }
    })
    .unwrap();
}

/// The thumbs of the bar at the lower edge among PRIMS: 12 px less 3 px on each side.
fn side_thumbs(prims: &[Prim]) -> Vec<Rect> {
    prims
        .iter()
        .filter_map(|p| match p {
            Prim::Quad { rect, .. } if rect.h == 6 && rect.w >= 24 => Some(*rect),
            _ => None,
        })
        .collect()
}

#[test]
fn a_line_wider_than_its_view_has_a_bar_at_the_lower_edge_that_moves_the_text() {
    saman::entry(|b2| {
        let (sb, mut e) = engine();
        let mut w = win("dark");
        let mut docs = Documents::new();
        let long = format!("short\n{}\n", "x".repeat(500));
        let doc = docs.open_text(document(b2, &sb, "a.txt", &long));
        let (i, v) = editor(&mut docs, &mut e, doc, 800.0, 600.0, |ui, v| {
            ui.view(v).line_numbers().width(Lp(800.0)).height(Lp(600.0));
        });
        let drawn = |docs: &mut Documents, e: &mut Engine, w: &mut common::Win| {
            side_thumbs(&content_prims(&frame(b2, docs, e, w, 1.0, &[i])))
        };
        let first = drawn(&mut docs, &mut e, &mut w);
        let [thumb] = first[..] else {
            panic!("one bar: {first:?}");
        };
        assert!(thumb.y >= 600 - 12, "at the lower edge: {thumb:?}");

        assert!(docs.wheel(&mut e, 1, (Lp(100.0), Lp(100.0)), Wheel::SideCols(40.0)));
        let moved = drawn(&mut docs, &mut e, &mut w);
        assert!(moved[0].x > thumb.x, "{moved:?}");

        // a press on the track takes the thumb there, and a drag takes it back
        let y = Lp(594.0);
        let (view, grab) = docs.press_bar(1, (Lp(700.0), y)).expect("the bar");
        let far = drawn(&mut docs, &mut e, &mut w)[0].x;
        assert!(far > moved[0].x, "{far}");
        assert!(docs.drag_thumb(view, grab, (Lp(0.0), y)));
        assert_eq!(drawn(&mut docs, &mut e, &mut w)[0].x, thumb.x);

        // wrapped, the text has nothing to the side
        assert_eq!(docs.toggle_wrap(v), Some(true));
        assert_eq!(drawn(&mut docs, &mut e, &mut w), []);
    })
    .unwrap();
}

#[test]
fn a_view_that_is_closed_gives_its_model_to_the_next_one() {
    saman::entry(|b2| {
        let (sb, mut e) = engine();
        let mut docs = Documents::new();
        let doc = docs.open_text(document(b2, &sb, "a.txt", "a\n"));
        let first = docs.open_view(&mut e, doc).expect("a view");
        docs.close_view(first);
        let next = docs.open_view(&mut e, doc).expect("a view");
        assert_eq!(next.key(), first.key());
    })
    .unwrap();
}

/// A view with line numbers over N lines in a W×H pane, drawn once.
fn numbered(
    b: &saman::Blocking,
    sb: &raun::Sandbox,
    (docs, e, w): (&mut Documents, &mut Engine, &mut common::Win),
    n: usize,
) -> (InstanceId, Obj<ViewModel>, Vec<Prim>) {
    let doc = docs.open_text(document(b, sb, "long.txt", &lines(n)));
    let (i, v) = editor(docs, e, doc, 800.0, 600.0, |ui, v| {
        ui.view(v).line_numbers().width(Lp(800.0)).height(Lp(600.0));
    });
    let prims = content_prims(&frame(b, docs, e, w, 1.0, &[i]));
    (i, v, prims)
}

/// The scroll bar's thumbs among PRIMS: 12 px less 3 px on each side.
fn thumbs(prims: &[Prim]) -> usize {
    prims
        .iter()
        .filter(|p| matches!(p, Prim::Quad { rect, .. } if rect.w == 6))
        .count()
}

#[test]
fn a_view_scrolls_by_lines_pages_and_the_wheel_and_stops_at_its_ends() {
    saman::entry(|b2| {
        let (sb, mut e) = engine();
        let mut w = win("dark");
        let mut docs = Documents::new();
        let (_, v, _) = numbered(b2, &sb, (&mut docs, &mut e, &mut w), 100);
        let rows = usize::try_from(600 / line_h(b2, &w)).expect("rows");
        assert!(!docs.scroll_view(v, ScrollBy::Lines(-1)), "above the start");
        assert!(docs.scroll_view(v, ScrollBy::Pages(1)));
        assert_eq!(docs.top_line(v), Some(rows - 1));
        assert!(docs.scroll_view(v, ScrollBy::Bottom));
        // the empty line after the last newline is one more, because this file takes text
        assert_eq!(docs.top_line(v), Some(101 - rows));
        assert!(!docs.scroll_view(v, ScrollBy::Lines(1)), "below the end");
        assert!(docs.scroll_view(v, ScrollBy::Top));
        assert!(docs.wheel(&mut e, 1, (Lp(100.0), Lp(100.0)), Wheel::Rows(3.0)));
        assert_eq!(docs.top_line(v), Some(3));
    })
    .unwrap();
}

#[test]
fn a_press_puts_the_cursor_under_the_pointer_and_the_scroll_bar_jumps() {
    saman::entry(|b2| {
        let (sb, mut e) = engine();
        let mut w = win("dark");
        let mut docs = Documents::new();
        let (_, v, prims) = numbered(b2, &sb, (&mut docs, &mut e, &mut w), 100);
        assert_eq!(thumbs(&prims), 1);
        let lh = line_h(b2, &w) as f32;
        assert!(docs.click_focus(&mut e, 1, (Lp(53.0), Lp(3.0 * lh + 5.0))));
        assert_eq!(docs.view_cursor(v), Some((3, 0)));
        assert_eq!(docs.focused_view(1).map(|f| f.erase()), Some(v.erase()));
        docs.click_focus(&mut e, 1, (Lp(794.0), Lp(598.0)));
        let rows = usize::try_from(600 / line_h(b2, &w)).expect("rows");
        // the empty line after the last newline is one more, because this file takes text
        assert_eq!(docs.top_line(v), Some(101 - rows));
        assert_eq!(
            docs.view_cursor(v),
            Some((3, 0)),
            "the bar moved the cursor"
        );
        docs.goto_line(&mut e, v, 0, 0);
        assert_eq!(docs.top_line(v), Some(0), "the line did not come into view");
    })
    .unwrap();
}

#[test]
fn an_edit_in_a_closed_fold_opens_it() {
    saman::entry(|b2| {
        let (sb, mut e) = engine();
        let mut w = win("dark");
        let mut docs = Documents::new();
        let (_, v, _) = numbered(b2, &sb, (&mut docs, &mut e, &mut w), 100);
        // the lines 3 to 9 are hidden, one cursor in them; each of these lines has 7 chars
        docs.fold_text(&mut e, v, 2 * 7 + 6, 9 * 7 + 6);
        docs.place_cursors(&mut e, v, &[[(0, 0); 2], [(5, 0); 2]]);
        assert_eq!(docs.count_cursors(v), (2, 1), "the fold hides one");
        docs.type_text(b2, &mut e, v, "x", false).expect("typing");
        assert_eq!(docs.count_cursors(v), (2, 0));
    })
    .unwrap();
}

#[test]
fn the_scroll_bar_and_its_marks_count_the_rows_that_a_fold_leaves() {
    saman::entry(|b2| {
        let (sb, mut e) = engine();
        let mut w = win("dark");
        let mut docs = Documents::new();
        let (i, v, _) = numbered(b2, &sb, (&mut docs, &mut e, &mut w), 100);
        let fit = 600 / line_h(b2, &w);
        // the lines 3 to 60 are hidden: 43 rows of the 101 lines stay
        docs.fold_text(&mut e, v, 2 * 7 + 6, 10 * 7 + 50 * 8 + 7);
        docs.place_cursors(&mut e, v, &[[(99, 0); 2], [(0, 0); 2]]);
        assert!(docs.scroll_view(v, ScrollBy::Top));
        assert!(docs.scroll_view(v, ScrollBy::Lines(3)));
        assert_eq!(docs.top_line(v), Some(61), "the first row after the fold");
        assert!(docs.scroll_view(v, ScrollBy::Lines(-1)));
        assert_eq!(docs.top_line(v), Some(2), "the row of the fold");
        assert!(docs.scroll_view(v, ScrollBy::Bottom));
        let last = usize::try_from(43 - fit).expect("rows");
        assert_eq!(docs.top_line(v), Some(last + 58));
        let prims = content_prims(&frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]));
        let thumb = prims.iter().find_map(|p| match p {
            Prim::Quad { rect, .. } if rect.w == 6 => Some(*rect),
            _ => None,
        });
        let thumb = thumb.expect("a thumb");
        assert_eq!((thumb.h, thumb.y + thumb.h), (600 * fit / 43, 600));
        // the cursor in line 99 is in the view, so its mark is on the thumb; the one in line 0 is not
        let on_thumb = |y: f32| y >= thumb.y as f32 && y <= 600.0;
        let marks = docs.cursor_marks(view_block(&docs, i));
        let marks: Vec<bool> = marks.iter().map(|m| on_thumb(m.y.0)).collect();
        assert_eq!(marks, [false, true]);
    })
    .unwrap();
}

#[test]
fn more_cursors_than_the_limit_are_refused_and_the_ones_there_stay() {
    saman::entry(|b2| {
        let (sb, mut e) = engine();
        let mut w = win("dark");
        let mut docs = Documents::new();
        let (_, v, _) = numbered(b2, &sb, (&mut docs, &mut e, &mut w), 100);
        docs.set_user_writer(ME);
        let one = [Sel { anchor: 3, head: 3 }];
        docs.set_cursors(&mut e, v, ME, &one).expect("one cursor");
        let many = vec![one[0]; skjal::CURSORS_MOST + 1];
        let refused = docs
            .set_cursors(&mut e, v, ME, &many)
            .expect_err("too many");
        assert_eq!(refused.kind(), villa::Kind::Refused);
        assert!(refused.message().contains("10,000"), "{refused}");
        assert_eq!(docs.count_cursors(v), (1, 0));
    })
    .unwrap();
}

#[test]
fn the_cursor_is_2_by_17_and_the_current_line_and_the_bar_take_the_whole_width() {
    saman::entry(|b2| {
        let (sb, mut e) = engine();
        let mut w = win("dark");
        let mut docs = Documents::new();
        let (i, v, _) = numbered(b2, &sb, (&mut docs, &mut e, &mut w), 100);
        docs.set_user_writer(ME);
        docs.set_cursors(&mut e, v, ME, &[Sel { anchor: 0, head: 0 }])
            .expect("the cursor");
        // the cursor changes the content layer; the focus draws the caret in the layer over it, so it does not
        let prims = content_prims(&frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]));
        let b = view_block(&docs, i);
        assert!(docs.set_focus(1, b), "a view does not take the focus");
        frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]);
        let caret = docs.caret(b).expect("a focused view shows a caret");
        assert_eq!((caret.y.0, caret.w.0, caret.h.0), (1.0, 2.0, 17.0));
        let lh = line_h(b2, &w);
        let quad = |want: &dyn Fn(&Rect) -> bool| {
            prims
                .iter()
                .any(|p| matches!(p, Prim::Quad { rect, .. } if want(rect)))
        };
        assert!(
            quad(&|r| r.x == 0 && r.y == 0 && r.w == 800 && r.h == lh),
            "the current line's band stops short of the edge"
        );
        // the thumb lies over the text, 3 px in from the view's edge
        assert!(quad(&|r| r.w == 6 && r.x == 800 - 9), "the thumb's place");
    })
    .unwrap();
}

#[test]
fn a_file_that_fits_its_view_has_no_scroll_bar() {
    saman::entry(|b2| {
        let (sb, mut e) = engine();
        let mut w = win("dark");
        let mut docs = Documents::new();
        let (_, _, prims) = numbered(b2, &sb, (&mut docs, &mut e, &mut w), 3);
        assert_eq!(thumbs(&prims), 0);
    })
    .unwrap();
}

#[test]
fn a_text_that_is_read_again_keeps_the_line_at_the_top_and_the_cursor() {
    saman::entry(|b2| {
        let (sb, mut e) = engine();
        let mut w = win("dark");
        let mut docs = Documents::new();
        let (_, v, _) = numbered(b2, &sb, (&mut docs, &mut e, &mut w), 100);
        docs.set_user_writer(ME);
        docs.set_cursors(&mut e, v, ME, &[Sel { anchor: 0, head: 0 }])
            .expect("the cursor");
        assert!(docs.scroll_view(v, ScrollBy::Lines(40)));
        // three lines more above the one at the top
        let longer = format!("new\nnew\nnew\n{}", lines(100));
        docs.reload_text(&mut e, document(b2, &sb, "long.txt", &longer));
        assert_eq!(docs.top_line(v), Some(43));
        assert_eq!(docs.view_cursor(v).map(|c| c.0), Some(0));
    })
    .unwrap();
}

#[test]
fn a_text_that_is_empty_for_a_moment_keeps_the_place_of_its_view() {
    saman::entry(|b2| {
        let (sb, mut e) = engine();
        let mut w = win("dark");
        let mut docs = Documents::new();
        let (i, v, _) = numbered(b2, &sb, (&mut docs, &mut e, &mut w), 100);
        assert!(docs.scroll_view(v, ScrollBy::Lines(40)));
        frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]);
        // a program that writes a file in place cuts it first
        let path = sb.home().join("long.txt");
        docs.reload_text(&mut e, Document::view_bytes(&path, b""));
        frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]);
        docs.reload_text(&mut e, Document::view_bytes(&path, lines(100).as_bytes()));
        assert_eq!(docs.top_line(v), Some(40));
    })
    .unwrap();
}

#[test]
fn a_mapped_text_written_in_place_keeps_the_line_at_the_top() {
    saman::entry(|b2| {
        let (sb, mut e) = engine();
        let mut w = win("dark");
        let mut docs = Documents::new();
        let (i, v, _) = numbered(b2, &sb, (&mut docs, &mut e, &mut w), 100);
        assert!(docs.scroll_view(v, ScrollBy::Lines(40)));
        frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]);
        let longer = format!("new\nnew\nnew\n{}", lines(100));
        let path = sb.home().join("long.txt");
        eitri::fs::write_in_place(b2, &path, longer.as_bytes()).expect("write in place");
        docs.reload_text(&mut e, Document::view_bytes(&path, longer.as_bytes()));
        assert_eq!(docs.top_line(v), Some(43));
    })
    .unwrap();
}

#[test]
fn a_read_only_view_with_the_focus_keeps_its_caret_and_arms_no_timer() {
    saman::entry(|b2| {
        let (sb, mut e) = engine();
        let mut w = win("dark");
        let mut docs = Documents::new();
        let doc = docs.open_text(document(b2, &sb, "long.txt", &lines(3)));
        let (i, v) = editor(&mut docs, &mut e, doc, 800.0, 600.0, |ui, v| {
            ui.view(v).read_only().width(Lp(800.0)).height(Lp(600.0));
        });
        frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]);
        docs.click_focus(&mut e, 1, (Lp(20.0), Lp(5.0)));
        assert_eq!(docs.focused_view(1).map(|f| f.erase()), Some(v.erase()));
        frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]);
        assert_eq!(e.stats().timers, 0, "a read-only view armed a timer");
    })
    .unwrap();
}

/// The right edges of the clips of the code text among COMMITS, without the line numbers.
fn text_right_edges(commits: &[glitnir::layer::LayerCommit], after: i32) -> Vec<i32> {
    content_prims(commits)
        .into_iter()
        .filter_map(|p| match p {
            Prim::Text { run, .. } if run.x >= after => Some(run.clip.x + run.clip.w),
            _ => None,
        })
        .collect()
}

/// A file of TEXT in a view with line numbers, 800 by 600, drawn with the focus and the cursor at CHAR.
fn long_file(
    b: &saman::Blocking,
    sb: &raun::Sandbox,
    (docs, e, w): (&mut Documents, &mut Engine, &mut common::Win),
    text: &str,
    at: usize,
) -> (BlockId, Obj<ViewModel>, Vec<glitnir::layer::LayerCommit>) {
    let doc = docs.open_text(document(b, sb, "wide.txt", text));
    let (i, v) = editor(docs, e, doc, 800.0, 600.0, |ui, v| {
        ui.view(v).line_numbers().width(Lp(800.0)).height(Lp(600.0));
    });
    frame(b, docs, e, w, 1.0, &[i]);
    docs.set_user_writer(ME);
    docs.set_cursors(
        e,
        v,
        ME,
        &[Sel {
            anchor: at,
            head: at,
        }],
    )
    .expect("the cursor");
    let block = view_block(docs, i);
    assert!(docs.set_focus(1, block), "a view does not take the focus");
    let commits = frame(b, docs, e, w, 1.0, &[i]);
    (block, v, commits)
}

#[test]
fn the_text_of_a_file_ends_12_px_before_the_edge_with_and_without_a_thumb() {
    saman::entry(|b2| {
        for more in [0, 100] {
            let (sb, mut e) = engine();
            let mut w = win("dark");
            let mut docs = Documents::new();
            let text = format!("{}\n{}", "x".repeat(300), lines(more));
            let (_, _, commits) = long_file(b2, &sb, (&mut docs, &mut e, &mut w), &text, 0);
            let edges = text_right_edges(&commits, 53);
            assert_eq!(
                edges.iter().max(),
                Some(&(800 - 12)),
                "{more} lines: {edges:?}"
            );
            // the band of the current line still goes to the edge
            let lh = line_h(b2, &w);
            assert!(
                content_prims(&commits).iter().any(|p| matches!(
                    p,
                    Prim::Quad { rect, .. } if rect.x == 0 && rect.w == 800 && rect.h == lh
                )),
                "{more} lines: the band stops short of the edge"
            );
        }
    })
    .unwrap();
}

#[test]
fn the_pointer_and_the_caret_stop_where_the_text_stops() {
    saman::entry(|b2| {
        let (sb, mut e) = engine();
        let mut w = win("dark");
        let mut docs = Documents::new();
        let text = format!("{}\n", "x".repeat(300));
        // the cursor is at a column that does not show
        let (block, v, commits) = long_file(b2, &sb, (&mut docs, &mut e, &mut w), &text, 200);
        assert_eq!(docs.caret(block), None, "a caret past the edge of the text");
        let run = row_run(&content_prims(&commits), 0, line_h(b2, &w));
        // the strip of the thumb, in a file that has none: the last whole column, so that the caret shows
        docs.click_focus(&mut e, 1, (Lp(796.0), Lp(5.0)));
        let room = 800 - 12 - 53 - 2;
        let last = run
            .glyphs
            .iter()
            .rposition(|g| g.x <= room)
            .expect("a column in view");
        assert_eq!(docs.view_cursor(v), Some((0, last)));
        let shown = docs.instances();
        frame(b2, &mut docs, &mut e, &mut w, 1.0, &shown);
        assert!(docs.caret(block).is_some(), "the caret does not show");
    })
    .unwrap();
}

#[test]
fn each_window_ends_the_text_of_its_view_12_px_before_its_own_edge() {
    saman::entry(|b2| {
        let (sb, mut e) = engine();
        let mut w = win("dark");
        let mut docs = Documents::new();
        let doc = docs.open_text(document(b2, &sb, "wide.txt", &"x".repeat(300)));
        for (window, width) in [(1, 800.0_f32), (2, 500.0)] {
            let v = docs.open_view(&mut e, doc).expect("open the view");
            let name = format!("editor-{window}");
            docs.register(&name, move |ui, _| {
                ui.view(v).line_numbers().width(Lp(width)).height(Lp(600.0));
                Ok(())
            });
            let mut place = at(width, 600.0);
            place.window = window;
            let i = docs
                .open(&mut e, &name, Args::new(), place)
                .expect("open the editor");
            let commits = docs
                .frame(
                    b2,
                    WindowFrame {
                        engine: &mut e,
                        window,
                        scale: scale(1.0),
                        fonts: &w.fonts,
                        cache: &mut w.cache,
                        atlases: &mut w.atlases,
                        theme: &w.theme,
                    },
                    &[i],
                )
                .expect("the frame");
            let edges = text_right_edges(&commits, 53);
            assert_eq!(edges.iter().max(), Some(&(width as i32 - 12)), "{window}");
        }
    })
    .unwrap();
}

/// The drawn run of the text of row ROW of a view at the window's top, rows LH device px high: the longest run of the
/// row (its number is short).
fn row_run(prims: &[Prim], row: i32, lh: i32) -> glitnir::text::TextRun {
    prims
        .iter()
        .filter_map(|p| match p {
            Prim::Text { run, .. } if run.clip.y == row * lh => Some(run),
            _ => None,
        })
        .max_by_key(|run| run.glyphs.len())
        .cloned()
        .expect("the text of the row")
}

/// The x of the edge before the drawn char AT of RUN (device px, the run's end for the char after the last).
fn edge(run: &glitnir::text::TextRun, at: usize) -> i32 {
    run.x + run.glyphs.get(at).map_or_else(|| run.width(), |g| g.x)
}

/// The prims on the screen: a frame that draws the text again gives them all, one that moves the caret only gives none.
fn keep(screen: &mut Vec<Prim>, commits: &[glitnir::layer::LayerCommit]) {
    let now = content_prims(commits);
    if !now.is_empty() {
        *screen = now;
    }
}

const WIDE: &str = "\tab 返信 cd\t\tefgh 返信 ij";

#[test]
fn the_caret_stands_at_the_edge_of_the_drawn_text_and_a_click_there_gives_its_column() {
    saman::entry(|b2| {
        let long = "0123456789".repeat(20);
        let text = format!("{long}\n{WIDE}\n");
        let drawn = skuggsja::tabs::offsets(WIDE, 4);
        // the columns of the long line: the start, in the view, past the view's edge and the end; then each of the line
        // with tabs and wide characters
        let places: Vec<(usize, usize, usize)> = [0, 45, 89, 150, 173, 200]
            .into_iter()
            .map(|col| (0, col, col))
            .chain(drawn.iter().enumerate().map(|(col, at)| (1, col, *at)))
            .collect();
        for s in [1.0f32, 1.25, 2.0] {
            let (sb, mut e) = engine();
            let mut w = win("dark");
            let mut docs = Documents::new();
            let doc = docs.open_text(document(b2, &sb, "wide.txt", &text));
            let (i, v) = editor(&mut docs, &mut e, doc, 800.0, 600.0, |ui, v| {
                ui.view(v).line_numbers().width(Lp(800.0)).height(Lp(600.0));
            });
            docs.set_user_writer(ME);
            let mut screen = Vec::new();
            keep(&mut screen, &frame(b2, &mut docs, &mut e, &mut w, s, &[i]));
            let block = view_block(&docs, i);
            assert!(docs.set_focus(1, block), "a view does not take the focus");
            keep(&mut screen, &frame(b2, &mut docs, &mut e, &mut w, s, &[i]));
            let lh = w
                .fonts
                .metrics(b2, stafr::Role::Code, &scale(s))
                .line_height
                .0;
            // the text of a line that the view is not moved to the side of starts here
            let origin = row_run(&screen, 0, lh).x;
            for &(line, col, at) in &places {
                docs.goto_line(&mut e, v, line, col);
                keep(&mut screen, &frame(b2, &mut docs, &mut e, &mut w, s, &[i]));
                let run = row_run(&screen, line as i32, lh);
                let caret = docs.caret(block).expect("the caret shows");
                let x = (caret.x.0 * s).round() as i32;
                assert_eq!(x, edge(&run, at), "scale {s}, line {line}, column {col}");
                assert!(x >= origin, "scale {s}: the caret is out of the view");
                let y = Lp((line as f32 * lh as f32 + 4.0) / s);
                docs.click_focus(&mut e, 1, (caret.x, y));
                assert_eq!(
                    docs.view_cursor(v),
                    Some((line, col)),
                    "scale {s}: a click at the caret"
                );
            }
        }
    })
    .unwrap();
}

#[test]
fn both_ends_of_a_selection_stand_at_the_edges_of_the_drawn_text() {
    saman::entry(|b2| {
        let drawn = skuggsja::tabs::offsets(WIDE, 4);
        let wide: Vec<usize> = WIDE
            .chars()
            .enumerate()
            .filter(|(_, c)| *c == '返')
            .map(|(i, _)| i)
            .collect();
        for s in [1.0f32, 1.25, 2.0] {
            for (from, to) in [(wide[0], wide[1] + 4), (wide[1] + 1, wide[1] + 5)] {
                let (sb, mut e) = engine();
                let mut w = win("dark");
                let mut docs = Documents::new();
                let doc = docs.open_text(document(b2, &sb, "wide.txt", WIDE));
                let (i, v) = editor(&mut docs, &mut e, doc, 800.0, 600.0, |ui, v| {
                    ui.view(v).line_numbers().width(Lp(800.0)).height(Lp(600.0));
                });
                docs.set_user_writer(ME);
                let mut screen = Vec::new();
                keep(&mut screen, &frame(b2, &mut docs, &mut e, &mut w, s, &[i]));
                docs.set_cursors(
                    &mut e,
                    v,
                    ME,
                    &[Sel {
                        anchor: from,
                        head: to,
                    }],
                )
                .expect("the selection");
                keep(&mut screen, &frame(b2, &mut docs, &mut e, &mut w, s, &[i]));
                let lh = w
                    .fonts
                    .metrics(b2, stafr::Role::Code, &scale(s))
                    .line_height
                    .0;
                let run = row_run(&screen, 0, lh);
                let block = view_block(&docs, i);
                let (_, r) = docs
                    .view_decorations(block)
                    .into_iter()
                    .find(|(d, _)| *d == Deco::Selection)
                    .expect("the selection is drawn");
                let ends = (
                    (r.x.0 * s).round() as i32,
                    ((r.x.0 + r.w.0) * s).round() as i32,
                );
                assert_eq!(
                    ends,
                    (edge(&run, drawn[from]), edge(&run, drawn[to])),
                    "scale {s}, chars {from}..{to}"
                );
            }
        }
    })
    .unwrap();
}

#[test]
fn lines_from_the_disk_are_marked_until_the_main_cursor_comes_to_them() {
    saman::entry(|b2| {
        for theme in ["dark", "high-contrast"] {
            let (sb, mut e) = engine();
            let mut w = win(theme);
            let mut docs = Documents::new();
            let doc = docs.open_text(document(b2, &sb, "came.txt", &lines(100)));
            let (i, v) = editor(&mut docs, &mut e, doc, 800.0, 600.0, |ui, v| {
                ui.view(v).line_numbers().width(Lp(800.0)).height(Lp(600.0));
            });
            docs.set_user_writer(ME);
            let mine = Edit {
                at: 0,
                del: 0,
                ins: "my ".into(),
            };
            docs.edit(b2, &mut e, v, ME, mine).expect("typing");
            // two lines that touch, one that goes, and one below the view
            let now = lines(100)
                .replace("line 3\nline 4\n", "LINE 3\nLINE 4\n")
                .replace("line 10\n", "")
                .replace("line 80\n", "LINE 80\n");
            let began = docs.text_doc(doc, |d| d.disk()).expect("the document");
            let found = skjal::OnDisk::of(skjal::Found::of(now.as_bytes()));
            docs.store().look(b2, doc, began, &found).expect("the look");
            frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]);
            let block = view_block(&docs, i);
            let lh = line_h(b2, &w) as f32;
            let (came, marks) = docs.from_disk(block);
            let places: Vec<(f32, f32)> = came.iter().map(|r| (r.y.0, r.h.0)).collect();
            assert_eq!(places, [(3.0 * lh, 2.0 * lh), (10.0 * lh - 1.0, 2.0)]);
            assert_eq!(came[0].w.0, 800.0, "the whole row");
            assert_eq!(marks.len(), 3, "one for each block, also below the view");
            // another writer's cursor is not the user
            let at4 = line_start(&docs, doc, 4);
            let there = [Sel {
                anchor: at4,
                head: at4,
            }];
            docs.set_cursors(&mut e, v, ALICE, &there)
                .expect("a cursor");
            assert_eq!(docs.text_doc(doc, |d| d.came_count()).ok(), Some(4));
            docs.set_cursors(&mut e, v, ME, &there).expect("a cursor");
            frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]);
            let (came, marks) = docs.from_disk(block);
            assert_eq!((came.len(), marks.len()), (1, 2), "{theme}");
        }
    })
    .unwrap();
}

#[test]
fn high_contrast_draws_selected_code_in_the_text_colour() {
    saman::entry(|b2| {
        let lock = stig::var("DRGNX_PACK_LOCK").expect("the check sets DRGNX_PACK_LOCK");
        let dir = stig::var("DRGNX_PACK_GRAMMARS").expect("the check sets DRGNX_PACK_GRAMMARS");
        for theme in ["high-contrast", "dark"] {
            let (sb, mut e) = engine();
            let mut w = win(theme);
            let mut docs = Documents::new();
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
                let doc = docs.open_text(document(b2, &sb, "a.rs", "fn main() { return; }\n"));
                let (i, v) = editor(&mut docs, &mut e, doc, 800.0, 600.0, plain);
                docs.set_user_writer(ME);
                let mut screen = Vec::new();
                keep(
                    &mut screen,
                    &frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]),
                );
                a_turn().await;
                rx.try_recv().expect("the parse never ended");
                keep(
                    &mut screen,
                    &frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]),
                );
                // `fn` and `main`: a keyword and a function's name
                docs.set_cursors(&mut e, v, ME, &[Sel { anchor: 0, head: 7 }])
                    .expect("the selection");
                keep(
                    &mut screen,
                    &frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]),
                );
                let block = view_block(&docs, i);
                let (_, r) = docs
                    .view_decorations(block)
                    .into_iter()
                    .find(|(d, _)| *d == Deco::Selection)
                    .expect("the selection is drawn");
                let end = (r.x.0 + r.w.0) as i32;
                // the colours of the text that shows in the selection, and past it
                let (mut inside, mut past) = (Vec::new(), Vec::new());
                for p in &screen {
                    let Prim::Text { run, .. } = p else {
                        continue;
                    };
                    for g in run.visible().iter() {
                        let x = run.x + g.x;
                        if x >= run.clip.x && x + g.adv <= run.clip.x + run.clip.w {
                            if x + g.adv <= end {
                                inside.push(run.color);
                            } else if x >= end {
                                past.push(run.color);
                            }
                        }
                    }
                }
                let fg = w.theme.colour(mot::Token::Fg).to_argb();
                let kw = w.theme.colour(mot::Token::Kw).to_argb();
                assert!(!inside.is_empty(), "{theme}: no text in the selection");
                if theme == "high-contrast" {
                    assert!(inside.iter().all(|c| *c == fg), "{inside:?}");
                } else {
                    assert!(inside.contains(&kw), "{inside:?}");
                }
                assert!(past.contains(&kw), "{theme}: {past:?}");
            });
        }
    })
    .unwrap();
}
