//! Task 8: trunks, forks, paths and texts, positions, and engines that follow the log.

use std::path::{Path, PathBuf};

use super::common::{Author, bus, on, open, seg_path, take, text_of, writer};
use skra::{StreamId, TaskId, Version};
use spor::StreamState;

#[test]
fn fork_costs_no_copy() {
    saman::entry(|b| {
        let d = tempfile::tempdir().expect("a folder");
        let mut st = open(b, d.path(), &bus());
        let trunk = st.trunk(&on("main")).expect("a trunk");
        let w = writer(&mut st, "a");
        let mut au = Author::new(w);
        let (doc, mut evs) = au.create("big.txt", &"line of text\n".repeat(20_000));
        for i in 0..200 {
            evs.push(au.insert(doc, i, "x"));
        }
        take(b, &mut st, trunk, &evs);
        let fork = st.fork(b, trunk, TaskId(1)).expect("a fork");
        let dir = seg_path(d.path(), fork);
        let bytes: u64 = eitri::fs::read_dir(b, dir.parent().expect("a folder"))
            .map(|rd| {
                rd.filter_map(Result::ok)
                    .filter_map(|e| e.metadata().ok())
                    .map(|m| m.len())
                    .sum()
            })
            .unwrap_or(0);
        assert!(
            bytes < 1024,
            "a fork holds no copy of the parent: {bytes} bytes"
        );
        let text = text_of(b, &mut st, fork, "big.txt");
        assert_eq!(
            text.len(),
            13 * 20_000 + 200,
            "it reads the parent's whole text"
        );
        assert_eq!(text, text_of(b, &mut st, trunk, "big.txt"));
    })
    .unwrap();
}

#[test]
fn a_fork_does_not_see_the_parents_later_edits_and_the_parent_not_the_forks() {
    saman::entry(|b2| {
        let d = tempfile::tempdir().expect("a folder");
        let mut st = open(b2, d.path(), &bus());
        let trunk = st.trunk(&on("main")).expect("a trunk");
        let (wa, wb) = (writer(&mut st, "a"), writer(&mut st, "b"));
        let mut a = Author::new(wa);
        let (doc, evs) = a.create("f.txt", "base");
        take(b2, &mut st, trunk, &evs);
        let fork = st.fork(b2, trunk, TaskId(7)).expect("a fork");
        let mut b = Author::new(wb);
        b.see(&evs);
        let later = a.insert(doc, 4, " trunk");
        take(b2, &mut st, trunk, &[later]);
        let own = b.insert(doc, 0, "fork ");
        take(b2, &mut st, fork, &[own]);
        assert_eq!(text_of(b2, &mut st, trunk, "f.txt"), "base trunk");
        assert_eq!(text_of(b2, &mut st, fork, "f.txt"), "fork base");
        let s = st.stream(fork).expect("a stream");
        assert_eq!(s.parent, Some(trunk));
        assert_eq!(s.task, Some(TaskId(7)));
        assert!(matches!(s.state, StreamState::Open { .. }));
    })
    .unwrap();
}

#[test]
fn a_trunk_is_made_once_for_a_branch() {
    saman::entry(|b2| {
        let d = tempfile::tempdir().expect("a folder");
        let b = bus();
        let (one, two) = {
            let mut st = open(b2, d.path(), &b);
            let one = st.trunk(&on("main")).expect("a trunk");
            (one, st.trunk(&on("main")).expect("the same trunk"))
        };
        assert_eq!(one, two);
        let mut st = open(b2, d.path(), &b);
        assert_eq!(st.trunk(&on("main")).expect("after restart"), one);
        assert_ne!(st.trunk(&on("other")).expect("another branch"), one);
    })
    .unwrap();
}

#[test]
fn edits_without_a_task_land_in_trunk() {
    saman::entry(|b| {
        let d = tempfile::tempdir().expect("a folder");
        let mut st = open(b, d.path(), &bus());
        let trunk = st.trunk(&on("main")).expect("a trunk");
        let w = writer(&mut st, "me");
        let mut au = Author::new(w);
        assert_eq!(au.task, None);
        let (_, evs) = au.create("a.txt", "typed by hand");
        // the route: a take for an event with no task goes to the branch's trunk
        let routed = st.stream_for(b, None, &on("main")).expect("a stream");
        assert_eq!(routed, trunk);
        take(b, &mut st, routed, &evs);
        assert_eq!(text_of(b, &mut st, trunk, "a.txt"), "typed by hand");
        let fork = st.fork(b, trunk, TaskId(3)).expect("a fork");
        assert_eq!(
            st.stream_for(b, Some(TaskId(3)), &on("main"))
                .expect("a stream"),
            fork,
            "an event of a task goes to the task's fork"
        );
    })
    .unwrap();
}

