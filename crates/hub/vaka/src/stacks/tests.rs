use super::*;

fn part(title: &'static str, text: &'static str) -> Part {
    Part::new(title, move || text.to_string())
}

// [D] a stuck part never blocks the dump: the others go in and the stuck one is named, within one wait
#[test]
fn a_part_that_does_not_answer_is_named_and_the_others_are_written() {
    saman::entry(|b| {
        let stuck = Part::new("stuck", || {
            stund::real::sleep_blocking(Duration::from_secs(3));
            "never read".into()
        });
        let text = render(
            b,
            "header",
            &[part("first", "one"), stuck, part("last", "two")],
            Duration::from_millis(200),
        );
        assert!(text.starts_with("header\n"), "{text}");
        assert!(text.contains("== first ==\none"), "{text}");
        assert!(text.contains("== last ==\ntwo"), "{text}");
        assert!(
            text.contains("== stuck ==\nno answer within 200 ms"),
            "{text}"
        );
        assert!(!text.contains("never read"), "{text}");
    })
    .unwrap();
}

// [D] the hub's own parts, as one file: every part has its title, the threads are listed (this test's own among them),
// the file is whole, and a secret the process holds is nowhere in it
#[test]
fn the_dump_is_one_file_with_every_part_and_no_secret() {
    saman::entry(|b| {
        let held = hulda::Secret::new("sk-held-in-the-hub-0123456789".to_string());
        let dir = tempfile::tempdir().unwrap();
        let _serving = accepted();
        let path = dump_to(
            b,
            dir.path(),
            "test-build",
            &parts(),
            Duration::from_secs(5),
        )
        .unwrap();
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        assert!(name.starts_with(PREFIX) && name.ends_with(SUFFIX), "{name}");
        let text = eitri::fs::read_to_string(b, &path).unwrap();
        assert!(text.contains(", build test-build, "), "{text}");
        for title in [
            "threads",
            "accept loop",
            "runners queue: owner thread",
            "runners queue: last frames",
            "runtime workers",
            "runtime tasks",
        ] {
            assert!(text.contains(&format!("== {title} ==")), "{title}: {text}");
        }
        assert!(text.contains("connections being served now: 1"), "{text}");
        if crate::platform::HAS_THREAD_LIST {
            // the thread this test runs on is in the list, by its kernel id
            assert!(text.contains(" threads\n"), "{text}");
        }
        assert!(
            !text.contains(held.expose().as_str()),
            "a secret in the dump: {text}"
        );
        assert_eq!(
            eitri::fs::read_dir(b, dir.path()).unwrap().count(),
            1,
            "the file is made whole (no temporary file left)"
        );
    })
    .unwrap();
}

// [D] the queue owner's part names what the thread does and for how long, and the mailbox's depth and waits
#[test]
fn the_owner_part_names_the_phase_and_how_long_it_lasts() {
    use saman::owner::{Phase, ReportNow};
    let tick = ReportNow {
        phase: Phase::Tick,
        since_ms: 10,
        age_ms: 4200,
        depth: 3,
        oldest_wait_ms: 7,
        head_wait_ms: 900,
        last_batch_ms: 15,
        batches: 9,
        behind_depth: 5,
        behind_age_ms: 2500,
    };
    let text = owner_text(&tick);
    assert!(text.contains("running a tick, for 4200 ms"), "{text}");
    assert!(text.contains("messages waiting: 3"), "{text}");
    assert!(text.contains("the next waits 900 ms"), "{text}");
    assert!(text.contains("batches taken: 9"), "{text}");
    assert!(
        text.contains("jobs.db's writer: 5 batches wait, the oldest 2500 ms"),
        "{text}"
    );
    let idle = owner_text(&ReportNow {
        phase: Phase::Idle,
        ..tick
    });
    assert!(
        idle.contains("idle (waiting for a message), for 4200 ms"),
        "{idle}"
    );
}

