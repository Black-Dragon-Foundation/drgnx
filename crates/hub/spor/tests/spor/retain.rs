//! Task 10: compaction in steps that keep forks' bases, and redaction of every copy of a secret.

use std::path::Path;

use super::common::{Author, bus, on, open, take, text_of, writer};
use skra::{StreamId, TaskId, Version};
use spor::{Cause, Crash, Keep, Step, Store, TakeFrom, compact_step, redact};

pub const SECRET: &str = "sk-SECRET-0123456789";

pub fn compact_all(b: &saman::Blocking, st: &mut Store, s: StreamId, keep: &Keep) -> u64 {
    let mut freed = 0;
    loop {
        match compact_step(b, st, s, keep, 65_536).expect("a step") {
            Step::More { .. } => {}
            Step::Done { freed: f } => {
                freed += f;
                return freed;
            }
        }
    }
}

/// Every byte of every file under `root`.
fn files(b: &saman::Blocking, root: &Path, out: &mut Vec<Vec<u8>>) {
    for e in eitri::fs::read_dir(b, root).expect("a folder").flatten() {
        let p = e.path();
        if eitri::fs::is_dir(b, &p) {
            files(b, &p, out);
        } else {
            out.push(eitri::fs::read(b, &p).expect("a file"));
        }
    }
}

pub fn hits(b2: &saman::Blocking, root: &Path, needle: &str) -> usize {
    let mut all = Vec::new();
    files(b2, root, &mut all);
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
    saman::entry(|b| {
        let d = tempfile::tempdir().expect("a folder");
        let mut st = open(b, d.path(), &bus());
        st.set_segment_events(500);
        let s = st.trunk(&on("main")).expect("a trunk");
        let w = writer(&mut st, "a");
        let mut au = Author::new(w);
        let (doc, first) = au.create("t.txt", "");
        take(b, &mut st, s, &first);
        for chunk in typing(&mut au, doc, 20_000).chunks(500) {
            take(b, &mut st, s, chunk);
        }
        let before = text_of(b, &mut st, s, "t.txt");
        let size = st.disk_bytes(b, s).expect("size");
        let head = st.stream_version(b, s).expect("a version");
        let freed = compact_all(
            b,
            &mut st,
            s,
            &Keep {
                versions: vec![head],
            },
        );
        assert!(freed > 0);
        assert!(
            st.disk_bytes(b, s).expect("size") < size / 4,
            "the log shrinks"
        );
        assert_eq!(
            text_of(b, &mut st, s, "t.txt"),
            before,
            "the text is unchanged"
        );
        st.verify(b, s).expect("the seals that are left verify");
        drop(st);
        let mut st = open(b, d.path(), &bus());
        assert_eq!(
            text_of(b, &mut st, s, "t.txt"),
            before,
            "also after a restart"
        );
        // an edit after the fold still has the next number and lands
        let e = au.insert(doc, 0, "!");
        take(b, &mut st, s, &[e]);
        assert!(text_of(b, &mut st, s, "t.txt").starts_with('!'));
    })
    .unwrap();
}

#[test]
#[ignore = "K-perf: 1M events"]
fn million_events_compact_shrinks() {
    saman::entry(|b| {
        let d = tempfile::tempdir().expect("a folder");
        let mut st = open(b, d.path(), &bus());
        let s = st.trunk(&on("main")).expect("a trunk");
        let w = writer(&mut st, "a");
        let mut au = Author::new(w);
        let (doc, first) = au.create("t.txt", "");
        take(b, &mut st, s, &first);
        for chunk in typing(&mut au, doc, 1_000_000).chunks(10_000) {
            take(b, &mut st, s, chunk);
        }
        let before = text_of(b, &mut st, s, "t.txt");
        let size = st.disk_bytes(b, s).expect("size");
        let head = st.stream_version(b, s).expect("a version");
        let keep = Keep {
            versions: vec![head],
        };
        compact_all(b, &mut st, s, &keep);
        assert!(st.disk_bytes(b, s).expect("size") < size / 4);
        assert_eq!(text_of(b, &mut st, s, "t.txt"), before);
    })
    .unwrap();
}

