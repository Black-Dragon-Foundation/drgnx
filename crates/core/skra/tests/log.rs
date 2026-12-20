//! The segment log and the editor's journal: order and counts across a reopen, torn tails, a writer killed for real,
//! a reader that never reads, whole-segment retirement and links refused.
//!
//! test-pattern: real files in the sandbox's temp HOME, and one real child process (through `draugr`); the p99 bar
//! is an `#[ignore]`d perf test. Nothing waits on real time: a flush is `sync()`.

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};

use skra::{DocId, Event, EventId, Journal, JournalPos, Op, Record, Segment, Version, WriterId};

const W: WriterId = WriterId([9; 16]);

fn ev(seq: u64, text: &str) -> Event {
    Event {
        id: EventId { writer: W, seq },
        parents: Version::default(),
        task: None,
        time_ms: seq,
        op: Op::Insert {
            doc: DocId(1),
            pos: seq as usize,
            text: text.to_string(),
        },
    }
}

fn dir(b: &saman::Blocking, sb: &raun::Sandbox, name: &str) -> PathBuf {
    let d = sb.home().join(name);
    eitri::fs::create_dir_all(b, &d).expect("a folder in the sandbox");
    d
}

fn seqs(b: &saman::Blocking, seg: &Segment) -> Vec<u64> {
    seg.records_from(b, 0)
        .map(|r| match r.expect("a whole record") {
            (_, Record::Event(e)) => e.id.seq,
            other => panic!("only events were written: {other:?}"),
        })
        .collect()
}

#[test]
fn append_then_reopen_returns_every_event_in_order() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let d = dir(b, &sb, "log");
        let seg = Segment::open(b, &d, "a.seg").expect("open");
        let mut offs = Vec::new();
        for i in 0..10_000 {
            offs.push(seg.append(&Record::Event(ev(i, "x"))).expect("append"));
        }
        assert!(offs.windows(2).all(|w| w[0] < w[1]), "offsets grow");
        seg.sync(b).expect("sync");
        assert_eq!(seg.flushed(), seg.next_offset());
        drop(seg);
        let again = Segment::open(b, &d, "a.seg").expect("reopen");
        assert_eq!(seqs(b, &again), (0..10_000).collect::<Vec<_>>());
        let from_mid: Vec<_> = again.records_from(b, offs[5_000]).collect();
        assert_eq!(from_mid.len(), 5_000, "a read from an offset starts there");
    })
    .unwrap();
}

#[test]
fn torn_tail_is_dropped_on_reopen() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let d = dir(b, &sb, "log");
        let seg = Segment::open(b, &d, "a.seg").expect("open");
        for i in 0..10 {
            seg.append(&Record::Event(ev(i, "x"))).expect("append");
        }
        seg.sync(b).expect("sync");
        let good = seg.next_offset();
        drop(seg);
        let mut raw = eitri::open_append(b, &d.join("a.seg"), None).expect("append handle");
        raw.write_all(&[200, 0, 0, 0, 1, 2, 3, 4, 5])
            .expect("a torn frame");
        drop(raw);
        let again = Segment::open(b, &d, "a.seg").expect("reopen");
        assert_eq!(seqs(b, &again), (0..10).collect::<Vec<_>>());
        assert_eq!(
            again.bytes_on_disk(),
            good,
            "the torn tail is cut off the file"
        );
        again.append(&Record::Event(ev(10, "y"))).expect("append");
        again.sync(b).expect("sync");
        assert_eq!(seqs(b, &again).len(), 11, "the log goes on after the cut");
    })
    .unwrap();
}

/// The child of `a_killed_writer_reopens_with_whole_events_only`: appends until it is killed.
#[test]
fn child_writer() {
    saman::entry(|b| {
        let Some(d) = stig::var_os("SKRA_LOG_DIR") else {
            return;
        };
        let seg = Segment::open(b, Path::new(&d), "a.seg").expect("the child opens the log");
        let mut i = 0u64;
        loop {
            seg.append(&Record::Event(ev(i, "some text for the child's events")))
                .expect("the child appends");
            i += 1;
            if i.is_multiple_of(1_000) {
                // keep the queue short: a flush every 1,000 events
                seg.sync(b).expect("the child syncs");
            }
            if i == 100 {
                seg.sync(b).expect("the child syncs");
                annall::cli_out("skra-child-ready").expect("the child says it is ready");
            }
        }
    })
    .unwrap();
}

