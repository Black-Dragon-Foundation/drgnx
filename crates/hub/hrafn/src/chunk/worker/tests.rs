//! The tests of the parse worker and its hub side.

use super::*;

fn frame(body: &[u8]) -> Vec<u8> {
    let mut v = (body.len() as u32).to_be_bytes().to_vec();
    v.extend_from_slice(body);
    v
}

#[test]
fn a_frame_round_trips_and_a_clean_end_is_none() {
    let mut bytes = frame(b"one");
    bytes.extend(frame(b""));
    let mut r = &bytes[..];
    assert_eq!(read_frame(&mut r, 100), Ok(Some(b"one".to_vec())));
    assert_eq!(read_frame(&mut r, 100), Ok(Some(Vec::new())));
    assert_eq!(read_frame(&mut r, 100), Ok(None));
}

#[test]
fn a_length_over_the_cap_is_refused_before_anything_is_allocated() {
    // a hostile 4 GiB length with no body: refused on the length alone
    let mut r = &[0xff, 0xff, 0xff, 0xff][..];
    assert_eq!(
        read_frame(&mut r, MAX_FRAME),
        Err(FrameError::Oversized {
            len: u32::MAX as usize,
            max: MAX_FRAME
        })
    );
    let mut r = &frame(&[0u8; 11])[..];
    assert!(matches!(
        read_frame(&mut r, 10),
        Err(FrameError::Oversized { len: 11, max: 10 })
    ));
}

#[test]
fn a_stream_that_ends_inside_a_frame_is_truncated_never_a_short_read() {
    for cut in [1, 2, 3, 5, 9] {
        let full = frame(b"0123456789");
        let mut r = &full[..cut];
        assert_eq!(read_frame(&mut r, 100), Err(FrameError::Truncated), "{cut}");
    }
}

/// A reader that gives one byte at a time (a pipe may).
struct Trickle<'a>(&'a [u8]);
impl Read for Trickle<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.0.is_empty() || buf.is_empty() {
            return Ok(0);
        }
        buf[0] = self.0[0];
        self.0 = &self.0[1..];
        Ok(1)
    }
}

#[test]
fn a_frame_arriving_a_byte_at_a_time_reads_whole() {
    let bytes = frame(b"hello world");
    assert_eq!(
        read_frame(&mut Trickle(&bytes), 100),
        Ok(Some(b"hello world".to_vec()))
    );
}

/// Whatever the bytes, the reader returns (a frame, none or an error), never panics, and never keeps more than it
/// was sent plus its piece buffer.
#[test]
fn fuzzed_streams_never_panic_or_over_allocate() {
    let mut state = 0x9e37_79b9_7f4a_7c15_u64;
    let mut next = move || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    for round in 0..4000 {
        let n = (next() % 64) as usize;
        let mut bytes: Vec<u8> = (0..n).map(|_| next() as u8).collect();
        // half the rounds start with a plausible small length so bodies get exercised
        if round % 2 == 0 && bytes.len() >= 4 {
            let len = (next() % 40) as u32;
            bytes[..4].copy_from_slice(&len.to_be_bytes());
        }
        let mut r = &bytes[..];
        let mut frames = 0;
        while let Ok(Some(f)) = read_frame(&mut r, 1 << 10) {
            assert!(f.len() <= bytes.len());
            frames += 1;
            assert!(frames <= bytes.len());
        }
    }
}

#[test]
fn the_hub_does_not_take_a_workers_offsets_on_trust() {
    let text = "héllo";
    let chunk = |s: u32, e: u32| Chunk {
        start: s,
        end: e,
        line_start: 1,
        line_end: 1,
        symbol: None,
        header: String::new(),
        embed_text: String::new(),
        fts: super::super::FtsCols::default(),
        embed: false,
    };
    assert!(check(text, &[chunk(0, 6)], &[], &[]).is_ok());
    // past the end, inside a multi-byte character, backwards, overlapping
    assert!(check(text, &[chunk(0, 7)], &[], &[]).is_err());
    assert!(check(text, &[chunk(0, 2)], &[], &[]).is_err());
    assert!(check(text, &[chunk(3, 2)], &[], &[]).is_err());
    assert!(check(text, &[chunk(0, 3), chunk(2, 6)], &[], &[]).is_err());
}

// ---- the hub side against hostile or broken workers (no process: two pipes and a thread) ----

use std::sync::atomic::{AtomicUsize, Ordering};

type Script = dyn Fn(&mut dyn Read, &mut dyn Write) + Send + Sync;

/// A launcher whose "worker" is SCRIPT on the far ends of two pipes; `kills` counts how often the hub ended it.
struct Stub {
    script: Arc<Script>,
    starts: Arc<AtomicUsize>,
    kills: Arc<AtomicUsize>,
}

impl Launch for Stub {
    fn start(&self, _b2: &saman::Blocking, _: &WorkerSpec) -> Result<Started, String> {
        self.starts.fetch_add(1, Ordering::SeqCst);
        let (req_r, req_w) = io::pipe().map_err(|e| e.to_string())?;
        let (rep_r, rep_w) = io::pipe().map_err(|e| e.to_string())?;
        let script = self.script.clone();
        saman::spawn_thread("hrafn-parse-script", move |_b| {
            let (mut r, mut w) = (req_r, rep_w);
            script(&mut r, &mut w);
        })
        .map_err(|e| e.to_string())?;
        let kills = self.kills.clone();
        Ok(Started {
            stdin: Box::new(req_w),
            stdout: Box::new(rep_r),
            kill: Box::new(move || {
                kills.fetch_add(1, Ordering::SeqCst);
            }),
            stderr: Box::new(String::new),
            still: Box::new(|_, _| Ok(())),
        })
    }
}

fn worker_with(
    script: impl Fn(&mut dyn Read, &mut dyn Write) + Send + Sync + 'static,
) -> (Worker, Arc<AtomicUsize>, Arc<AtomicUsize>) {
    let (starts, kills) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
    let launch = Arc::new(Stub {
        script: Arc::new(script),
        starts: starts.clone(),
        kills: kills.clone(),
    });
    let mut w = Worker::new(fixture_spec(), Init::default(), launch);
    // a worker that never answers is cut at this deadline: short, so the test is (the only real wait here)
    w.request_deadline = Duration::from_millis(150);
    w.start_deadline = Duration::from_millis(150);
    (w, starts, kills)
}

