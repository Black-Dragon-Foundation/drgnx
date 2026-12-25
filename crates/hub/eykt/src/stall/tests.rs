use super::*;

#[test]
fn the_threshold_is_the_variable_else_the_default_and_never_on_the_virtual_clock() {
    let ms = |v: u64| Some(Duration::from_millis(v));
    assert_eq!(threshold(Some("400"), false), ms(400));
    // on by default, in every build
    assert_eq!(threshold(None, false), ms(DEFAULT_MS));
    assert_eq!(threshold(Some(""), false), ms(DEFAULT_MS));
    assert_eq!(threshold(Some("nope"), false), None);
    // at least two canary periods, so a tick merely due is never a stall
    assert_eq!(threshold(Some("10"), false), ms(200));
    assert_eq!(threshold(Some("400"), true), None);
}

/// A stall's line holds the judge's reason too, for a hold that names its poll: the file call, the files the hub maps, the
/// evidence. Without it the stall file cannot say which rule of the judge held the hub (the stall of
/// `server::every_snapshot_the_hub_builds_passes_the_registry_check` could not be told from a fault in a store).
#[test]
fn a_stall_line_keeps_the_judges_reason_for_a_named_hold() {
    let reason = "the process maps data files: /data/hub/runtime.db";
    let now = "w in conn for 341 ms (state D (disk sleep), wchan folio_wait_bit_common)";
    let line = stall_head(now.to_owned(), reason);
    assert!(line.starts_with(now), "{line}");
    assert!(line.contains(reason), "{line}");
}

#[test]
fn a_late_beat_or_a_held_poll_is_a_stall() {
    saman::entry(|b| {
        let t = Duration::from_millis(250);
        assert_eq!(report(b, Duration::from_millis(60), t, &[]), None);
        assert!(
            report(b, Duration::from_millis(900), t, &[])
                .unwrap()
                .contains("no named task")
        );
        let held = vec![("w".to_owned(), 0, "session:turn".to_owned(), 300)];
        let line = report(b, Duration::from_millis(60), t, &held).unwrap();
        assert!(line.starts_with("w in session:turn for 300 ms"), "{line}");
    })
    .unwrap();
}

#[test]
fn a_worker_held_in_sync_work_is_named_with_its_task() {
    saman::entry(|b| {
        let rt = saman::Executor::new(2).unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let (free, freed) = std::sync::mpsc::channel::<()>();
        let _holder = rt.spawn(
            "test:holder",
            Named::new(Cow::Borrowed("test:holder"), async move {
                tx.send(()).unwrap();
                // sync work on the worker, until the test frees it: what the watchdog is for
                annall::done(saman::recv_held(&freed), "tests");
            }),
        );
        saman::recv(b, &rx).unwrap();
        // the kernel's view of the held thread once it waits: asleep in the wait's syscall (Linux reads /proc)
        skuld::wait_until("the holder asleep in its wait", 30, || {
            let held: Vec<_> = holders(Duration::ZERO)
                .into_iter()
                .filter(|h| h.2 == "test:holder")
                .collect();
            assert_eq!(held.len(), 1, "{held:?}");
            let line = report(b, Duration::ZERO, Duration::ZERO, &held).unwrap();
            assert!(line.contains("in test:holder for"), "{line}");
            (!cfg!(target_os = "linux") || line.contains("state S")).then_some(line)
        });
        free.send(()).unwrap();
        rt.shutdown_timeout(Duration::from_secs(2));
    })
    .unwrap();
}

