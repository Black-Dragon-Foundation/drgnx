//! The list of the changes of a file: the text of an older time, for a part of the file too, and one change taken out.
//!
//! test-pattern: pure (D) and property (P) over made-up histories; no disk, no hub.

use std::ops::Range;

use proptest::prelude::*;
use skjal::history::{Cannot, Kind, MarkKind, Picture, Row, Stop, TakeOut, Timeline, moved_along};
use skra::history::{Entry, Why};
use skra::{DocId, EventId, Made, Step, StepEdit, StepKind, Version, WriterId};
use vefr::{Edit, Rope};

/// A text and what was done to it.
struct Hand {
    text: String,
    entries: Vec<Entry>,
    seq: u64,
    time: u64,
}

const CLAUDE: WriterId = WriterId([9; 16]);

impl Hand {
    fn new(text: &str) -> Hand {
        Hand {
            text: text.to_owned(),
            entries: Vec::new(),
            seq: 1,
            time: 1_000,
        }
    }

    fn step(&mut self, kind: StepKind, user: bool, made: Made, edit: StepEdit) -> EventId {
        let mut chars: Vec<char> = self.text.chars().collect();
        let del = edit.del.chars().count();
        assert_eq!(
            chars[edit.at..edit.at + del].iter().collect::<String>(),
            edit.del
        );
        chars.splice(edit.at..edit.at + del, edit.ins.chars());
        self.text = chars.into_iter().collect();
        let first = EventId {
            writer: if user { WriterId([1; 16]) } else { CLAUDE },
            seq: self.seq,
        };
        (self.seq, self.time) = (self.seq + 2, self.time + 60_000);
        self.entries.push(Entry::Step(Step {
            doc: DocId(1),
            first,
            parents: Version(Vec::new()),
            time_ms: self.time,
            kind,
            user,
            made,
            group: None,
            line: 0,
            edits: vec![edit],
            before: Vec::new(),
            after: Vec::new(),
        }));
        first
    }

    /// The one `old` of the text becomes `new`.
    fn swap(&mut self, user: bool, old: &str, new: &str) -> EventId {
        assert_eq!(self.text.matches(old).count(), 1, "{old:?} is there once");
        let byte = self.text.find(old).expect("it is there");
        let edit = StepEdit {
            at: self.text[..byte].chars().count(),
            del: old.to_owned(),
            ins: new.to_owned(),
            secret: (false, false),
        };
        let kind = StepKind::Typed { continues: false };
        self.step(kind, user, Made::Other, edit)
    }

    fn mine(&mut self, old: &str, new: &str) -> EventId {
        self.swap(true, old, new)
    }

    /// The change `of`, which nothing came after in its place, is taken back.
    fn undo(&mut self, of: EventId) {
        let step = self.entries.iter().find_map(|e| match e {
            Entry::Step(s) if s.first == of => Some(s.edits[0].clone()),
            _ => None,
        });
        let e = step.expect("the change");
        let back = StepEdit {
            at: e.at,
            del: e.ins,
            ins: e.del,
            secret: (false, false),
        };
        self.step(StepKind::Undo { of }, true, Made::Other, back);
    }

    fn save(&mut self) {
        self.time += 1_000;
        self.entries.push(Entry::Saved {
            time_ms: self.time,
            hash: [u8::try_from(self.entries.len()).expect("few"); 32],
            branch: None,
        });
    }

    fn now(&self) -> Rope {
        Rope::from_bytes(self.text.as_bytes())
    }

    fn list(&self) -> Timeline {
        let mut list = Timeline::of(self.entries.clone(), None);
        list.settle(&self.now());
        list
    }

    /// The chars of `part` in the text.
    fn part(&self, part: &str) -> Range<usize> {
        let byte = self.text.find(part).expect("the part");
        let at = self.text[..byte].chars().count();
        at..at + part.chars().count()
    }
}

fn string(r: &Rope) -> String {
    String::from_utf8(r.to_vec().expect("bytes")).expect("text")
}

fn apply(text: &str, edits: &[Edit]) -> String {
    let mut chars: Vec<char> = text.chars().collect();
    for e in edits {
        chars.splice(e.at..e.at + e.del, e.ins.chars());
    }
    chars.into_iter().collect()
}

fn without(h: &Hand, run: Range<usize>) -> (TakeOut, String) {
    let out = h.list().take_out(&h.now(), &run).expect("it can");
    let text = apply(&h.text, &out.edits(|_| false));
    (out, text)
}

const FILE: &str = "one\ntwo\nthree\nfour\nfive\n";

