//! The journal's restart and crash model (spec 4.7.1): a segment is complete only at its `End` record, a writer that
//! opens a journal ends the segments a crash left open, and a restart replays what the file does not hold.
//!
//! test-pattern: real files in the sandbox's temp HOME; a crash is a journal folder built by hand, as it is left on disk.
//! Nothing waits on real time: a flush is `sync()`.

use std::path::PathBuf;

use skra::{DocId, Event, EventId, Journal, JournalPos, Op, Record, Segment, Version, WriterId};

const W: WriterId = WriterId([9; 16]);
const DOC: DocId = DocId(7);

fn ev(seq: u64) -> Event {
    Event {
        id: EventId { writer: W, seq },
        parents: Version::default(),
        task: None,
        time_ms: seq,
        op: Op::Insert {
            doc: DOC,
            pos: seq as usize,
            text: "x".to_string(),
        },
    }
}

/// The line that a log gets of a skipped record names the reason, the event and the length, and never the typed text.
#[test]
fn a_log_line_of_a_skipped_record_holds_no_typed_text() {
    let mut event = ev(3);
    event.op = Op::Insert {
        doc: DOC,
        pos: 0,
        text: "SECRETWORD".to_string(),
    };
    for why in [
        skra::BadWhy::Clash {
            event: event.clone(),
        },
        skra::BadWhy::Unanchored {
            event: event.clone(),
        },
        skra::BadWhy::MissingParent {
            parent: ev(1).id,
            event: Some(event.clone()),
        },
        skra::BadWhy::Undecodable {
            why: "an unknown kind".to_string(),
            bytes: b"SECRETWORD".to_vec(),
        },
    ] {
        let line = why.without_text();
        assert!(!line.contains("SECRET"), "{line}");
        assert!(!line.contains("83, 69, 67"), "{line}");
        assert!(line.contains("10"), "the length: {line}");
    }
}

fn folder(b: &saman::Blocking, sb: &raun::Sandbox) -> (PathBuf, PathBuf) {
    let root = sb.home().join("journals");
    let dir = root.join(format!("{:016x}", DOC.0));
    eitri::fs::create_dir_all(b, &dir).expect("the journal folder");
    (root, dir)
}

/// The records of segment `name` in `dir`.
fn records(b: &saman::Blocking, dir: &std::path::Path, name: &str) -> Vec<Record> {
    Segment::reader(b, dir, name, 0)
        .map(|r| r.expect("a whole record").1)
        .collect()
}

/// The end offset of the frames of segment `name` in `dir`, one for each record.
fn frame_ends(b: &saman::Blocking, dir: &std::path::Path, name: &str) -> Vec<u64> {
    let mut it = Segment::reader(b, dir, name, 0);
    let mut ends = Vec::new();
    while let Some(item) = it.next() {
        item.expect("a whole record");
        ends.push(it.next_offset());
    }
    ends
}

/// The segment file cut to `len` bytes, as a power cut leaves a file whose tail was not synced.
fn cut_to(b: &saman::Blocking, dir: &std::path::Path, name: &str, len: u64) {
    let f = eitri::open_lock(b, &dir.join(name), 0o600).expect("the segment opens");
    f.set_len(len).expect("the file is cut");
}

#[test]
fn the_next_numbers_of_a_writer_span_every_journal_under_the_root() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let root = sb.home().join("journals");
        let one = Journal::open(b, &root, DocId(7)).expect("open");
        one.append(b, &ev(0)).expect("append");
        one.append(b, &ev(1)).expect("append");
        let two = Journal::open(b, &root, DocId(8)).expect("open");
        two.saving(DocId(8), None, [0; 32], vec![(W, 9)])
            .expect("the intent")
            .sync(b)
            .expect("sync");
        one.sync(b).expect("sync");
        let next = Journal::next_seqs(b, &root).expect("the journals read");
        assert_eq!(
            next.get(&W),
            Some(&9),
            "the saved number of one journal is above the events of the other"
        );
    })
    .unwrap();
}