/// A poll that waits for a lock which another worker holds: the stall's line names the place that asked for the lock, on the
/// waiter only, and only while it waits (the stall of `exec:queue-restore` said "futex" and no more).
#[cfg(target_os = "linux")] // the line's part about a thread is the kernel's view, which is Linux's
#[test]
fn a_poll_that_waits_for_a_held_lock_names_the_place_of_the_wait() {
    saman::entry(|b| {
        let rt = saman::Executor::new(2).unwrap();
        let lock = Arc::new(Mutex::new(()));
        let (holds, held) = std::sync::mpsc::channel();
        let (free, freed) = std::sync::mpsc::channel::<()>();
        let of_holder = lock.clone();
        let _holder = rt.spawn(
            "test:lock-holder",
            Named::new(Cow::Borrowed("test:lock-holder"), async move {
                let _guard = saman::lock(&of_holder);
                holds.send(()).unwrap();
                annall::done(saman::recv_held(&freed), "tests");
            }),
        );
        saman::recv(b, &held).unwrap();
        let (asks, asked) = std::sync::mpsc::channel();
        let (end, ended) = std::sync::mpsc::channel::<()>();
        let _waiter = rt.spawn(
            "test:lock-waiter",
            Named::new(Cow::Borrowed("test:lock-waiter"), async move {
                asks.send(line!() + 1).unwrap();
                drop(saman::lock(&lock));
                annall::done(saman::recv_held(&ended), "tests");
            }),
        );
        let place = format!("{}:{}", file!(), saman::recv(b, &asked).unwrap());
        let line_of = |task: &str| {
            let polls: Vec<_> = holders(Duration::ZERO)
                .into_iter()
                .filter(|h| h.2 == task)
                .collect();
            assert_eq!(polls.len(), 1, "{polls:?}");
            report(b, Duration::ZERO, Duration::ZERO, &polls).unwrap()
        };
        // asleep in the lock's wait: the record is made before it, so one look at the line is enough from here
        let line = skuld::wait_until("the waiter asleep in the lock's wait", 30, || {
            let line = line_of("test:lock-waiter");
            line.contains("wchan futex").then_some(line)
        });
        assert!(line.contains(&place), "no {place} in: {line}");
        let line = line_of("test:lock-holder");
        assert!(!line.contains("for the lock"), "{line}");

        free.send(()).unwrap();
        // it has the lock and sleeps in another wait: the place is gone from its line
        skuld::wait_until("the waiter past the lock", 30, || {
            (!line_of("test:lock-waiter").contains(&place)).then_some(())
        });
        end.send(()).unwrap();
        rt.shutdown_timeout(Duration::from_secs(2));
    })
    .unwrap();
}

/// A late runtime with no named task in a poll names each of its threads: state, wait channel and wait to run, so the
/// line tells an unnamed task's hold from the machine's.
#[test]
fn a_late_runtime_with_no_named_task_names_its_threads() {
    saman::entry(|b| {
        let rt = saman::Executor::new(1).unwrap();
        let worker = rt.drive(async {
            saman::spawn(
                "test:named-once",
                Named::new(Cow::Borrowed("test:named-once"), async {
                    std::thread::current().name().unwrap_or("?").to_owned()
                }),
            )
            .await
            .unwrap()
        });
        let line = report(
            b,
            Duration::from_millis(900),
            Duration::from_millis(250),
            &[],
        )
        .unwrap();
        assert!(line.contains("no named task"), "{line}");
        assert!(line.contains(&format!("{worker} (state ")), "{line}");
        assert!(line.contains("ms to run)"), "{line}");
        rt.shutdown_timeout(Duration::from_secs(2));
    })
    .unwrap();
}

#[test]
fn a_poll_that_ends_frees_its_slot() {
    let rt = saman::Executor::new(1).unwrap();
    rt.block_on(Named::new(Cow::Borrowed("test:quick"), async {
        tokio::task::yield_now().await;
    }));
    assert!(holders(Duration::ZERO).iter().all(|h| h.2 != "test:quick"));
}

/// The sync wait of the test below: a named function, so its name is in the thread's frames.
#[inline(never)]
fn parked_in_a_sync_wait(release: &std::sync::atomic::AtomicBool) {
    while !release.load(Ordering::Acquire) {
        std::thread::park();
    }
}

/// A stall's line names the top frames of the held thread (the stall file of a test or a conformance row, which a
/// failure prints): the function that blocks the worker is in it, not only the kernel's wait channel.
#[test]
fn a_stall_line_names_the_frames_of_the_held_thread() {
    saman::entry(|b| {
        let rt = saman::Executor::new(2).unwrap();
        let release = Arc::new(AtomicBool::new(false));
        let (tx, rx) = std::sync::mpsc::channel();
        let held = release.clone();
        let _holder = rt.spawn(
            "test:framed",
            Named::new(Cow::Borrowed("test:framed"), async move {
                tx.send(std::thread::current()).unwrap();
                parked_in_a_sync_wait(&held);
            }),
        );
        let worker = saman::recv(b, &rx).unwrap();
        let seen: Arc<Mutex<Vec<String>>> = Arc::default();
        let dog = rt.block_on(async {
            start_to(
                Duration::from_millis(200),
                2,
                Some(seen.clone()),
                true,
                None,
            )
        });
        let line = skuld::wait_until("the stall line", 30, || {
            lock(&seen).iter().find(|l| l.contains("stalled:")).cloned()
        });
        release.store(true, Ordering::Release);
        worker.unpark();
        dog.stop();
        rt.shutdown_timeout(Duration::from_secs(2));
        assert!(
            line.contains("frames of") && line.contains("parked_in_a_sync_wait"),
            "{line}"
        );
    })
    .unwrap();
}

