//! Task 8: trunks, forks, paths and texts, positions, and engines that follow the log.

use std::path::{Path, PathBuf};

use super::common::{Author, bus, open, seg_path, take, text_of, writer};
use skra::{StreamId, TaskId, Version};
use spor::StreamState;

#[test]
fn fork_costs_no_copy() {
    let d = tempfile::tempdir().expect("a folder");
    let mut st = open(d.path(), &bus());
    let trunk = st.trunk("main").expect("a trunk");
    let w = writer(&mut st, "a");
    let mut au = Author::new(w);
    let (doc, mut evs) = au.create("big.txt", &"line of text\n".repeat(20_000));
    for i in 0..200 {
        evs.push(au.insert(doc, i, "x"));
    }
    take(&mut st, trunk, &evs);
    let fork = st.fork(trunk, TaskId(1)).expect("a fork");
    let dir = seg_path(d.path(), fork);
    let bytes: u64 = std::fs::read_dir(dir.parent().expect("a folder"))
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
    let text = text_of(&mut st, fork, "big.txt");
    assert_eq!(
        text.len(),
        13 * 20_000 + 200,
        "it reads the parent's whole text"
    );
    assert_eq!(text, text_of(&mut st, trunk, "big.txt"));
}

#[test]
fn a_fork_does_not_see_the_parents_later_edits_and_the_parent_not_the_forks() {
    let d = tempfile::tempdir().expect("a folder");
    let mut st = open(d.path(), &bus());
    let trunk = st.trunk("main").expect("a trunk");
    let (wa, wb) = (writer(&mut st, "a"), writer(&mut st, "b"));
    let mut a = Author::new(wa);
    let (doc, evs) = a.create("f.txt", "base");
    take(&mut st, trunk, &evs);
    let fork = st.fork(trunk, TaskId(7)).expect("a fork");
    let mut b = Author::new(wb);
    b.see(&evs);
    let later = a.insert(doc, 4, " trunk");
    take(&mut st, trunk, &[later]);
    let own = b.insert(doc, 0, "fork ");
    take(&mut st, fork, &[own]);
    assert_eq!(text_of(&mut st, trunk, "f.txt"), "base trunk");
    assert_eq!(text_of(&mut st, fork, "f.txt"), "fork base");
    let s = st.stream(fork).expect("a stream");
    assert_eq!(s.parent, Some(trunk));
    assert_eq!(s.task, Some(TaskId(7)));
    assert!(matches!(s.state, StreamState::Open { .. }));
}

#[test]
fn a_trunk_is_made_once_for_a_branch() {
    let d = tempfile::tempdir().expect("a folder");
    let b = bus();
    let (one, two) = {
        let mut st = open(d.path(), &b);
        let one = st.trunk("main").expect("a trunk");
        (one, st.trunk("main").expect("the same trunk"))
    };
    assert_eq!(one, two);
    let mut st = open(d.path(), &b);
    assert_eq!(st.trunk("main").expect("after restart"), one);
    assert_ne!(st.trunk("other").expect("another branch"), one);
}

#[test]
fn edits_without_a_task_land_in_trunk() {
    let d = tempfile::tempdir().expect("a folder");
    let mut st = open(d.path(), &bus());
    let trunk = st.trunk("main").expect("a trunk");
    let w = writer(&mut st, "me");
    let mut au = Author::new(w);
    assert_eq!(au.task, None);
    let (_, evs) = au.create("a.txt", "typed by hand");
    // the route: a take for an event with no task goes to the branch's trunk
    let routed = st.stream_for(None, "main").expect("a stream");
    assert_eq!(routed, trunk);
    take(&mut st, routed, &evs);
    assert_eq!(text_of(&mut st, trunk, "a.txt"), "typed by hand");
    let fork = st.fork(trunk, TaskId(3)).expect("a fork");
    assert_eq!(
        st.stream_for(Some(TaskId(3)), "main").expect("a stream"),
        fork,
        "an event of a task goes to the task's fork"
    );
}

