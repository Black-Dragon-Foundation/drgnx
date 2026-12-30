//! Format 1: every record round-trips, a redacted text keeps its char count, no bytes make `decode` panic, a newer
//! version is refused, and the framing finds a torn or corrupt frame.
//!
//! test-pattern: property (P) and pure (D).

use std::path::PathBuf;

use proptest::prelude::*;
use skra::{
    Caret, Disk, DiskRecord, DocId, Event, EventId, GitAtWork, Head, Made, Op, Record, Seal,
    Snapshot, Step, StepEdit, StepKind, TaskId, Version, Whole, WriterId, content_hash, decode,
    encode, frame, redact_payload, unframe,
};

/// A `Disk` record as an editor before this one wrote it, byte by byte: the version, the kind, no flags, the document 7, no
/// file, no step, the hash, no edits, not clean, no git head, the time 5. Nothing comes after the time.
#[test]
fn a_disk_record_of_before_is_read_in_full() {
    let mut old = vec![1, 12, 0, 7, 0, 0];
    old.extend_from_slice(&[9; 32]);
    old.extend_from_slice(&[0, 0, 0, 0, 0, 5]);
    let want = Disk {
        doc: DocId(7),
        path: None,
        step: None,
        file: [9; 32],
        edits: Vec::new(),
        clean: false,
        head: None,
        time_ms: 5,
    };
    let got = decode(&old).expect("the old record");
    assert_eq!(
        got,
        Record::Disk(Box::new(DiskRecord {
            disk: want,
            git: None
        }))
    );
}

fn writer() -> impl Strategy<Value = WriterId> {
    any::<[u8; 16]>().prop_map(WriterId)
}

fn event_id() -> impl Strategy<Value = EventId> {
    (writer(), 0u64..1 << 40).prop_map(|(writer, seq)| EventId { writer, seq })
}

fn ids() -> impl Strategy<Value = Vec<EventId>> {
    proptest::collection::vec(event_id(), 0..4)
}

fn text() -> impl Strategy<Value = String> {
    proptest::collection::vec(
        prop_oneof![
            4 => proptest::char::range('a', 'z'),
            1 => Just('\n'),
            1 => Just('é'),
            1 => Just('中'),
            1 => Just('😀'),
        ],
        0..40,
    )
    .prop_map(|v| v.into_iter().collect())
}

fn path() -> impl Strategy<Value = PathBuf> {
    "[a-z]{1,6}(/[a-z]{1,6}){0,3}".prop_map(PathBuf::from)
}

fn op() -> impl Strategy<Value = Op> {
    let doc = any::<u64>().prop_map(DocId);
    prop_oneof![
        (doc.clone(), 0usize..1 << 30, text()).prop_map(|(doc, pos, text)| Op::Insert {
            doc,
            pos,
            text
        }),
        (doc.clone(), 0usize..1 << 30, 0usize..100, text()).prop_map(|(doc, pos, len, text)| {
            Op::Delete {
                doc,
                pos,
                len,
                text,
            }
        }),
        (doc.clone(), path(), any::<bool>()).prop_map(|(doc, path, bytes)| Op::Create {
            doc,
            path,
            bytes
        }),
        (path(), path()).prop_map(|(from, to)| Op::Rename { from, to }),
        doc.clone().prop_map(|doc| Op::Remove { doc }),
        event_id().prop_map(|target| Op::Redact { target }),
        (doc, ids(), ids(), ids(), 0u64..1000, 0u64..1000).prop_map(|(doc, base, a, b, s, n)| {
            Op::Conflict {
                doc,
                base: Version::of(base),
                sides: [a, b],
                lines: s..s + n,
            }
        }),
        (event_id(), ids()).prop_map(|(conflict, keep)| Op::Resolve { conflict, keep }),
    ]
}

fn event() -> impl Strategy<Value = Event> {
    (
        event_id(),
        ids(),
        proptest::option::of(any::<u64>().prop_map(TaskId)),
        any::<u64>(),
        op(),
    )
        .prop_map(|(id, parents, task, time_ms, op)| Event {
            id,
            parents: Version::of(parents),
            task,
            time_ms,
            op,
        })
}

