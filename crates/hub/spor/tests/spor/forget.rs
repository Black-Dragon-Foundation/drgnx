//! The deletion of a text at every place of the store.

use std::path::PathBuf;

use super::common::{Author, bus, editor, on, open, take, text_of, writer};
use super::retain::{SECRET, compact_all, hits, scene};
use skra::{JournalPos, TaskId};
use spor::{Cause, Crash, Keep, Lost, TakeFrom};

/// Three characters that no other bytes of the store have together.
const SHORT: &str = "żźć";

fn text(t: &str) -> Lost {
    Lost::Text(t.to_owned())
}

/// Proves: a text of three characters goes when it was typed key by key, and the same characters elsewhere stay.
#[test]
fn a_short_text_that_was_typed_key_by_key_goes_and_the_same_characters_elsewhere_stay() {
    saman::entry(|b| {
        let d = tempfile::tempdir().expect("a folder");
        let mut st = open(b, d.path(), &bus());
        let s = st.trunk(&on("main")).expect("a trunk");
        let mut a = Author::new(writer(&mut st, "a"));
        let (doc, mut evs) = a.create("t.txt", "key = ; ż ź ć");
        for (i, c) in SHORT.chars().enumerate() {
            evs.push(a.insert(doc, 6 + i, &c.to_string()));
        }
        evs.push(a.delete(doc, 6, 3, SHORT));
        take(b, &mut st, s, &evs);
        assert!(hits(b, d.path(), SHORT) > 0, "the deletion has a copy");

        let found = st.find_lost(b, &text(SHORT)).expect("a search");
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].path, Some(PathBuf::from("t.txt")));
        assert_eq!((found[0].records, found[0].live), (4, false));

        st.forget_lost(b, &text(SHORT), None).expect("a deletion");
        assert_eq!(hits(b, d.path(), SHORT), 0);
        assert_eq!(st.find_lost(b, &text(SHORT)).expect("a search"), []);
        assert_eq!(text_of(b, &mut st, s, "t.txt"), "key = ; ż ź ć");
        st.verify(b, s).expect("the seals verify");
        // the journal sends its events again: they are the same events
        let again = take(b, &mut st, s, &evs);
        assert_eq!((again.added, again.duplicates), (0, evs.len() as u32));
    })
    .unwrap();
}

/// Proves: the text goes from the snapshot, the log of a fork and the deletions, and a crash between two can be repeated.
#[test]
fn a_folded_text_and_the_copies_of_a_fork_go_also_after_a_crash() {
    saman::entry(|b| {
        for crash in [
            None,
            Some(Crash::AfterNewFiles),
            Some(Crash::AfterCommit),
            Some(Crash::MidApply),
        ] {
            let sc = scene(b);
            let (d, mut st) = (sc.d, sc.st);
            let before = text_of(b, &mut st, sc.parent, "s.txt");
            if crash.is_some() {
                st.inject_crash(crash);
                st.forget_lost(b, &text(SECRET), None)
                    .expect_err("the injected crash stops it");
                drop(st);
                st = open(b, d.path(), &bus());
            }
            st.forget_lost(b, &text(SECRET), None).expect("a deletion");
            assert_eq!(hits(b, d.path(), SECRET), 0, "{crash:?}");
            assert_eq!(text_of(b, &mut st, sc.parent, "s.txt"), before);
            assert_eq!(text_of(b, &mut st, sc.child, "s.txt"), "pre  end");
            st.verify(b, sc.parent).expect("the parent verifies");
            st.verify(b, sc.child).expect("the child verifies");
        }
    })
    .unwrap();
}

/// Proves: what a file still has stays as it is, and the answer names the file.
#[test]
fn a_text_that_a_file_still_has_stays_and_is_named() {
    saman::entry(|b| {
        let d = tempfile::tempdir().expect("a folder");
        let mut st = open(b, d.path(), &bus());
        let s = st.trunk(&on("main")).expect("a trunk");
        let mut a = Author::new(writer(&mut st, "a"));
        let (_, evs) = a.create("live.txt", SECRET);
        take(b, &mut st, s, &evs);
        let (gone, evs) = a.create("gone.txt", SECRET);
        take(b, &mut st, s, &evs);
        let del = a.delete(gone, 0, SECRET.len(), SECRET);
        take(b, &mut st, s, &[del]);

        let found = st.forget_lost(b, &text(SECRET), None).expect("a deletion");
        let live: Vec<_> = found
            .iter()
            .map(|f| (f.path.clone().unwrap_or_default(), f.records, f.live))
            .collect();
        assert!(
            live.contains(&(PathBuf::from("live.txt"), 0, true)),
            "{live:?}"
        );
        assert!(
            live.contains(&(PathBuf::from("gone.txt"), 2, false)),
            "{live:?}"
        );
        assert_eq!(text_of(b, &mut st, s, "live.txt"), SECRET);
        assert_eq!(
            st.find_lost(b, &text(SECRET)).expect("a search").len(),
            1,
            "only the file that has it"
        );
    })
    .unwrap();
}

/// Proves: only the documents of the call are cleaned.
#[test]
fn a_document_that_the_call_does_not_name_keeps_its_records() {
    saman::entry(|b| {
        let d = tempfile::tempdir().expect("a folder");
        let mut st = open(b, d.path(), &bus());
        let s = st.trunk(&on("main")).expect("a trunk");
        let mut a = Author::new(writer(&mut st, "a"));
        let mut docs = Vec::new();
        for path in ["one.txt", "two.txt"] {
            let (doc, mut evs) = a.create(path, SECRET);
            evs.push(a.delete(doc, 0, SECRET.len(), SECRET));
            take(b, &mut st, s, &evs);
            docs.push(doc);
        }
        let did = st
            .forget_lost(b, &text(SECRET), Some(&docs[..1]))
            .expect("a deletion");
        assert_eq!(did.len(), 1);
        let left = st.find_lost(b, &text(SECRET)).expect("a search");
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].doc, docs[1]);
    })
    .unwrap();
}

