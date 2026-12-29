//! A debug job's stream on the fake platform: the adapter's bytes go up as `stream-data` frames within the credit
//! window, the hub's go down and are credited once written, each end of the stream has a reason, and a joined stream with
//! no bytes wakes nothing.
//!
//! test-pattern: [D] `serve` driven by hand with its event channel; a stream's events are given to the loop as it would.

use super::*;
use crate::serve::stream::{DebugStream, WINDOW};
use hofr::{Frame, StreamEnd};
use std::time::Duration;

/// How long, in seconds, a test waits for what a thread of the stream does: it fails then, never a hang.
const BOUND: u64 = 30;

fn debug_spec() -> forseti::JobSpec {
    let mut spec = crate::serve::tests_spec();
    spec.derived.debug = Some(forseti::DebugSpec {
        adapter: vec!["adapter".into()],
    });
    spec
}

/// A runner with the debug attempt `j1` running and its event channel.
fn running(
    b: &saman::Blocking,
    d: &Path,
) -> (Serve<Out>, Out, Shared<Calls>, mpsc::Receiver<Event>) {
    let (mut s, out, calls, _up) = serve(b, d);
    hello(b, &mut s);
    out.take();
    offer_and_start(b, &mut s, &out, &debug_spec());
    out.take();
    let (tx, rx) = mpsc::channel();
    s.events = Some(tx);
    s.stream_wait(&jr());
    (s, out, calls, rx)
}

/// The next event of a stream thread, given to the loop as it would be.
fn next(s: &mut Serve<Out>, rx: &mpsc::Receiver<Event>) {
    let ev = skuld::wait_until("an event of the stream", BOUND, || rx.try_recv().ok());
    s.on_stream_event(ev);
}

/// The hub opens the stream, and the adapter's connection arrives: the runner answers.
fn open(b: &saman::Blocking, s: &mut Serve<Out>, rx: &mpsc::Receiver<Event>) {
    s.handle(b, Frame::StreamOpen { r: jr() });
    next(s, rx);
}

fn data(frames: &[Frame]) -> Vec<(u64, Vec<u8>)> {
    frames
        .iter()
        .filter_map(|f| match f {
            Frame::StreamData { offset, bytes, .. } => Some((*offset, bytes.clone())),
            _ => None,
        })
        .collect()
}

fn closes(frames: &[Frame]) -> Vec<StreamEnd> {
    frames
        .iter()
        .filter_map(|f| match f {
            Frame::StreamClose { why, .. } => Some(why.clone()),
            _ => None,
        })
        .collect()
}

fn down(b: &saman::Blocking, s: &mut Serve<Out>, offset: u64, bytes: &[u8]) {
    s.handle(
        b,
        Frame::StreamData {
            r: jr(),
            offset,
            bytes: bytes.to_vec(),
        },
    );
}

// [D] An open is answered once the adapter is joined, and the adapter's bytes reach the hub in order, each frame at the
// offset it starts at.
#[test]
fn an_open_stream_carries_the_adapters_bytes_up_in_order() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, calls, rx) = running(b, d.path());
        open(b, &mut s, &rx);
        let frames = out.take();
        assert!(
            frames.iter().any(|f| matches!(f, Frame::StreamOpen { .. })),
            "the open is answered: {frames:?}"
        );
        let adapter = saman::lock(&calls).adapters[0].clone();
        adapter.say(b"abc");
        adapter.say(b"def");
        let mut got: Vec<(u64, Vec<u8>)> = vec![];
        while got.iter().map(|(_, v)| v.len()).sum::<usize>() < 6 {
            next(&mut s, &rx);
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

// [D] The adapter connects before the hub asks: its bytes wait, and go up once the hub opens the stream.
#[test]
fn an_adapter_that_connects_first_waits_for_the_hub() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, calls, rx) = running(b, d.path());
        next(&mut s, &rx);
        assert!(out.take().is_empty(), "nothing is said before the hub asks");
        saman::lock(&calls).adapters[0].say(b"early");
        s.handle(b, Frame::StreamOpen { r: jr() });
        let mut frames = out.take();
        while data(&frames).is_empty() {
            next(&mut s, &rx);
            frames.extend(out.take());
        }
        assert!(matches!(frames[0], Frame::StreamOpen { .. }), "{frames:?}");
        assert_eq!(data(&frames), vec![(0, b"early".to_vec())]);
    })
    .unwrap();
}