/// A step of one to five changes, from the last place of the text to the first. A few texts stand at more than one of
/// them, as they do when many cursors type the same.
fn step() -> impl Strategy<Value = Step> {
    let caret =
        (0usize..1 << 30, 0usize..1 << 30).prop_map(|(anchor, head)| Caret { anchor, head });
    let carets = proptest::collection::vec(caret, 0..5);
    let word = prop_oneof![2 => Just(String::new()), 2 => Just("é".to_string()), 3 => text()];
    let kind = prop_oneof![
        any::<bool>().prop_map(|continues| StepKind::Typed { continues }),
        event_id().prop_map(|of| StepKind::Undo { of }),
        event_id().prop_map(|of| StepKind::Redo { of }),
    ];
    let made = prop_oneof![
        Just(Made::Other),
        Just(Made::Typed),
        Just(Made::Deleted),
        Just(Made::Cut),
        Just(Made::Pasted),
        Just(Made::Killed),
        text().prop_map(Made::Command),
        Just(Made::GoneBack),
        Just(Made::TakenOut),
        Just(Made::Disk),
    ];
    let change = (0usize..50, word.clone(), word, any::<(bool, bool)>());
    (
        (event_id(), ids(), any::<u64>(), any::<u64>()),
        kind,
        any::<bool>(),
        (made, proptest::option::of(any::<[u8; 16]>()), any::<u64>()),
        proptest::collection::vec(change, 1..6),
        carets.clone(),
        carets,
    )
        .prop_map(
            |((first, parents, time_ms, doc), kind, user, how, changes, before, after)| {
                let (made, group, line) = how;
                let (mut at, mut edits) = (0, Vec::new());
                for (gap, del, ins, secret) in changes {
                    at += gap;
                    let ins = if del.is_empty() && ins.is_empty() {
                        "x".into()
                    } else {
                        ins
                    };
                    let len = del.chars().count();
                    edits.push(StepEdit {
                        at,
                        del,
                        ins,
                        secret,
                    });
                    at += len + 1;
                }
                edits.reverse();
                Step {
                    doc: DocId(doc),
                    first,
                    parents: Version::of(parents),
                    time_ms,
                    kind,
                    user,
                    made,
                    group,
                    line,
                    edits,
                    before,
                    after,
                }
            },
        )
}

fn head() -> impl Strategy<Value = Option<Head>> {
    let name = || proptest::option::of("[a-z/]{0,12}");
    proptest::option::of((name(), name()).prop_map(|(branch, commit)| Head { branch, commit }))
}

fn disk() -> impl Strategy<Value = Disk> {
    (
        any::<u64>(),
        proptest::option::of(path()),
        proptest::option::of(step()),
        any::<[u8; 32]>(),
        proptest::option::of(step()),
        head(),
        any::<u64>(),
    )
        .prop_map(|(doc, path, step, file, changes, head, time_ms)| Disk {
            doc: DocId(doc),
            path,
            step,
            file,
            clean: changes.is_none(),
            edits: changes.map(|s| s.edits).unwrap_or_default(),
            head,
            time_ms,
        })
}

fn git_at_work() -> impl Strategy<Value = GitAtWork> {
    let index = proptest::option::of((any::<u64>(), any::<u64>(), any::<u32>()));
    (any::<bool>(), index).prop_map(|(works, index)| GitAtWork { works, index })
}

