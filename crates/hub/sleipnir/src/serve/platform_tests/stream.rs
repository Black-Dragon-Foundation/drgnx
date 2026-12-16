//! A debug job's stream (the debugger spec 2026-12-14, approach A), on the fake platform: the adapter's bytes go up as
//! `stream-data` frames within the credit window, the hub's go down and are credited once written, a peer that vanishes ends
//! the stream, and an open stream with no bytes wakes nothing.
//!
//! test-pattern: [D] `serve` driven by hand with its event channel; a stream's events are given to the loop as it would.

use super::*;
use crate::proto::Frame;
use crate::serve::stream::WINDOW;
use std::time::Duration;

/// How long, in seconds, a test waits for what a thread of the stream does: it fails then, never a hang.
const BOUND: u64 = 30;

/// A runner with its attempt `j1` running and its event channel.
fn running(
    b: &saman::Blocking,
    d: &Path,
) -> (Serve<Out>, Out, Shared<Calls>, mpsc::Receiver<Event>) {
    let (mut s, out, calls, _up) = serve(b, d);
    hello(b, &mut s);
    out.take();
    offer_and_start(b, &mut s, &out, &crate::serve::tests_spec());
    out.take();
    // the event channel after the start: with it, the platform's calls run on their own threads and answer as events
    let (tx, rx) = mpsc::channel();
    s.events = Some(tx);
    (s, out, calls, rx)
}

/// The next event of a stream thread, given to the loop as it would be (true: the test fails, naming the wait, when none
/// comes within [`BOUND`] seconds).
fn next(b: &saman::Blocking, s: &mut Serve<Out>, rx: &mpsc::Receiver<Event>) -> bool {
    let ev = skuld::wait_until("an event of the stream", BOUND, || rx.try_recv().ok());
    s.on_stream_event(b, ev);
    true
}

fn open(b: &saman::Blocking, s: &mut Serve<Out>, rx: &mpsc::Receiver<Event>) {
    s.handle(
        b,
        Frame::StreamOpen {
            r: jr(),
            name: "dap".into(),
        },
    );
    assert!(next(b, s, rx), "the adapter's connection is an event");
}

/// The bytes of the `stream-data` frames among FRAMES, with the offsets they start at.
fn data(frames: &[Frame]) -> Vec<(u64, Vec<u8>)> {
    frames
        .iter()
        .filter_map(|f| match f {
            Frame::StreamData { offset, bytes, .. } => Some((*offset, bytes.clone())),
            _ => None,
        })
        .collect()
}

// [D] An open is answered with the same frame once the adapter is connected, and the adapter's bytes reach the hub in
// order, each frame at the offset it starts at.
#[test]
fn an_open_stream_carries_the_adapters_bytes_up_in_order() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, calls, rx) = running(b, d.path());
        open(b, &mut s, &rx);
        let frames = out.take();
        assert!(
            frames
                .iter()
                .any(|f| matches!(f, Frame::StreamOpen { name, .. } if name == "dap")),
            "the open is answered: {frames:?}"
        );
        let adapter = saman::lock(&calls).adapters[0].clone();
        adapter.say(b"abc");
        adapter.say(b"def");
        let mut got: Vec<(u64, Vec<u8>)> = vec![];
        while got.iter().map(|(_, v)| v.len()).sum::<usize>() < 6 {
            assert!(next(b, &mut s, &rx), "the bytes come up: {got:?}");
            got.extend(data(&out.take()));
        }
        let all: Vec<u8> = got.iter().flat_map(|(_, v)| v.clone()).collect();
        assert_eq!(all, b"abcdef");
        let mut at = 0;
        for (offset, v) in &got {
            assert_eq!(*offset, at, "each frame starts where the last ended");
            at += v.len() as u64;
        }
    })
    .unwrap();
}

// [D] The hub's bytes are written to the adapter, and credited to the hub once written (never before); bytes at an offset that
// is not the next one end the stream.
#[test]
fn the_hubs_bytes_reach_the_adapter_and_are_credited_when_written() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, calls, rx) = running(b, d.path());
        open(b, &mut s, &rx);
        out.take();
        let adapter = saman::lock(&calls).adapters[0].clone();
        s.handle(
            b,
            Frame::StreamData {
                r: jr(),
                name: "dap".into(),
                offset: 0,
                bytes: b"hello".to_vec(),
            },
        );
        let heard = skuld::wait_until("the runner writes to the adapter", BOUND, || {
            adapter.heard()
        });
        assert_eq!(heard, b"hello");
        assert!(next(b, &mut s, &rx), "the credit is an event");
        let frames = out.take();
        assert!(
            frames
                .iter()
                .any(|f| matches!(f, Frame::StreamCredit { upto: 5, .. })),
            "the hub is credited what was written: {frames:?}"
        );
        // a gap: the next bytes start at 9, not 5
        s.handle(
            b,
            Frame::StreamData {
                r: jr(),
                name: "dap".into(),
                offset: 9,
                bytes: b"x".to_vec(),
            },
        );
        assert!(next(b, &mut s, &rx), "the stream's end is an event");
        let frames = out.take();
        assert!(
            frames.iter().any(
                |f| matches!(f, Frame::StreamClose { why, .. } if why.contains("out of order"))
            ),
            "{frames:?}"
        );
    })
    .unwrap();
}

