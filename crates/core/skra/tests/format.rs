//! Format 1: every record round-trips, a redacted text keeps its char count, no bytes make `decode` panic, a newer
//! version is refused, and the framing finds a torn or corrupt frame.
//!
//! test-pattern: property (P) and pure (D).

use std::path::PathBuf;

use proptest::prelude::*;
use skra::{
    DocId, Event, EventId, Op, Record, Seal, Snapshot, TaskId, Version, WriterId, decode, encode,
    frame, redact_payload, unframe,
};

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
        1 => (any::<u64>(), any::<[u8; 32]>(), proptest::option::of("[a-z/]{0,12}"))
            .prop_map(|(d, hash, p)| Record::Base { doc: DocId(d), hash, path: p.map(Into::into) }),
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
fn a_newer_format_version_is_invalid() {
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
    assert_eq!(e.kind(), villa::Kind::Invalid);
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