#[test]
fn a_checked_read_skips_a_whole_frame_that_is_no_record_and_goes_on() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let (root, dir) = folder(b, &sb);
        let seg = Segment::open(b, &dir, "0000.seg").expect("segment 0");
        seg.append(&Record::Event(ev(0))).expect("append");
        seg.sync(b).expect("sync");
        let bad_at = seg.next_offset();
        // a frame with a sound length and CRC whose payload is of a record kind nobody knows
        let mut bytes = Vec::new();
        skra::frame(&[1, 99, 0], &mut bytes);
        let mut f = eitri::open_append(b, &dir.join("0000.seg"), None).expect("append");
        std::io::Write::write_all(&mut f, &bytes).expect("the bad frame");
        drop(f);
        let seg = Segment::open(b, &dir, "0000.seg").expect("reopen");
        seg.append(&Record::Event(ev(1))).expect("append");
        seg.sync(b).expect("sync");
        let got =
            Journal::read_checked(b, &root, DOC, JournalPos::default()).expect("the read goes on");
        assert_eq!(
            got.events.iter().map(|e| e.id.seq).collect::<Vec<_>>(),
            vec![0, 1],
            "the events on both sides of the bad frame are read"
        );
        assert_eq!(got.bad.len(), 1);
        assert_eq!((got.bad[0].segment, got.bad[0].offset), (0, bad_at));
        assert!(matches!(got.bad[0].why, skra::BadWhy::Undecodable { .. }));
        assert_eq!(
            got.pos.offset,
            seg.next_offset(),
            "the position is after the last record"
        );
    })
    .unwrap();
}

#[test]
fn a_position_past_the_end_of_a_journal_that_lost_its_tail_reads_the_segment_again() {
    saman::entry(|b| {
    let sb = raun::Sandbox::new();
    let (root, dir) = folder(b, &sb);
    let seg = Segment::open(b, &dir, "0000.seg").expect("segment 0");
    for s in 0..3 {
        seg.append(&Record::Event(ev(s))).expect("append");
    }
    seg.sync(b).expect("sync");
    let (_, taken) = Journal::read_from(b, &root, DOC, JournalPos::default()).expect("read");
    // the machine lost power: the tail that was not synced is gone, and the editor goes on writing at the new end
    let ends = frame_ends(b, &dir, "0000.seg");
    drop(seg);
    cut_to(b, &dir, "0000.seg", ends[0]);
    let seg = Segment::open(b, &dir, "0000.seg").expect("reopen");
    seg.append(&Record::Event(ev(3))).expect("append");
    seg.sync(b).expect("sync");
    assert!(
        seg.next_offset() < taken.offset,
        "the file is shorter than the hub's position"
    );
    let (events, _) = Journal::read_from(b, &root, DOC, taken).expect("the read goes on");
    assert!(
        events.iter().any(|e| e.id.seq == 3),
        "the new event is read: the segment is read from its start, and the hub drops the ones it has"
    );
}).unwrap();
}

#[test]
fn a_position_in_the_middle_of_a_frame_reads_the_segment_again() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let (root, dir) = folder(b, &sb);
        let seg = Segment::open(b, &dir, "0000.seg").expect("segment 0");
        for s in 0..3 {
            seg.append(&Record::Event(ev(s))).expect("append");
        }
        seg.sync(b).expect("sync");
        let (_, taken) = Journal::read_from(b, &root, DOC, JournalPos::default()).expect("read");
        let ends = frame_ends(b, &dir, "0000.seg");
        drop(seg);
        cut_to(b, &dir, "0000.seg", ends[0]);
        let seg = Segment::open(b, &dir, "0000.seg").expect("reopen");
        // the new events are longer: the file grows past the hub's position, which lands inside one of their frames
        for s in 3..6 {
            let mut e = ev(s);
            e.op = Op::Insert {
                doc: DOC,
                pos: 0,
                text: "y".repeat(200),
            };
            seg.append(&Record::Event(e)).expect("append");
        }
        seg.sync(b).expect("sync");
        assert!(
            seg.next_offset() > taken.offset,
            "the file is longer than the hub's position"
        );
        let (events, _) = Journal::read_from(b, &root, DOC, taken).expect("the read goes on");
        assert!(
            events.iter().any(|e| e.id.seq == 5),
            "the position is not at a frame's start: the segment is read from its start"
        );
    })
    .unwrap();
}

#[test]
fn a_journal_that_another_process_holds_is_refused() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let (root, dir) = folder(b, &sb);
        // a separate open of the lock file stands for another process: a lock belongs to the open file description
        let other = eitri::open_lock(b, &dir.join("lock"), 0o600).expect("the lock file");
        other
            .try_lock()
            .expect("the other process holds the journal");
        let refused =
            Journal::open(b, &root, DOC).expect_err("two writers would cut each other's frames");
        assert_eq!(refused.kind(), villa::Kind::Conflict);
        drop(other);
        Journal::open(b, &root, DOC).expect("the journal opens when no one holds it");
    })
    .unwrap();
}

