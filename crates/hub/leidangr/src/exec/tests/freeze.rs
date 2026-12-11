//! The freeze of a job's tree at submit (`Inner::freeze_inputs`). test-pattern: [D] a freezer the test gives in place of
//! `sync::freeze`, so the thread and the overlap of the freezes are the test's to read.

use super::*;

/// A runner whose tree freeze is FREEZER (in place of `sync::freeze`).
fn freezing(b: &saman::Blocking, root: &Path, freezer: Freezer) -> Runner {
    open_with(
        b,
        root,
        Hooks {
            freezer: Some(freezer),
            ..hooks()
        },
    )
}

/// The freeze of a job's tree walks the worktree and copies its bytes: it never runs on a thread of the runtime (a
/// hub whose workers walked trees stopped answering every client). The runtime here has one thread, the test's own.
#[test]
fn a_jobs_freeze_runs_off_the_runtime_thread() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let d = tempfile::tempdir().unwrap();
            let on = Arc::new(Mutex::new(None));
            let seen = on.clone();
            let r = freezing(
                b,
                d.path(),
                Arc::new(move |_| {
                    *saman::lock(&seen) = Some(std::thread::current().id());
                    Err(villa::Error::invalid("held"))
                }),
            );
            let i = r.inner.get().unwrap().clone();
            let why = i
                .freeze_inputs(d.path(), &Placement::default())
                .await
                .unwrap_err();
            assert_eq!(why, "held");
            let on = saman::lock(&on).take().expect("the freeze ran");
            assert_ne!(
                on,
                std::thread::current().id(),
                "frozen on the runtime's thread"
            );
        })
    })
    .unwrap();
}

/// A burst of jobs that no check froze makes one walk of the tree at a time, never one per job.
#[test]
fn jobs_without_a_check_freeze_one_at_a_time() {
    saman::entry(|b| {
        saman::Executor::new(4).unwrap().block_on(async move {
            let d = tempfile::tempdir().unwrap();
            let (now, most) = (Arc::new(AtomicU64::new(0)), Arc::new(AtomicU64::new(0)));
            let (n, m) = (now.clone(), most.clone());
            let r = freezing(
                b,
                d.path(),
                Arc::new(move |_| {
                    let inside = n.fetch_add(1, Ordering::SeqCst) + 1;
                    m.fetch_max(inside, Ordering::SeqCst);
                    stund::real::sleep_blocking(Duration::from_millis(50));
                    n.fetch_sub(1, Ordering::SeqCst);
                    Err(villa::Error::invalid("held"))
                }),
            );
            let i = r.inner.get().unwrap().clone();
            let tasks: Vec<_> = (0..8)
                .map(|_| {
                    let i = i.clone();
                    let tree = d.path().to_path_buf();
                    crate::clock::spawn("test:freeze", async move {
                        drop(i.freeze_inputs(&tree, &Placement::default()).await);
                    })
                })
                .collect();
            for t in tasks {
                annall::done(t.await, "a freeze task");
            }
            assert_eq!(
                most.load(Ordering::SeqCst),
                1,
                "freezes ran at the same time"
            );
        })
    })
    .unwrap();
}