fn record() -> impl Strategy<Value = Record> {
    prop_oneof![
        8 => event().prop_map(Record::Event),
        1 => (ids(), proptest::collection::vec((any::<u64>(), path(), any::<bool>(), text()), 0..3))
            .prop_map(|(at, docs)| Record::Snapshot(Snapshot {
                at: Version::of(at),
                docs: docs.into_iter().map(|(d, p, b, t)| (DocId(d), p, b, t)).collect(),
            })),
        1 => (event_id(), any::<u32>(), any::<[u8; 32]>(), any::<[u8; 32]>(), any::<[u8; 32]>())
            .prop_map(|(first, count, hash, s1, s2)| {
                let mut sig = [0u8; 64];
                sig[..32].copy_from_slice(&s1);
                sig[32..].copy_from_slice(&s2);
                Record::Seal(Seal { first, count, hash, sig })
            }),
        1 => (any::<u64>(), any::<[u8; 32]>(), proptest::option::of("[a-z/]{0,12}"), head(), any::<u64>())
            .prop_map(|(d, hash, p, head, time_ms)| Record::Base {
                doc: DocId(d),
                hash,
                path: p.map(Into::into),
                head,
                time_ms,
            }),
        1 => (any::<u64>(), proptest::option::of(event_id()), any::<[u8; 32]>(), head(), any::<u64>())
            .prop_map(|(d, upto, hash, head, time_ms)| Record::Saving {
                doc: DocId(d),
                seqs: upto.iter().map(|id| (id.writer, id.seq)).collect(),
                upto,
                hash,
                head,
                time_ms,
            }),
        1 => (disk(), proptest::option::of(git_at_work()))
            .prop_map(|(disk, git)| Record::Disk(Box::new(DiskRecord { disk, git }))),
        2 => step().prop_map(Record::Step),
        1 => (any::<u64>(), proptest::option::of(path()), proptest::collection::vec(any::<u8>(), 0..60))
            .prop_map(|(d, path, text)| Record::Text { doc: DocId(d), path, text }),
        1 => (
            any::<u64>(),
            proptest::option::of(path()),
            proptest::option::of(any::<[u8; 32]>()),
            proptest::option::of(event_id()),
            proptest::collection::vec(any::<u8>(), 0..60),
            head(),
            any::<u64>(),
        )
            .prop_map(|(d, path, file, upto, text, head, time_ms)| Record::Whole(Whole {
                doc: DocId(d),
                path,
                file,
                seqs: upto.iter().map(|id| (id.writer, id.seq)).collect(),
                upto,
                hash: content_hash(&text),
                text,
                head,
                time_ms,
            })),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]

    #[test]
    fn every_record_round_trips(r in record()) {
        let mut payload = Vec::new();
        encode(&r, &mut payload);
        let back = decode(&payload);
        prop_assert_eq!(back.as_ref().ok(), Some(&r));
        let mut framed = Vec::new();
        frame(&payload, &mut framed);
        let (p, n) = unframe(&framed).expect("a whole frame");
        prop_assert_eq!(n, framed.len());
        prop_assert_eq!(p, &payload[..]);
    }

    #[test]
    fn a_redacted_text_decodes_to_the_same_char_count(
        t in text().prop_filter("not empty", |t| !t.is_empty()),
        ins in any::<bool>(),
    ) {
        let doc = DocId(1);
        let op = if ins {
            Op::Insert { doc, pos: 3, text: t.clone() }
        } else {
            Op::Delete { doc, pos: 3, len: t.chars().count(), text: t.clone() }
        };
        let ev = Event {
            id: EventId { writer: WriterId([2; 16]), seq: 9 },
            parents: Version::default(),
            task: None,
            time_ms: 5,
            op,
        };
        let mut payload = Vec::new();
        encode(&Record::Event(ev), &mut payload);
        prop_assert!(redact_payload(&mut payload));
        match decode(&payload) {
            Ok(Record::Event(e)) => {
                let (Op::Insert { text, .. } | Op::Delete { text, .. }) = e.op else {
                    panic!("the op kind stays");
                };
                prop_assert_eq!(text.chars().count(), t.chars().count());
                prop_assert!(text.chars().all(|c| c == skra::REDACTED));
            }
            other => prop_assert!(false, "a redacted event decodes: {other:?}"),
        }
    }

    #[test]
    fn decode_of_a_cut_or_flipped_record_is_an_error_not_a_panic(
        r in record(),
        cut in any::<prop::sample::Index>(),
        flip in any::<prop::sample::Index>(),
    ) {
        let mut payload = Vec::new();
        encode(&r, &mut payload);
        let i = flip.index(payload.len());
        payload[i] ^= 0xff;
        std::hint::black_box(decode(&payload).is_ok());
        let n = cut.index(payload.len());
        std::hint::black_box(decode(&payload[..n]).is_ok());
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(10_000))]

    #[test]
    fn decode_of_any_bytes_is_an_error_not_a_panic(
        bytes in proptest::collection::vec(any::<u8>(), 0..200),
    ) {
        // the decode may succeed (a few byte strings are records); it must never panic
        std::hint::black_box(decode(&bytes).is_ok());
    }
}

#[test]
fn a_newer_format_version_is_not_called_damaged() {
    let r = Record::Event(Event {
        id: EventId {
            writer: WriterId([1; 16]),
            seq: 1,
        },
        parents: Version::default(),
        task: None,
        time_ms: 0,
        op: Op::Remove { doc: DocId(1) },
    });
    let mut payload = Vec::new();
    encode(&r, &mut payload);
    assert_eq!(payload[0], skra::FORMAT_VERSION as u8, "the version leads");
    payload[0] = skra::FORMAT_VERSION as u8 + 1;
    let e = decode(&payload).expect_err("a newer version is refused");
    assert_eq!(e.kind(), villa::Kind::Unavailable);
}

#[test]
fn a_torn_or_corrupt_frame_is_not_a_frame() {
    let mut framed = Vec::new();
    frame(b"hello world", &mut framed);
    assert!(unframe(&framed).is_some());
    assert!(unframe(&framed[..framed.len() - 1]).is_none(), "cut short");
    let mut bad = framed.clone();
    bad[9] ^= 1;
    assert!(unframe(&bad).is_none(), "the CRC catches a flipped byte");
    let mut lens = framed.clone();
    let n = lens.len();
    lens[n - 1] ^= 1;
    assert!(unframe(&lens).is_none(), "the two lengths must agree");
}