/// Proves: the typing of a writer goes from a number on, also what it deleted itself, and what was there before stays.
#[test]
fn typing_that_the_user_let_go_leaves_no_text() {
    saman::entry(|b| {
        let d = tempfile::tempdir().expect("a folder");
        let mut st = open(b, d.path(), &bus());
        let s = st.trunk(&on("main")).expect("a trunk");
        let w = writer(&mut st, "a");
        let mut a = Author::new(w);
        let (doc, evs) = a.create("t.txt", "saved text");
        take(b, &mut st, s, &evs);
        let from = a.seq();
        let mut evs = vec![a.insert(doc, 5, SECRET)];
        // back to the text of the file: over the edge of the typing and the saved text
        evs.push(a.delete(doc, 3, 2 + SECRET.len(), &format!("ed{SECRET}")));
        evs.push(a.insert(doc, 3, "ed"));
        take(b, &mut st, s, &evs);

        let typed = Lost::Typed { writer: w, from };
        st.forget_lost(b, &typed, None).expect("a deletion");
        assert_eq!(hits(b, d.path(), SECRET), 0);
        assert_eq!(text_of(b, &mut st, s, "t.txt"), "saved text");
        st.verify(b, s).expect("the seals verify");
    })
    .unwrap();
}

/// Proves: a snapshot that was made while the text was in the file has none of it after the deletion.
#[test]
fn a_snapshot_with_the_text_is_cleaned() {
    saman::entry(|b| {
        let d = tempfile::tempdir().expect("a folder");
        let mut st = open(b, d.path(), &bus());
        st.set_segment_events(2);
        let s = st.trunk(&on("main")).expect("a trunk");
        let mut a = Author::new(writer(&mut st, "a"));
        let (doc, evs) = a.create("t.txt", SECRET);
        take(b, &mut st, s, &evs);
        let keep = Keep {
            versions: vec![st.stream_version(b, s).expect("a version")],
        };
        let evs = [a.insert(doc, 0, "x"), a.insert(doc, 1, "y")];
        take(b, &mut st, s, &evs);
        compact_all(b, &mut st, s, &keep);
        let del = a.delete(doc, 2, SECRET.len(), SECRET);
        take(b, &mut st, s, &[del]);
        st.forget_lost(b, &text(SECRET), None).expect("a deletion");
        assert_eq!(hits(b, d.path(), SECRET), 0);
        assert_eq!(text_of(b, &mut st, s, "t.txt"), "xy");
    })
    .unwrap();
}

/// Proves: a record that the intake set aside keeps its reason and loses the text, also when it was typed key by key.
#[test]
fn a_record_that_was_set_aside_loses_the_text() {
    saman::entry(|b| {
        let d = tempfile::tempdir().expect("a folder");
        let mut st = open(b, d.path(), &bus());
        let s = st.trunk(&on("main")).expect("a trunk");
        let mut a = Author::new(editor(&mut st, "a"));
        let (doc, mut good) = a.create("t.txt", "one");
        good.truncate(1);
        let bad: Vec<skra::BadRecord> = SHORT
            .chars()
            .enumerate()
            .map(|(i, c)| skra::BadRecord {
                segment: 0,
                offset: 40 + i as u64,
                why: skra::BadWhy::Clash {
                    event: a.insert(doc, 3 + i, &c.to_string()),
                },
            })
            .collect();
        let journal = d.path().join("journal");
        let from = TakeFrom::JournalChecked {
            root: journal.clone(),
            doc,
            upto: JournalPos {
                segment: 0,
                offset: 99,
            },
            bad,
        };
        st.take(b, s, &good, &Cause::default(), from)
            .expect("a take");
        st.forget_lost(b, &text(SHORT), None).expect("a deletion");
        let rows = st.quarantined(&journal, doc).expect("the rows");
        assert_eq!(rows.len(), 3);
        for row in rows {
            let skra::BadWhy::Clash { event } = row.why else {
                panic!("the reason changed: {:?}", row.why);
            };
            let skra::Op::Insert { text, .. } = event.op else {
                panic!("the kind of the event changed");
            };
            assert_eq!(text, skra::REDACTED.to_string());
        }
    })
    .unwrap();
}

/// Proves: a task's fork that still has the text in a file keeps it, and the trunk's own copies stay readable for it.
#[test]
fn a_text_that_an_open_fork_has_is_not_broken_there() {
    saman::entry(|b| {
        let d = tempfile::tempdir().expect("a folder");
        let mut st = open(b, d.path(), &bus());
        let s = st.trunk(&on("main")).expect("a trunk");
        let mut a = Author::new(writer(&mut st, "a"));
        let (doc, evs) = a.create("t.txt", SECRET);
        take(b, &mut st, s, &evs);
        let fork = st.fork(b, s, TaskId(1)).expect("a fork");
        let del = a.delete(doc, 0, SECRET.len(), SECRET);
        take(b, &mut st, s, &[del]);
        let found = st.forget_lost(b, &text(SECRET), None).expect("a deletion");
        assert!(found[0].live, "{found:?}");
        assert_eq!(text_of(b, &mut st, fork, "t.txt"), SECRET);
    })
    .unwrap();
}