#[test]
#[ignore = "K-perf: a timing bar (1M events)"]
fn a_compaction_step_takes_at_most_100ms() {
    saman::entry(|b| {
        let d = tempfile::tempdir().expect("a folder");
        let mut st = open(b, d.path(), &bus());
        let s = st.trunk(&on("main")).expect("a trunk");
        let w = writer(&mut st, "a");
        let mut au = Author::new(w);
        let (doc, first) = au.create("t.txt", "");
        take(b, &mut st, s, &first);
        for chunk in typing(&mut au, doc, 1_000_000).chunks(10_000) {
            take(b, &mut st, s, chunk);
        }
        let head = st.stream_version(b, s).expect("a version");
        let keep = Keep {
            versions: vec![head],
        };
        let mut worst = std::time::Duration::ZERO;
        loop {
            let t = stund::real::Instant::now();
            let step = compact_step(b, &mut st, s, &keep, 65_536).expect("a step");
            worst = worst.max(t.elapsed());
            if matches!(step, Step::Done { .. }) {
                break;
            }
        }
        assert!(worst.as_millis() <= 100, "a step took {worst:?}");
    })
    .unwrap();
}

#[test]
fn compaction_keeps_a_forked_childs_base() {
    saman::entry(|b2| {
        let d = tempfile::tempdir().expect("a folder");
        let mut st = open(b2, d.path(), &bus());
        st.set_segment_events(200);
        let trunk = st.trunk(&on("main")).expect("a trunk");
        let (wa, wb) = (writer(&mut st, "a"), writer(&mut st, "b"));
        let mut a = Author::new(wa);
        let (doc, first) = a.create("t.txt", "");
        take(b2, &mut st, trunk, &first);
        for chunk in typing(&mut a, doc, 2_000).chunks(200) {
            take(b2, &mut st, trunk, chunk);
        }
        let base_text = text_of(b2, &mut st, trunk, "t.txt");
        let base = st.stream_version(b2, trunk).expect("a version");
        let fork = st.fork(b2, trunk, TaskId(1)).expect("a fork");
        // the trunk goes on, the child writes too
        let mut b = Author::new(wb);
        b.see(
            &st.events(b2, trunk, None, &Version::default())
                .expect("events"),
        );
        for chunk in (0..2_000)
            .map(|_| a.insert(doc, 0, "y"))
            .collect::<Vec<_>>()
            .chunks(200)
        {
            take(b2, &mut st, trunk, chunk);
        }
        let own = b.insert(doc, 0, "child ");
        take(b2, &mut st, fork, &[own]);
        let head = st.stream_version(b2, trunk).expect("a version");
        // the trunk's compaction may fold up to its oldest kept version: the child's base
        let keep = Keep {
            versions: vec![base.clone(), head],
        };
        compact_all(b2, &mut st, trunk, &keep);
        assert_eq!(
            text_of(b2, &mut st, fork, "t.txt"),
            format!("child {base_text}"),
            "the child still has its parent's text at its base"
        );
        st.verify(b2, trunk).expect("the trunk verifies");
        st.verify(b2, fork).expect("the child verifies");
    })
    .unwrap();
}

/// The scene of Review Focus 4: insert the secret, fork a child that deletes it too, delete it in the parent, compact so
/// that a snapshot holds the text at the version where the secret was alive, and return what the redaction needs.
pub struct Scene {
    pub d: tempfile::TempDir,
    pub st: Store,
    pub parent: StreamId,
    pub child: StreamId,
    insert: skra::EventId,
    hub: skra::WriterId,
}