/// The worker's part up to [`Reply::Ready`]: reads the init, says ready.
fn ready(r: &mut dyn Read, w: &mut dyn Write) -> bool {
    if read_frame(r, MAX_FRAME).ok().flatten().is_none() {
        return false;
    }
    send(w, &Reply::Ready { abi: 15 }).is_ok()
}

fn id_of(r: &mut dyn Read) -> Option<u64> {
    let body = read_frame(r, MAX_FRAME).ok()??;
    Some(serde_json::from_slice::<Request>(&body).ok()?.id())
}

fn fixture_spec() -> WorkerSpec {
    WorkerSpec {
        pack: "fixture".into(),
        lib: "/nowhere.so".into(),
        grammar: "fixture".into(),
        sha256: "0".repeat(64),
    }
}

/// A fetched pack whose worker is SCRIPT (as [`worker_with`]); the count of workers started.
fn pack_with(
    script: impl Fn(&mut dyn Read, &mut dyn Write) + Send + Sync + 'static,
) -> (FetchedPack, Arc<AtomicUsize>) {
    let starts = Arc::new(AtomicUsize::new(0));
    let launch = Arc::new(Stub {
        script: Arc::new(script),
        starts: starts.clone(),
        kills: Arc::new(AtomicUsize::new(0)),
    });
    let fetched = Fetched {
        spec: fixture_spec(),
        init: Init::default(),
        extensions: vec!["x".into()],
    };
    (FetchedPack::new(fetched, launch), starts)
}

/// [`Stub`] with each stop and continue written down.
struct Stopping {
    inner: Stub,
    stills: Arc<Mutex<Vec<bool>>>,
}

impl Launch for Stopping {
    fn start(&self, b: &saman::Blocking, spec: &WorkerSpec) -> Result<Started, String> {
        let mut started = self.inner.start(b, spec)?;
        let stills = self.stills.clone();
        started.still = Box::new(move |_, still| {
            saman::lock(&stills).push(still);
            Ok(())
        });
        Ok(started)
    }
}

/// Catches: a fetched pack's worker that runs on between two requests, one that is stopped and continued for each file
/// of a pass, or one that is written to while it stands still.
#[test]
fn a_fetched_packs_worker_stands_still_between_requests_and_one_time_for_a_pass() {
    saman::entry(|b| {
        let stills: Arc<Mutex<Vec<bool>>> = Arc::default();
        let launch = Arc::new(Stopping {
            inner: Stub {
                script: Arc::new(|r, w| {
                    if !ready(r, w) {
                        return;
                    }
                    while let Some(id) = id_of(r) {
                        if send(w, &empty_chunked(id)).is_err() {
                            return;
                        }
                    }
                }),
                starts: Arc::new(AtomicUsize::new(0)),
                kills: Arc::new(AtomicUsize::new(0)),
            },
            stills: stills.clone(),
        });
        let fetched = Fetched {
            spec: fixture_spec(),
            init: Init::default(),
            extensions: vec!["x".into()],
        };
        let set = crate::chunk::ParserSet::build(Default::default(), vec![fetched], launch);
        let pack = set.claims("a.x").unwrap();
        let ask = |text: &str| {
            pack.chunk(b, "a.x", false, text, 100).unwrap();
        };
        let said = || std::mem::take(&mut *saman::lock(&stills));
        ask("a");
        assert_eq!(said(), [true]);
        ask("b");
        assert_eq!(said(), [false, true]);
        let pass = set.at_work();
        ask("c");
        ask("d");
        assert_eq!(said(), [false]);
        drop(pass);
        skuld::wait_until("the stop at the pass's end", 10, || {
            (*saman::lock(&stills) == [true]).then_some(())
        });
    })
    .unwrap();
}

/// A built-in pack's worker: each file that ends it is lost alone and not tried again until its text changes, and
/// however many do, the next file is chunked. Catches a count of crashes that takes the language from every file,
/// and a file that starts a worker again at each pass.
#[test]
fn a_file_that_ends_a_built_in_packs_worker_costs_that_file_alone() {
    saman::entry(|b| {
        let (pack, starts) = pack_with(|r, w| {
            if !ready(r, w) {
                return;
            }
            while let Some(body) = read_frame(r, MAX_FRAME).ok().flatten() {
                let Ok(Request::Chunk { id, text, .. }) = serde_json::from_slice(&body) else {
                    return;
                };
                if text.starts_with("die") {
                    return;
                }
                let reply = Reply::Chunked {
                    id,
                    chunks: whole(&text),
                    symbols: Vec::new(),
                    refs: Vec::new(),
                };
                if send(w, &reply).is_err() {
                    return;
                }
            }
        });
        let pack = pack.per_file(Killed::default());
        for text in ["die 1", "die 2", "die 3", "die 4", "die 5"] {
            assert!(matches!(
                pack.chunk(b, "a.x", false, text, 100),
                Err(WorkerError::File(_))
            ));
        }
        assert_eq!(starts.load(Ordering::SeqCst), 5);
        assert!(matches!(
            pack.chunk(b, "a.x", false, "die 1", 100),
            Err(WorkerError::File(_))
        ));
        assert_eq!(
            starts.load(Ordering::SeqCst),
            5,
            "the same text started a worker"
        );
        assert!(pack.chunk(b, "b.x", false, "fine", 100).is_ok());
        assert!(pack.dead(b).is_none());
    })
    .unwrap();
}

/// The chunk a test worker answers for TEXT (one line): the whole text, so each caller can tell its own answer.
fn whole(text: &str) -> Vec<Chunk> {
    vec![chunk_at(
        0,
        u32::try_from(text.len()).unwrap_or(u32::MAX),
        1,
        1,
    )]
}