// Proves: the part goes back, and what others and the user did beside it stays; its list has only what touched it.
#[test]
fn go_back_in_a_selection_changes_nothing_outside_it() {
    let mut h = Hand::new(FILE);
    h.mine("two", "TWO");
    h.mine("five", "FIVE");
    h.mine("three\n", "");
    h.swap(false, "one", "zero\none");
    let list = h.list();
    let scope = list.scope(h.part("TWO\nfour\n"));
    let rows = list.rows(Some(&scope));
    assert_eq!(rows, [Row::Changes(2..3), Row::Changes(0..1)]);
    let back = |at| {
        let then = list.state_in(&h.now(), at, Some(&scope)).expect("a text");
        string(&then.text)
    };
    assert_eq!(back(2), "zero\none\nTWO\nthree\nfour\nFIVE\n");
    assert_eq!(back(0), "zero\none\ntwo\nthree\nfour\nFIVE\n");
}

// Proves: what an undo took away before the user typed something new is still a row, and its text can be had.
#[test]
fn an_undone_way_can_be_reached_after_new_typing() {
    let mut h = Hand::new(FILE);
    let way = h.mine("three", "THREE");
    h.undo(way);
    h.mine("four", "4");
    let list = h.list();
    assert_eq!(
        list.rows(None),
        [Row::Changes(2..3), Row::Changes(0..1)],
        "the undo is no row"
    );
    assert!(list.changes[0].undone);
    let then = list.state(&h.now(), 1).expect("the way");
    assert_eq!(string(&then.text), "one\ntwo\nTHREE\nfour\nfive\n");
}

// Proves: a result that the user looks at keeps what is typed meanwhile at another place, and says so when it is the same.
#[test]
fn a_result_moves_along_with_a_change_at_another_place() {
    let mut h = Hand::new(FILE);
    h.mine("two", "TWO");
    let old = h.text.clone();
    let then = string(&h.list().state(&h.now(), 0).expect("a text").text);
    h.mine("five", "FIVE");
    let moved = moved_along(&old, &then, &h.text);
    assert_eq!(moved.as_deref(), Some("one\ntwo\nthree\nfour\nFIVE\n"));
    h.mine("TWO", "2");
    assert_eq!(moved_along(&old, &then, &h.text), None);
}

// Proves: behind a gap no text is made, but what a change took out can be seen; a change that does not fit the text after
// it is such a gap.
#[test]
fn beyond_a_gap_only_the_change_itself_is_known() {
    let mut h = Hand::new(FILE);
    h.mine("two\n", "");
    h.entries.push(Entry::Gap {
        time_ms: h.time + 5,
        why: Why::Paused,
    });
    h.mine("five", "5");
    let list = h.list();
    assert_eq!(list.reach(), 1);
    assert_eq!(list.state(&h.now(), 0).err(), Some(Stop::Gap));
    assert_eq!(list.take_out(&h.now(), &(0..1)).err(), Some(Cannot::Gap));
    let did = list.did(&(0..1));
    let only = Picture::only(&did.went, &did.came);
    assert_eq!(only.text, "two\n");
    assert_eq!(
        (only.lines[0].kind, only.lines[0].number),
        (Kind::Out, None)
    );
    let changed = Picture::only("old\n", "new\n");
    let kinds: Vec<Kind> = changed.lines.iter().map(|l| l.kind).collect();
    assert_eq!(
        (changed.text.as_str(), kinds),
        ("old\nnew\n", vec![Kind::Out, Kind::In])
    );
    assert_eq!(
        list.rows(None),
        [Row::Changes(1..2), Row::Gap(0), Row::Changes(0..1)]
    );
    // the file is another one than the changes made
    let mut list = Timeline::of(h.entries.clone(), None);
    list.settle(&Rope::from_bytes(b"nothing of it\n"));
    assert_eq!(list.reach(), 2);
}

// Proves: a save stands between the changes that it came between, and a save with nothing before it is no mark.
#[test]
fn a_change_is_not_taken_out_into_the_place_of_a_secret() {
    // the history gives MASK for a secret that a later step took out of the line
    let covered = skra::history::MASK.to_string().repeat(8);
    let mut h = Hand::new(&format!("x = {covered}\n"));
    h.swap(false, "x", "y");
    h.mine(&covered, "");
    let out = h.list().take_out(&h.now(), &(0..1));
    assert_eq!(out.err(), Some(Cannot::Secret));
}

