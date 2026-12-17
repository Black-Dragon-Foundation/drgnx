//! A start of a child must not stop the parent's other threads. A full `fork()` of the hub write-locks the parent's
//! memory map for the copy of its page tables and holds every allocator lock; a thread that touches its heap or calls
//! `malloc` meanwhile sleeps in the kernel (no CPU, no run-queue wait) until the copy ends. On a loaded machine the
//! forking thread is descheduled inside the copy: measured on the runners, a hub of 250 MB stood still for 63 to 451 ms
//! at one `fork()`, and the stall watchdog read each as a late runtime with no cause. (Measurement of this test's
//! before and after, a thread writing a 1 GiB heap while 30 children start, 48 busy threads: fork 408 ms and a gap of
//! 243 ms before; no fork, 21 ms to start and exit, and a gap of 17 ms after.)

use draugr::{Opts, Spec, env, spawn, spawn_pinned, spawn_std};
use std::sync::atomic::{AtomicU64, Ordering};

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
    });
    saman::entry(|b| {
        let mut child = spawn_std(b, &true_spec(), &Opts::default()).unwrap();
        assert!(child.wait().unwrap().success());
    })
    .unwrap();
    assert_eq!(
        FORKS.load(Ordering::Relaxed),
        0,
        "a start of a child forked the whole process (its memory map is locked for the copy)"
    );
}