/// Two threads chunk on one pack at once: the first request is held in the worker while the second caller comes,
/// and each caller gets the answer to its own text. Catches a pack request that runs without the turn (the second
/// caller finds the worker's slot empty, or the turn is free while a request is out), and a slot that is not filled
/// again after the request (the second caller fails).
#[test]
fn two_callers_of_one_pack_take_turns_and_each_gets_its_own_answer() {
    saman::entry(|b| {
        let (got_tx, got_rx) = mpsc::channel::<()>();
        let (go_tx, go_rx) = mpsc::channel::<()>();
        let go_rx = Mutex::new(go_rx);
        let (pack, starts) = pack_with(move |r, wr| {
            if !ready(r, wr) {
                return;
            }
            let mut first = true;
            while let Some(body) = read_frame(r, MAX_FRAME).ok().flatten() {
                let Ok(Request::Chunk { id, text, .. }) = serde_json::from_slice(&body) else {
                    return;
                };
                if first {
                    // the first request stays here until the test lets it go
                    first = false;
                    saman::delivered(got_tx.send(()), "the first request came");
                    hold(&go_rx);
                }
                let reply = Reply::Chunked {
                    id,
                    chunks: whole(&text),
                    symbols: vec![],
                    refs: vec![],
                };
                if send(wr, &reply).is_err() {
                    return;
                }
            }
        });
        let pack = Arc::new(pack);
        let call = |name: &'static str, text: &'static str| {
            let (tx, rx) = mpsc::channel();
            let p = pack.clone();
            let h = saman::spawn_thread(name, move |b| {
                saman::delivered(tx.send(p.chunk(b, "a.x", false, text, 100)), name);
            })
            .expect("a thread for the caller");
            (h, rx)
        };
        let (first, first_rx) = call("hrafn-test-first", "aa");
        saman::recv_timeout(b, &got_rx, Duration::from_secs(10))
            .expect("the first request reached the worker");
        // the first request is out: its caller holds the turn
        assert!(pack.turn.try_enter().is_none());
        let (second, second_rx) = call("hrafn-test-second", "bbbbb");
        drop(go_tx);
        let answer = |rx: &mpsc::Receiver<Result<Chunked, WorkerError>>| {
            saman::recv_timeout(b, rx, Duration::from_secs(10))
                .expect("the caller got an answer")
                .map(|(chunks, _, _)| chunks)
        };
        assert_eq!(answer(&first_rx), Ok(whole("aa")));
        assert_eq!(answer(&second_rx), Ok(whole("bbbbb")));
        saman::join(b, first).expect("the first caller ended");
        saman::join(b, second).expect("the second caller ended");
        assert_eq!(starts.load(Ordering::SeqCst), 1);
        assert!(pack.dead(b).is_none());
    })
    .unwrap();
}

/// A request the worker fails puts the worker back: the next request is served by the same process. Catches a turn
/// that puts the worker back only when its request succeeded (the next request finds the slot empty).
#[test]
fn a_failed_request_puts_the_worker_back_for_the_next() {
    saman::entry(|b| {
        let (pack, starts) = pack_with(|r, wr| {
            if !ready(r, wr) {
                return;
            }
            while let Some(id) = id_of(r) {
                let reply = if id == 1 {
                    Reply::Failed {
                        id,
                        error: "the file did not parse".into(),
                    }
                } else {
                    empty_chunked(id)
                };
                if send(wr, &reply).is_err() {
                    return;
                }
            }
        });
        assert_eq!(
            pack.chunk(b, "a.x", false, "text", 100),
            Err(WorkerError::File("the file did not parse".into()))
        );
        assert!(pack.chunk(b, "b.x", false, "", 100).is_ok());
        assert_eq!(starts.load(Ordering::SeqCst), 1);
        assert!(pack.dead(b).is_none());
    })
    .unwrap();
}

#[test]
fn a_worker_that_answers_is_used_again_and_a_failed_file_costs_only_the_file() {
    saman::entry(|b| {
        let (mut w, starts, kills) = worker_with(|r, wr| {
            if !ready(r, wr) {
                return;
            }
            while let Some(id) = id_of(r) {
                let reply = if id == 1 {
                    Reply::Failed {
                        id,
                        error: "the file did not parse".into(),
                    }
                } else {
                    Reply::Chunked {
                        id,
                        chunks: vec![],
                        symbols: vec![],
                        refs: vec![],
                    }
                };
                if send(wr, &reply).is_err() {
                    return;
                }
            }
        });
        assert_eq!(
            w.chunk(b, "a.x", false, "text", 100),
            Err(WorkerError::File("the file did not parse".into()))
        );
        assert!(w.chunk(b, "b.x", false, "", 100).is_ok());
        assert!(w.chunk(b, "c.x", false, "", 100).is_ok());
        // one process served all three; nothing was killed; the pack is not dead
        assert_eq!(
            (starts.load(Ordering::SeqCst), kills.load(Ordering::SeqCst)),
            (1, 0)
        );
        assert!(w.dead().is_none());
    })
    .unwrap();
}

/// Each of these workers is broken in its own way on the first request: the hub reports this file as failed, ends the
/// process, and the next file gets a fresh one. None may hang the caller.
#[test]
fn a_broken_worker_fails_the_file_ends_the_process_and_the_next_file_starts_another() {
    saman::entry(|b| {
        type Break = fn(&mut dyn Write);
        let breaks: Vec<(&str, Break)> = vec![
            ("an oversized frame", |w| {
                drop(w.write_all(&[0xff, 0xff, 0xff, 0xff]));
            }),
            ("a frame that stops short", |w| {
                drop(w.write_all(&[0, 0, 0, 100, b'x', b'y']));
            }),
            ("a frame that is not JSON", |w| {
                drop(write_frame(w, b"not json at all"));
            }),
            ("an answer of another id", |w| {
                drop(send(
                    w,
                    &Reply::Chunked {
                        id: 999,
                        chunks: vec![],
                        symbols: vec![],
                        refs: vec![],
                    },
                ));
            }),
            ("a chunk outside the file", |w| {
                drop(send(
                    w,
                    &Reply::Chunked {
                        id: 1,
                        chunks: vec![Chunk {
                            start: 0,
                            end: 9999,
                            line_start: 1,
                            line_end: 1,
                            symbol: None,
                            header: String::new(),
                            embed_text: String::new(),
                            fts: super::super::FtsCols::default(),
                            embed: false,
                        }],
                        symbols: vec![],
                        refs: vec![],
                    },
                ));
            }),
            ("a reply that is the wrong kind", |w| {
                drop(send(w, &Reply::Ready { abi: 15 }));
            }),
        ];
        for (what, brk) in breaks {
            let (mut w, starts, kills) = worker_with(move |r, wr| {
                if !ready(r, wr) {
                    return;
                }
                if id_of(r).is_some() {
                    brk(wr);
                }
                // then it just stays up: only the hub's kill ends it (the pipe closes with the thread)
            });
            let e = w.chunk(b, "a.x", false, "text", 100).unwrap_err();
            assert!(matches!(e, WorkerError::File(_)), "{what}: {e:?}");
            assert_eq!(
                kills.load(Ordering::SeqCst),
                1,
                "{what}: the process is ended"
            );
            assert!(!w.running(), "{what}");
            // the next file starts a new one (and fails the same way: this is about the restart)
            drop(w.chunk(b, "b.x", false, "text", 100));
            assert_eq!(starts.load(Ordering::SeqCst), 2, "{what}");
        }
    })
    .unwrap();
}

