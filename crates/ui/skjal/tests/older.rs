//! Undo through saves and restarts: the steps that a save wrote are read back from the journal and from the packs of the
//! history, each one time.
//!
//! test-pattern: pure (D) and property (P) over real files in the sandbox's temp HOME, with the history owner; no hub.

use std::path::{Path, PathBuf};

use proptest::prelude::*;
use skjal::history::{End, Timeline};
use skjal::{Document, Found, Grow, How, NewStep, OnDisk, Undone};
use skra::history::{History, Limits};
use skra::{Caret, JournalPos, Keep, WriterId};
use vefr::Edit;

fn at(p: usize) -> Caret {
    Caret { anchor: p, head: p }
}

fn text(d: &Document) -> String {
    d.buffer().slice(0..d.buffer().len_chars())
}

struct Editor {
    sb: raun::Sandbox,
    history: History,
    path: PathBuf,
    /// Each run of the program has a writer of its own.
    runs: u8,
}

fn journals(sb: &raun::Sandbox) -> PathBuf {
    sb.home().join("journals")
}

impl Editor {
    fn new(b: &saman::Blocking, start: &str) -> (Editor, Document) {
        let sb = raun::Sandbox::new();
        let dir = sb.home().join("text-history");
        let history = History::start(b, dir, journals(&sb), Limits::default()).expect("the owner");
        assert!(history.kept());
        let path = sb.home().join("a.txt");
        eitri::replace_file(b, &path, start.as_bytes()).expect("write the file");
        let d =
            Document::open_bytes(&path, start.as_bytes(), None).with_journal_root(journals(&sb));
        let editor = Editor {
            sb,
            history,
            path,
            runs: 1,
        };
        (editor, d)
    }

    fn me(&self) -> WriterId {
        WriterId([self.runs; 16])
    }

    /// The document after the editor ended and started again.
    fn restart(&mut self, b: &saman::Blocking, d: Document) -> Document {
        d.sync_journal(b).expect("sync");
        drop(d);
        self.runs += 1;
        let now = eitri::fs::read(b, &self.path).expect("the file");
        let now = OnDisk::of(Found::of(&now));
        Document::restore_text(b, &journals(&self.sb), &self.path, &now, None).expect("restart")
    }

    /// The file is written, and the journal drops what the hub has: all of it.
    fn save(&self, b: &saman::Blocking, d: &mut Document) {
        let receipt = d.save_job().expect("a job").run(b).expect("a save");
        d.saved(receipt).expect("the receipt");
        let all = JournalPos {
            segment: u32::MAX,
            offset: 0,
        };
        if let Some(after) = d.after_save() {
            after.run(b, Keep::Text, Some(all)).expect("settled");
        }
    }

    fn type_end(&self, b: &saman::Blocking, d: &mut Document, s: &str) {
        let p = d.buffer().len_chars();
        let step = NewStep {
            user: true,
            before: vec![at(p)],
            after: vec![at(p + s.chars().count())],
            how: How::Grow(Grow::Type),
            ..NewStep::by(
                self.me(),
                vec![Edit {
                    at: p,
                    del: 0,
                    ins: s.into(),
                }],
            )
        };
        d.step(b, step).expect("typing");
        d.seal(self.me(), true);
    }

    fn undo(&self, b: &saman::Blocking, d: &mut Document) -> Undone {
        d.undo(b, self.me(), true, false, Vec::new()).expect("undo")
    }

    fn redo(&self, b: &saman::Blocking, d: &mut Document) -> Undone {
        d.undo(b, self.me(), true, true, Vec::new()).expect("redo")
    }

    /// The texts that one undo after the other gives, until there is none.
    fn back(&self, b: &saman::Blocking, d: &mut Document) -> Vec<String> {
        let mut texts = Vec::new();
        while let Undone::Done(_) = self.undo(b, d) {
            texts.push(text(d));
        }
        texts
    }
}