pub fn scene(b2: &saman::Blocking) -> Scene {
    let d = tempfile::tempdir().expect("a folder");
    let mut st = open(b2, d.path(), &bus());
    st.set_segment_events(4);
    let parent = st.trunk(&on("main")).expect("a trunk");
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
    take(b2, &mut st, parent, &evs);
    let alive = st.stream_version(b2, parent).expect("a version");
    let child = st.fork(b2, parent, TaskId(1)).expect("a fork");
    let mut b = Author::new(wb);
    b.see(&evs);
    let cdel = b.delete(doc, 4, SECRET.len(), SECRET);
    take(b2, &mut st, child, &[cdel]);
    let pdel = a.delete(doc, 4, SECRET.len(), SECRET);
    // the insert is folded into the snapshot; the parent's delete keeps a live copy of the text, and names the secret
    let insert = pdel.id;
    take(b2, &mut st, parent, &[pdel]);
    for i in 0..12 {
        let e = a.insert(doc, 4, &format!("{i}"));
        take(b2, &mut st, parent, &[e]);
    }
    compact_all(
        b2,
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
    saman::entry(|b| {
        let mut sc = scene(b);
        assert!(
            hits(b, sc.d.path(), SECRET) > 0,
            "the secret is on disk before"
        );
        let r = redact(b, &mut sc.st, sc.parent, sc.insert, sc.hub).expect("redacted");
        assert!(r.events >= 1, "the parent's delete copy: {r:?}");
        assert_eq!(hits(b, sc.d.path(), SECRET), 0, "no copy is left");
        drop(sc.st);
        assert_eq!(
            hits(b, sc.d.path(), SECRET),
            0,
            "none after a restart either"
        );
    })
    .unwrap();
}

#[test]
fn redaction_keeps_later_events_valid() {
    saman::entry(|b| {
        let mut sc = scene(b);
        let before = text_of(b, &mut sc.st, sc.parent, "s.txt");
        redact(b, &mut sc.st, sc.parent, sc.insert, sc.hub).expect("redacted");
        assert_eq!(
            text_of(b, &mut sc.st, sc.parent, "s.txt"),
            before,
            "the secret was deleted; the text now is unchanged"
        );
        sc.st.verify(b, sc.parent).expect("the seals verify");
        let d = sc.d;
        drop(sc.st);
        let mut st = open(b, d.path(), &bus());
        assert_eq!(text_of(b, &mut st, sc.parent, "s.txt"), before);
        let w = writer(&mut st, "after");
        let mut au = Author::new(w);
        au.see(
            &st.events(b, sc.parent, None, &Version::default())
                .expect("events"),
        );
        let doc = *st
            .paths(b, sc.parent)
            .expect("paths")
            .get(Path::new("s.txt"))
            .expect("the document");
        let e = au.insert(doc, 0, "later ");
        take(b, &mut st, sc.parent, &[e]);
        assert!(text_of(b, &mut st, sc.parent, "s.txt").starts_with("later "));
    })
    .unwrap();
}

/// Review Focus 4.
#[test]
fn redaction_reaches_delete_copies_snapshots_and_forks() {
    saman::entry(|b| {
        let mut sc = scene(b);
        let r = redact(b, &mut sc.st, sc.parent, sc.insert, sc.hub).expect("redacted");
        assert!(r.events >= 1, "the parent's delete: {r:?}");
        assert!(
            r.snapshots >= 1,
            "the snapshot at the version where it was alive: {r:?}"
        );
        assert_eq!(r.forks, 1, "the child's own delete: {r:?}");
        assert_eq!(
            hits(b, sc.d.path(), SECRET),
            0,
            "0 hits under the store root"
        );
        let child = text_of(b, &mut sc.st, sc.child, "s.txt");
        assert_eq!(
            child, "pre  end",
            "the child's text is valid (the secret was deleted there)"
        );
        sc.st.verify(b, sc.parent).expect("the parent verifies");
        sc.st.verify(b, sc.child).expect("the child verifies");
    })
    .unwrap();
}

// ---- the crash model (spec 4.7.1): the commit is the truth, the files follow it ----

/// A compaction that a crash stops at `point`: after the restart the stream is whole (text and seals), and the compaction
/// can be done again to its end.
fn compaction_survives_a_crash_at(b: &saman::Blocking, point: Crash) {
    let d = tempfile::tempdir().expect("a folder");
    let mut st = open(b, d.path(), &bus());
    st.set_segment_events(500);
    let s = st.trunk(&on("main")).expect("a trunk");
    let w = writer(&mut st, "a");
    let mut au = Author::new(w);
    let (doc, first) = au.create("t.txt", "");
    take(b, &mut st, s, &first);
    for chunk in typing(&mut au, doc, 3_000).chunks(500) {
        take(b, &mut st, s, chunk);
    }
    let before = text_of(b, &mut st, s, "t.txt");
    let head = st.stream_version(b, s).expect("a version");
    let keep = Keep {
        versions: vec![head],
    };
    st.inject_crash(Some(point));
    let stopped = compact_step(b, &mut st, s, &keep, 65_536);
    assert!(
        stopped.is_err(),
        "the injected crash stops the step at {point:?}"
    );
    drop(st);

    let mut st = open(b, d.path(), &bus());
    assert_eq!(
        text_of(b, &mut st, s, "t.txt"),
        before,
        "the text after {point:?}"
    );
    st.verify(b, s)
        .unwrap_or_else(|e| panic!("the seals verify after a crash at {point:?}: {e}"));
    compact_all(b, &mut st, s, &keep);
    assert_eq!(
        text_of(b, &mut st, s, "t.txt"),
        before,
        "and after the repeat"
    );
    st.verify(b, s).expect("the seals verify after the repeat");
    drop(st);
    let mut st = open(b, d.path(), &bus());
    assert_eq!(
        text_of(b, &mut st, s, "t.txt"),
        before,
        "and after one more restart"
    );
}

#[test]
fn a_crash_after_the_new_files_leaves_the_old_log_whole() {
    saman::entry(|b| {
        compaction_survives_a_crash_at(b, Crash::AfterNewFiles);
    })
    .unwrap();
}

#[test]
fn a_crash_after_the_commit_is_finished_at_the_next_start() {
    saman::entry(|b| {
        compaction_survives_a_crash_at(b, Crash::AfterCommit);
    })
    .unwrap();
}

#[test]
fn a_crash_in_the_middle_of_the_renames_is_finished_at_the_next_start() {
    saman::entry(|b| {
        compaction_survives_a_crash_at(b, Crash::MidApply);
    })
    .unwrap();
}

#[test]
fn a_write_that_fails_halfway_does_not_wedge_the_stream() {
    saman::entry(|b| {
        let d = tempfile::tempdir().expect("a folder");
        let mut st = open(b, d.path(), &bus());
        let s = st.trunk(&on("main")).expect("a trunk");
        let w = writer(&mut st, "a");
        let mut au = Author::new(w);
        let (doc, first) = au.create("t.txt", "");
        take(b, &mut st, s, &first);
        let evs = vec![
            au.insert(doc, 0, "a"),
            au.insert(doc, 1, "b"),
            au.insert(doc, 2, "c"),
        ];
        st.inject_crash(Some(Crash::InWrite));
        let failed = st.take(b, s, &evs, &Cause::default(), TakeFrom::Tool);
        assert!(failed.is_err(), "the write failed after its first event");
        // the same events again: the stream took nothing the first time, and the failed bytes are not in the way
        take(b, &mut st, s, &evs);
        assert_eq!(text_of(b, &mut st, s, "t.txt"), "abc");
        st.verify(b, s).expect("the seals verify");
        drop(st);
        let mut st = open(b, d.path(), &bus());
        assert_eq!(
            text_of(b, &mut st, s, "t.txt"),
            "abc",
            "also after a restart"
        );
        st.verify(b, s).expect("the seals verify after a restart");
    })
    .unwrap();
}

#[test]
fn a_crash_between_streams_leaves_the_secret_findable_for_a_repeat() {
    saman::entry(|b| {
        let sc = scene(b);
        let Scene {
            d,
            mut st,
            parent,
            insert,
            hub,
            ..
        } = sc;
        st.inject_crash(Some(Crash::AfterCommit));
        let stopped = redact(b, &mut st, parent, insert, hub);
        assert!(stopped.is_err(), "the injected crash stops the redaction");
        drop(st);
        let mut st = open(b, d.path(), &bus());
        redact(b, &mut st, parent, insert, hub).expect("the repeat finishes what the crash left");
        assert_eq!(
            hits(b, d.path(), SECRET),
            0,
            "no copy is left in any stream, the fork's included"
        );
    })
    .unwrap();
}

#[test]
fn a_secret_shorter_than_the_minimum_is_refused() {
    saman::entry(|b| {
        let d = tempfile::tempdir().expect("a folder");
        let mut st = open(b, d.path(), &bus());
        let s = st.trunk(&on("main")).expect("a trunk");
        let (w, hub) = (writer(&mut st, "a"), writer(&mut st, "hub"));
        let mut au = Author::new(w);
        let (doc, mut evs) = au.create("t.txt", "");
        let key = au.insert(doc, 0, "e");
        let target = key.id;
        evs.push(key);
        evs.push(au.insert(doc, 1, "fine text"));
        take(b, &mut st, s, &evs);
        let refused = redact(b, &mut st, s, target, hub).expect_err("one char matches everything");
        assert_eq!(refused.kind(), villa::Kind::Invalid);
        assert_eq!(
            text_of(b, &mut st, s, "t.txt"),
            "efine text",
            "nothing was removed"
        );
    })
    .unwrap();
}

/// A journal still holds the secret that the store has redacted: the resend is the same event, not another one.
#[test]
fn a_redacted_event_sent_again_is_a_duplicate() {
    saman::entry(|b| {
        let d = tempfile::tempdir().expect("a folder");
        let mut st = open(b, d.path(), &bus());
        let s = st.trunk(&on("main")).expect("a trunk");
        let (w, hub) = (writer(&mut st, "a"), writer(&mut st, "hub"));
        let mut a = Author::new(w);
        let (doc, mut evs) = a.create("s.txt", "pre ");
        evs.push(a.insert(doc, 4, SECRET));
        evs.push(a.delete(doc, 4, SECRET.len(), SECRET));
        take(b, &mut st, s, &evs);
        redact(b, &mut st, s, evs[2].id, hub).expect("redacted");
        let again = take(b, &mut st, s, &evs);
        assert_eq!((again.added, again.duplicates), (0, 4));
    })
    .unwrap();
}