#[test]
fn a_worker_that_never_answers_is_cut_at_the_deadline_never_waited_for() {
    saman::entry(|b| {
        let (mut w, _, kills) = worker_with(|r, wr| {
            if !ready(r, wr) {
                return;
            }
            // reads its requests and says nothing, until the hub closes the pipe
            while read_frame(r, MAX_FRAME).ok().flatten().is_some() {}
        });
        let e = w.chunk(b, "a.x", false, "text", 100).unwrap_err();
        assert!(
            matches!(&e, WorkerError::File(m) if m.contains("no answer")),
            "{e:?}"
        );
        assert_eq!(kills.load(Ordering::SeqCst), 1);
    })
    .unwrap();
}

#[test]
fn a_worker_that_never_says_ready_is_cut_at_the_start_deadline() {
    saman::entry(|b| {
        let (mut w, _, kills) =
            worker_with(
                |r, _| {
                    while read_frame(r, MAX_FRAME).ok().flatten().is_some() {}
                },
            );
        let e = w.chunk(b, "a.x", false, "text", 100).unwrap_err();
        assert!(
            matches!(&e, WorkerError::File(m) if m.contains("did not start")),
            "{e:?}"
        );
        assert_eq!(kills.load(Ordering::SeqCst), 1);
    })
    .unwrap();
}

/// The one count of crashes is the supervisor's window (3 restarts in 60 s): a worker the supervisor still allows is
/// never the pack's, so that many failures in a row leave the pack parsed, and the next one is the pack's.
#[test]
fn the_supervisors_window_is_the_one_count_of_crashes() {
    saman::entry(|b| {
        use saman::supervise::INTENSITY;
        let (mut w, _, _) = worker_with(|r, wr| {
            if ready(r, wr) {
                while read_frame(r, MAX_FRAME).ok().flatten().is_some() {}
            }
        });
        let strike = |w: &mut Worker| {
            w.ensure(b).expect("a worker that says ready starts");
            w.fail_with(FailWhy::Unasked)
        };
        for n in 1..=INTENSITY {
            assert!(
                matches!(strike(&mut w), WorkerError::File(_)),
                "crash {n} is inside the window: the file's error, the pack still parsed"
            );
        }
        assert!(
            matches!(strike(&mut w), WorkerError::Dead(_)),
            "the crash past the window puts the pack down"
        );
        assert!(
            w.dead().is_some_and(|why| why.contains("60 s")),
            "the supervisor's text says why"
        );
    })
    .unwrap();
}

#[test]
fn four_crashes_in_the_window_make_the_pack_text_and_it_is_not_started_again() {
    saman::entry(|b| {
        let (mut w, starts, _) = worker_with(|r, _| {
            // exits at once: the hub's init write or its wait fails
            drop(read_frame(r, MAX_FRAME));
        });
        for _ in 0..3 {
            assert!(matches!(
                w.chunk(b, "a.x", false, "text", 100),
                Err(WorkerError::File(_))
            ));
        }
        assert!(matches!(
            w.chunk(b, "a.x", false, "text", 100),
            Err(WorkerError::Dead(_))
        ));
        assert!(w.dead().is_some());
        let n = starts.load(Ordering::SeqCst);
        // dead stays dead: no start, no wait
        for _ in 0..5 {
            assert!(matches!(
                w.chunk(b, "a.x", false, "text", 100),
                Err(WorkerError::Dead(_))
            ));
        }
        assert_eq!(starts.load(Ordering::SeqCst), n);
    })
    .unwrap();
}

#[test]
fn a_launcher_that_cannot_start_a_worker_makes_the_pack_text_at_once() {
    saman::entry(|b2| {
        struct Refuses;
        impl Launch for Refuses {
            fn start(&self, _b: &saman::Blocking, _: &WorkerSpec) -> Result<Started, String> {
                Err("the sandbox is on its reduced tier".into())
            }
        }
        let spec = WorkerSpec {
            pack: "fixture".into(),
            lib: "/x".into(),
            grammar: "g".into(),
            sha256: String::new(),
        };
        let init = Init::default();
        let mut w = Worker::new(spec, init, Arc::new(Refuses));
        let e = w.chunk(b2, "a.x", false, "t", 10).unwrap_err();
        assert_eq!(
            e,
            WorkerError::Dead("the sandbox is on its reduced tier".into())
        );
        assert!(w.dead().is_some());
    })
    .unwrap();
}

