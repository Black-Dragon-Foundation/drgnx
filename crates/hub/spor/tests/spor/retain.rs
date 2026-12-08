//! Task 10: compaction in steps that keep forks' bases, and redaction of every copy of a secret.

use std::path::Path;

use super::common::{Author, bus, open, take, text_of, writer};
use skra::{StreamId, TaskId, Version};
use spor::{Cause, Crash, Keep, Step, Store, TakeFrom, compact_step, redact};

const SECRET: &str = "sk-SECRET-0123456789";

fn compact_all(st: &mut Store, s: StreamId, keep: &Keep) -> u64 {
    let mut freed = 0;
    loop {
        match compact_step(st, s, keep, 65_536).expect("a step") {
            Step::More { .. } => {}
            Step::Done { freed: f } => {
                freed += f;
                return freed;
            }
        }
    }
}

/// Every byte of every file under `root`.
fn files(root: &Path, out: &mut Vec<Vec<u8>>) {
    for e in std::fs::read_dir(root).expect("a folder").flatten() {
        let p = e.path();
        if p.is_dir() {
            files(&p, out);
        } else {
            out.push(std::fs::read(&p).expect("a file"));
        }
    }
}

fn hits(root: &Path, needle: &str) -> usize {
    let mut all = Vec::new();
    files(root, &mut all);
    all.iter()
        .filter(|b| b.windows(needle.len()).any(|w| w == needle.as_bytes()))
        .count()
}

/// `n` single-char events on one document: typed, and then half of it deleted again.
fn typing(au: &mut Author, doc: skra::DocId, n: usize) -> Vec<skra::Event> {
    let mut evs = Vec::with_capacity(n);
    let mut len = 0;
    for i in 0..n {
        if i % 4 == 3 && len > 0 {
            evs.push(au.delete(doc, len - 1, 1, "x"));
            len -= 1;
        } else {
            evs.push(au.insert(doc, len, "x"));
            len += 1;
        }
    }
    evs
}

#[test]
fn compaction_shrinks_the_log_and_keeps_the_text() {
    let d = tempfile::tempdir().expect("a folder");
    let mut st = open(d.path(), &bus());
    st.set_segment_events(500);
    let s = st.trunk("main").expect("a trunk");
    let w = writer(&mut st, "a");
    let mut au = Author::new(w);
    let (doc, first) = au.create("t.txt", "");
    take(&mut st, s, &first);
    for chunk in typing(&mut au, doc, 20_000).chunks(500) {
        take(&mut st, s, chunk);
    }
    let before = text_of(&mut st, s, "t.txt");
    let size = st.disk_bytes(s).expect("size");
    let head = st.stream_version(s).expect("a version");
    let freed = compact_all(
        &mut st,
        s,
        &Keep {
            versions: vec![head],
        },
    );
    assert!(freed > 0);
    assert!(
        st.disk_bytes(s).expect("size") < size / 4,
        "the log shrinks"
    );
    assert_eq!(
        text_of(&mut st, s, "t.txt"),
        before,
        "the text is unchanged"
    );
    st.verify(s).expect("the seals that are left verify");
    drop(st);
    let mut st = open(d.path(), &bus());
    assert_eq!(text_of(&mut st, s, "t.txt"), before, "also after a restart");
    // an edit after the fold still has the next number and lands
    let e = au.insert(doc, 0, "!");
    take(&mut st, s, &[e]);
    assert!(text_of(&mut st, s, "t.txt").starts_with('!'));
}

#[test]
#[ignore = "K-perf: 1M events"]
fn million_events_compact_shrinks() {
    let d = tempfile::tempdir().expect("a folder");
    let mut st = open(d.path(), &bus());
    let s = st.trunk("main").expect("a trunk");
    let w = writer(&mut st, "a");
    let mut au = Author::new(w);
    let (doc, first) = au.create("t.txt", "");
    take(&mut st, s, &first);
    for chunk in typing(&mut au, doc, 1_000_000).chunks(10_000) {
        take(&mut st, s, chunk);
    }
    let before = text_of(&mut st, s, "t.txt");
    let size = st.disk_bytes(s).expect("size");
    let head = st.stream_version(s).expect("a version");
    let keep = Keep {
        versions: vec![head],
    };
    compact_all(&mut st, s, &keep);
    assert!(st.disk_bytes(s).expect("size") < size / 4);
    assert_eq!(text_of(&mut st, s, "t.txt"), before);
}