// [D] a connection is counted from its accept until its serving ends, and the accept time is kept: the dump's accept
// part read "never" and "0" on a hub that served clients, because the main socket's loop never counted
#[test]
fn a_connection_is_counted_from_its_accept_until_its_serving_ends() {
    saman::block_on_current(async move {
        let (end, ended) = tokio::sync::oneshot::channel::<()>();
        let serving = counted(async move {
            annall::done(ended.await, "the test's end");
        });
        let text = accept_text();
        assert!(text.contains("connections being served now: 1"), "{text}");
        assert!(
            text.contains("last accept: ") && !text.contains("never"),
            "{text}"
        );
        assert!(end.send(()).is_ok());
        serving.await;
        let text = accept_text();
        assert!(text.contains("connections being served now: 0"), "{text}");
    })
}

// [D] a worker stuck in a poll is named with its task and the time, the longest first
#[test]
fn a_worker_inside_a_poll_is_named_with_its_task_and_time() {
    let text = workers_lines(&[
        ("saman-worker".into(), 11, "short".into(), 5),
        ("saman-worker".into(), 12, "long".into(), 4000),
    ]);
    let first = text.lines().next().unwrap();
    assert!(
        first.contains("12 saman-worker: task `long`, 4000 ms"),
        "{text}"
    );
    assert!(workers_lines(&[]).contains("no runtime thread"));
}

// [D] a thread in the disk wait is named by the blocking call it runs (proof run 9: a `saman-worker` in D with no name for
// the call); a thread in no wait gets no call line
#[test]
fn a_thread_in_the_disk_wait_names_its_blocking_call() {
    let rows = [
        (
            7,
            "saman-worker".to_string(),
            "state D (disk sleep), wchan folio_wait_bit_common".to_string(),
        ),
        (
            8,
            "saman-worker".to_string(),
            "state S (sleeping), wchan futex_do_wait".to_string(),
        ),
    ];
    let calls = [
        saman::blocking::Call {
            class: "fs",
            task: "link-log",
            tid: 7,
            age_ms: 2300,
        },
        saman::blocking::Call {
            class: "git",
            task: "not-this-one",
            tid: 8,
            age_ms: 9,
        },
    ];
    let text = threads_lines(&rows, &calls);
    assert!(text.starts_with("2 threads\n"), "{text}");
    assert!(
        text.contains("in the `fs` blocking call `link-log` for 2300 ms"),
        "{text}"
    );
    assert!(
        !text.contains("not-this-one"),
        "a thread that is not in the disk wait is not annotated: {text}"
    );
}

// a part whose thread from an earlier dump has not ended is not asked again: one thread at most, the part named as such,
// however many dumps ask
#[test]
fn a_stuck_part_is_not_asked_again_while_its_thread_runs() {
    saman::entry(|b2| {
        let (release, released) = std::sync::mpsc::channel::<()>();
        let started = Arc::new(AtomicUsize::new(0));
        let s = started.clone();
        let released = std::sync::Mutex::new(released);
        static PLACE: Place = Place::new();
        let stuck = Part::placed("stuck-twice", &PLACE, move |b| {
            s.fetch_add(1, Ordering::SeqCst);
            // the test's end of the channel is gone: this and each later call goes on
            saman::recv(b, &saman::lock(&released)).unwrap_or_default();
            "late".into()
        });
        let parts = [stuck];
        let first = render(b2, "h", &parts, Duration::from_millis(100));
        assert!(first.contains("no answer within 100 ms"), "{first}");
        for again in 2..=3 {
            let text = render(b2, "h", &parts, Duration::from_millis(100));
            assert!(
                text.contains("its thread from an earlier dump has not ended"),
                "dump {again}: {text}"
            );
        }
        assert_eq!(started.load(Ordering::SeqCst), 1, "no second thread");
        // the thread ends: the part is asked again
        drop(release);
        let text = render(b2, "h", &parts, Duration::from_secs(10));
        assert!(text.contains("== stuck-twice ==\nlate"), "{text}");
        assert_eq!(started.load(Ordering::SeqCst), 2);
    })
    .unwrap();
}