#[test]
fn edit_follows_concurrent_rename() {
    saman::entry(|b2| {
        let d = tempfile::tempdir().expect("a folder");
        let mut st = open(b2, d.path(), &bus());
        let trunk = st.trunk(&on("main")).expect("a trunk");
        let (wa, wb) = (writer(&mut st, "a"), writer(&mut st, "b"));
        let mut a = Author::new(wa);
        let (doc, evs) = a.create("old.txt", "hello");
        take(b2, &mut st, trunk, &evs);
        let fork = st.fork(b2, trunk, TaskId(1)).expect("a fork");
        let mut b = Author::new(wb);
        b.see(&evs);
        take(b2, &mut st, trunk, &[a.rename("old.txt", "new.txt")]);
        take(b2, &mut st, fork, &[b.insert(doc, 5, " world")]);
        st.merge(b2, trunk, fork).expect("a merge");
        let paths = st.paths(b2, trunk).expect("paths");
        assert_eq!(
            paths.get(&PathBuf::from("new.txt")),
            Some(&doc),
            "{paths:?}"
        );
        assert!(!paths.contains_key(Path::new("old.txt")));
        assert_eq!(text_of(b2, &mut st, trunk, "new.txt"), "hello world");
    })
    .unwrap();
}

#[test]
fn transform_pos_follows_concurrent_inserts() {
    saman::entry(|b2| {
        let d = tempfile::tempdir().expect("a folder");
        let mut st = open(b2, d.path(), &bus());
        let s = st.trunk(&on("main")).expect("a trunk");
        let (wa, wb) = (writer(&mut st, "a"), writer(&mut st, "b"));
        let mut a = Author::new(wa);
        let (doc, evs) = a.create("t.txt", "0123456789");
        take(b2, &mut st, s, &evs);
        let at = st.stream_version(b2, s).expect("a version");
        let mut b = Author::new(wb);
        b.see(&evs);
        // b types 3 chars at the start, then a deletes chars 0..2 of the older text (concurrent with b)
        take(b2, &mut st, s, &[b.insert(doc, 0, "abc")]);
        assert_eq!(
            st.transform_pos(b2, s, doc, 5, &at).expect("pos"),
            8,
            "3 inserted before it"
        );
        assert_eq!(
            st.transform_pos(b2, s, doc, 0, &at).expect("pos"),
            3,
            "an insert at its place pushes it"
        );
        let del = a.delete(doc, 0, 2, "01");
        take(b2, &mut st, s, &[del]);
        assert_eq!(
            st.transform_pos(b2, s, doc, 5, &at).expect("pos"),
            6,
            "3 inserted, 2 deleted before it"
        );
        assert_eq!(
            st.transform_pos(b2, s, doc, 1, &at).expect("pos"),
            3,
            "a position inside a deleted span goes to its start"
        );
    })
    .unwrap();
}

#[test]
fn an_engine_behind_the_log_catches_up_before_it_answers() {
    saman::entry(|b2| {
        let d = tempfile::tempdir().expect("a folder");
        let mut st = open(b2, d.path(), &bus());
        let s = st.trunk(&on("main")).expect("a trunk");
        let (wa, wb) = (writer(&mut st, "a"), writer(&mut st, "b"));
        let mut a = Author::new(wa);
        let (doc, evs) = a.create("t.txt", "one");
        take(b2, &mut st, s, &evs);
        assert_eq!(
            text_of(b2, &mut st, s, "t.txt"),
            "one",
            "the engine exists now"
        );
        let at = st.stream_version(b2, s).expect("a version");
        // the log moves on with no read between
        let mut b = Author::new(wb);
        b.see(&evs);
        let e1 = b.insert(doc, 3, " two");
        let e2 = b.insert(doc, 7, " three");
        take(b2, &mut st, s, &[e1]);
        take(b2, &mut st, s, &[e2]);
        assert_eq!(text_of(b2, &mut st, s, "t.txt"), "one two three");
        assert_eq!(
            st.transform_pos(b2, s, doc, 3, &at).expect("pos"),
            13,
            "both inserts at or before the place move it"
        );
        // a restart drops every engine: the next read replays from the log
        drop(st);
        let mut st = open(b2, d.path(), &bus());
        assert_eq!(text_of(b2, &mut st, s, "t.txt"), "one two three");
    })
    .unwrap();
}

#[test]
fn a_closed_stream_takes_no_edit_and_reads_still_work() {
    saman::entry(|b| {
        let d = tempfile::tempdir().expect("a folder");
        let mut st = open(b, d.path(), &bus());
        let s = st.trunk(&on("main")).expect("a trunk");
        let w = writer(&mut st, "a");
        let mut au = Author::new(w);
        let (doc, evs) = au.create("t.txt", "x");
        take(b, &mut st, s, &evs);
        st.close(s, spor::CloseWhy::User).expect("closed");
        let e = au.insert(doc, 1, "y");
        let r = st.take(b, s, &[e], &spor::Cause::default(), spor::TakeFrom::Tool);
        assert!(r.is_err(), "a closed stream takes no edit");
        assert_eq!(text_of(b, &mut st, s, "t.txt"), "x");
        assert!(st.fork(b, s, TaskId(1)).is_err(), "nor a fork");
        let _: StreamId = s;
        let _: Version = st.stream_version(b, s).expect("a version");
    })
    .unwrap();
}
