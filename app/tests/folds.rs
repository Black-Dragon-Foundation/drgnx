//! The fold commands: recursive fold and unfold, the hidden-line summary, a reload that keeps folds on their anchors,
//! positions in `vefr` chars, and no hub method on any fold (a read-only document included).
//!
//! test-pattern: pure (D) over a `vefr::Buffer`, a `skjal::View` and the `hlidskjalf` model; commands run through the
//! linked registry.

use drgnx::folds::{self, FoldAction};
use hlidskjalf::Model;
use skjal::{Document, ReqId, StreamPort, UndoScope, View};
use skra::{DocId, StreamId, WriterId};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use vefr::{Buffer, Edit, Stamp, WriterKey};

/// Two functions; the first holds a block, so there are three foldable blocks:
/// fn a (lines 0-4), the `if` in it (lines 1-2) and fn b (lines 6-7).
const CODE: &str = "fn a() {\n  if x {\n    y\n  }\n  z\n}\nfn b() {\n  w\n}\n";

struct Doc {
    buf: Buffer,
    view: View,
    model: Model,
    seq: u64,
}

impl Doc {
    fn new(text: &str) -> Doc {
        let buf = Buffer::from_bytes(text.as_bytes());
        let model = folds::model(&buf, 8).expect("a model");
        Doc {
            buf,
            view: View::new(DocId(1)),
            model,
            seq: 0,
        }
    }

    fn run(&mut self, b: &saman::Blocking, act: FoldAction, at: usize) {
        folds::apply(b, act, &self.buf, &mut self.view, &mut self.model, at)
            .expect("a fold command");
    }

    fn folded(&self) -> Vec<(usize, usize)> {
        self.view.folds.ranges(&self.buf).expect("ranges")
    }

    /// Inserts INS at char AT, tells the model, and reloads the folds.
    fn type_at(&mut self, b: &saman::Blocking, at: usize, ins: &str) {
        self.buf
            .apply(
                Edit {
                    at,
                    del: 0,
                    ins: ins.into(),
                },
                Stamp {
                    writer: WriterKey([1; 16]),
                    seq: self.seq,
                },
            )
            .expect("an edit");
        self.seq += 1;
        let n = ins.chars().count();
        self.model
            .edit(b, at as u64, at as u64, (at + n) as u64, &self.buf)
            .expect("the model takes the edit");
        folds::reload(&self.buf, &mut self.view, &mut self.model).expect("a reload");
    }
}

#[test]
fn recursive_folds_and_unfolds_the_blocks_inside() {
    saman::entry(|b| {
        let mut d = Doc::new(CODE);
        // fn a folds with the `if` inside it
        d.run(b, FoldAction::Toggle, 0);
        let a_end = CODE.find("  z\n").expect("z") + 3;
        let if_end = CODE.find("    y").expect("y") + 5;
        assert_eq!(
            d.folded(),
            vec![(8, a_end), (17, if_end)],
            "the outer block and the block inside it"
        );
        // toggled again, on its first line: both unfold
        d.run(b, FoldAction::Toggle, 0);
        assert!(d.folded().is_empty());
        // all, then none
        d.run(b, FoldAction::All, 0);
        assert_eq!(d.folded().len(), 3);
        d.run(b, FoldAction::None, 0);
        assert!(d.folded().is_empty());
        assert_eq!(d.model.hidden_count(), 0);
    })
    .unwrap();
}

#[test]
fn the_summary_counts_the_hidden_lines() {
    saman::entry(|b| {
        let mut d = Doc::new(CODE);
        d.run(b, FoldAction::Toggle, 0);
        // the model is told the hidden ranges: fn a hides its lines 1-4, the `if` its line 2
        let got = d.model.hidden_in(b, 0, CODE.len() as u64);
        assert_eq!(got, [(0, 4, None), (1, 1, None)]);
    })
    .unwrap();
}