/// Frees a parked worker when it goes (at the end of a test, or as a failed one unwinds).
struct Freed(Arc<AtomicBool>, std::thread::Thread);

impl Drop for Freed {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
        self.1.unpark();
    }
}

/// What the watchdog tells goes to its sink too (the hub's stall ring): the stall with the held task as its owner, then
/// its end once the worker runs again.
#[test]
fn the_sink_gets_the_stall_with_its_owner_and_then_its_end() {
    saman::entry(|b| {
        let rt = saman::Executor::new(2).unwrap();
        let release = Arc::new(AtomicBool::new(false));
        let (tx, rx) = std::sync::mpsc::channel();
        let held = release.clone();
        let _holder = rt.spawn(
            "test:sunk",
            Named::new(Cow::Borrowed("test:sunk"), async move {
                tx.send(std::thread::current()).unwrap();
                parked_in_a_sync_wait(&held);
            }),
        );
        let worker = saman::recv(b, &rx).unwrap();
        // the worker runs again however the test ends: a failed wait must not leave the runtime's drop waiting on it
        let freed = Freed(release.clone(), worker);
        let told: Arc<Mutex<Vec<Told>>> = Arc::default();
        let into = told.clone();
        let sink: Sink = Arc::new(move |t| lock(&into).push(t));
        let dog =
            rt.block_on(async { start_to(Duration::from_millis(200), 2, None, false, Some(sink)) });
        let owner = skuld::wait_until("the stall told to the sink", 30, || {
            lock(&told).iter().find_map(|t| match t {
                Told::Stall { owner, .. } => Some(owner.clone()),
                _ => None,
            })
        });
        drop(freed);
        skuld::wait_until("the end told to the sink", 30, || {
            lock(&told)
                .iter()
                .any(|t| matches!(t, Told::Ended { .. }))
                .then_some(())
        });
        dog.stop();
        rt.shutdown_timeout(Duration::from_secs(2));
        assert_eq!(owner, "test:sunk");
    })
    .unwrap();
}

/// The stall verdict never waits on this feature: a thread that blocks the signal gives the text that says so, at once
/// (within the bound), and the capture of another thread works after it.
#[cfg(target_os = "linux")]
#[test]
fn a_thread_that_blocks_the_signal_gives_no_frames_and_the_verdict_goes_on() {
    saman::entry(|b| {
        let release = Arc::new(AtomicBool::new(false));
        let (tx, rx) = std::sync::mpsc::channel();
        let held = release.clone();
        let blocker = saman::spawn_thread("test-blocks-signal", move |_b| {
            // SAFETY: the set holds one signal of this process; the call changes this thread's mask only.
            unsafe {
                let mut set: libc::sigset_t = std::mem::zeroed();
                libc::sigemptyset(&mut set);
                libc::sigaddset(&mut set, libc::SIGPROF);
                libc::pthread_sigmask(libc::SIG_BLOCK, &set, std::ptr::null_mut());
            }
            // SAFETY: gettid(2) takes no argument.
            let tid = unsafe { libc::syscall(libc::SYS_gettid) };
            tx.send((tid, std::thread::current())).unwrap();
            parked_in_a_sync_wait(&held);
        })
        .unwrap();
        let (tid, thread) = saman::recv(b, &rx).unwrap();
        let started = stund::real::instant();
        let said = frames::top(b, tid);
        let took = started.elapsed();
        // the text that says so, and the function of the thread's instruction pointer when the kernel gives it
        assert!(said.starts_with(frames::SILENT), "{said}");
        assert!(said.contains("its instruction pointer is in"), "{said}");
        // the bound is 200 ms: a verdict that waited past this would be a hang of the watchdog
        assert!(took < Duration::from_secs(5), "took {took:?}");
        release.store(true, Ordering::Release);
        thread.unpark();
        saman::join(b, blocker).unwrap();
    })
    .unwrap();
}