// a dump that comes while a part's thread from the dump before is at its end waits for that end and asks the part: the
// part was missing from the user's dump because the thread of a stall's dump, a moment before, was not done. The other
// parts are asked first: here the thread ends only when one of them runs
#[test]
fn a_part_still_at_work_for_an_earlier_dump_is_asked_when_it_ends() {
    saman::entry(|b| {
        let (release, released) = std::sync::mpsc::channel::<()>();
        let released = std::sync::Mutex::new(released);
        let calls = AtomicUsize::new(0);
        static PLACE: Place = Place::new();
        let slow = Part::placed("slow", &PLACE, move |b| {
            let call = calls.fetch_add(1, Ordering::SeqCst) + 1;
            if call == 1 {
                saman::recv(b, &saman::lock(&released)).unwrap_or_default();
            }
            format!("call {call}")
        });
        let first = render(
            b,
            "h",
            std::slice::from_ref(&slow),
            Duration::from_millis(100),
        );
        assert!(first.contains("no answer within 100 ms"), "{first}");
        let frees = Part::new("frees", move || {
            release.send(()).unwrap();
            "freed".into()
        });
        let second = render(b, "h", &[slow, frees], Duration::from_secs(10));
        assert!(second.contains("== slow ==\ncall 2"), "{second}");
        assert!(second.contains("== frees ==\nfreed"), "{second}");
    })
    .unwrap();
}

// a part that panics frees its place: the next dump asks it
#[test]
fn a_part_that_panics_is_asked_by_the_next_dump() {
    saman::entry(|b| {
        let calls = AtomicUsize::new(0);
        static PLACE: Place = Place::new();
        let parts = [Part::placed("panics", &PLACE, move |_b| {
            if calls.fetch_add(1, Ordering::SeqCst) == 0 {
                panic!("the part's first call");
            }
            "second call".into()
        })];
        let first = render(b, "h", &parts, Duration::from_secs(10));
        assert!(first.contains("no answer"), "{first}");
        let second = render(b, "h", &parts, Duration::from_secs(10));
        assert!(second.contains("== panics ==\nsecond call"), "{second}");
    })
    .unwrap();
}

// the handler's write leaves `errno` as it was, also when the write fails (a full pipe)
#[test]
fn the_signal_handlers_write_keeps_errno() {
    let mut fds = [0 as libc::c_int; 2];
    // SAFETY: pipe(2) fills the two descriptors of the array; fcntl(2) on the write end just made.
    unsafe {
        assert_eq!(libc::pipe(fds.as_mut_ptr()), 0);
        let flags = libc::fcntl(fds[1], libc::F_GETFL);
        libc::fcntl(fds[1], libc::F_SETFL, flags | libc::O_NONBLOCK);
    }
    // a full pipe: the next write fails with EAGAIN
    let one = 1u8;
    // SAFETY: write(2) of one live byte to a non-blocking pipe, until it is full.
    while unsafe { libc::write(fds[1], (&raw const one).cast(), 1) } == 1 {}
    // SAFETY: this thread's own errno.
    unsafe { *errno_place() = libc::ENOENT };
    write_byte_keeping_errno(fds[1]);
    // SAFETY: as above.
    assert_eq!(unsafe { *errno_place() }, libc::ENOENT);
    // SAFETY: both descriptors are this test's own.
    unsafe {
        libc::close(fds[0]);
        libc::close(fds[1]);
    }
}

// [D] the trigger is a signal: SIGUSR2 to this process, through the real handler and its thread, makes the file (the
// accept path and the runtime are not asked)
#[test]
fn a_signal_makes_a_dump_on_a_thread_of_its_own() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let rt = saman::Executor::tuned(1, |_| {}).unwrap();
        install(dir.path().to_path_buf(), rt.handle(), "test-build").unwrap();
        // SAFETY: kill(2) of this process with the signal the handler is installed for.
        assert_eq!(unsafe { libc::kill(libc::getpid(), SIGNAL) }, 0);
        // the dump's own thread writes it; nothing announces it
        skuld::wait_until("the dump after the signal", 10, || {
            eitri::fs::read_dir(b, dir.path())
                .unwrap()
                .filter_map(Result::ok)
                .find(|e| e.file_name().to_string_lossy().starts_with(PREFIX))
        });
    })
    .unwrap();
}
