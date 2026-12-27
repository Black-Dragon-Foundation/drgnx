//! What an attempt gives back at its end, the link's queue and the hub's credit (the concurrency audit, C14).
//! test-pattern: [D] `serve` driven by hand over an outbox whose writer the test holds; no clock, the order is the test's
//! own.

use super::pool_per_job::start_job;
use super::*;
use std::time::Duration;

/// [D] An end that waits for the hub's credit holds back no other end: the rows of an attempt that ends after it go at once,
/// and its `finished` too, with no credit given. The end that waits goes on when the hub gives credit.
#[test]
fn an_end_that_waits_for_credit_holds_back_no_end_after_it() {
    let window = (outbox::RETURNED_WINDOW / hofr::MAX_CHUNK as u64) as usize;
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, _, _) = serve(b, d.path());
        hello(b, &mut s);
        out.take();
        for job in ["j1", "j2"] {
            start_job(b, &mut s, &out, job, forseti::Priority::P3);
        }
        let ended = |frames: &[Frame]| -> Vec<String> {
            frames
                .iter()
                .filter_map(|f| match f {
                    Frame::Finished { r, .. } => Some(r.job.clone()),
                    _ => None,
                })
                .collect()
        };
        let chunks = |frames: &[Frame]| {
            frames
                .iter()
                .filter(|f| matches!(f, Frame::Returned { .. }))
                .count()
        };
        // `j1` is first in the order of the ends, and gives back one chunk more than the window
        let first = ("j1".to_string(), 1);
        assert!(s.end_returning_for_test(b, &first, window + 1) == Next::Go);
        let frames = out.take();
        assert_eq!(chunks(&frames), window, "the window is full");
        assert_eq!(ended(&frames), Vec::<String>::new(), "`j1` waits");
        // `j2` ends with rows only, and the hub gave nothing back
        let second = ("j2".to_string(), 1);
        assert!(s.end_with_rows_for_test(b, &second, 3) == Next::Go);
        let frames = out.take();
        let rows: Vec<&str> = frames
            .iter()
            .filter_map(|f| match f {
                Frame::Row { r, name, .. } if r.job == "j2" => Some(name.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(rows, ["t0", "t1", "t2"], "the rows of `j2` go past `j1`");
        assert_eq!(ended(&frames), ["j2"]);
        assert_eq!(s.endings_left_for_test(), 1, "only `j1` waits");
        // the hub took one chunk: `j1` sends its last one and ends
        let bytes = hofr::MAX_CHUNK as u64;
        assert!(s.handle(b, Frame::ReturnedTaken { bytes }) == Next::Go);
        assert!(s.ending_step(b) == Next::Go);
        let frames = out.take();
        assert_eq!(chunks(&frames), 1);
        assert_eq!(ended(&frames), ["j1"]);
    })
    .unwrap();
}

/// [D] (C14 of the concurrency audit) An attempt's end gives back outputs of more chunks than the link's queue holds. The
/// chunks wait for the hub's credit: with none given back they stop at the window, and the link goes on (a ping is
/// answered, `serve` does not end with "the write queue is full"); each chunk that the hub took sends the next; every
/// chunk goes once, in order, and `finished` follows the last.
#[test]
fn an_ends_returned_chunks_wait_for_the_hubs_credit_and_finished_follows_the_last() {
    const CHUNKS: usize = 90;
    let window = (outbox::RETURNED_WINDOW / hofr::MAX_CHUNK as u64) as usize;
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
        let before = backlog.queued();
        assert!(
            s.end_returning_for_test(b, &key, CHUNKS) == Next::Go,
            "the chunks filled the queue: the end went on past its mark"
        );
        assert_eq!(
            backlog.queued() - before,
            window,
            "the chunks on their way are the window: {}",
            backlog.describe()
        );
        assert!(
            s.ending_bytes_for_test() <= hofr::MAX_CHUNK,
            "the waiting chunks are not in memory: {} bytes",
            s.ending_bytes_for_test()
        );
        // the link goes on: a ping is answered while the chunks wait
        assert!(s.handle(b, Frame::Ping { at: 1, ms: 1000 }) == Next::Go);
        assert!(s.ending_step(b) == Next::Go);
        assert_eq!(s.returned_out, outbox::RETURNED_WINDOW);
        drop(open);
        for taken in window..CHUNKS {
            assert_eq!(
                s.endings_left_for_test(),
                1,
                "{taken} chunks went and the end waits"
            );
            while backlog.above_mark() {
                saman::recv_timeout(b, &low, Duration::from_secs(20))
                    .expect("the fall to the mark");
            }
            let bytes = hofr::MAX_CHUNK as u64;
            assert!(s.handle(b, Frame::ReturnedTaken { bytes }) == Next::Go);
            assert!(s.ending_step(b) == Next::Go);
            assert_eq!(
                s.returned_out,
                outbox::RETURNED_WINDOW,
                "one taken, one sent"
            );
        }
        assert_eq!(s.endings_left_for_test(), 0, "the chunks never all went");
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
        let want: Vec<u64> = (0..CHUNKS as u64)
            .map(|i| i * hofr::MAX_CHUNK as u64)
            .collect();
        assert_eq!(offsets, want, "every chunk, once, in order");
        assert_eq!(finished_at.len(), 1, "one `finished`");
        assert!(
            finished_at[0] > last_chunk_at,
            "`finished` follows the chunks"
        );
    })
    .unwrap();
}