// under the supervisor: a worker that answers once and then crashes is a restart each time (an answer between
// crashes does not end the count); the fourth crash inside 60 s puts the pack down
#[test]
fn the_parse_worker_runs_under_the_supervisor() {
    saman::entry(|b| {
        use saman::supervise::{ChildState, DownReason, INTENSITY, WINDOW};
        let (mut w, starts, _) = worker_with(|r, wr| {
            if !ready(r, wr) {
                return;
            }
            if let Some(id) = id_of(r) {
                drop(send(wr, &empty_chunked(id)));
            }
            // the second request is read, and the worker ends: a crash
            let _second = id_of(r);
        });
        let mut calls = 0;
        while w.dead().is_none() && calls < 16 {
            drop(w.chunk(b, "a.x", false, "t", 100));
            calls += 1;
        }
        assert_eq!(
            starts.load(Ordering::SeqCst),
            (INTENSITY + 1) as usize,
            "the first start and three restarts, after {calls} calls"
        );
        assert_eq!(
            w.child_state(),
            ChildState::Down {
                reason: DownReason::Intensity {
                    restarts: INTENSITY,
                    within: WINDOW,
                    how: saman::supervise::How::Died,
                }
            }
        );
        let why = w.dead().expect("the pack reads as text");
        assert!(why.contains("60 s"), "{why}");
        let n = starts.load(Ordering::SeqCst);
        assert!(matches!(
            w.chunk(b, "a.x", false, "t", 100),
            Err(WorkerError::Dead(_))
        ));
        assert_eq!(
            starts.load(Ordering::SeqCst),
            n,
            "a down worker starts nothing"
        );
    })
    .unwrap();
}

// a worker that the hub stops ends on purpose: down as stopped, no crash
#[test]
fn a_stopped_worker_is_down_as_stopped_and_counts_nothing() {
    use saman::supervise::{ChildState, DownReason};
    let (mut w, _, _) = worker_with(|r, wr| {
        if ready(r, wr) {
            while id_of(r).is_some() {}
        }
    });
    w.stop();
    assert_eq!(
        w.child_state(),
        ChildState::Down {
            reason: DownReason::Stopped
        }
    );
}

#[test]
fn a_file_over_the_text_cap_never_reaches_the_worker() {
    saman::entry(|b| {
        let (mut w, starts, _) = worker_with(|r, wr| {
            ready(r, wr);
        });
        let big = "x".repeat(MAX_TEXT + 1);
        assert!(matches!(
            w.chunk(b, "a.x", false, &big, 100),
            Err(WorkerError::File(_))
        ));
        assert_eq!(starts.load(Ordering::SeqCst), 0);
    })
    .unwrap();
}

// ---- the review's findings: flooding, writes that block, offsets the hub must not trust ----

/// Runs F on a thread, with that thread's own token, and fails the test, instead of hanging it, when F has not
/// returned within SECS.
fn within<T: Send + 'static>(
    b2: &saman::Blocking,
    secs: u64,
    f: impl FnOnce(&saman::Blocking) -> T + Send + 'static,
) -> T {
    let (tx, rx) = mpsc::channel();
    saman::spawn_thread("hrafn-within", move |b| {
        saman::delivered(tx.send(f(b)), "within");
    })
    .expect("a thread for the call");
    saman::recv_timeout(b2, &rx, Duration::from_secs(secs))
        .expect("the hub blocked: it waited on the worker past any deadline")
}

fn empty_chunked(id: u64) -> Reply {
    Reply::Chunked {
        id,
        chunks: vec![],
        symbols: vec![],
        refs: vec![],
    }
}

#[test]
fn a_worker_that_floods_after_its_answer_is_killed_and_the_hub_queues_a_few_frames_at_most() {
    saman::entry(|b| {
        let written = Arc::new(AtomicUsize::new(0));
        let w2 = written.clone();
        let (mut w, _, kills) = worker_with(move |r, wr| {
            if !ready(r, wr) {
                return;
            }
            let Some(id) = id_of(r) else { return };
            if send(wr, &empty_chunked(id)).is_err() {
                return;
            }
            // then frames nobody asked for, 1 MiB each, as fast as the pipe takes them
            let big = "x".repeat(1 << 20);
            for _ in 0..300 {
                let junk = Reply::Failed {
                    id: 999_999,
                    error: big.clone(),
                };
                if send(wr, &junk).is_err() {
                    return;
                }
                w2.fetch_add(1, Ordering::SeqCst);
            }
        });
        assert!(w.chunk(b, "a.x", false, "text", 100).is_ok());
        // between requests nobody reads: let the flood run until it stops by itself, either because the hub took all 300 MiB
        // or because the pipe is full and the hub's reader will not take more
        let (mut last, mut same) = (usize::MAX, 0);
        skuld::wait_until("the flood stops by itself", 60, || {
            let n = written.load(Ordering::SeqCst);
            if n == last {
                same += 1;
            } else {
                (last, same) = (n, 0);
            }
            (same >= 20).then_some(())
        });
        // a pipe's buffer, the frame the reader holds and the one in its channel: the rest of the flood stays in the worker
        assert!(
            written.load(Ordering::SeqCst) <= 4,
            "the hub took {} unsolicited frames of 1 MiB",
            written.load(Ordering::SeqCst)
        );
        // the next request finds a frame it did not ask for: the worker is killed
        let e = w.chunk(b, "b.x", false, "text", 100).unwrap_err();
        assert!(matches!(e, WorkerError::File(_)), "{e:?}");
        assert_eq!(kills.load(Ordering::SeqCst), 1);
    })
    .unwrap();
}

/// Waits on RX until its sender is dropped: the fake worker's own thread is no runtime's, so it takes its token.
fn hold(rx: &Mutex<mpsc::Receiver<()>>) {
    saman::entry(|b| saman::recv(b, &saman::lock(rx)).unwrap_or_default())
        .expect("the fake worker's thread takes the token");
}

/// A worker that never reads its stdin: it is the init (bigger than a pipe's buffer) or a request that blocks the write.
fn deaf(_b: &saman::Blocking, big_init: bool) -> (Worker, Arc<AtomicUsize>, mpsc::Sender<()>) {
    let (done_tx, done_rx) = mpsc::channel::<()>();
    let done_rx = Mutex::new(done_rx);
    let (mut w, _, kills) = worker_with(move |r, wr| {
        if big_init {
            // never reads: the init write fills the pipe and blocks
            // the test ends it by dropping the sender; the answer is never read
            hold(&done_rx);
            return;
        }
        if !ready(r, wr) {
            return;
        }
        // ready, then deaf: a request larger than the pipe's buffer blocks the write
        // the test ends it by dropping the sender; the answer is never read
        hold(&done_rx);
    });
    if big_init {
        w.set_init_for_test(Init {
            chunks_scm: "x".repeat(300_000),
            ..Init::default()
        });
    }
    (w, kills, done_tx)
}