#[test]
#[ignore = "K-perf: a timing bar (1M events)"]
fn a_compaction_step_takes_at_most_100ms() {
    let d = tempfile::tempdir().expect("a folder");
    let mut st = open(d.path(), &bus());
    let s = st.trunk("main").expect("a trunk");
    let w = writer(&mut st, "a");
    let mut au = Author::new(w);
    let (doc, first) = au.create("t.txt", "");
    take(&mut st, s, &first);
    for chunk in typing(&mut au, doc, 1_000_000).chunks(10_000) {
        take(&mut st, s, chunk);
    }
    let head = st.stream_version(s).expect("a version");
    let keep = Keep {
        versions: vec![head],
    };
    let mut worst = std::time::Duration::ZERO;
    loop {
        let t = stund::real::Instant::now();
        let step = compact_step(&mut st, s, &keep, 65_536).expect("a step");
        worst = worst.max(t.elapsed());
        if matches!(step, Step::Done { .. }) {
            break;
        }
    }
    assert!(worst.as_millis() <= 100, "a step took {worst:?}");
}

#[test]
fn compaction_keeps_a_forked_childs_base() {
    let d = tempfile::tempdir().expect("a folder");
    let mut st = open(d.path(), &bus());
    st.set_segment_events(200);
    let trunk = st.trunk("main").expect("a trunk");
    let (wa, wb) = (writer(&mut st, "a"), writer(&mut st, "b"));
    let mut a = Author::new(wa);
    let (doc, first) = a.create("t.txt", "");
    take(&mut st, trunk, &first);
    for chunk in typing(&mut a, doc, 2_000).chunks(200) {
        take(&mut st, trunk, chunk);
    }
    let base_text = text_of(&mut st, trunk, "t.txt");
    let base = st.stream_version(trunk).expect("a version");
    let fork = st.fork(trunk, TaskId(1)).expect("a fork");
    // the trunk goes on, the child writes too
    let mut b = Author::new(wb);
    b.see(&st.events(trunk, None, &Version::default()).expect("events"));
    for chunk in (0..2_000)
        .map(|_| a.insert(doc, 0, "y"))
        .collect::<Vec<_>>()
        .chunks(200)
    {
        take(&mut st, trunk, chunk);
    }
    let own = b.insert(doc, 0, "child ");
    take(&mut st, fork, &[own]);
    let head = st.stream_version(trunk).expect("a version");
    // the trunk's compaction may fold up to its oldest kept version: the child's base
    let keep = Keep {
        versions: vec![base.clone(), head],
    };
    compact_all(&mut st, trunk, &keep);
    assert_eq!(
        text_of(&mut st, fork, "t.txt"),
        format!("child {base_text}"),
        "the child still has its parent's text at its base"
    );
    st.verify(trunk).expect("the trunk verifies");
    st.verify(fork).expect("the child verifies");
}

/// The scene of Review Focus 4: insert the secret, fork a child that deletes it too, delete it in the parent, compact so
/// that a snapshot holds the text at the version where the secret was alive, and return what the redaction needs.
struct Scene {
    d: tempfile::TempDir,
    st: Store,
    parent: StreamId,
    child: StreamId,
    insert: skra::EventId,
    hub: skra::WriterId,
}

fn scene() -> Scene {
    let d = tempfile::tempdir().expect("a folder");
    let mut st = open(d.path(), &bus());
    st.set_segment_events(4);
    let parent = st.trunk("main").expect("a trunk");
    let (wa, wb, hub) = (
        writer(&mut st, "a"),
        writer(&mut st, "b"),
        writer(&mut st, "hub"),
    );
    let mut a = Author::new(wa);
    // batch 1 is exactly one segment (4 events): the compaction folds it into a snapshot that holds the secret
    let (doc, mut evs) = a.create("s.txt", "pre ");
    evs.push(a.insert(doc, 4, SECRET));
    evs.push(a.insert(doc, 4 + SECRET.len(), " end"));
    take(&mut st, parent, &evs);
    let alive = st.stream_version(parent).expect("a version");
    let child = st.fork(parent, TaskId(1)).expect("a fork");
    let mut b = Author::new(wb);
    b.see(&evs);
    let cdel = b.delete(doc, 4, SECRET.len(), SECRET);
    take(&mut st, child, &[cdel]);
    let pdel = a.delete(doc, 4, SECRET.len(), SECRET);
    // the insert is folded into the snapshot; the parent's delete keeps a live copy of the text, and names the secret
    let insert = pdel.id;
    take(&mut st, parent, &[pdel]);
    for i in 0..12 {
        let e = a.insert(doc, 4, &format!("{i}"));
        take(&mut st, parent, &[e]);
    }
    compact_all(
        &mut st,
        parent,
        &Keep {
            versions: vec![alive],
        },
    );
    Scene {
        d,
        st,
        parent,
        child,
        insert,
        hub,
    }
}