#[test]
fn a_fold_moved_down_by_a_reload_follows_its_anchors_and_one_whose_line_changed_is_dropped() {
    saman::entry(|b| {
        let mut d = Doc::new(CODE);
        let b_line = CODE.find("fn b").expect("fn b");
        d.run(b, FoldAction::Toggle, 0);
        d.run(b, FoldAction::Toggle, b_line);
        let before = d.folded();
        assert_eq!(before.len(), 3);
        // a comment line typed above everything: the folds move down by its length
        d.type_at(b, 0, "// c\n");
        let after = d.folded();
        assert_eq!(
            after,
            before
                .iter()
                .map(|&(a, b)| (a + 5, b + 5))
                .collect::<Vec<_>>(),
            "every fold follows its anchors"
        );
        // a char typed in fn b's first line: that fold is dropped, the others stay
        let b_now = b_line + 5;
        d.type_at(b, b_now + 3, "x");
        let left = d.folded();
        assert_eq!(left.len(), 2, "{left:?}");
        assert!(left.iter().all(|&(a, _)| a < b_now), "fn b's fold went");
        assert_eq!(d.model.hidden_count(), 2, "the model is told what is left");
    })
    .unwrap();
}

#[test]
fn positions_are_vefr_chars() {
    saman::entry(|b| {
        // "fn 日本() {" is 9 chars (not 13 bytes); "  😀" is 3 chars, "  x" 3
        let text = "fn 日本() {\n  😀\n  x\n}\n";
        let mut d = Doc::new(text);
        d.run(b, FoldAction::Toggle, 0);
        assert_eq!(
            d.folded(),
            vec![(9, 17)],
            "from the end of line 0 to the end of line 2, in chars"
        );
        assert_eq!(d.buf.slice(9..17), "\n  😀\n  x");
    })
    .unwrap();
}

/// A port that counts every call: folding never makes one.
struct NoHub {
    calls: AtomicUsize,
    root: PathBuf,
}

impl StreamPort for NoHub {
    fn undo(&self, _s: StreamId, _w: WriterId, _scope: UndoScope, _req: ReqId) {
        self.calls.fetch_add(1, Ordering::SeqCst);
    }

    fn journal_root(&self) -> PathBuf {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.root.clone()
    }

    fn taken(&self, _doc: skra::DocId) -> Option<skra::JournalPos> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        None
    }
}

#[test]
fn folding_calls_no_hub_method() {
    saman::entry(|b2| {
        let sb = raun::Sandbox::new();
        let path = sb.home().join("a.rs");
        saman::entry(|b| eitri::fs::write(b, &path, CODE.as_bytes()))
            .expect("a thread no runtime owns")
            .expect("a file in the sandbox");
        let hub = NoHub {
            calls: AtomicUsize::new(0),
            root: sb.home().join("journals"),
        };
        // a read-only document: its text cannot change, and folding still works
        let mut doc = Document::open_file(b2, &path, true).expect("open");
        assert!(doc.read_only());
        let reg = bod::Registry::linked().expect("registry");
        let mut view = View::new(doc.id);
        let mut model = folds::model(doc.buffer(), 8).expect("a model");
        for (id, want) in [
            ("fold.toggle", FoldAction::Toggle),
            ("fold.all", FoldAction::All),
            ("fold.none", FoldAction::None),
        ] {
            let act = folds::run(&reg, id).expect("the command");
            assert_eq!(act, want, "{id}");
            folds::apply(b2, act, doc.buffer(), &mut view, &mut model, 0)
                .expect("folds on a read-only text");
        }
        assert!(view.folds.ranges(doc.buffer()).expect("ranges").is_empty());
        folds::apply(b2, FoldAction::All, doc.buffer(), &mut view, &mut model, 0)
            .expect("fold all");
        assert_eq!(view.folds.ranges(doc.buffer()).expect("ranges").len(), 3);
        assert_eq!(
            hub.calls.load(Ordering::SeqCst),
            0,
            "no hub method was called"
        );
        let refused = doc.edit(
            b2,
            WriterId([1; 16]),
            Edit {
                at: 0,
                del: 0,
                ins: "x".into(),
            },
        );
        assert!(refused.is_err(), "the document is read-only");
    })
    .unwrap();
}
