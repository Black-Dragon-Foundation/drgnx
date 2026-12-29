//! The open path: at most 127 events replayed after a checkpoint, a saved huge file reopened from the file, a changed
//! file refused as a conflict. (The log's overhead on a 100 MB document is a timing test, `tests/timing.rs`.)
//!
//! test-pattern: pure (D) over real files in the sandbox's temp HOME.

use std::collections::HashMap;
use std::io::Write;

use skra::{
    Checkpoint, DocId, DocIndex, Event, EventId, Op, Record, Segment, Version, WriterId,
    file_stamp, open_document, write_checkpoint,
};
use vefr::{Buffer, Edit, Stamp, WriterKey};

const DOC: DocId = DocId(1);

fn insert(seq: u64, text: &str) -> Event {
    Event {
        id: EventId {
            writer: WriterId([4; 16]),
            seq,
        },
        parents: Version::default(),
        task: None,
        time_ms: seq,
        op: Op::Insert {
            doc: DOC,
            pos: 0,
            text: text.to_string(),
        },
    }
}

fn dir(b: &saman::Blocking, sb: &raun::Sandbox, name: &str) -> std::path::PathBuf {
    let d = sb.home().join(name);
    eitri::fs::create_dir_all(b, &d).expect("a folder in the sandbox");
    d
}

#[test]
fn a_segment_opened_again_holds_the_frames_an_earlier_handle_queued() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let d = dir(b, &sb, "queued");
        let first = Segment::open(b, &d, "a.seg").expect("open");
        // large, and behind it nothing asks for a flush: its bytes are still queued when the file is opened again
        first
            .append(&Record::Event(insert(0, &"x".repeat(4 << 20))))
            .expect("append");
        let end = first.next_offset();
        drop(first);
        let again = Segment::open(b, &d, "a.seg").expect("open again");
        assert_eq!(again.next_offset(), end, "no offset is handed out twice");
        again
            .append(&Record::Event(insert(1, "y")))
            .expect("append");
        again.sync(b).expect("sync");
        let read: Vec<u64> = Segment::reader(b, &d, "a.seg", 0)
            .map(|item| match item.expect("a record").1 {
                Record::Event(ev) => ev.id.seq,
                other => panic!("{other:?}"),
            })
            .collect();
        assert_eq!(read, [0, 1]);
    })
    .expect("an entry");
}

#[test]
fn open_replays_at_most_127_events() {
    saman::entry(|b| {
        for n in [0u64, 1, 127, 128, 129, 255, 256, 1_000] {
            let sb = raun::Sandbox::new();
            let d = dir(b, &sb, &format!("open{n}"));
            let seg = Segment::open(b, &d, "a.seg").expect("open");
            let mut idx: HashMap<DocId, DocIndex> = HashMap::new();
            let mut model = Buffer::from_bytes(b"");
            let mut at = Version::default();
            for seq in 0..n {
                let mut e = insert(seq, "ab");
                if let skra::Op::Insert { pos, .. } = &mut e.op {
                    *pos = model.len_chars();
                }
                seg.append(&Record::Event(e.clone())).expect("append");
                model
                    .apply(
                        Edit {
                            at: model.len_chars(),
                            del: 0,
                            ins: "ab".into(),
                        },
                        Stamp {
                            writer: WriterKey(e.id.writer.0),
                            seq,
                        },
                    )
                    .expect("the model edit");
                at = Version(vec![e.id]);
                let di = idx.entry(DOC).or_default();
                if di.note_event() {
                    let (from, cp) =
                        write_checkpoint(&seg, DOC, "a.txt".as_ref(), false, &model, &at)
                            .expect("a checkpoint");
                    di.push(from, cp);
                }
            }
            seg.sync(b).expect("sync");
            let o = open_document(b, &seg, &idx, DOC).expect("open the document");
            assert!(o.replayed <= 127, "n = {n}: replayed {}", o.replayed);
            assert_eq!(o.replayed as u64, n % 128, "n = {n}");
            assert_eq!(
                o.buffer.slice(0..o.buffer.len_chars()),
                "ab".repeat(n as usize),
                "n = {n}"
            );
            if n > 0 {
                assert_eq!(o.version, at, "n = {n}");
            }
        }
    })
    .unwrap();
}

fn saved_file(
    b: &saman::Blocking,
    sb: &raun::Sandbox,
) -> (std::path::PathBuf, Segment, HashMap<DocId, DocIndex>) {
    let d = dir(b, sb, "huge");
    let file = d.join("doc.txt");
    let mut f = eitri::create_exclusive(b, &file, 0o600).expect("the saved file");
    f.write_all("line of the saved file\n".repeat(50_000).as_bytes())
        .expect("write");
    drop(f);
    let seg = Segment::open(b, &d, "a.seg").expect("open");
    let (mtime_ns, len) = file_stamp(b, &file).expect("stamp");
    let mut idx: HashMap<DocId, DocIndex> = HashMap::new();
    idx.entry(DOC).or_default().push(
        seg.next_offset(),
        Checkpoint::File {
            path: file.clone(),
            mtime_ns,
            len,
        },
    );
    (file, seg, idx)
}

#[test]
fn a_huge_file_reopens_from_the_file_and_replays_edits_since_save() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let (file, seg, idx) = saved_file(b, &sb);
        for seq in 0..5 {
            seg.append(&Record::Event(insert(seq, "HEAD")))
                .expect("append");
        }
        seg.sync(b).expect("sync");
        let o = open_document(b, &seg, &idx, DOC).expect("open");
        assert_eq!(o.replayed, 5);
        let plain = Buffer::open_mapped(b, &file).expect("plain open");
        assert_eq!(
            o.buffer.len_chars(),
            plain.len_chars() + 20,
            "the edits are on the file"
        );
        assert_eq!(o.buffer.slice(0..8), "HEADHEAD");
        assert_eq!(
            o.buffer.slice(20..30),
            plain.slice(0..10),
            "the saved text follows the edits"
        );
    })
    .unwrap();
}

#[test]
fn a_changed_file_under_a_file_checkpoint_is_conflict() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let (file, seg, idx) = saved_file(b, &sb);
        let mut f = eitri::open_append(b, &file, None).expect("the file changes after the save");
        f.write_all(b"more").expect("write");
        drop(f);
        let e = open_document(b, &seg, &idx, DOC)
            .err()
            .expect("the open says the file changed");
        assert_eq!(e.kind(), villa::Kind::Conflict);
    })
    .unwrap();
}