#[test]
fn an_init_written_to_a_worker_that_never_reads_is_cut_at_the_start_deadline() {
    saman::entry(|b2| {
        saman::entry(|_| {
            let (mut w, kills, done) = deaf(b2, true);
            let e = within(b2, 10, move |b| w.chunk(b, "a.x", false, "text", 100)).unwrap_err();
            assert!(matches!(e, WorkerError::File(_)), "{e:?}");
            assert_eq!(kills.load(Ordering::SeqCst), 1);
            drop(done);
        })
        .unwrap();
    })
    .unwrap();
}

#[test]
fn a_request_written_to_a_worker_that_stops_reading_is_cut_at_the_request_deadline() {
    saman::entry(|b2| {
        saman::entry(|_| {
            let (mut w, kills, done) = deaf(b2, false);
            let text = "y".repeat(1 << 20);
            let e = within(b2, 10, move |b| w.chunk(b, "a.x", false, &text, 100)).unwrap_err();
            assert!(matches!(e, WorkerError::File(_)), "{e:?}");
            assert_eq!(kills.load(Ordering::SeqCst), 1);
            drop(done);
        })
        .unwrap();
    })
    .unwrap();
}

fn sym(name: &str, chunk: u32, start: u32, end: u32) -> Symbol {
    Symbol {
        name: name.into(),
        kind: "function".into(),
        start,
        end,
        chunk,
        definer: String::new(),
        doc1: None,
        line_start: 1,
        line_end: 1,
        sig: String::new(),
    }
}

fn chunk_at(start: u32, end: u32, line_start: u32, line_end: u32) -> Chunk {
    Chunk {
        start,
        end,
        line_start,
        line_end,
        symbol: None,
        header: String::new(),
        embed_text: String::new(),
        fts: super::super::FtsCols::default(),
        embed: false,
    }
}

#[test]
fn symbols_lines_and_references_get_the_same_checks_as_chunks() {
    let text = "🦀 fn a() {}\nfn b() {}\n";
    let ok = [chunk_at(0, text.len() as u32, 1, 2)];
    let refs = |lines: Vec<u32>| {
        vec![Ref {
            name: "a".into(),
            n: 1,
            lines,
        }]
    };
    assert!(check(text, &ok, &[sym("a", 0, 5, 12)], &refs(vec![1])).is_ok());
    // a symbol cut inside the crab, past the file, backwards, outside its chunk
    for (what, s) in [
        ("inside a character", sym("a", 0, 1, 5)),
        ("past the file", sym("a", 0, 5, 9999)),
        ("backwards", sym("a", 0, 9, 5)),
    ] {
        assert!(check(text, &ok, &[s], &refs(vec![1])).is_err(), "{what}");
    }
    let two = [chunk_at(0, 12, 1, 1), chunk_at(12, text.len() as u32, 2, 2)];
    assert!(
        check(text, &two, &[sym("b", 0, 13, 20)], &refs(vec![1])).is_err(),
        "starts in another chunk"
    );
    // lines: zero, backwards, past the end; a reference's lines the same
    assert!(check(text, &[chunk_at(0, text.len() as u32, 0, 2)], &[], &[]).is_err());
    assert!(check(text, &[chunk_at(0, text.len() as u32, 2, 1)], &[], &[]).is_err());
    assert!(check(text, &[chunk_at(0, text.len() as u32, 1, 99)], &[], &[]).is_err());
    let mut late = sym("a", 0, 5, 12);
    late.line_end = 99;
    assert!(check(text, &ok, &[late], &[]).is_err());
    assert!(check(text, &ok, &[], &refs(vec![0])).is_err());
    assert!(check(text, &ok, &[], &refs(vec![99])).is_err());
}

// ---- 6b-2: structural search and inline values over the same channel ----

fn a_match(start: usize, end: usize, line: u32, end_line: u32) -> crate::structural::Match {
    crate::structural::Match {
        start,
        end,
        line,
        col: 0,
        end_line,
        end_col: 0,
        captures: Default::default(),
        replacement: None,
    }
}

/// A worker that answers a find with MATCHES (or says the pattern is bad) and a scan with FOUND.
fn answering(
    matches: Vec<crate::structural::Match>,
    found: Vec<(usize, usize, String)>,
) -> (Worker, Arc<AtomicUsize>) {
    let (w, _, kills) = worker_with(move |r, wr| {
        if !ready(r, wr) {
            return;
        }
        while let Some(body) = read_frame(r, MAX_FRAME).ok().flatten() {
            let Ok(req) = serde_json::from_slice::<Request>(&body) else {
                return;
            };
            let reply = match req {
                Request::Find { id, pattern, .. } if pattern == "bad" => Reply::BadPattern {
                    id,
                    error: "pattern is not valid C# at col 1".into(),
                },
                Request::Find { id, .. } => Reply::Found {
                    id,
                    matches: matches.clone(),
                },
                Request::Scan { id, .. } => Reply::Scanned {
                    id,
                    found: found.clone(),
                },
                Request::Chunk { id, .. } => empty_chunked(id),
                Request::Probe { id, .. } => Reply::Probed { id },
                // lines 0–1 a block; a text naming a range (first, last, kind) gets that one
                Request::Folds { id, text } => Reply::Folded {
                    id,
                    folds: vec![match text.split_once("fold ").map(|(_, r)| {
                        r.lines()
                            .next()
                            .unwrap_or_default()
                            .split_whitespace()
                            .map(|n| n.parse().unwrap_or(0))
                            .collect::<Vec<u32>>()
                    }) {
                        Some(n) if n.len() == 3 => super::super::folds::Fold {
                            first: n[0],
                            last: n[1],
                            kind: n[2] as u8,
                        },
                        _ => super::super::folds::Fold {
                            first: 0,
                            last: 1,
                            kind: 0,
                        },
                    }],
                },
                Request::Part { id, .. } => Reply::Listed {
                    id,
                    looked: Default::default(),
                },
            };
            if send(wr, &reply).is_err() {
                return;
            }
        }
    });
    (w, kills)
}

