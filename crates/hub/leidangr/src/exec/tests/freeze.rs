//! The freeze of a job's tree at submit (`Inner::freeze_inputs`). test-pattern: [D] a freezer the test gives in place of
//! `sync::freeze`, so the thread and the overlap of the freezes are the test's to read.

use super::*;

/// A runner whose tree freeze is FREEZER (in place of `sync::freeze`).
fn freezing(b: &saman::Blocking, root: &Path, freezer: Freezer) -> Runner {
    open_with(
        b,
        root,
        Hooks {
            doubles: Doubles {
                freezer: Some(freezer),
                ..Doubles::default()
            },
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

/// Inputs as a freeze gives them, keyed `k`.
fn frozen_k(tree: &Path) -> crate::runners::sync::Frozen {
    crate::runners::sync::Frozen {
        worktree: tree.to_path_buf(),
        repo: "p".into(),
        commit: "a".repeat(40),
        tree: "b".repeat(40),
        manifest: vec![],
        extras: vec![],
        input_key: "k".into(),
        blobs: tree.join("blobs"),
        origin_url: None,
        not_on_origin: 0,
        visibility: crate::runners::sync::Visibility::default(),
        shared_overlay: false,
        tree_bytes: 0,
        optimized: false,
        pack_overlay: vec![],
        fetched: vec![],
    }
}

/// A check's stage takes its inputs while no runner but this machine's own is linked (a hub that has just started, a
/// runner machine that is down): every runner, this machine's in-process one too, runs a stage on its synced inputs.
/// The first stage of a check that came in before the desktop linked entered with none, and later ran there on an
/// empty source ("could not find `Cargo.toml` in `/work`", 2026-12-20).
#[test]
fn a_checks_stage_is_frozen_while_no_other_runner_is_linked() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let d = tempfile::tempdir().unwrap();
            let tree = d.path().to_path_buf();
            let r = freezing(b, d.path(), Arc::new(move |_| Ok(frozen_k(&tree))));
            let i = r.inner.get().unwrap().clone();
            let mut s = spec(Starter::User, d.path(), "true", Duration::from_secs(60));
            s.place = Placement {
                pack: Some(crate::runners::check::PackJob::default()),
                ..Placement::default()
            };
            let who = (forseti::ProjectId("p".into()), None);
            let (place, inputs) = i.placed_frozen("j", &s, &who).await.unwrap();
            assert_eq!(
                inputs.map(|f| f.input_key),
                Some("k".to_string()),
                "a stage entered with no inputs"
            );
            assert!(!place.local_only, "a stage is a runner's job");
        })
    })
    .unwrap();
}

/// A command that is not frozen (no runner but this machine's own is linked at its submit) has no inputs, so it can
/// only run in its worktree: it stays on this machine, never sent later to a runner that links meanwhile.
#[test]
fn a_command_that_is_not_frozen_stays_on_this_machine() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let d = tempfile::tempdir().unwrap();
            let r = freezing(
                b,
                d.path(),
                Arc::new(|_| Err(villa::Error::invalid("not asked"))),
            );
            let i = r.inner.get().unwrap().clone();
            let mut s = spec(Starter::User, d.path(), "true", Duration::from_secs(60));
            s.place = Placement::default();
            let who = (forseti::ProjectId("p".into()), None);
            let (place, inputs) = i.placed_frozen("j", &s, &who).await.unwrap();
            assert!(inputs.is_none());
            assert!(place.local_only, "a job with no inputs may leave");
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