/// A hub that ends stops its watchdog first: the runtime's shutdown ends the heartbeat, and a watchdog still running
/// then reported a stall that was the hub's exit (one a perf run, "no named task", never ended).
#[test]
fn a_stopped_watchdog_reports_no_stall_when_the_runtime_ends() {
    let rt = saman::Executor::new(2).unwrap();
    let seen: Arc<Mutex<Vec<String>>> = Arc::default();
    let dog = rt.block_on(async {
        start_to(
            Duration::from_millis(200),
            2,
            Some(seen.clone()),
            false,
            None,
        )
    });
    // the canaries have ticked: the watchdog is watching a live runtime
    skuld::wait_until("the first ticks", 30, || {
        dog.beats()
            .iter()
            .all(|b| b.now().progress > 1)
            .then_some(())
    });
    dog.stop();
    rt.shutdown_timeout(Duration::from_secs(2));
    assert!(lock(&seen).is_empty(), "{:?}", lock(&seen));
}

/// The lines of a watchdog over a runtime with one worker held, while the hub's own work (`saman::stall::own`: its task
/// dump) holds the runtime for BOUND: until a line that names the hold or a stall is written.
fn held_worker_lines(b2: &saman::Blocking, bound: Duration) -> Vec<String> {
    let rt = saman::Executor::new(2).unwrap();
    let release = Arc::new(AtomicBool::new(false));
    let (tx, rx) = std::sync::mpsc::channel();
    let held = release.clone();
    let _own = saman::stall::own("test:dump", bound);
    let _holder = rt.spawn(
        "test:own-holder",
        Named::new(Cow::Borrowed("test:own-holder"), async move {
            tx.send(std::thread::current()).unwrap();
            parked_in_a_sync_wait(&held);
        }),
    );
    let worker = saman::recv(b2, &rx).unwrap();
    let seen: Arc<Mutex<Vec<String>>> = Arc::default();
    let dog = rt.drive(async {
        start_to(
            Duration::from_millis(200),
            2,
            Some(seen.clone()),
            false,
            None,
        )
    });
    skuld::wait_until("a line about the held worker", 30, || {
        lock(&seen)
            .iter()
            .any(|l| l.contains("own work:") || l.contains("stalled:"))
            .then_some(())
    });
    // the first line is not the end of the look: a judgement that kept the hold as a stall comes two looks after it, so
    // the watchdog goes on watching until the free canary has ticked three more times (each tick is two looks or more)
    let progress = || {
        dog.beats()
            .iter()
            .map(|b| b.now().progress)
            .max()
            .unwrap_or(0)
    };
    let from = progress();
    skuld::wait_until("more looks of the watchdog", 30, || {
        (progress() >= from + 3).then_some(())
    });
    release.store(true, Ordering::Release);
    worker.unpark();
    dog.stop();
    rt.shutdown_timeout(Duration::from_secs(2));
    lock(&seen).clone()
}

/// The hub's own work holds the runtime: the line names the hold and its cause, and is no stall.
#[test]
fn a_hold_by_the_hubs_own_work_is_named_and_is_no_stall() {
    saman::entry(|b| {
        let lines = held_worker_lines(b, Duration::from_secs(60));
        let first = lines.first().cloned().unwrap_or_default();
        assert!(first.starts_with("own work: test:dump"), "{lines:?}");
        assert!(lines.iter().all(|l| !l.contains("stalled:")), "{lines:?}");
    })
    .unwrap();
}

/// The same hold past its bound is a stall: the excuse never extends itself.
#[test]
fn a_hold_past_its_bound_is_a_stall() {
    saman::entry(|b| {
        let lines = held_worker_lines(b, Duration::from_millis(100));
        assert!(lines.iter().any(|l| l.contains("stalled:")), "{lines:?}");
        assert!(
            lines.iter().all(|l| !l.starts_with("own work:")),
            "{lines:?}"
        );
    })
    .unwrap();
}