// [D] The adapter's bytes go up only while the hub's credit lags by less than the window: past it the reader waits for the
// hub's `stream-credit` frame, then goes on.
#[test]
fn the_up_half_stops_at_the_window_and_goes_on_with_the_hubs_credit() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, calls, rx) = running(b, d.path());
        open(b, &mut s, &rx);
        out.take();
        let adapter = saman::lock(&calls).adapters[0].clone();
        let piece = vec![7u8; 1 << 20];
        for _ in 0..(WINDOW >> 20) + 1 {
            adapter.say(&piece);
        }
        let mut sent = 0u64;
        while sent < WINDOW {
            assert!(next(b, &mut s, &rx), "{sent} of {WINDOW} bytes came");
            sent += data(&out.take())
                .iter()
                .map(|(_, v)| v.len() as u64)
                .sum::<u64>();
        }
        assert_eq!(sent, WINDOW);
        // the reader is at the window: it has read no more of the adapter than the window (five megabytes wait for it)
        assert_eq!(adapter.taken(), WINDOW, "the reader read past its window");
        s.handle(
            b,
            Frame::StreamCredit {
                r: jr(),
                name: "dap".into(),
                upto: 1 << 20,
            },
        );
        assert!(next(b, &mut s, &rx), "the credit lets the next bytes go");
        let more: u64 = data(&out.take()).iter().map(|(_, v)| v.len() as u64).sum();
        assert_eq!(more, 1 << 20, "the credited megabyte goes up");
    })
    .unwrap();
}

// [D] A peer that vanishes (its end closes with no `stream-close`) ends the stream: the hub is told, and the attempt keeps no
// stream.
#[test]
fn an_adapter_that_vanishes_ends_the_stream_with_a_close() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, calls, rx) = running(b, d.path());
        open(b, &mut s, &rx);
        out.take();
        saman::lock(&calls).adapters[0].vanish();
        assert!(next(b, &mut s, &rx), "the end is an event");
        let frames = out.take();
        assert!(
            frames
                .iter()
                .any(|f| matches!(f, Frame::StreamClose { name, .. } if name == "dap")),
            "{frames:?}"
        );
        assert!(
            s.live
                .get(&("j1".to_string(), 1))
                .is_some_and(|l| l.stream.is_none()),
            "the attempt keeps no stream"
        );
    })
    .unwrap();
}

// [D] An open for an attempt this runner does not hold is refused with a close that says so; one for a runner whose
// platform carries no stream says that.
#[test]
fn an_open_for_an_unknown_attempt_is_closed_with_its_reason() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, _calls, _rx) = running(b, d.path());
        let mut other = jr();
        other.job = "nope".into();
        s.handle(
            b,
            Frame::StreamOpen {
                r: other,
                name: "dap".into(),
            },
        );
        let frames = out.take();
        assert!(
            frames.iter().any(
                |f| matches!(f, Frame::StreamClose { why, .. } if why.contains("no such attempt"))
            ),
            "{frames:?}"
        );
    })
    .unwrap();
}

// [D] The hub's close ends the stream with no frame back: the adapter's end shuts down, and its reader ends silently.
#[test]
fn the_hubs_close_ends_the_stream_and_says_nothing_back() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, calls, rx) = running(b, d.path());
        open(b, &mut s, &rx);
        out.take();
        s.handle(
            b,
            Frame::StreamClose {
                r: jr(),
                name: "dap".into(),
                why: "the debugger ended".into(),
            },
        );
        assert!(
            s.live
                .get(&("j1".to_string(), 1))
                .is_some_and(|l| l.stream.is_none()),
            "the attempt keeps no stream"
        );
        // the link was shut: the reader's read ends, and whatever it then says to the loop reaches the hub as nothing
        let adapter = saman::lock(&calls).adapters[0].clone();
        skuld::wait_until("the reader sees the link end", BOUND, || {
            adapter.ended().then_some(())
        });
        while let Ok(ev) = rx.try_recv() {
            s.on_stream_event(b, ev);
        }
        assert!(
            out.take().is_empty(),
            "a stream the hub closed says nothing to it"
        );
    })
    .unwrap();
}

// [D] (the timer rule: events, not timers) An open stream with no bytes sets no deadline, wakes the loop for nothing and
// sends no frame in an hour: the loop's wait is the idle runner's.
#[test]
fn an_open_stream_with_no_bytes_wakes_nothing() {
    saman::entry(|b| {
        let clock = stund::Manual::default();
        clock.advance(Duration::from_secs(3600));
        let _clock = clock.on_this_thread();
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, _calls, rx) = running(b, d.path());
        let before = s.next_wait();
        open(b, &mut s, &rx);
        out.take();
        assert_eq!(s.next_wait(), before, "an open stream sets no deadline");
        clock.advance(Duration::from_secs(3600));
        assert!(rx.try_recv().is_err(), "no thread woke the loop");
        assert!(out.take().is_empty(), "no frame went");
    })
    .unwrap();
}
