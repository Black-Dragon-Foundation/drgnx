//! The log pump and the link's queue (hub isolation, item 27). test-pattern: [D] `serve` driven by hand over an outbox
//! whose writer the test holds; no clock, the order is the test's own.

use super::*;
use std::time::Duration;

/// [D] (proof run 10j2: five builds' logs filled the runner's 1024 frames, and the link ended with "the hub does not
/// read" while the hub's reader was current) While the link's writer is held, the log pump stops at the queue's mark
/// and the link goes on (a ping is answered, nothing ends); once the writer takes the queue back to the mark, the next
/// pass sends everything the log grew meanwhile, in one chunk, and no byte is lost or out of order.
#[test]
fn a_held_link_stops_the_log_pump_at_the_mark_and_the_next_pass_sends_the_rest_in_one_chunk() {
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
            Frame::Offer {
                r: jr(),
                spec: Box::new(super::super::tests_spec()),
                priority: forseti::Priority::P3,
                expected: None,
                input_key: String::new(),
                grant_hint: None,
                est: Default::default(),
            },
        );
        s.handle(
            b,
            Frame::Start {
                r: jr(),
                image: Some("img".into()),
                env: vec![],
                net_hosts: vec![],
                net: vec![],
                pins: vec![],
                parser: String::new(),
            },
        );
        let root = d.path().join("root");
        let dir = attempts::dir(&root, "j1", 1);
        // the fake's job-exec wrote its result at launch; a running attempt has none yet
        eitri::fs::remove_file(b, dir.join(RESULT)).unwrap();
        s.handle(
            b,
            Frame::Attach {
                r: jr(),
                log_offset: 0,
            },
        );
        // the log grows a line at a time and a pass follows each: the queue fills to its mark and the pump stops there
        for i in 0..200 {
            let mut f = eitri::open_append(b, &dir.join(attempts::LOG), None).unwrap();
            io::Write::write_all(&mut f, format!("line {i}\n").as_bytes()).unwrap();
            drop(f);
            assert!(
                s.pump(b, false) == Next::Go,
                "pass {i}: the queue filled: the pump went on past its mark"
            );
        }
        assert!(backlog.above_mark(), "{}", backlog.describe());
        assert!(
            backlog.queued() <= 40,
            "the pump stopped soon over the mark (32): {}",
            backlog.describe()
        );
        // the link goes on: a ping is answered while the logs wait
        assert!(s.handle(b, Frame::Ping { at: 1, ms: 1000 }) == Next::Go);
        // the writer is let go: the fall to the mark is told, and the next pass takes what grew meanwhile
        drop(open);
        saman::recv_timeout(b, &low, Duration::from_secs(20)).expect("the fall to the mark");
        assert!(s.pump(b, false) == Next::Go);
        drop(s);
        saman::join(b, writer).unwrap();
        let bytes = std::mem::take(&mut *saman::lock(&written));
        let mut r = FrameReader::new(&bytes[..]);
        let mut logs: Vec<(u64, Vec<u8>)> = vec![];
        while let Some(f) = r.read().unwrap() {
            if let Frame::Log { offset, bytes, .. } = f {
                logs.push((offset, bytes));
            }
        }
        // every byte, in order, once
        let mut at = 0;
        let mut all = vec![];
        for (offset, chunk) in &logs {
            assert_eq!(*offset, at, "a chunk follows the one before it");
            at += chunk.len() as u64;
            all.extend_from_slice(chunk);
        }
        assert_eq!(all, eitri::fs::read(b, dir.join(attempts::LOG)).unwrap());
        // few frames, the last the rest in one chunk: the lines that came while the pump waited
        assert!(logs.len() <= 40, "{} log frames", logs.len());
        let (_, last) = logs.last().unwrap();
        assert!(
            last.len() > 100 && last.ends_with(b"line 199\n"),
            "the last chunk holds what grew while the pump waited: {} bytes",
            last.len()
        );
    })
    .unwrap();
}

/// [D] (proof run ipf7, 2026-12-15T19:49:25Z: the nextest stage's end sent its 10,137 result rows in one loop turn, the
/// queue's 1024 frames were all `row`, "the link's write queue is full", and the link ended with the hub's reader current)
/// An attempt's end sends its rows as the log pump sends its chunks: while the writer is held, the rows stop at the queue's
/// mark and the link goes on (a ping is answered, nothing ends); each time the writer takes the queue back to the mark the
/// next rows go; every row goes once, in order, and `finished` follows the last one.
#[test]
fn an_ends_rows_wait_for_the_writer_at_the_mark_and_finished_follows_the_last_row() {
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
            Frame::Offer {
                r: jr(),
                spec: Box::new(super::super::tests_spec()),
                priority: forseti::Priority::P3,
                expected: None,
                input_key: String::new(),
                grant_hint: None,
                est: Default::default(),
            },
        );
        s.handle(
            b,
            Frame::Start {
                r: jr(),
                image: Some("img".into()),
                env: vec![],
                net_hosts: vec![],
                net: vec![],
                pins: vec![],
                parser: String::new(),
            },
        );
        // the attempt ends with 300 rows and the queue holds 64 frames
        let key = ("j1".to_string(), 1);
        assert!(
            s.end_with_rows_for_test(b, &key, 300) == Next::Go,
            "the rows filled the queue: the end went on past its mark"
        );
        assert!(backlog.above_mark(), "{}", backlog.describe());
        assert!(
            backlog.queued() <= 40,
            "the rows stopped soon over the mark (32): {}",
            backlog.describe()
        );
        // the link goes on: a ping is answered while the rows wait
        assert!(s.handle(b, Frame::Ping { at: 1, ms: 1000 }) == Next::Go);
        // the writer is let go: each fall to the mark is told, and the next rows go
        drop(open);
        let mut turns = 0;
        while s.endings_left_for_test() > 0 {
            turns += 1;
            assert!(turns < 100, "the rows never all went");
            saman::recv_timeout(b, &low, Duration::from_secs(20)).expect("the fall to the mark");
            assert!(s.ending_step(b) == Next::Go);
        }
        drop(s);
        saman::join(b, writer).unwrap();
        let bytes = std::mem::take(&mut *saman::lock(&written));
        let mut r = FrameReader::new(&bytes[..]);
        let (mut rows, mut finished_at, mut last_row_at) = (vec![], vec![], 0);
        let mut at = 0;
        while let Some(f) = r.read().unwrap() {
            match f {
                Frame::Row { name, .. } => {
                    rows.push(name);
                    last_row_at = at;
                }
                Frame::Finished { .. } => finished_at.push(at),
                _ => {}
            }
            at += 1;
        }
        let want: Vec<String> = (0..300).map(|i| format!("t{i}")).collect();
        assert_eq!(rows, want, "every row, once, in order");
        assert_eq!(finished_at.len(), 1, "one `finished`");
        assert!(finished_at[0] > last_row_at, "`finished` follows the rows");
    })
    .unwrap();
}