#[test]
fn the_marks_stand_at_their_moments() {
    let mut h = Hand::new(FILE);
    h.save();
    assert!(h.list().marks.is_empty(), "nothing is known before it");
    h.mine("two", "TWO");
    h.save();
    h.mine("five", "FIVE");
    let list = h.list();
    let kinds: Vec<(usize, &MarkKind)> = list.marks.iter().map(|m| (m.at, &m.kind)).collect();
    assert_eq!(kinds, [(1, &MarkKind::Saved)]);
    assert_eq!(
        list.rows(None),
        [Row::Changes(1..2), Row::Mark(0), Row::Changes(0..1)]
    );
}

// Proves: one change that wrote the whole file again counts only where it differs.
#[test]
fn a_change_of_the_whole_file_touches_only_the_lines_that_differ() {
    let mut h = Hand::new(FILE);
    h.swap(false, FILE, "one\ntwo\nthree\nFOUR\nfive\n");
    let list = h.list();
    assert!(!list.scope(h.part("two\n")).has(0));
    assert!(list.scope(h.part("FOUR\n")).has(0));
    assert_eq!(list.changes[0].line, 3);
}

// Proves: the line of a change is the one that its place has in the text of now, whatever lines came and went above it later;
// lines that went have the place where they were.
#[test]
fn the_line_of_a_change_is_the_one_in_the_text_of_now() {
    let mut h = Hand::new(FILE);
    h.mine("four", "FOUR");
    h.mine("three\n", "");
    h.mine("one\n", "zero\nhalf\none\n");
    h.mine("five", "five\nsix");
    h.mine("zero\n", "");
    // now: half, one, two, FOUR, five, six
    let lines: Vec<u64> = h.list().changes.iter().map(|c| c.line).collect();
    assert_eq!(lines, [3, 3, 0, 4, 0]);
}

fn typed(h: &mut Hand, at: usize, ins: &str) {
    let edit = StepEdit {
        at,
        ins: ins.to_owned(),
        ..StepEdit::default()
    };
    let kind = StepKind::Typed { continues: false };
    h.step(kind, true, Made::Typed, edit);
}

// Proves: words that follow each other in one place are one row, and a word at another place is not in it.
#[test]
fn words_that_follow_each_other_are_one_row() {
    let mut h = Hand::new("\n\n");
    typed(&mut h, 0, "fn ");
    typed(&mut h, 3, "main");
    typed(&mut h, 9, "x");
    let list = h.list();
    assert_eq!(list.rows(None), [Row::Changes(2..3), Row::Changes(0..2)]);
    let did = list.did(&(0..2));
    assert_eq!((did.came.as_str(), did.put.lines), ("fn main", 1));
}

// Proves: a change goes out, and what came later at other places, or beside it in its line, stays.
#[test]
fn take_out_keeps_each_later_change() {
    let mut h = Hand::new(FILE);
    h.mine("two\n", "2a\n2b\n");
    h.mine("one", "zero\none");
    h.mine("four", "FOUR");
    let (out, text) = without(&h, 0..1);
    assert!(out.asks().is_empty() && !out.found);
    assert_eq!(text, "zero\none\ntwo\nthree\nFOUR\nfive\n");
}

// Proves: a later change of the same text makes the place a question, with both texts and its name; without a choice
// nothing is written there.
#[test]
fn take_out_asks_when_a_later_change_touches_it() {
    let mut h = Hand::new(FILE);
    h.mine("three", "tree");
    h.mine("tree", "trees");
    h.mine("five", "FIVE");
    let (out, text) = without(&h, 0..1);
    assert_eq!(out.asks(), [0]);
    assert_eq!(out.places[0].by, Some(1));
    assert_eq!(text, h.text, "nothing is taken");
    assert_eq!(
        apply(&h.text, &out.edits(|_| true)),
        "one\ntwo\nthree\nfour\nFIVE\n"
    );
    let shown = out.picture(&h.now(), |_| None).expect("a picture");
    let kinds: Vec<Kind> = shown.lines.iter().map(|l| l.kind).collect();
    assert_eq!(kinds[2..4], [Kind::Now, Kind::Before]);
    assert!(shown.text.contains("\ntrees\nthree\n"), "{}", shown.text);
    let taken = out.picture(&h.now(), |_| Some(true)).expect("a picture");
    assert_eq!(taken.texts().1, "one\ntwo\nthree\nfour\nFIVE\n");
}

// Proves: of what a program wrote whole lines are judged: a later change beside its text in the line is a question.
#[test]
fn a_later_change_of_a_line_of_another_program_is_always_a_question() {
    let edits = |user| {
        let mut h = Hand::new("let a = 1; let b = 2;\nend\n");
        h.swap(user, "a = 1", "a = 7");
        h.mine("b = 2", "b = 8");
        without(&h, 0..1)
    };
    let (mine, text) = edits(true);
    assert!(mine.asks().is_empty());
    assert_eq!(text, "let a = 1; let b = 8;\nend\n");
    let (other, _) = edits(false);
    assert!(other.found);
    assert_eq!(other.asks(), [0]);
    assert_eq!(other.places[0].old, "let a = 1; let b = 2;\n");
}