#[test]
fn undo_past_a_save_then_restart_then_undo_never_takes_a_change_back_twice() {
    saman::entry(|b| {
        let (mut ed, mut d) = Editor::new(b, "");
        ed.type_end(b, &mut d, "one ");
        ed.save(b, &mut d);
        ed.type_end(b, &mut d, "two ");
        ed.save(b, &mut d);
        ed.type_end(b, &mut d, "three");
        ed.save(b, &mut d);
        assert!(matches!(ed.undo(b, &mut d), Undone::Done(_)));
        assert_eq!(text(&d), "one two ");
        let mut d = ed.restart(b, d);
        assert_eq!(text(&d), "one two ", "the unsaved undo is there");
        assert_eq!(ed.back(b, &mut d), ["one ", ""]);
        ed.history.end(b);
    })
    .unwrap();
}

#[test]
fn redo_after_a_restart_gives_the_change_that_was_undone_last() {
    saman::entry(|b| {
        let (mut ed, mut d) = Editor::new(b, "");
        ed.type_end(b, &mut d, "a");
        ed.type_end(b, &mut d, "b");
        ed.save(b, &mut d);
        ed.undo(b, &mut d);
        ed.save(b, &mut d);
        let mut d = ed.restart(b, d);
        assert_eq!(text(&d), "a");
        assert!(matches!(ed.redo(b, &mut d), Undone::Done(_)));
        assert_eq!(text(&d), "ab");
        ed.history.end(b);
    })
    .unwrap();
}

#[test]
fn a_save_between_an_undo_and_a_restart_changes_nothing() {
    saman::entry(|b| {
        let (mut ed, mut d) = Editor::new(b, "x");
        ed.type_end(b, &mut d, "a");
        ed.type_end(b, &mut d, "b");
        ed.undo(b, &mut d);
        ed.save(b, &mut d);
        let mut d = ed.restart(b, d);
        assert_eq!(ed.back(b, &mut d), ["x"]);
        ed.history.end(b);
    })
    .unwrap();
}

#[test]
fn a_file_changed_while_it_was_closed_ends_the_undo_with_the_gap() {
    saman::entry(|b| {
        let (mut ed, mut d) = Editor::new(b, "");
        ed.type_end(b, &mut d, "a");
        ed.save(b, &mut d);
        eitri::replace_file(b, &ed.path, b"other").expect("another program");
        let mut d = ed.restart(b, d);
        let got = ed.undo(b, &mut d);
        assert!(matches!(got, Undone::End(End::Gap { .. })), "{got:?}");
        assert_eq!(text(&d), "other");
        ed.history.end(b);
    })
    .unwrap();
}

#[test]
fn a_secret_is_in_no_pack_and_the_undo_stops_there() {
    saman::entry(|b| {
        let (mut ed, mut d) = Editor::new(b, "");
        let key = format!("ghp_{}", "a".repeat(40));
        ed.type_end(b, &mut d, &key);
        ed.save(b, &mut d);
        let p = d.buffer().len_chars();
        let step = NewStep {
            user: true,
            ..NewStep::by(
                ed.me(),
                vec![Edit {
                    at: 0,
                    del: p,
                    ins: "clean".into(),
                }],
            )
        };
        d.step(b, step).expect("the secret goes");
        ed.save(b, &mut d);
        ed.type_end(b, &mut d, "!");
        ed.save(b, &mut d);
        assert_eq!(
            found(b, ed.sb.home().join("text-history").as_path(), "ghp_"),
            0
        );
        let mut d = ed.restart(b, d);
        assert_eq!(ed.back(b, &mut d), ["clean"]);
        ed.history.end(b);
    })
    .unwrap();
}

/// How many files under `dir` hold `what`.
fn found(b: &saman::Blocking, dir: &Path, what: &str) -> usize {
    let mut n = 0;
    for entry in eitri::fs::read_dir(b, dir).expect("the folder") {
        let path = entry.expect("an entry").path();
        if eitri::fs::read_dir(b, &path).is_ok() {
            n += found(b, &path, what);
        } else {
            let bytes = eitri::fs::read(b, &path).expect("a file");
            // a pack is compressed; the other files are not
            let bytes = skra::history::unpacked(&bytes).unwrap_or(bytes);
            n += usize::from(bytes.windows(what.len()).any(|w| w == what.as_bytes()));
        }
    }
    n
}

