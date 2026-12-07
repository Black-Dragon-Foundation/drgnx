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

fn dir(sb: &raun::Sandbox, name: &str) -> PathBuf {
    let d = sb.home().join(name);
    std::fs::create_dir_all(&d).expect("a folder in the sandbox");
    d
}

fn seqs(seg: &Segment) -> Vec<u64> {
    seg.records_from(0)
        .map(|r| match r.expect("a whole record") {
            (_, Record::Event(e)) => e.id.seq,
            other => panic!("only events were written: {other:?}"),
        })
        .collect()
}

#[test]
fn append_then_reopen_returns_every_event_in_order() {
    let sb = raun::Sandbox::new();
    let d = dir(&sb, "log");
    let seg = Segment::open(&d, "a.seg").expect("open");
    let mut offs = Vec::new();
    for i in 0..10_000 {
        offs.push(seg.append(&Record::Event(ev(i, "x"))).expect("append"));
    }
    assert!(offs.windows(2).all(|w| w[0] < w[1]), "offsets grow");
    seg.sync().expect("sync");
    assert_eq!(seg.flushed(), seg.next_offset());
    drop(seg);
    let again = Segment::open(&d, "a.seg").expect("reopen");
    assert_eq!(seqs(&again), (0..10_000).collect::<Vec<_>>());
    let from_mid: Vec<_> = again.records_from(offs[5_000]).collect();
    assert_eq!(from_mid.len(), 5_000, "a read from an offset starts there");
}

#[test]
fn torn_tail_is_dropped_on_reopen() {
    let sb = raun::Sandbox::new();
    let d = dir(&sb, "log");
    let seg = Segment::open(&d, "a.seg").expect("open");
    for i in 0..10 {
        seg.append(&Record::Event(ev(i, "x"))).expect("append");
    }
    seg.sync().expect("sync");
    let good = seg.next_offset();
    drop(seg);
    let mut raw = eitri::open_append(&d.join("a.seg"), None).expect("append handle");
    raw.write_all(&[200, 0, 0, 0, 1, 2, 3, 4, 5])
        .expect("a torn frame");
    drop(raw);
    let again = Segment::open(&d, "a.seg").expect("reopen");
    assert_eq!(seqs(&again), (0..10).collect::<Vec<_>>());
    assert_eq!(
        again.bytes_on_disk(),
        good,
        "the torn tail is cut off the file"
    );
    again.append(&Record::Event(ev(10, "y"))).expect("append");
    again.sync().expect("sync");
    assert_eq!(seqs(&again).len(), 11, "the log goes on after the cut");
}

/// The child of `a_killed_writer_reopens_with_whole_events_only`: appends until it is killed.
#[test]
fn child_writer() {
    let Some(d) = std::env::var_os("SKRA_LOG_DIR") else {
        return;
    };
    let seg = Segment::open(Path::new(&d), "a.seg").expect("the child opens the log");
    let mut i = 0u64;
    loop {
        seg.append(&Record::Event(ev(i, "some text for the child's events")))
            .expect("the child appends");
        i += 1;
        if i.is_multiple_of(1_000) {
            // keep the queue short: a flush every 1,000 events
            seg.sync().expect("the child syncs");
        }
        if i == 100 {
            seg.sync().expect("the child syncs");
            annall::cli_out("skra-child-ready").expect("the child says it is ready");
        }
    }
}

#[test]
fn a_killed_writer_reopens_with_whole_events_only() {
    let sb = raun::Sandbox::new();
    let d = dir(&sb, "killed");
    let spec = draugr::spawn::Spec {
        program: std::env::current_exe().expect("this test binary"),
        args: ["--exact", "child_writer", "--nocapture"]
            .iter()
            .map(Into::into)
            .collect(),
        env: vec![("SKRA_LOG_DIR".into(), d.clone().into_os_string())],
        cwd: None,
        stdin_null: true,
        pass_fds: Vec::new(),
        new_session: false,
    };
    let mut child =
        draugr::spawn::spawn_std(&spec, &draugr::spawn::Opts::default()).expect("start the child");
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

    let seg = Segment::open(&d, "a.seg").expect("reopen after the kill");
    let got = seqs(&seg);
    assert!(
        got.len() >= 100,
        "everything synced before the kill is there"
    );
    assert_eq!(
        got,
        (0..got.len() as u64).collect::<Vec<_>>(),
        "whole events only, with no gap and no cut one"
    );
}

#[test]
fn retire_removes_only_segments_taken_and_saved() {
    let sb = raun::Sandbox::new();
    let root = dir(&sb, "journals");
    let j = Journal::open(&root, DocId(2)).expect("open");
    let big = "x".repeat(1 << 20);
    for i in 0..20 {
        j.append(&ev(i, &big)).expect("append");
    }
    j.sync().expect("sync");
    let pos = j.pos();
    assert!(pos.segment >= 2, "20 MiB makes three segments: {pos:?}");
    let folder = root.join(format!("{:016x}", 2));
    let count = || {
        std::fs::read_dir(&folder)
            .expect("the journal folder")
            .count()
    };
    assert_eq!(count() as u32, pos.segment + 1);

    let taken = JournalPos {
        segment: 1,
        offset: 0,
    };
    assert_eq!(
        j.retire_upto(taken, false).expect("retire"),
        0,
        "not saved: nothing goes"
    );
    assert_eq!(
        j.retire_upto(taken, true).expect("retire"),
        1,
        "only segment 0 is before the taken one"
    );
    assert!(!folder.join("0000.seg").exists());
    assert!(folder.join("0001.seg").exists());
    // the hub has taken everything, but the segment being written stays
    assert_eq!(j.retire_upto(pos, true).expect("retire"), pos.segment - 1);
    assert!(folder.join(format!("{:04}.seg", pos.segment)).exists());
    let (events, _) = Journal::read_from(&root, DocId(2), taken).expect("read");
    assert!(!events.is_empty(), "what is left still reads");
}

#[test]
fn a_journal_segment_is_never_opened_through_a_link() {
    let sb = raun::Sandbox::new();
    let root = dir(&sb, "journals");
    let folder = dir(&sb, "journals/0000000000000003");
    let target = sb.home().join("elsewhere.seg");
    let mut f = eitri::create_exclusive(&target, 0o600).expect("a file");
    f.flush().expect("flush");
    std::os::unix::fs::symlink(&target, folder.join("0000.seg")).expect("a link");
    let e = Journal::open(&root, DocId(3))
        .err()
        .expect("a link at the segment's path is refused");
    assert_eq!(e.kind(), villa::Kind::Refused);
}
