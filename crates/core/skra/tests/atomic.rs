//! The journal's steps that must stay atomic with its data, with two or more callers at once: the one lock per journal
//! folder in the process, the rotation of a full segment, and the save point's rotation. The data locks are short (no
//! disk step runs under them); a `saman::Serial` orders the steps.
//!
//! test-pattern: real files in the sandbox's temp HOME; callers are real threads let go together by a flag. Nothing
//! waits on real time: every thread is joined.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use skra::{DocId, Event, EventId, Journal, JournalPos, Op, Record, Segment, Version, WriterId};

const W: WriterId = WriterId([3; 16]);
const DOC: DocId = DocId(11);

fn ev(seq: u64) -> Event {
    Event {
        id: EventId { writer: W, seq },
        parents: Version::default(),
        task: None,
        time_ms: seq,
        op: Op::Insert {
            doc: DOC,
            pos: 0,
            text: "x".repeat(1024),
        },
    }
}

/// A thread that waits for GO, then runs F.
fn after<T: Send + 'static>(
    go: &Arc<AtomicBool>,
    f: impl FnOnce(&saman::Blocking) -> T + Send + 'static,
) -> std::thread::JoinHandle<T> {
    let go = Arc::clone(go);
    saman::spawn_thread("skra-atomic", move |b| {
        while !go.load(Ordering::Acquire) {
            std::hint::spin_loop();
        }
        f(b)
    })
    .expect("a thread")
}

fn records(b: &saman::Blocking, dir: &Path, num: u32) -> Vec<Record> {
    Segment::reader(b, dir, &format!("{num:04}.seg"), 0)
        .map(|r| r.expect("a whole record").1)
        .collect()
}

#[test]
fn openers_of_one_journal_at_once_all_get_it() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        for round in 0..30 {
            let root = Arc::new(sb.home().join(format!("round{round}")));
            let go = Arc::new(AtomicBool::new(false));
            let openers: Vec<_> = (0..8)
                .map(|_| {
                    let root = Arc::clone(&root);
                    after(&go, move |b| Journal::open(b, &root, DOC))
                })
                .collect();
            go.store(true, Ordering::Release);
            let opened: Vec<_> = openers
                .into_iter()
                .map(|h| saman::join(b, h).expect("an opener ends"))
                .collect();
            for o in &opened {
                assert!(
                    o.is_ok(),
                    "round {round}: an opener while others opened the same journal got {:?}",
                    o.as_ref().err()
                );
            }
        }
    })
    .unwrap();
}

#[test]
fn appends_across_rotations_keep_every_record_once_and_one_end_per_segment() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let root: PathBuf = sb.home().join("journals");
        let j = Arc::new(Journal::open(b, &root, DOC).expect("open"));
        let go = Arc::new(AtomicBool::new(false));
        let (threads, each) = (8u64, 3000u64);
        let writers: Vec<_> = (0..threads)
            .map(|t| {
                let j = Arc::clone(&j);
                after(&go, move |b| {
                    for i in 0..each {
                        j.append(b, &ev(t * each + i)).expect("append");
                    }
                })
            })
            .collect();
        go.store(true, Ordering::Release);
        for w in writers {
            saman::join(b, w).expect("a writer ends");
        }
        j.sync(b).expect("sync");
        let last = j.pos().segment;
        assert!(
            last >= 2,
            "the test must cross rotations, ended in segment {last}"
        );
        let got = Journal::read_checked(b, &root, DOC, JournalPos::default()).expect("read");
        assert!(
            got.bad.is_empty(),
            "records that are no records: {:?}",
            got.bad
        );
        let mut seqs: Vec<u64> = got.events.iter().map(|e| e.id.seq).collect();
        seqs.sort_unstable();
        assert_eq!(
            seqs,
            (0..threads * each).collect::<Vec<_>>(),
            "every record once"
        );
        let dir = root.join(format!("{:016x}", DOC.0));
        for num in 0..=last {
            let ends = records(b, &dir, num)
                .iter()
                .filter(|r| **r == Record::End)
                .count();
            assert_eq!(
                ends,
                usize::from(num < last),
                "segment {num} of {last}: one End, and only a segment that was left"
            );
        }
    })
    .unwrap();
}

#[test]
fn a_save_point_is_the_last_record_of_its_segment_before_its_end() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let root: PathBuf = sb.home().join("journals");
        let j = Arc::new(Journal::open(b, &root, DOC).expect("open"));
        let go = Arc::new(AtomicBool::new(false));
        let saver = {
            let j = Arc::clone(&j);
            after(&go, move |b| {
                for i in 0..30 {
                    j.mark_saved(b, DOC, Some(EventId { writer: W, seq: i }), Vec::new())
                        .expect("a save point");
                }
            })
        };
        let writer = {
            let j = Arc::clone(&j);
            after(&go, move |b| {
                for i in 0..4000 {
                    j.append(b, &ev(i)).expect("append");
                }
            })
        };
        go.store(true, Ordering::Release);
        saman::join(b, saver).expect("the saver ends");
        saman::join(b, writer).expect("the writer ends");
        j.sync(b).expect("sync");
        let dir = root.join(format!("{:016x}", DOC.0));
        for num in 0..=j.pos().segment {
            let rs = records(b, &dir, num);
            if let Some(at) = rs.iter().position(|r| matches!(r, Record::Saved { .. })) {
                assert!(
                    rs[at + 1..].iter().all(|r| *r == Record::End),
                    "segment {num}: a record came after its save point: {:?}",
                    &rs[at + 1..]
                );
            }
        }
        let got = Journal::read_checked(b, &root, DOC, JournalPos::default()).expect("read");
        assert_eq!(got.events.len(), 4000, "every event once");
    })
    .unwrap();
}