// [D] The hub's bytes are written to the adapter and credited once written; bytes at an offset that is not the next one
// end the stream with a protocol reason.
#[test]
fn the_hubs_bytes_reach_the_adapter_and_are_credited_when_written() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, calls, rx) = running(b, d.path());
        open(b, &mut s, &rx);
        out.take();
        let adapter = saman::lock(&calls).adapters[0].clone();
        down(b, &mut s, 0, b"hello");
        let heard = skuld::wait_until("the runner writes to the adapter", BOUND, || {
            adapter.heard()
        });
        assert_eq!(heard, b"hello");
        next(&mut s, &rx);
        let frames = out.take();
        assert!(
            frames
                .iter()
                .any(|f| matches!(f, Frame::StreamCredit { upto: 5, .. })),
            "the hub is credited what was written: {frames:?}"
        );
        down(b, &mut s, 9, b"x");
        next(&mut s, &rx);
        let why = closes(&out.take());
        assert!(
            matches!(why.as_slice(), [StreamEnd::Protocol { .. }]),
            "{why:?}"
        );
    })
    .unwrap();
}

// [D] The adapter's bytes go up only while the hub's credit lags by less than the window; a credit lets the next go.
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
            next(&mut s, &rx);
            sent += data(&out.take())
                .iter()
                .map(|(_, v)| v.len() as u64)
                .sum::<u64>();
        }
        assert_eq!(sent, WINDOW);
        assert_eq!(adapter.taken(), WINDOW, "the reader read past its window");
        s.handle(
            b,
            Frame::StreamCredit {
                r: jr(),
                upto: 1 << 20,
            },
        );
        next(&mut s, &rx);
        let more: u64 = data(&out.take()).iter().map(|(_, v)| v.len() as u64).sum();
        assert_eq!(more, 1 << 20, "the credited megabyte goes up");
    })
    .unwrap();
}

// [D] An adapter that goes ends the stream with `adapter-ended`.
#[test]
fn an_adapter_that_vanishes_ends_the_stream_with_a_close() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, calls, rx) = running(b, d.path());
        open(b, &mut s, &rx);
        out.take();
        saman::lock(&calls).adapters[0].vanish();
        next(&mut s, &rx);
        assert_eq!(closes(&out.take()), vec![StreamEnd::AdapterEnded]);
        // the hub asks again: it hears the same reason
        s.handle(b, Frame::StreamOpen { r: jr() });
        assert_eq!(closes(&out.take()), vec![StreamEnd::AdapterEnded]);
    })
    .unwrap();
}

// [D] An open for an attempt this runner does not hold, or one that is not a debug job, is closed with its reason.
#[test]
fn an_open_that_cannot_be_joined_is_closed_with_its_reason() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, _calls, _up) = serve(b, d.path());
        hello(b, &mut s);
        out.take();
        let mut other = jr();
        other.job = "nope".into();
        s.handle(b, Frame::StreamOpen { r: other });
        assert_eq!(closes(&out.take()), vec![StreamEnd::NoAttempt]);
        offer_and_start(b, &mut s, &out, &crate::serve::tests_spec());
        out.take();
        s.handle(b, Frame::StreamOpen { r: jr() });
        assert_eq!(closes(&out.take()), vec![StreamEnd::NotDebug]);
    })
    .unwrap();
}

// [D] The hub's close ends the stream with no frame back: the adapter's end shuts down.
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
                why: StreamEnd::HubClosed,
            },
        );
        let adapter = saman::lock(&calls).adapters[0].clone();
        skuld::wait_until("the reader sees the link end", BOUND, || {
            adapter.ended().then_some(())
        });
        while let Ok(ev) = rx.try_recv() {
            s.on_stream_event(ev);
        }
        assert!(
            out.take().is_empty(),
            "a stream the hub closed says nothing to it"
        );
    })
    .unwrap();
}

// [D] (events, not timers) A joined stream with no bytes (a job that waits at a breakpoint) sets no deadline, wakes the
// loop for nothing and sends no frame in an hour.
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
        assert_eq!(s.next_wait(), before, "a joined stream sets no deadline");
        clock.advance(Duration::from_secs(3600));
        assert!(rx.try_recv().is_err(), "no thread woke the loop");
        assert!(out.take().is_empty(), "no frame went");
    })
    .unwrap();
}

/// What a random history does to one debug attempt.
#[derive(Clone, Copy, Debug)]
enum Op {
    Open,
    Data,
    Gap,
    Credit,
    Close,
    Cancel,
    Vanish,
    Say,
    Restart,
}

const OPS: [Op; 9] = [
    Op::Open,
    Op::Data,
    Op::Gap,
    Op::Credit,
    Op::Close,
    Op::Cancel,
    Op::Vanish,
    Op::Say,
    Op::Restart,
];