#[test]
fn find_and_scan_answers_come_back_and_a_bad_pattern_costs_nothing() {
    saman::entry(|b| {
        let text = "class A {}\nclass B {}\n";
        let (mut w, kills) = answering(
            vec![a_match(0, 10, 1, 1), a_match(11, 21, 2, 2)],
            vec![(0, 6, "A".into()), (1, 6, "B".into())],
        );
        assert_eq!(w.find(b, "class $N {}", text).unwrap().len(), 2);
        assert_eq!(w.scan(b, text, 1).unwrap().len(), 2);
        // a pattern the grammar refuses: its own error, the worker kept, the pack not struck
        let e = w.find(b, "bad", text).unwrap_err();
        assert_eq!(
            e,
            WorkerError::Pattern("pattern is not valid C# at col 1".into())
        );
        assert_eq!(kills.load(Ordering::SeqCst), 0);
        assert!(w.running() && w.dead().is_none());
        assert_eq!(w.find(b, "class $N {}", text).unwrap().len(), 2);
    })
    .unwrap();
}

#[test]
fn a_workers_matches_and_names_outside_the_file_end_it() {
    saman::entry(|b| {
        let text = "héllo\nworld\n";
        // past the end, inside a character, backwards, lines not the file's
        for what in [
            a_match(0, 999, 1, 1),
            a_match(0, 2, 1, 1),
            a_match(4, 2, 1, 1),
            a_match(0, 3, 0, 1),
            a_match(0, 3, 1, 9),
        ] {
            let (mut w, kills) = answering(vec![what.clone()], vec![]);
            assert!(w.find(b, "x", text).is_err(), "{what:?}");
            assert_eq!(kills.load(Ordering::SeqCst), 1, "{what:?}");
        }
        // a fold backwards, of one line, past the text's lines, of no kind
        for range in ["2 1 0", "1 1 0", "0 9 0", "0 1 99"] {
            let (mut w, kills) = answering(vec![], vec![]);
            assert!(
                w.folds(b, &format!("fold {range}\nb\nc\n")).is_err(),
                "{range}"
            );
            assert_eq!(kills.load(Ordering::SeqCst), 1, "{range}");
        }
        let (mut w, _) = answering(vec![], vec![]);
        assert_eq!(w.folds(b, "a\nb\n").unwrap().len(), 1);
        for found in [vec![(9, 0, "x".into())], vec![(0, 0, "n".repeat(10_000))]] {
            let (mut w, kills) = answering(vec![], found.clone());
            assert!(w.scan(b, text, 0).is_err(), "{found:?}");
            assert_eq!(kills.load(Ordering::SeqCst), 1);
        }
    })
    .unwrap();
}

#[test]
fn an_answer_of_the_wrong_kind_to_a_find_ends_the_worker() {
    saman::entry(|b| {
        // a worker that answers every request with a chunk answer
        let (mut w, _, kills) = worker_with(|r, wr| {
            if !ready(r, wr) {
                return;
            }
            while let Some(id) = id_of(r) {
                if send(wr, &empty_chunked(id)).is_err() {
                    return;
                }
            }
        });
        assert!(w.find(b, "x", "text").is_err());
        assert_eq!(kills.load(Ordering::SeqCst), 1);
    })
    .unwrap();
}

// ---- the state: random runs of requests, stops and restarts against a model ----

/// How one start of the stub worker behaves.
#[derive(Clone, Copy, Debug)]
enum Mode {
    /// Says ready and answers every request, rightly.
    Good,
    /// Reads its init and ends: no ready.
    NoReady,
    /// Says ready, then answers its first request with a frame that is not JSON.
    Garbage,
    /// Says ready, reads its first request and ends.
    Eof,
    /// The launcher refuses to start it.
    Refuse,
}

/// A launcher that takes the next [`Mode`] of its queue at each start (`Good` when it is empty).
struct Modes {
    next: Arc<Mutex<std::collections::VecDeque<Mode>>>,
    starts: Arc<AtomicUsize>,
    kills: Arc<AtomicUsize>,
}

impl Launch for Modes {
    fn start(&self, _b2: &saman::Blocking, _: &WorkerSpec) -> Result<Started, String> {
        let mode = saman::lock(&self.next).pop_front().unwrap_or(Mode::Good);
        if matches!(mode, Mode::Refuse) {
            return Err("the sandbox is on its reduced tier".into());
        }
        self.starts.fetch_add(1, Ordering::SeqCst);
        let (req_r, req_w) = io::pipe().map_err(|e| e.to_string())?;
        let (rep_r, rep_w) = io::pipe().map_err(|e| e.to_string())?;
        saman::spawn_thread("hrafn-parse-script", move |_b| {
            let (mut r, mut w) = (req_r, rep_w);
            match mode {
                Mode::NoReady | Mode::Refuse => drop(read_frame(&mut r, MAX_FRAME)),
                Mode::Eof => {
                    if ready(&mut r, &mut w) {
                        drop(read_frame(&mut r, MAX_FRAME));
                    }
                }
                Mode::Garbage => {
                    if ready(&mut r, &mut w) && id_of(&mut r).is_some() {
                        drop(write_frame(&mut w, b"not json at all"));
                    }
                }
                Mode::Good => {
                    if !ready(&mut r, &mut w) {
                        return;
                    }
                    while let Some(body) = read_frame(&mut r, MAX_FRAME).ok().flatten() {
                        let Ok(req) = serde_json::from_slice::<Request>(&body) else {
                            return;
                        };
                        let reply = match req {
                            Request::Chunk { id, .. } => empty_chunked(id),
                            Request::Find { id, .. } => Reply::Found {
                                id,
                                matches: vec![],
                            },
                            Request::Folds { id, .. } => Reply::Folded { id, folds: vec![] },
                            Request::Scan { id, .. } => Reply::Scanned { id, found: vec![] },
                            Request::Probe { id, .. } => Reply::Probed { id },
                            Request::Part { id, .. } => Reply::Listed {
                                id,
                                looked: Default::default(),
                            },
                        };
                        if send(&mut w, &reply).is_err() {
                            return;
                        }
                    }
                }
            }
        })
        .map_err(|e| e.to_string())?;
        let kills = self.kills.clone();
        Ok(Started {
            stdin: Box::new(req_w),
            stdout: Box::new(rep_r),
            kill: Box::new(move || {
                kills.fetch_add(1, Ordering::SeqCst);
            }),
            stderr: Box::new(String::new),
            still: Box::new(|_, _| Ok(())),
        })
    }
}

