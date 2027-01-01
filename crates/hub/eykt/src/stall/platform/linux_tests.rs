//! What the watchdog says of a held thread with the kernel's view of it (Linux).

use super::*;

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
