//! What an attempt gives back at its end and the link's queue (the concurrency audit, C14). test-pattern: [D] `serve`
//! driven by hand over an outbox whose writer the test holds; no clock, the order is the test's own.

use super::*;
use std::time::Duration;

/// [D] (C14 of the concurrency audit) An attempt's end gives back outputs of more chunks than the link's queue holds. The
/// chunks wait for the writer as the end's rows do: while the writer is held they stop at the queue's mark and the link goes
/// on (a ping is answered, `serve` does not end with "the write queue is full"); each fall to the mark sends the next; every
/// chunk goes once, in order, and `finished` follows the last.
#[test]
fn an_ends_returned_chunks_wait_for_the_writer_at_the_mark_and_finished_follows_the_last() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (open, gate) = mpsc::channel::<()>();
        let (entered_tx, entered) = mpsc::channel();
        let written = Shared::<Vec<u8>>::default();
        let held = Held {
            gate,
            entered: entered_tx,
            out: written.clone(),
        };
        let (outbox, writer) = outbox::start(held, 64).unwrap();
        let backlog = outbox.backlog();
        let (low_tx, low) = mpsc::channel();
        backlog.on_low(move || {
            annall::done(low_tx.send(()), "the test is gone");
        });
        let (mut s, _calls) = start_on(
            b,
            d.path(),
            MachineRole::Dedicated,
            Shared::default(),
            Up::default(),
            |_| {},
            outbox,
        )
        .unwrap();
        s.backlog = Some(backlog.clone());
        s.handle(
            b,
            Frame::Hello {
                version: PROTO_VERSION,
                hub_id: "hubA".into(),
            },
        );
        // the writer takes the first frame and waits on the link
        saman::recv(b, &entered).unwrap();
        s.handle(
            b,
            Frame::Job {
                r: jr(),
                spec: Box::new(super::super::tests_spec()),
                priority: forseti::Priority::P3,
                expected: None,
                input_key: String::new(),
                head: None,
                est: Default::default(),
            },
        );
        s.handle(
            b,
            Frame::Start {
                r: jr(),
                image: Some(TESTS_IMAGE.into()),
                env: vec![],
                net_hosts: vec![],
                net: vec![],
                pins: vec![],
                parser: String::new(),
            },
        );
        // the attempt ends with 90 chunks of outputs and the queue holds 64 frames
        let key = ("j1".to_string(), 1);
        assert!(
            s.end_returning_for_test(b, &key, 90) == Next::Go,
            "the chunks filled the queue: the end went on past its mark"
        );
        assert!(backlog.above_mark(), "{}", backlog.describe());
        assert!(
            backlog.queued() <= 40,
            "the chunks stopped soon over the mark (32): {}",
            backlog.describe()
        );
        assert!(
            s.ending_bytes_for_test() <= hofr::MAX_CHUNK,
            "the waiting chunks are not in memory: {} bytes",
            s.ending_bytes_for_test()
        );
        // the link goes on: a ping is answered while the chunks wait
        assert!(s.handle(b, Frame::Ping { at: 1, ms: 1000 }) == Next::Go);
        drop(open);
        let mut turns = 0;
        while s.endings_left_for_test() > 0 {
            turns += 1;
            assert!(turns < 200, "the chunks never all went");
            saman::recv_timeout(b, &low, Duration::from_secs(20)).expect("the fall to the mark");
            assert!(s.ending_step(b) == Next::Go);
        }
        drop(s);
        saman::join(b, writer).unwrap();
        let bytes = std::mem::take(&mut *saman::lock(&written));
        let mut r = FrameReader::new(&bytes[..]);
        let (mut offsets, mut finished_at, mut last_chunk_at) = (vec![], vec![], 0);
        let mut at = 0;
        while let Some(f) = r.read().unwrap() {
            match f {
                Frame::Returned { offset, .. } => {
                    offsets.push(offset);
                    last_chunk_at = at;
                }
                Frame::Finished { .. } => finished_at.push(at),
                _ => {}
            }
            at += 1;
        }
        let want: Vec<u64> = (0..90u64).map(|i| i * hofr::MAX_CHUNK as u64).collect();
        assert_eq!(offsets, want, "every chunk, once, in order");
        assert_eq!(finished_at.len(), 1, "one `finished`");
        assert!(
            finished_at[0] > last_chunk_at,
            "`finished` follows the chunks"
        );
    })
    .unwrap();
}