/// An event of the loop, given to it: a stream's, or the end of a call (the loop holds an attempt's frames until then).
fn given(b: &saman::Blocking, s: &mut Serve<Out>, ev: Event) {
    match ev {
        Event::Done(id, done) => {
            s.call_done(b, id, done);
        }
        ev => {
            s.on_stream_event(ev);
        }
    }
}

/// The state's name, and whether it is final.
fn state(s: &Serve<Out>) -> Option<(&'static str, bool)> {
    s.live.get(&("j1".to_string(), 1)).map(|l| match l.stream {
        DebugStream::None => ("none", true),
        DebugStream::Waiting { .. } => ("waiting", false),
        DebugStream::Connected(_) => ("connected", false),
        DebugStream::Up(_) => ("up", false),
        DebugStream::Ended(_) => ("ended", true),
    })
}

// [D] Random orders of open, data, credit, close, cancel, the adapter's end and a restart of the hub's stream: the
// stream never leaves a final state, never says a second close, and a close from the hub or a vanished adapter always
// ends it.
#[test]
fn a_stream_reaches_an_end_in_any_order() {
    use proptest::prelude::*;
    use proptest::test_runner::{Config, TestRunner};
    saman::entry(|b| {
        let mut runner = TestRunner::new(Config {
            cases: 40,
            // a case that hangs waits its whole bound on every try to make it smaller
            max_shrink_iters: 0,
            ..Config::default()
        });
        let ops = proptest::collection::vec(proptest::sample::select(OPS.to_vec()), 1..12);
        runner
            .run(&ops, |ops| {
                let d = tempfile::tempdir().unwrap();
                let (mut s, out, calls, rx) = running(b, d.path());
                let mut at = 0u64;
                let mut ended = false;
                let mut said_close = 0;
                // what each step left, for a failure: the state and whether frames wait
                let mut trace = vec![(state(&s), s.busy(&("j1".to_string(), 1)))];
                for op in ops.clone() {
                    match op {
                        Op::Open => {
                            s.handle(b, Frame::StreamOpen { r: jr() });
                        }
                        Op::Data => {
                            down(b, &mut s, at, b"x");
                            at += 1;
                        }
                        Op::Gap => down(b, &mut s, at + 7, b"x"),
                        Op::Credit => {
                            s.handle(b, Frame::StreamCredit { r: jr(), upto: at });
                        }
                        Op::Close => {
                            s.handle(
                                b,
                                Frame::StreamClose {
                                    r: jr(),
                                    why: StreamEnd::HubClosed,
                                },
                            );
                            prop_assert!(
                                state(&s).is_none_or(|(_, end)| end),
                                "the hub's close ends every stream: {:?}",
                                state(&s)
                            );
                        }
                        Op::Cancel => {
                            s.handle(b, Frame::Cancel { r: jr() });
                        }
                        Op::Vanish => saman::lock(&calls).adapters[0].vanish(),
                        Op::Say => saman::lock(&calls).adapters[0].say(b"y"),
                        // a `serve` that starts again takes the attempt up with its stream ended
                        Op::Restart => {
                            if let Some(l) = s.live.get_mut(&("j1".to_string(), 1)) {
                                l.stream = DebugStream::adopted(&l.meta.spec);
                            }
                        }
                    }
                    while let Ok(ev) = rx.try_recv() {
                        given(b, &mut s, ev);
                    }
                    while s.busy(&("j1".to_string(), 1)) {
                        let ev = skuld::wait_until("a call's end", BOUND, || rx.try_recv().ok());
                        given(b, &mut s, ev);
                    }
                    let now = state(&s);
                    trace.push((now, s.busy(&("j1".to_string(), 1))));
                    prop_assert!(!ended || now.is_none_or(|(_, e)| e), "{now:?}");
                    ended |= now.is_some_and(|(_, e)| e);
                    said_close += closes(&out.take())
                        .iter()
                        .filter(|w| !matches!(w, StreamEnd::Busy))
                        .count();
                }
                // the adapter's end reaches every joined stream
                saman::lock(&calls).adapters[0].vanish();
                s.handle(b, Frame::StreamOpen { r: jr() });
                if let Some(("up" | "connected" | "waiting", _)) = state(&s) {
                    skuld::wait_until(
                        &format!(
                            "the stream ends after {ops:?}, steps {trace:?}, now {:?}",
                            state(&s)
                        ),
                        BOUND,
                        || {
                            while let Ok(ev) = rx.try_recv() {
                                given(b, &mut s, ev);
                            }
                            state(&s).is_none_or(|(_, e)| e).then_some(())
                        },
                    );
                }
                // one close of the thread's, plus one answer for each open of an ended stream
                prop_assert!(said_close <= 12, "{said_close} closes");
                Ok(())
            })
            .unwrap();
    })
    .unwrap();
}