#[derive(Clone, Copy, Debug)]
enum Op {
    Chunk,
    Find,
    Folds,
    Scan,
    Stop,
    /// The hub restarts: a new worker for the same pack.
    Restart,
}

/// The state as the property reads it: the model's own alphabet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Seen {
    Idle,
    Live,
    Dead,
    Stopped,
}

fn seen(w: &Worker) -> Seen {
    match &w.state {
        WorkerState::Idle { why } => {
            // an idle worker has a reason: not started yet, or the failure that ended its last run
            assert_eq!(
                w.last_failure().is_some(),
                matches!(why, IdleWhy::Failed(_))
            );
            Seen::Idle
        }
        WorkerState::Live { .. } => Seen::Live,
        WorkerState::Dead { why } => {
            assert!(!why.to_string().is_empty());
            Seen::Dead
        }
        WorkerState::Stopped { .. } => {
            assert!(w.stopped().is_some());
            Seen::Stopped
        }
    }
}

fn modes() -> impl proptest::strategy::Strategy<Value = Mode> {
    use proptest::prelude::*;
    prop_oneof![
        4 => Just(Mode::Good),
        2 => Just(Mode::NoReady),
        2 => Just(Mode::Garbage),
        2 => Just(Mode::Eof),
        1 => Just(Mode::Refuse),
    ]
}

fn ops() -> impl proptest::strategy::Strategy<Value = Op> {
    use proptest::prelude::*;
    prop_oneof![
        3 => Just(Op::Chunk),
        1 => Just(Op::Find),
        1 => Just(Op::Folds),
        1 => Just(Op::Scan),
        1 => Just(Op::Stop),
        1 => Just(Op::Restart),
    ]
}

proptest::proptest! {
    #![proptest_config(proptest::prelude::ProptestConfig::with_cases(24))]

    /// Random starts (good, silent, garbled, ended, refused) and random requests, stops and restarts against a model of
    /// the one state: the supervisor's window is the one count of crashes (an answer between them does not end it, the
    /// crash past `INTENSITY` is `Dead`), a stop is final, a restart is a fresh `Idle`, every process started is
    /// ended, and a call on a final worker starts nothing.
    #[test]
    fn worker_state_property(
        starts_as in proptest::collection::vec(modes(), 0..14),
        ops in proptest::collection::vec(ops(), 1..30),
    ) {
        saman::entry(|b| -> Result<(), proptest::test_runner::TestCaseError> {
        let (starts, kills) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        let queue = Arc::new(Mutex::new(starts_as.iter().copied().collect::<std::collections::VecDeque<_>>()));
        let mut model_queue: std::collections::VecDeque<Mode> = starts_as.into_iter().collect();
        let make = || {
            let spec = WorkerSpec {
                pack: "fixture".into(),
                lib: "/nowhere.so".into(),
                grammar: "fixture".into(),
                sha256: "0".repeat(64),
            };
            let launch = Arc::new(Modes {
                next: queue.clone(),
                starts: starts.clone(),
                kills: kills.clone(),
            });
            Worker::new(spec, Init::default(), launch)
        };
        let mut w = make();
        let mut model = Seen::Idle;
        // the crashes of this worker's life: the supervisor's window holds them all (the test's clock stands still)
        let mut crashes = 0u32;
        proptest::prop_assert_eq!(seen(&w), model);
        for op in ops {
            let before = starts.load(Ordering::SeqCst);
            match op {
                Op::Stop => {
                    w.stop();
                    model = if model == Seen::Dead { Seen::Dead } else { Seen::Stopped };
                }
                Op::Restart => {
                    drop(std::mem::replace(&mut w, make()));
                    proptest::prop_assert_eq!(
                        kills.load(Ordering::SeqCst),
                        starts.load(Ordering::SeqCst),
                        "a worker that is dropped has ended its process"
                    );
                    model = Seen::Idle;
                    crashes = 0;
                }
                request => {
                    let got = match request {
                        Op::Chunk => w.chunk(b, "a.x", false, "t", 100).map(drop),
                        Op::Find => w.find(b, "p", "t").map(drop),
                        Op::Folds => w.folds(b, "t").map(drop),
                        _ => w.scan(b, "t", 0).map(drop),
                    };
                    match model {
                        Seen::Dead | Seen::Stopped => {
                            proptest::prop_assert!(matches!(got, Err(WorkerError::Dead(_))), "{got:?}");
                            proptest::prop_assert_eq!(starts.load(Ordering::SeqCst), before, "a final worker starts nothing");
                        }
                        Seen::Live => proptest::prop_assert_eq!(got, Ok(())),
                        Seen::Idle => match model_queue.pop_front().unwrap_or(Mode::Good) {
                            Mode::Good => {
                                proptest::prop_assert_eq!(got, Ok(()));
                                model = Seen::Live;
                            }
                            Mode::Refuse => {
                                proptest::prop_assert!(matches!(got, Err(WorkerError::Dead(_))), "{got:?}");
                                model = Seen::Dead;
                            }
                            _ if crashes >= saman::supervise::INTENSITY => {
                                proptest::prop_assert!(matches!(got, Err(WorkerError::Dead(_))), "{got:?}");
                                model = Seen::Dead;
                            }
                            _ => {
                                proptest::prop_assert!(matches!(got, Err(WorkerError::File(_))), "{got:?}");
                                crashes += 1;
                                model = Seen::Idle;
                            }
                        },
                    }
                }
            }
            proptest::prop_assert_eq!(seen(&w), model, "after {:?}", op);
        }
        drop(w);
        proptest::prop_assert_eq!(
            kills.load(Ordering::SeqCst),
            starts.load(Ordering::SeqCst),
            "every process started is ended"
        );
        Ok(())
        })
        .expect("the test thread takes the token")?;
    }
}