#[test]
fn a_killed_writer_reopens_with_whole_events_only() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let d = dir(b, &sb, "killed");
        let spec = draugr::spawn::Spec {
            program: std::env::current_exe().expect("this test binary"),
            // the test's name in the one test program `it`: this file's module, then the test
            args: ["--exact", "log::child_writer", "--nocapture"]
                .iter()
                .map(Into::into)
                .collect(),
            env: vec![("SKRA_LOG_DIR".into(), d.clone().into_os_string())],
            cwd: None,
            stdin_null: true,
            pass_fds: Vec::new(),
            new_session: false,
        };
        let mut child = draugr::spawn::spawn_direct(b, &spec, &draugr::spawn::Opts::default())
            .expect("start the child");
        let out = child.stdout.take().expect("a piped stdout");
        let mut ready = false;
        for line in BufReader::new(out).lines() {
            if line
                .expect("a line of the child's output")
                .contains("skra-child-ready")
            {
                ready = true;
                break;
            }
        }
        assert!(ready, "the child reached 100 synced events");
        child.kill().expect("kill the child mid-batch");
        child.wait().expect("reap the child");

        let seg = Segment::open(b, &d, "a.seg").expect("reopen after the kill");
        let got = seqs(b, &seg);
        assert!(
            got.len() >= 100,
            "everything synced before the kill is there"
        );
        assert_eq!(
            got,
            (0..got.len() as u64).collect::<Vec<_>>(),
            "whole events only, with no gap and no cut one"
        );
    })
    .unwrap();
}

#[test]
fn retire_removes_only_segments_taken_and_saved() {
    saman::entry(|b| {
    let sb = raun::Sandbox::new();
    let root = dir(b, &sb, "journals");
    let j = Journal::open(b, &root, DocId(2)).expect("open");
    let folder = root.join(format!("{:016x}", 2));
    let at = |segment| JournalPos { segment, offset: 0 };
    j.append(b, &ev(0, "a")).expect("append");
    j.append(b, &ev(1, "b")).expect("append");
    assert_eq!(
        j.retire(b, at(9)).expect("retire"),
        0,
        "no save point: nothing goes, whatever the hub has taken"
    );
    j.mark_saved(b, DocId(2), Some(ev(1, "b").id), Vec::new())
        .expect("save point 1");
    j.append(b, &ev(2, "c")).expect("append");
    j.mark_saved(b, DocId(2), Some(ev(2, "c").id), Vec::new())
        .expect("save point 2");
    j.sync(b).expect("sync");
    assert_eq!(j.pos().segment, 2, "each save point starts a segment");

    assert_eq!(
        j.retire(b, at(0)).expect("retire"),
        0,
        "the hub has taken none of it"
    );
    assert_eq!(
        j.retire(b, at(9)).expect("retire"),
        1,
        "the hub has taken all: only segment 0 is before the segment of the newest save point's event"
    );
    assert!(!eitri::fs::present(b, folder.join("0000.seg")));
    assert!(
        eitri::fs::present(b, folder.join("0001.seg")),
        "it holds the event the file has"
    );
    assert!(
        eitri::fs::present(b, folder.join("0002.seg")),
        "the segment being written stays"
    );
    assert_eq!(
        j.retire(b, at(9)).expect("retire"),
        0,
        "nothing more to remove"
    );
}).unwrap();
}

#[test]
fn a_journal_segment_is_never_opened_through_a_link() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let root = dir(b, &sb, "journals");
        let folder = dir(b, &sb, "journals/0000000000000003");
        let target = sb.home().join("elsewhere.seg");
        let mut f = eitri::create_exclusive(b, &target, 0o600).expect("a file");
        f.flush().expect("flush");
        eitri::fs::symlink(b, &target, folder.join("0000.seg")).expect("a link");
        let e =
            Journal::open(b, &root, DocId(3)).expect_err("a link at the segment's path is refused");
        assert_eq!(e.kind(), villa::Kind::Refused);
    })
    .unwrap();
}