#[test]
fn an_undone_change_cannot_be_taken_out() {
    let mut h = Hand::new(FILE);
    let of = h.mine("three", "tree");
    h.undo(of);
    let out = h.list().take_out(&h.now(), &(0..1));
    assert_eq!(out.err(), Some(Cannot::Undone));
}

// Proves: a later change at the place that was undone, also with other changes between it and its undo, asks nothing.
#[test]
fn undone_pairs_do_not_make_a_conflict() {
    let mut h = Hand::new(FILE);
    h.mine("three", "tree");
    let of = h.mine("tree", "trees");
    h.mine("five", "FIVE");
    h.undo(of);
    let (out, text) = without(&h, 0..1);
    assert!(out.asks().is_empty(), "{out:?}");
    assert_eq!(text, "one\ntwo\nthree\nfour\nFIVE\n");
}

// Proves: lines that were moved with a cut and a paste are named: the text came in again.
#[test]
fn a_text_that_was_moved_says_where_it_came_in() {
    let mut h = Hand::new(FILE);
    h.mine("two\nthree\n", "");
    h.mine("four", "4");
    typed(&mut h, 6, "two\nthree\n");
    let out = h.list().take_out(&h.now(), &(0..1)).expect("it can");
    assert_eq!(out.same, Some(2));
}

// Proves: the text of a file that is gone comes from its changes when the first one was made in an empty text, and not when
// the start is not known or something was not kept.
#[test]
fn the_last_text_is_known_only_from_an_empty_start_on() {
    let mut h = Hand::new("");
    typed(&mut h, 0, "one\ntwo\n");
    h.mine("two", "TWO");
    assert_eq!(h.list().last_text(), None, "the start is not known");
    let start = Entry::Base {
        time_ms: 500,
        hash: skra::content_hash(b""),
        branch: None,
    };
    h.entries.insert(0, start);
    assert_eq!(h.list().last_text().as_deref(), Some("one\nTWO\n"));
    let gap = Entry::Gap {
        time_ms: h.time - 1,
        why: Why::Paused,
    };
    h.entries.insert(2, gap);
    assert_eq!(h.list().last_text(), None, "a part is not known");
}

// Proves: the undo in a selection goes from one own change to the one before it, and leaves those of others.
#[test]
fn the_newest_own_change_of_a_part_goes_one_after_the_other() {
    let mut h = Hand::new(FILE);
    let first = h.mine("three", "tree");
    let second = h.mine("tree", "trees");
    h.swap(false, "four", "FOUR");
    let list = h.list();
    let scope = list.scope(h.part("trees\nFOUR\n"));
    assert_eq!(list.newest_in(&scope), Some(1..2));
    let out = list.take_out(&h.now(), &(1..2)).expect("it can");
    assert!(out.asks().is_empty());
    let edit = StepEdit {
        at: h.part("trees").start + 4,
        del: "s".into(),
        ..StepEdit::default()
    };
    // the change was made as a whole word: only its last letter differs
    assert_eq!(
        apply(&h.text, &out.edits(|_| false))
            .matches("tree\n")
            .count(),
        1
    );
    let kind = StepKind::Typed { continues: false };
    let step = h.step(kind, true, Made::TakenOut, edit);
    let mut list = h.list();
    list.pair(second, step);
    let scope = list.scope(h.part("tree\nFOUR\n"));
    let next = list.newest_in(&scope).expect("one more");
    assert_eq!(list.changes[next.start].id, first);
}

proptest! {
    /// Of changes that each have a line of their own, any one goes out alone.
    #[test]
    fn one_change_of_many_goes_out_alone(
        order in Just((0usize..8).collect::<Vec<_>>()).prop_shuffle(),
        new in prop::collection::vec("[a-c\n]{0,4}", 8),
        which in 0usize..8,
    ) {
        let line = |i: usize| format!("<{i}>\n");
        let text: String = (0..8).map(|i| format!("{}={i}=\n", line(i))).collect();
        let mut h = Hand::new(&text);
        for i in &order {
            h.mine(&line(*i), &format!("[{i}]{}\n", new[*i]));
        }
        let (out, text) = without(&h, which..which + 1);
        let want = h.text.replace(&format!("[{0}]{1}\n={0}=", order[which], new[order[which]]),
            &format!("{}={}=", line(order[which]), order[which]));
        prop_assert!(out.asks().is_empty());
        prop_assert_eq!(text, want);
    }
}