#[test]
fn a_saving_with_no_saved_counts_only_when_the_file_has_its_hash() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let (root, _dir) = folder(b, &sb);
        let j = Journal::open(b, &root, DOC).expect("open");
        j.append(b, &ev(0)).expect("append");
        j.append(b, &ev(1)).expect("append");
        let hash = skra::content_hash(b"the text of the file");
        j.saving(DOC, Some(ev(1).id), hash, vec![(W, 2)])
            .expect("the intent")
            .sync(b)
            .expect("the intent is on disk");
        // the process dies after the file write and before the save point: there is no `Saved` record
        let held = Journal::read_unsaved(b, &root, DOC, &|h| Ok(*h == hash)).expect("reads");
        assert!(
            held.events.is_empty(),
            "the file has the bytes of the intent: the events up to it are in the file"
        );
        assert_eq!(
            held.resolved,
            Some(Some(ev(1).id)),
            "the restore writes the missing save point"
        );
        let old = Journal::read_unsaved(b, &root, DOC, &|_| Ok(false)).expect("reads");
        assert_eq!(
            old.events.len(),
            2,
            "the file is the old one: every event is replayed"
        );
        assert_eq!(
            old.seqs.get(&W),
            Some(&2),
            "the writer's next number is kept either way"
        );
    })
    .unwrap();
}

#[test]
fn a_reader_stays_in_a_segment_that_has_no_end_record() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let (root, dir) = folder(b, &sb);
        // the writer has queued the segment 0 events, the syncer wrote two, and the writer already made segment 1
        let first = Segment::open(b, &dir, "0000.seg").expect("segment 0");
        first.append(&Record::Event(ev(0))).expect("append");
        first.append(&Record::Event(ev(1))).expect("append");
        first.sync(b).expect("sync");
        let end_of_two = first.next_offset();
        let second = Segment::open(b, &dir, "0001.seg").expect("segment 1, empty");
        let (events, pos) = Journal::read_from(b, &root, DOC, JournalPos::default()).expect("read");
        assert_eq!(events.len(), 2);
        assert_eq!(
            pos,
            JournalPos {
                segment: 0,
                offset: end_of_two
            },
            "no End record: segment 0 is the live tail, and the hub's position stays in it"
        );
        // the rest of segment 0 arrives, then its End, then an event in segment 1: the reader gets all of it, in order
        first.append(&Record::Event(ev(2))).expect("append");
        first.append(&Record::End).expect("append");
        first.sync(b).expect("sync");
        second.append(&Record::Event(ev(3))).expect("append");
        second.sync(b).expect("sync");
        let (later, pos) = Journal::read_from(b, &root, DOC, pos).expect("read");
        assert_eq!(
            later.iter().map(|e| e.id.seq).collect::<Vec<_>>(),
            vec![2, 3],
            "nothing of segment 0 is lost"
        );
        assert_eq!(pos.segment, 1);
    })
    .unwrap();
}

#[test]
fn a_rotation_ends_the_old_segment_before_the_next_one_has_any_event() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let root = sb.home().join("journals");
        let j = Journal::open(b, &root, DOC).expect("open");
        j.append(b, &ev(0)).expect("append");
        j.append(b, &ev(1)).expect("append");
        j.mark_saved(b, DOC, Some(ev(1).id), Vec::new())
            .expect("a save point rotates");
        j.sync(b).expect("sync");
        let dir = root.join(format!("{:016x}", DOC.0));
        assert_eq!(
            records(b, &dir, "0000.seg").last(),
            Some(&Record::End),
            "the old segment ends with End"
        );
        // an idle editor: nothing is written after the rotation, and the hub still gets everything and moves on
        let (events, pos) = Journal::read_from(b, &root, DOC, JournalPos::default()).expect("read");
        assert_eq!(events.len(), 2);
        assert_eq!(pos.segment, 1, "the reader moved past the ended segment");
    })
    .unwrap();
}

#[test]
fn a_writer_that_opens_a_journal_ends_the_segments_a_crash_left_open() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let (root, dir) = folder(b, &sb);
        let first = Segment::open(b, &dir, "0000.seg").expect("segment 0");
        first.append(&Record::Event(ev(0))).expect("append");
        first.sync(b).expect("sync");
        let second = Segment::open(b, &dir, "0001.seg").expect("segment 1");
        second.append(&Record::Event(ev(1))).expect("append");
        second.sync(b).expect("sync");
        drop((first, second));
        // the process died with segment 0 never ended; the editor starts again
        let j = Journal::open(b, &root, DOC).expect("open");
        j.sync(b).expect("sync");
        assert_eq!(
            records(b, &dir, "0000.seg").last(),
            Some(&Record::End),
            "the writer ended segment 0 on open"
        );
        let (events, pos) = Journal::read_from(b, &root, DOC, JournalPos::default()).expect("read");
        assert_eq!(events.len(), 2, "the hub reaches the events of segment 1");
        assert_eq!(pos.segment, 1);
    })
    .unwrap();
}
