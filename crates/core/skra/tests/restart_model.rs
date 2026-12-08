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

fn folder(sb: &raun::Sandbox) -> (PathBuf, PathBuf) {
    let root = sb.home().join("journals");
    let dir = root.join(format!("{:016x}", DOC.0));
    std::fs::create_dir_all(&dir).expect("the journal folder");
    (root, dir)
}

/// The records of segment `name` in `dir`.
fn records(dir: &std::path::Path, name: &str) -> Vec<Record> {
    Segment::reader(dir, name, 0)
        .map(|r| r.expect("a whole record").1)
        .collect()
}

#[test]
fn a_saving_with_no_saved_counts_only_when_the_file_has_its_hash() {
    let sb = raun::Sandbox::new();
    let (root, _dir) = folder(&sb);
    let j = Journal::open(&root, DOC).expect("open");
    j.append(&ev(0)).expect("append");
    j.append(&ev(1)).expect("append");
    let hash = skra::content_hash(b"the text of the file");
    j.saving(DOC, Some(ev(1).id), hash, vec![(W, 2)])
        .expect("the intent")
        .sync()
        .expect("the intent is on disk");
    // the process dies after the file write and before the save point: there is no `Saved` record
    let held = Journal::read_unsaved(&root, DOC, &|h| Ok(*h == hash)).expect("reads");
    assert!(
        held.events.is_empty(),
        "the file has the bytes of the intent: the events up to it are in the file"
    );
    assert_eq!(
        held.resolved,
        Some(Some(ev(1).id)),
        "the restore writes the missing save point"
    );
    let old = Journal::read_unsaved(&root, DOC, &|_| Ok(false)).expect("reads");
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
}

#[test]
fn a_reader_stays_in_a_segment_that_has_no_end_record() {
    let sb = raun::Sandbox::new();
    let (root, dir) = folder(&sb);
    // the writer has queued the segment 0 events, the syncer wrote two, and the writer already made segment 1
    let first = Segment::open(&dir, "0000.seg").expect("segment 0");
    first.append(&Record::Event(ev(0))).expect("append");
    first.append(&Record::Event(ev(1))).expect("append");
    first.sync().expect("sync");
    let end_of_two = first.next_offset();
    let second = Segment::open(&dir, "0001.seg").expect("segment 1, empty");
    let (events, pos) = Journal::read_from(&root, DOC, JournalPos::default()).expect("read");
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
    first.sync().expect("sync");
    second.append(&Record::Event(ev(3))).expect("append");
    second.sync().expect("sync");
    let (later, pos) = Journal::read_from(&root, DOC, pos).expect("read");
    assert_eq!(
        later.iter().map(|e| e.id.seq).collect::<Vec<_>>(),
        vec![2, 3],
        "nothing of segment 0 is lost"
    );
    assert_eq!(pos.segment, 1);
}

#[test]
fn a_rotation_ends_the_old_segment_before_the_next_one_has_any_event() {
    let sb = raun::Sandbox::new();
    let root = sb.home().join("journals");
    let j = Journal::open(&root, DOC).expect("open");
    j.append(&ev(0)).expect("append");
    j.append(&ev(1)).expect("append");
    j.mark_saved(DOC, Some(ev(1).id), Vec::new())
        .expect("a save point rotates");
    j.sync().expect("sync");
    let dir = root.join(format!("{:016x}", DOC.0));
    assert_eq!(
        records(&dir, "0000.seg").last(),
        Some(&Record::End),
        "the old segment ends with End"
    );
    // an idle editor: nothing is written after the rotation, and the hub still gets everything and moves on
    let (events, pos) = Journal::read_from(&root, DOC, JournalPos::default()).expect("read");
    assert_eq!(events.len(), 2);
    assert_eq!(pos.segment, 1, "the reader moved past the ended segment");
}

#[test]
fn a_writer_that_opens_a_journal_ends_the_segments_a_crash_left_open() {
    let sb = raun::Sandbox::new();
    let (root, dir) = folder(&sb);
    let first = Segment::open(&dir, "0000.seg").expect("segment 0");
    first.append(&Record::Event(ev(0))).expect("append");
    first.sync().expect("sync");
    let second = Segment::open(&dir, "0001.seg").expect("segment 1");
    second.append(&Record::Event(ev(1))).expect("append");
    second.sync().expect("sync");
    drop((first, second));
    // the process died with segment 0 never ended; the editor starts again
    let j = Journal::open(&root, DOC).expect("open");
    j.sync().expect("sync");
    assert_eq!(
        records(&dir, "0000.seg").last(),
        Some(&Record::End),
        "the writer ended segment 0 on open"
    );
    let (events, pos) = Journal::read_from(&root, DOC, JournalPos::default()).expect("read");
    assert_eq!(events.len(), 2, "the hub reaches the events of segment 1");
    assert_eq!(pos.segment, 1);
}
