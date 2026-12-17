//! A start of a child must not stop the parent's other threads. A full `fork()` of the hub write-locks the parent's
//! memory map for the copy of its page tables and holds every allocator lock; a thread that touches its heap or calls
//! `malloc` meanwhile sleeps in the kernel (no CPU, no run-queue wait) until the copy ends. On a loaded machine the
//! forking thread is descheduled inside the copy: measured on the runners, a hub of 250 MB stood still for 63 to 451 ms
//! at one `fork()`, and the stall watchdog read each as a late runtime with no cause. (Measurement of this file's
//! second test, before and after, a thread writing a 1 GiB heap while 30 children start, 48 busy threads: fork 408 ms
//! and a gap of 243 ms before; no fork, 21 ms to start and exit, and a gap of 17 ms after.)
//!
//! The first test counts `pthread_atfork` calls: it proves "no glibc `fork()`", not "no copy of the memory map" (a raw
//! `clone()` without `CLONE_VM` would pass it). The second test measures the stop itself.

use draugr::{Opts, Spec, env, spawn, spawn_pinned, spawn_with};
use std::os::fd::{FromRawFd, OwnedFd};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

/// The forks of this process.
static FORKS: AtomicU64 = AtomicU64::new(0);

extern "C" fn after_fork_in_parent() {
    FORKS.fetch_add(1, Ordering::Relaxed);
}

/// Counts every `fork()` of this process: libc's `fork` runs the handler; `posix_spawn` and `vfork` do not.
fn count_forks() {
    // SAFETY: the handler is an `extern "C"` function that lives for the process.
    let r = unsafe { libc::pthread_atfork(None, Some(after_fork_in_parent), None) };
    assert_eq!(r, 0, "pthread_atfork");
}

fn true_spec() -> Spec {
    Spec {
        program: "/bin/true".into(),
        args: vec![],
        env: env::build(&["PATH"], &[], &[]),
        cwd: None,
        stdin_null: true,
        pass_fds: vec![],
        new_session: false,
    }
}

#[test]
fn a_start_of_a_child_never_forks_the_parent() {
    count_forks();
    saman::block_on_current(async {
        let mut child = spawn(true_spec()).await.unwrap();
        assert!(child.wait().await.unwrap().unwrap().success());
        let mut child = spawn_pinned(true_spec()).await.unwrap();
        assert!(child.wait().await.unwrap().unwrap().success());
        let mut sessioned = true_spec();
        sessioned.new_session = true;
        let mut child = spawn(sessioned).await.unwrap();
        assert!(child.wait().await.unwrap().unwrap().success());
        // a niceness is the start's too
        let niced = Opts {
            nice: Some(5),
            ..Opts::default()
        };
        let mut child = spawn_with(true_spec(), &niced).await.unwrap();
        assert!(child.wait().await.unwrap().unwrap().success());
    });
    assert_eq!(
        FORKS.load(Ordering::Relaxed),
        0,
        "a start of a child forked the whole process (its memory map is locked for the copy)"
    );
}

/// A shell on a terminal: a session of its own and the terminal as its controlling terminal, with no fork.
#[test]
fn a_start_on_a_terminal_forks_nothing_and_the_terminal_is_the_childs() {
    count_forks();
    saman::block_on_current(async {
        // SAFETY: posix_openpt and friends on descriptors this test owns.
        let (master, slave) = unsafe {
            let m = libc::posix_openpt(libc::O_RDWR | libc::O_NOCTTY);
            assert!(m >= 0 && libc::grantpt(m) == 0 && libc::unlockpt(m) == 0);
            let name = libc::ptsname(m);
            let s = libc::open(name, libc::O_RDWR | libc::O_NOCTTY);
            assert!(s >= 0);
            (OwnedFd::from_raw_fd(m), OwnedFd::from_raw_fd(s))
        };
        let slave = Arc::new(slave);
        let mut spec = true_spec();
        spec.program = "/bin/sh".into();
        // field 7 of /proc/self/stat is the controlling terminal's number: 0 without one
        spec.args = vec!["-c".into(), "cut -d' ' -f7 /proc/self/stat >&2".into()];
        spec.new_session = true;
        let opts = Opts {
            controlling_tty: Some(slave.clone()),
            ..Opts::default()
        };
        let mut child = spawn_with(spec, &opts).await.unwrap();
        assert!(child.wait().await.unwrap().unwrap().success());
        let tty = child.stderr().ended(Duration::from_secs(20));
        assert_ne!(tty.trim(), "0", "the child has no controlling terminal");
        drop(master);
    });
    assert_eq!(
        FORKS.load(Ordering::Relaxed),
        0,
        "a start on a terminal forked the whole process"
    );
}

/// 1 GiB, written: a fork copies its page tables (2 MiB of them) and locks the memory map for the copy.
const HEAP: usize = 1 << 30;
/// The longest the writer may stand still.
const MOST_STILL: Duration = Duration::from_millis(50);
/// A start and its exit, on average, with every core busy: the old fork took 408 ms, this one 21 ms.
const MOST_PER_START: Duration = Duration::from_millis(150);
const STARTS: u32 = 30;

#[test]
fn a_start_stops_no_other_thread_of_the_parent() {
    let stop = Arc::new(AtomicBool::new(false));
    // every core busy, twice: the thread that starts a child is descheduled inside a copy, if it makes one
    let cores = std::thread::available_parallelism().map_or(4, |n| n.get());
    let busy: Vec<_> = (0..cores * 2)
        .map(|_| {
            let stop = stop.clone();
            saman::spawn_thread("busy", move |_b| {
                while !stop.load(Ordering::Relaxed) {
                    std::hint::spin_loop();
                }
            })
            .unwrap()
        })
        .collect();
    // the writer touches the heap all the time and notes its longest gap between two rounds of writes
    let writer = {
        let stop = stop.clone();
        saman::spawn_thread("heap-writer", move |_b| {
            let mut heap = vec![1u8; HEAP];
            let mut worst = Duration::ZERO;
            let mut at = 0usize;
            let mut last = stund::real::instant();
            while !stop.load(Ordering::Relaxed) {
                for _ in 0..64 {
                    heap[at] = heap[at].wrapping_add(1);
                    at = (at + 4097) % HEAP;
                }
                worst = worst.max(last.elapsed());
                last = stund::real::instant();
            }
            worst
        })
        .unwrap()
    };
    // let the heap be written before the first start
    stund::real::sleep_blocking(Duration::from_millis(500));
    let began = stund::real::instant();
    saman::block_on_current(async {
        for _ in 0..STARTS {
            let mut child = spawn(true_spec()).await.unwrap();
            assert!(child.wait().await.unwrap().unwrap().success());
        }
    });
    let per_start = began.elapsed() / STARTS;
    stop.store(true, Ordering::Relaxed);
    let worst = saman::entry(|b| {
        for t in busy {
            saman::join(b, t).unwrap();
        }
        saman::join(b, writer).unwrap()
    })
    .unwrap();
    assert!(
        worst < MOST_STILL,
        "a thread that wrote the heap stood still for {worst:?} while children started (a fork's copy of the memory map)"
    );
    assert!(
        per_start < MOST_PER_START,
        "a start and its exit took {per_start:?} on average"
    );
}
