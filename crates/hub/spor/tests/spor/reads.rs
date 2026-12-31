//! Batch 7: the reads that stand in for the old edit history's records and authors: the takes of a stream, a place in its
//! list as a version, and the event that wrote each char.

use super::common::{Author, bus, on, open, writer};
use skra::Version;
use spor::{Cause, TakeFrom};

fn cause(session: &str, step: &str) -> Cause {
    Cause {
        session: Some(session.into()),
        step: Some(step.into()),
        ..Cause::default()
    }
}

#[test]
fn takes_list_each_batch_with_its_cause_and_first_index() {
    saman::entry(|b| {
        let d = tempfile::tempdir().expect("a folder");
        let mut st = open(b, d.path(), &bus());
        let s = st.trunk(&on("main")).expect("a trunk");
        let w = writer(&mut st, "agent-a");
        let mut au = Author::new(w);
        let (doc, first) = au.create("a.txt", "one\n");
        st.take(b, s, &first, &cause("a1", "1"), TakeFrom::Tool)
            .expect("a take");
        let more = [au.insert(doc, 4, "two\n"), au.insert(doc, 8, "three\n")];
        st.take(b, s, &more, &cause("a1", "2"), TakeFrom::Tool)
            .expect("a take");
        let takes = st.takes(b, s).expect("the takes");
        let shape: Vec<_> = takes
            .iter()
            .map(|t| (t.index, t.count, t.cause.step.clone()))
            .collect();
        assert_eq!(
            shape,
            [(0, 2, Some("1".to_string())), (2, 2, Some("2".to_string()))],
            "the create and its insert, then the two inserts"
        );
        assert_eq!(takes[1].cause.session.as_deref(), Some("a1"));
        assert_eq!(st.list_len(b, s).expect("a length"), 4);
    })
    .unwrap();
}

/// Catches: `history/hunks` reading each file of the stream again, also those that did not change after the place.
#[test]
fn docs_since_names_only_the_documents_changed_after_the_place() {
    saman::entry(|b| {
        let d = tempfile::tempdir().expect("a folder");
        let mut st = open(b, d.path(), &bus());
        let s = st.trunk(&on("main")).expect("a trunk");
        let w = writer(&mut st, "agent-a");
        let mut au = Author::new(w);
        let (first, mut evs) = au.create("a.txt", "one\n");
        let (second, more) = au.create("b.txt", "two\n");
        evs.extend(more);
        st.take(b, s, &evs, &Cause::default(), TakeFrom::Tool)
            .expect("a take");
        let place = st.list_len(b, s).expect("a length");
        let edit = [au.insert(second, 4, "three\n")];
        st.take(b, s, &edit, &Cause::default(), TakeFrom::Tool)
            .expect("a take");
        let since = st.docs_since(b, s, place).expect("the documents");
        assert!(
            since.contains(&second) && !since.contains(&first),
            "{since:?}"
        );
        assert_eq!(since.len(), 1);
    })
    .unwrap();
}

#[test]
fn version_at_a_list_prefix_is_the_maximal_events_of_it() {
    saman::entry(|b| {
        let d = tempfile::tempdir().expect("a folder");
        let mut st = open(b, d.path(), &bus());
        let s = st.trunk(&on("main")).expect("a trunk");
        let w = writer(&mut st, "agent-a");
        let mut au = Author::new(w);
        let (doc, mut evs) = au.create("a.txt", "one\n");
        evs.push(au.insert(doc, 4, "two\n"));
        st.take(b, s, &evs, &Cause::default(), TakeFrom::Tool)
            .expect("a take");
        assert_eq!(
            st.version_at(b, s, 0).expect("the empty prefix"),
            Version::default()
        );
        // the list is the create, the first insert and the second insert
        let all = st.version_at(b, s, 3).expect("three events");
        assert_eq!(all, st.stream_version(b, s).expect("the version"));
        let two = st.version_at(b, s, 2).expect("two events");
        assert_eq!(two, Version::of(vec![evs[0].id, evs[1].id]));
        let one = st.version_at(b, s, 1).expect("one event");
        assert_eq!(one, Version::of(vec![evs[0].id]));
        assert_eq!(
            st.version_at(b, s, 99).expect("past the end"),
            all,
            "a length past the end is the whole list"
        );
    })
    .unwrap();
}

#[test]
fn char_authors_name_the_event_of_each_char() {
    saman::entry(|b2| {
        let d = tempfile::tempdir().expect("a folder");
        let mut st = open(b2, d.path(), &bus());
        let s = st.trunk(&on("main")).expect("a trunk");
        let (ada, bob) = (writer(&mut st, "ada"), writer(&mut st, "bob"));
        let (mut a, mut b) = (Author::new(ada), Author::new(bob));
        let (doc, mut evs) = a.create("a.txt", "ab\n");
        st.take(b2, s, &evs, &Cause::default(), TakeFrom::Tool)
            .expect("a take");
        b.see(&evs);
        let typed = b.insert(doc, 3, "cd\n");
        evs.push(typed.clone());
        st.take(
            b2,
            s,
            std::slice::from_ref(&typed),
            &Cause::default(),
            TakeFrom::Tool,
        )
        .expect("a take");
        let authors = st
            .char_authors(b2, s, std::path::Path::new("a.txt"))
            .expect("authors");
        assert!(authors.is_some(), "a document has authors");
        let authors = authors.unwrap_or_default();
        assert_eq!(authors.len(), 6, "a char each");
        let writers: Vec<_> = authors.iter().map(|e| e.map(|id| id.writer)).collect();
        assert_eq!(
            writers,
            [
                Some(ada),
                Some(ada),
                Some(ada),
                Some(bob),
                Some(bob),
                Some(bob)
            ],
            "ada wrote `ab` and its newline, bob `cd` and its newline"
        );
        assert!(
            st.char_authors(b2, s, std::path::Path::new("none.txt"))
                .expect("no document")
                .is_none()
        );
    })
    .unwrap();
}

/// The reads of a text that the hub kept out hang on the withheld row, so the prune leaves it until a version of the file
/// stands after it, whatever other rows stand there.
#[test]
fn a_withheld_row_with_no_version_after_it_stays() {
    saman::entry(|b| {
        let d = tempfile::tempdir().expect("a folder");
        let mut st = open(b, d.path(), &bus());
        let (root, doc) = (d.path(), skra::DocId(7));
        let row = |offset, why: Option<&str>, version: bool| spor::JournalBase {
            segment: 0,
            offset,
            hash: [0; 32],
            stream: skra::StreamId(1),
            stream_doc: doc,
            anchor: version.then(|| Version::of(Vec::new())),
            why: why.map(str::to_owned),
            unsaved: false,
            rel: None,
            replaces: None,
        };
        for r in [
            row(0, None, true),
            row(10, Some(spor::WITHHELD), false),
            row(20, Some(spor::CHANGED_OUTSIDE), false),
            row(30, None, false),
        ] {
            st.put_journal_base(root, doc, &r).expect("a row");
        }
        let past = skra::JournalPos {
            segment: 0,
            offset: 100,
        };
        let left = |st: &spor::Store| {
            let rows = st.journal_bases(root, doc).expect("the rows");
            rows.iter().map(|r| r.offset).collect::<Vec<_>>()
        };
        st.prune_journal_bases(root, doc, past).expect("a prune");
        assert_eq!(left(&st), [10, 30]);
        st.put_journal_base(root, doc, &row(40, None, true))
            .expect("a version");
        st.prune_journal_bases(root, doc, past).expect("a prune");
        assert_eq!(left(&st), [40]);
    })
    .unwrap();
}