#[test]
fn edit_follows_concurrent_rename() {
    let d = tempfile::tempdir().expect("a folder");
    let mut st = open(d.path(), &bus());
    let trunk = st.trunk("main").expect("a trunk");
    let (wa, wb) = (writer(&mut st, "a"), writer(&mut st, "b"));
    let mut a = Author::new(wa);
    let (doc, evs) = a.create("old.txt", "hello");
    take(&mut st, trunk, &evs);
    let fork = st.fork(trunk, TaskId(1)).expect("a fork");
    let mut b = Author::new(wb);
    b.see(&evs);
    take(&mut st, trunk, &[a.rename("old.txt", "new.txt")]);
    take(&mut st, fork, &[b.insert(doc, 5, " world")]);
    st.merge(trunk, fork).expect("a merge");
    let paths = st.paths(trunk).expect("paths");
    assert_eq!(
        paths.get(&PathBuf::from("new.txt")),
        Some(&doc),
        "{paths:?}"
    );
    assert!(!paths.contains_key(Path::new("old.txt")));
    assert_eq!(text_of(&mut st, trunk, "new.txt"), "hello world");
}

#[test]
fn transform_pos_follows_concurrent_inserts() {
    let d = tempfile::tempdir().expect("a folder");
    let mut st = open(d.path(), &bus());
    let s = st.trunk("main").expect("a trunk");
    let (wa, wb) = (writer(&mut st, "a"), writer(&mut st, "b"));
    let mut a = Author::new(wa);
    let (doc, evs) = a.create("t.txt", "0123456789");
    take(&mut st, s, &evs);
    let at = st.stream_version(s).expect("a version");
    let mut b = Author::new(wb);
    b.see(&evs);
    // b types 3 chars at the start, then a deletes chars 0..2 of the older text (concurrent with b)
    take(&mut st, s, &[b.insert(doc, 0, "abc")]);
    assert_eq!(
        st.transform_pos(s, doc, 5, &at).expect("pos"),
        8,
        "3 inserted before it"
    );
    assert_eq!(
        st.transform_pos(s, doc, 0, &at).expect("pos"),
        3,
        "an insert at its place pushes it"
    );
    let del = a.delete(doc, 0, 2, "01");
    take(&mut st, s, &[del]);
    assert_eq!(
        st.transform_pos(s, doc, 5, &at).expect("pos"),
        6,
        "3 inserted, 2 deleted before it"
    );
    assert_eq!(
        st.transform_pos(s, doc, 1, &at).expect("pos"),
        3,
        "a position inside a deleted span goes to its start"
    );
}

#[test]
fn an_engine_behind_the_log_catches_up_before_it_answers() {
    let d = tempfile::tempdir().expect("a folder");
    let mut st = open(d.path(), &bus());
    let s = st.trunk("main").expect("a trunk");
    let (wa, wb) = (writer(&mut st, "a"), writer(&mut st, "b"));
    let mut a = Author::new(wa);
    let (doc, evs) = a.create("t.txt", "one");
    take(&mut st, s, &evs);
    assert_eq!(text_of(&mut st, s, "t.txt"), "one", "the engine exists now");
    let at = st.stream_version(s).expect("a version");
    // the log moves on with no read between
    let mut b = Author::new(wb);
    b.see(&evs);
    let e1 = b.insert(doc, 3, " two");
    let e2 = b.insert(doc, 7, " three");
    take(&mut st, s, &[e1]);
    take(&mut st, s, &[e2]);
    assert_eq!(text_of(&mut st, s, "t.txt"), "one two three");
    assert_eq!(
        st.transform_pos(s, doc, 3, &at).expect("pos"),
        13,
        "both inserts at or before the place move it"
    );
    // a restart drops every engine: the next read replays from the log
    drop(st);
    let mut st = open(d.path(), &bus());
    assert_eq!(text_of(&mut st, s, "t.txt"), "one two three");
}

#[test]
fn a_closed_stream_takes_no_edit_and_reads_still_work() {
    let d = tempfile::tempdir().expect("a folder");
    let mut st = open(d.path(), &bus());
    let s = st.trunk("main").expect("a trunk");
    let w = writer(&mut st, "a");
    let mut au = Author::new(w);
    let (doc, evs) = au.create("t.txt", "x");
    take(&mut st, s, &evs);
    st.close(s, spor::CloseWhy::User).expect("closed");
    let e = au.insert(doc, 1, "y");
    let r = st.take(s, &[e], &spor::Cause::default(), spor::TakeFrom::Tool);
    assert!(r.is_err(), "a closed stream takes no edit");
    assert_eq!(text_of(&mut st, s, "t.txt"), "x");
    assert!(st.fork(s, TaskId(1)).is_err(), "nor a fork");
    let _: StreamId = s;
    let _: Version = st.stream_version(s).expect("a version");
}
