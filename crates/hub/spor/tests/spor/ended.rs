//! A stream that ended leaves the memory at the end of the job that used it, and every question about it has the same
//! answer after that.

use super::common::{Author, bus, on, open, take, writer};
use skra::{DocId, EventId, StreamId, TaskId, Version, WriterId};
use spor::{CloseWhy, Store, UndoScope, redact};
use std::path::Path;

/// Every answer about stream S that a reader can ask.
fn answers(
    b: &saman::Blocking,
    st: &mut Store,
    s: StreamId,
    (doc, w, first): (DocId, WriterId, EventId),
) -> String {
    let version = st.stream_version(b, s).expect("a version");
    format!(
        "{:?}",
        (
            st.takes(b, s).expect("takes"),
            st.takes_of(b, s, &[first]).expect("the take of an event"),
            st.writer_at(b, s, 0).expect("a writer"),
            st.paths(b, s).expect("paths"),
            st.doc_is_bytes(b, s, doc).expect("a kind"),
            st.char_authors(b, s, Path::new("e.txt")).expect("authors"),
            st.path_parents(b, s).expect("path parents"),
            st.doc_at(b, s, doc, &version)
                .map(|d| (d.text, d.parents, d.exists)),
            st.events(b, s, None, &Version::default()).expect("events"),
            st.cause_of(b, s, first).map(|c| format!("{c:?}")),
            st.undo_writer(b, s, w, UndoScope::Last)
                .map_err(|e| e.message().to_string()),
            version,
        )
    )
}

/// A trunk with a document and a fork of it with an edit of its own.
fn forked(b: &saman::Blocking, st: &mut Store) -> (StreamId, StreamId, (DocId, WriterId, EventId)) {
    st.run_job(|st| {
        let trunk = st.trunk(&on("main")).expect("a trunk");
        let (wa, wb) = (writer(st, "a"), writer(st, "b"));
        let mut a = Author::new(wa);
        let (doc, evs) = a.create("e.txt", "a line of the base text");
        take(b, st, trunk, &evs);
        let fork = st.fork(b, trunk, TaskId(1)).expect("a fork");
        let mut writes = Author::new(wb);
        writes.see(&evs);
        let edit = writes.insert(doc, 0, "the secret words ");
        let first = edit.id;
        take(b, st, fork, &[edit]);
        (trunk, fork, (doc, wb, first))
    })
}

#[test]
fn a_stream_that_ended_leaves_the_memory_and_answers_as_before() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().expect("a folder");
        let mut st = open(b, dir.path(), &bus());
        let (trunk, fork, of) = forked(b, &mut st);
        assert_eq!(st.loaded_streams(), [trunk, fork], "both are open");
        let before = st.run_job(|st| {
            st.close(fork, CloseWhy::TaskDone).expect("closed");
            answers(b, st, fork, of)
        });
        assert_eq!(st.loaded_streams(), [trunk], "the ended one left");
        let again = st.run_job(|st| answers(b, st, fork, of));
        assert_eq!(again, before, "read from the disk again");
        assert_eq!(st.loaded_streams(), [trunk], "its reader ended: it left");
        assert!(spor::held_bytes() > 0, "the open stream is counted");
        drop(st);
        let mut st = open(b, dir.path(), &bus());
        assert_eq!(
            st.run_job(|st| answers(b, st, fork, of)),
            before,
            "a restart"
        );
        assert_eq!(st.loaded_streams(), [trunk]);
    })
    .unwrap();
}

// an event that comes after the end (a redaction) changes the files of a stream that left the memory
#[test]
fn a_redaction_after_the_end_reaches_a_stream_that_left() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().expect("a folder");
        let mut st = open(b, dir.path(), &bus());
        let (trunk, fork, of) = forked(b, &mut st);
        st.run_job(|st| st.close(fork, CloseWhy::TaskDone).expect("closed"));
        assert_eq!(st.loaded_streams(), [trunk]);
        let hub = st.run_job(|st| writer(st, "h"));
        st.run_job(|st| redact(b, st, fork, of.2, hub).expect("redacted"));
        assert_eq!(st.loaded_streams(), [trunk]);
        let text = st.run_job(|st| {
            let v = st.stream_version(b, fork).expect("a version");
            let doc = st.doc_at(b, fork, of.0, &v).expect("a text");
            doc.text.into_iter().collect::<String>()
        });
        assert!(!text.contains("secret"), "{text:?}");
        assert!(text.ends_with("a line of the base text"), "{text:?}");
    })
    .unwrap();
}

// a row that cannot be read keeps its stream in the memory, and the log says so once and not at each job
#[test]
fn a_stream_whose_row_cannot_be_read_stays_and_the_log_says_it_once() {
    saman::entry(|b| {
        let logs = annall::daily::capture();
        let dir = tempfile::tempdir().expect("a folder");
        let mut st = open(b, dir.path(), &bus());
        let (trunk, fork, _) = forked(b, &mut st);
        let set = |state: &str| {
            urdr::open_fixture(&dir.path().join("streams.db"))
                .expect("the file")
                .execute(
                    "update streams set state_json = ?1 where id = ?2",
                    (state, fork.0 as i64),
                )
                .expect("the row");
        };
        let said = || {
            let text = String::from_utf8(saman::lock(&logs).clone()).expect("text");
            text.matches(&format!("the row of stream {} cannot be read", fork.0))
                .count()
        };
        // the event says its sentence in two fields: the message and the error's own
        let (whole, broken) = (r#"{"s":"open","base":[]}"#, "{}");
        set(broken);
        st.run_job(|_| ());
        let once = said();
        assert!(once > 0, "nothing in the log");
        assert_eq!(st.loaded_streams(), [trunk, fork], "it stays");
        st.run_job(|_| ());
        assert_eq!(said(), once, "said again at the next job");
        set(whole);
        st.run_job(|_| ());
        assert_eq!(said(), once, "it reads again");
        set(broken);
        st.run_job(|_| ());
        assert_eq!(said(), 2 * once, "a new failure is a new line");
    })
    .unwrap();
}