#[test]
fn the_list_of_changes_gives_the_text_before_each_one() {
    saman::entry(|b| {
        let (ed, mut d) = Editor::new(b, "x");
        for s in ["a", "b", "c"] {
            ed.type_end(b, &mut d, s);
            ed.save(b, &mut d);
        }
        // and one that no save wrote
        ed.type_end(b, &mut d, "d");
        d.sync_journal(b).expect("sync");
        let mut list = Timeline::read(b, &ed.history, &ed.path).expect("the list");
        let now = d.buffer().rope();
        list.settle(now);
        let before: Vec<String> = (0..list.changes.len())
            .map(|i| list.state(now, i).expect("a text").text)
            .map(|t| String::from_utf8(t.to_vec().expect("bytes")).expect("text"))
            .collect();
        assert_eq!(before, ["x", "xa", "xab", "xabc"]);
        ed.history.end(b);
    })
    .unwrap();
}

// Proves: a change that is taken out is one step of the user, and one undo of it gives the text back.
#[test]
fn take_out_then_undo_gives_the_same_text() {
    saman::entry(|b| {
        let (ed, mut d) = Editor::new(b, "one\n");
        for s in ["two\n", "three\n", "four\n"] {
            ed.type_end(b, &mut d, s);
        }
        d.sync_journal(b).expect("sync");
        let list = Timeline::read(b, &ed.history, &ed.path).expect("the list");
        let was = text(&d);
        let out = list.take_out(d.buffer().rope(), &(1..2)).expect("it can");
        let step = NewStep {
            user: true,
            made: skra::Made::TakenOut,
            ..NewStep::by(ed.me(), out.edits(|_| false))
        };
        d.step(b, step).expect("one step");
        assert_eq!(text(&d), "one\ntwo\nfour\n");
        assert!(matches!(ed.undo(b, &mut d), Undone::Done(_)));
        assert_eq!(text(&d), was);
        ed.history.end(b);
    })
    .unwrap();
}

/// The cost of a long history (docs/develop/history.md, "Cost"): the read is on the thread that reads the file, never on
/// the UI thread. The numbers are printed, not asserted: a runner's load changes them.
#[test]
fn measure_the_open_of_a_file_with_a_long_history() {
    saman::entry(|b| {
        let (mut ed, mut d) = Editor::new(b, "");
        for i in 0..20_000 {
            ed.type_end(b, &mut d, "a");
            if i % 500 == 499 {
                ed.save(b, &mut d);
            }
        }
        ed.save(b, &mut d);
        let from = stund::real::Instant::now();
        let list = Timeline::read(b, &ed.history, &ed.path).expect("the list");
        let read = from.elapsed().as_secs_f64();
        let from = stund::real::Instant::now();
        let d = ed.restart(b, d);
        let open = from.elapsed().as_secs_f64();
        annall::cli_out(&format!(
            "a history of {} changes: the list in {read:.3} s, the open of the file in {open:.3} s",
            list.changes.len()
        ))
        .expect("the numbers");
        assert_eq!(list.changes.len(), 20_000);
        assert_eq!(text(&d).len(), 20_000);
        ed.history.end(b);
    })
    .unwrap();
}

#[derive(Clone, Debug)]
enum Act {
    Type(u8),
    Undo,
    Redo,
    Save,
    Restart,
}

fn act() -> impl Strategy<Value = Act> {
    prop_oneof![
        4 => (b'a'..=b'e').prop_map(Act::Type),
        3 => Just(Act::Undo),
        2 => Just(Act::Redo),
        2 => Just(Act::Save),
        1 => Just(Act::Restart),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]

    /// After a restart the undo goes back through the same texts as before it.
    #[test]
    fn a_restart_keeps_every_step_of_the_undo_one_time(acts in prop::collection::vec(act(), 1..24)) {
        saman::entry(|b| {
            let (mut ed, mut d) = Editor::new(b, "");
            for a in &acts {
                match a {
                    Act::Type(c) => ed.type_end(b, &mut d, &char::from(*c).to_string()),
                    Act::Undo => drop(ed.undo(b, &mut d)),
                    Act::Redo => drop(ed.redo(b, &mut d)),
                    Act::Save => ed.save(b, &mut d),
                    Act::Restart => d = ed.restart(b, d),
                }
            }
            let now = text(&d);
            let before = ed.back(b, &mut d);
            for _ in 0..before.len() {
                ed.redo(b, &mut d);
            }
            assert_eq!(text(&d), now);
            let mut d = ed.restart(b, d);
            assert_eq!(ed.back(b, &mut d), before);
            ed.history.end(b);
        })
        .unwrap();
    }
}