#[test]
fn redaction_leaves_no_trace_on_disk() {
    let mut sc = scene();
    assert!(
        hits(sc.d.path(), SECRET) > 0,
        "the secret is on disk before"
    );
    let r = redact(&mut sc.st, sc.parent, sc.insert, sc.hub).expect("redacted");
    assert!(r.events >= 1, "the parent's delete copy: {r:?}");
    assert_eq!(hits(sc.d.path(), SECRET), 0, "no copy is left");
    drop(sc.st);
    assert_eq!(hits(sc.d.path(), SECRET), 0, "none after a restart either");
}

#[test]
fn redaction_keeps_later_events_valid() {
    let mut sc = scene();
    let before = text_of(&mut sc.st, sc.parent, "s.txt");
    redact(&mut sc.st, sc.parent, sc.insert, sc.hub).expect("redacted");
    assert_eq!(
        text_of(&mut sc.st, sc.parent, "s.txt"),
        before,
        "the secret was deleted; the text now is unchanged"
    );
    sc.st.verify(sc.parent).expect("the seals verify");
    let d = sc.d;
    drop(sc.st);
    let mut st = open(d.path(), &bus());
    assert_eq!(text_of(&mut st, sc.parent, "s.txt"), before);
    let w = writer(&mut st, "after");
    let mut au = Author::new(w);
    au.see(
        &st.events(sc.parent, None, &Version::default())
            .expect("events"),
    );
    let doc = *st
        .paths(sc.parent)
        .expect("paths")
        .get(Path::new("s.txt"))
        .expect("the document");
    let e = au.insert(doc, 0, "later ");
    take(&mut st, sc.parent, &[e]);
    assert!(text_of(&mut st, sc.parent, "s.txt").starts_with("later "));
}

/// Review Focus 4.
#[test]
fn redaction_reaches_delete_copies_snapshots_and_forks() {
    let mut sc = scene();
    let r = redact(&mut sc.st, sc.parent, sc.insert, sc.hub).expect("redacted");
    assert!(r.events >= 1, "the parent's delete: {r:?}");
    assert!(
        r.snapshots >= 1,
        "the snapshot at the version where it was alive: {r:?}"
    );
    assert_eq!(r.forks, 1, "the child's own delete: {r:?}");
    assert_eq!(hits(sc.d.path(), SECRET), 0, "0 hits under the store root");
    let child = text_of(&mut sc.st, sc.child, "s.txt");
    assert_eq!(
        child, "pre  end",
        "the child's text is valid (the secret was deleted there)"
    );
    sc.st.verify(sc.parent).expect("the parent verifies");
    sc.st.verify(sc.child).expect("the child verifies");
}

// ---- the crash model (spec 4.7.1): the commit is the truth, the files follow it ----

/// A compaction that a crash stops at `point`: after the restart the stream is whole (text and seals), and the compaction
/// can be done again to its end.
fn compaction_survives_a_crash_at(point: Crash) {
    let d = tempfile::tempdir().expect("a folder");
    let mut st = open(d.path(), &bus());
    st.set_segment_events(500);
    let s = st.trunk("main").expect("a trunk");
    let w = writer(&mut st, "a");
    let mut au = Author::new(w);
    let (doc, first) = au.create("t.txt", "");
    take(&mut st, s, &first);
    for chunk in typing(&mut au, doc, 3_000).chunks(500) {
        take(&mut st, s, chunk);
    }
    let before = text_of(&mut st, s, "t.txt");
    let head = st.stream_version(s).expect("a version");
    let keep = Keep {
        versions: vec![head],
    };
    st.inject_crash(Some(point));
    let stopped = compact_step(&mut st, s, &keep, 65_536);
    assert!(
        stopped.is_err(),
        "the injected crash stops the step at {point:?}"
    );
    drop(st);

    let mut st = open(d.path(), &bus());
    assert_eq!(
        text_of(&mut st, s, "t.txt"),
        before,
        "the text after {point:?}"
    );
    st.verify(s)
        .unwrap_or_else(|e| panic!("the seals verify after a crash at {point:?}: {e}"));
    compact_all(&mut st, s, &keep);
    assert_eq!(text_of(&mut st, s, "t.txt"), before, "and after the repeat");
    st.verify(s).expect("the seals verify after the repeat");
    drop(st);
    let mut st = open(d.path(), &bus());
    assert_eq!(
        text_of(&mut st, s, "t.txt"),
        before,
        "and after one more restart"
    );
}

#[test]
fn a_crash_after_the_new_files_leaves_the_old_log_whole() {
    compaction_survives_a_crash_at(Crash::AfterNewFiles);
}

#[test]
fn a_crash_after_the_commit_is_finished_at_the_next_start() {
    compaction_survives_a_crash_at(Crash::AfterCommit);
}

#[test]
fn a_crash_in_the_middle_of_the_renames_is_finished_at_the_next_start() {
    compaction_survives_a_crash_at(Crash::MidApply);
}

#[test]
fn a_write_that_fails_halfway_does_not_wedge_the_stream() {
    let d = tempfile::tempdir().expect("a folder");
    let mut st = open(d.path(), &bus());
    let s = st.trunk("main").expect("a trunk");
    let w = writer(&mut st, "a");
    let mut au = Author::new(w);
    let (doc, first) = au.create("t.txt", "");
    take(&mut st, s, &first);
    let evs = vec![
        au.insert(doc, 0, "a"),
        au.insert(doc, 1, "b"),
        au.insert(doc, 2, "c"),
    ];
    st.inject_crash(Some(Crash::InWrite));
    let failed = st.take(s, &evs, &Cause::default(), TakeFrom::Tool);
    assert!(failed.is_err(), "the write failed after its first event");
    // the same events again: the stream took nothing the first time, and the failed bytes are not in the way
    take(&mut st, s, &evs);
    assert_eq!(text_of(&mut st, s, "t.txt"), "abc");
    st.verify(s).expect("the seals verify");
    drop(st);
    let mut st = open(d.path(), &bus());
    assert_eq!(text_of(&mut st, s, "t.txt"), "abc", "also after a restart");
    st.verify(s).expect("the seals verify after a restart");
}

#[test]
fn a_crash_between_streams_leaves_the_secret_findable_for_a_repeat() {
    let sc = scene();
    let Scene {
        d,
        mut st,
        parent,
        insert,
        hub,
        ..
    } = sc;
    st.inject_crash(Some(Crash::AfterCommit));
    let stopped = redact(&mut st, parent, insert, hub);
    assert!(stopped.is_err(), "the injected crash stops the redaction");
    drop(st);
    let mut st = open(d.path(), &bus());
    redact(&mut st, parent, insert, hub).expect("the repeat finishes what the crash left");
    assert_eq!(
        hits(d.path(), SECRET),
        0,
        "no copy is left in any stream, the fork's included"
    );
}

#[test]
fn a_secret_shorter_than_the_minimum_is_refused() {
    let d = tempfile::tempdir().expect("a folder");
    let mut st = open(d.path(), &bus());
    let s = st.trunk("main").expect("a trunk");
    let (w, hub) = (writer(&mut st, "a"), writer(&mut st, "hub"));
    let mut au = Author::new(w);
    let (doc, mut evs) = au.create("t.txt", "");
    let key = au.insert(doc, 0, "e");
    let target = key.id;
    evs.push(key);
    evs.push(au.insert(doc, 1, "fine text"));
    take(&mut st, s, &evs);
    let refused = redact(&mut st, s, target, hub).expect_err("one char matches everything");
    assert_eq!(refused.kind(), villa::Kind::Invalid);
    assert_eq!(
        text_of(&mut st, s, "t.txt"),
        "efine text",
        "nothing was removed"
    );
}
