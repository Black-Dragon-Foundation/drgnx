//! The runner's pull (allocator design 5.3.7) and the jobs that answer it, also in one burst (the concurrency audit, C3
//! and C4): a runner in `fill` pulls once, a job that answers it is never refused by the controller, and a runner that
//! holds pulls nothing.
//!
//! test-pattern: [D] `serve` driven by hand, with the loop's events (a call's end comes back as an event).

use super::*;

/// The frames `out` holds after the loop took events until it has N answers (an `admit` or a `refuse`) to offers, at most
/// ten seconds of waiting: a lost answer fails the test, never hangs it.
fn answers(
    b: &saman::Blocking,
    s: &mut Serve<Out>,
    out: &Out,
    rx: &mpsc::Receiver<Event>,
    n: usize,
) -> Vec<Frame> {
    let mut sent = vec![];
    let left = Duration::from_secs(10);
    while sent
        .iter()
        .filter(|f| matches!(f, Frame::Admit { .. } | Frame::Refuse { .. }))
        .count()
        < n
    {
        match saman::recv_timeout(b, rx, left) {
            Ok(Event::Done(id, done)) => {
                assert!(s.call_done(b, id, done) == Next::Go);
            }
            Ok(_) => {}
            Err(_) => panic!("no answer for {n} offers in {left:?}: {sent:?}"),
        }
        sent.extend(out.take());
    }
    sent
}

fn offer(job: &str, mem_mib: u64) -> Frame {
    let mut spec = crate::serve::tests_spec();
    spec.mem_mib.min = mem_mib;
    spec.mem_mib.max = mem_mib;
    let mut r = jr();
    r.job = job.into();
    Frame::Job {
        r,
        spec: Box::new(spec),
        priority: forseti::Priority::P3,
        expected: None,
        input_key: String::new(),
        head: None,
        // a key with history: its p95 is the job's need, and the first start counts it as owed for the next
        est: crate::serve::warm_est(mem_mib),
    }
}

/// [D] (C4 of the concurrency audit, allocator design 5.3.7) The hub gives one job to one pull, so two jobs in one burst
/// are a fault of the hub, not a case the runner decides: the controller refuses neither (it said it could start one),
/// and it counts both: its state after them is no `fill`, so no pull asks for a third.
#[test]
fn jobs_in_one_burst_are_not_refused_and_the_state_after_them_does_not_fill() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, _, _) = serve(b, d.path());
        let (tx, rx) = mpsc::channel();
        s.events = Some(tx);
        s.handle(
            b,
            Frame::Hello {
                version: PROTO_VERSION,
                hub_id: "hubA".into(),
            },
        );
        out.take();
        s.handle(b, offer("j1", 9_000));
        s.handle(b, offer("j2", 9_000));
        let sent = answers(b, &mut s, &out, &rx, 2);
        let admitted = sent
            .iter()
            .filter(|f| matches!(f, Frame::Admit { .. }))
            .count();
        assert_eq!(admitted, 2, "the controller refuses nothing: {sent:?}");
        let last = sent.iter().rev().find_map(|f| match f {
            Frame::State { frame, .. } => Some(frame.state.clone()),
            _ => None,
        });
        assert!(
            !matches!(last, Some(forseti::control::State::Fill)),
            "the state after both counts them: {sent:?}"
        );
        assert!(
            !sent.iter().any(|f| matches!(f, Frame::Pull { .. })),
            "{sent:?}"
        );
    })
    .unwrap();
}

/// The `pull` frames among FRAMES: the free-for-jobs figure of each.
fn pulls(frames: &[Frame]) -> Vec<i64> {
    frames
        .iter()
        .filter_map(|f| match f {
            Frame::Pull {
                free_for_jobs_mib, ..
            } => Some(*free_for_jobs_mib),
            _ => None,
        })
        .collect()
}

/// [D] A runner whose controller is in `fill` asks for a job with a `pull` that carries what its last state said is
/// free for jobs; it asks once (a look that changes nothing asks no more), and the job that answers the pull ends it.
#[test]
fn a_runner_in_fill_pulls_once_and_a_job_answers_it() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, _, _) = serve(b, d.path());
        hello(b, &mut s);
        let first = out.take();
        let said = wire::state_free(&first).expect("a state at the hello");
        assert_eq!(pulls(&first), vec![said], "{first:?}");
        for _ in 0..3 {
            s.ready(b);
        }
        assert!(
            pulls(&out.take()).is_empty(),
            "a look that changes nothing asks no more"
        );
        s.handle(b, offer("j1", 64));
        let sent = out.take();
        let admit = sent
            .iter()
            .position(|f| matches!(f, Frame::Admit { .. }))
            .unwrap_or_else(|| panic!("{sent:?}"));
        // the job used up the pull; the controller is still in `fill` (a small warm job), so the runner pulls again once
        // the answer is out, with no other event
        assert_eq!(pulls(&sent[admit..]).len(), 1, "{sent:?}");
    })
    .unwrap();
}

/// [D] A job that answers a pull is never refused by the controller, whatever the machine looks like at that moment:
/// even a job that needs more than the free figure of the pull is admitted (the hub placed it by the same start rule; a
/// refusal for memory here would be a loop of jobs and refusals).
#[test]
fn a_pull_is_never_refused() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, _, _) = serve(b, d.path());
        hello(b, &mut s);
        out.take();
        s.handle(b, offer("j1", 1_000));
        let sent = out.take();
        assert!(
            !sent.iter().any(|f| matches!(
                f,
                Frame::Refuse {
                    reason: Some(
                        forseti::WaitReason::NoRoom { .. } | forseti::WaitReason::Gap { .. }
                    ),
                    ..
                }
            )),
            "{sent:?}"
        );
        assert!(
            sent.iter().any(|f| matches!(f, Frame::Admit { .. })),
            "{sent:?}"
        );
    })
    .unwrap();
}

/// [D] (C3 of the concurrency audit) A burst of offers longer than the admission class's queue is each answered: an offer
/// waits its turn on the runner, and none is refused for the class being full.
#[test]
fn a_long_burst_of_offers_is_answered_without_a_refusal_for_a_full_class() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, _, _) = serve(b, d.path());
        let (tx, rx) = mpsc::channel();
        s.events = Some(tx);
        s.handle(
            b,
            Frame::Hello {
                version: PROTO_VERSION,
                hub_id: "hubA".into(),
            },
        );
        out.take();
        for i in 0..24 {
            s.handle(b, offer(&format!("j{i}"), 16));
        }
        let sent = answers(b, &mut s, &out, &rx, 24);
        assert!(
            !sent.iter().any(|f| matches!(
                f,
                Frame::Refuse {
                    reason: Some(forseti::WaitReason::Busy) | None,
                    ..
                }
            )),
            "an offer was refused for a full class: {sent:?}"
        );
    })
    .unwrap();
}

/// [D] (runner disk owners design, test 24; B12, R1) The attempt's folder is registered before it is made: an offer whose
/// register cannot be written is refused with the error, and no folder is made for it.
#[test]
fn a_job_folder_is_registered_before_it_is_made() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, _, _) = serve(b, d.path());
        hello(b, &mut s);
        out.take();
        let root = d.path().join("root");
        // the register file is a folder now: it cannot be read or written
        drop(eitri::fs::remove_file(
            b,
            root.join(crate::sync::register::FILE),
        ));
        eitri::fs::create_dir_all(b, root.join(crate::sync::register::FILE)).unwrap();
        s.handle(
            b,
            Frame::Job {
                r: jr(),
                spec: Box::new(crate::serve::tests_spec()),
                priority: forseti::Priority::P3,
                expected: None,
                input_key: String::new(),
                head: None,
                est: Default::default(),
            },
        );
        let sent = out.take();
        assert!(
            sent.iter().any(|f| matches!(f, Frame::Refuse { .. })),
            "an offer was admitted with no register entry: {sent:?}"
        );
        assert!(
            !eitri::fs::present(b, root.join("jobs").join("j1.1")),
            "a folder was made before its entry"
        );
    })
    .unwrap();
}

/// [D] (P6) A follower (a scratch view of share `compiled`) waits, naming the output (`MergeWaiting`), while a folder of its
/// share holds a good closed layer whose merge is owed and a writer waits for that merge: no view stacks on the layer then
/// (writers first, P6 B), and the folder without the layer is not the build it follows (the settle's end reads the offers
/// again).
#[test]
fn a_follower_waits_with_merge_waiting_while_a_writer_waits_for_its_shares_merge() {
    saman::entry(|b| {
        use crate::sync::outputs::{Pool, key_of};
        use forseti::disk::folder::{Event as Ev, Owner};
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, _, _) = serve(b, d.path());
        let root = d.path().join("root");
        let decl = forseti::OutputDecl {
            name: "target".into(),
            path: "target".into(),
            point: forseti::Point::Env("OUT_DIR".into()),
            mtime: true,
            reuse: forseti::Reuse::Always,
            trim: forseti::TrimDecl::default(),
        };
        let mut build = super::super::tests_spec();
        build.derived.outputs = vec![decl.clone()];
        build.derived.outputs_share = "compiled".into();
        let mut follower = build.clone();
        follower.name = "suite".into();
        follower.derived.outputs_mode = forseti::OutputsMode::Scratch;
        // the build stage's folder, built and settled, then a layer of a build that closed well: its merge is owed
        let mut pool = Pool::open(b, &root, 6).unwrap();
        let l = pool
            .borrow_all(
                b,
                &[(key_of(&build, &decl, &[]), decl.clone())],
                d.path(),
                ("w", &build.name, "compiled"),
                &[],
            )
            .unwrap()
            .remove(0);
        let id = l.id.clone();
        pool.release_with(b, l, "w", &[], None).unwrap();
        pool.settle_writable(b);
        // the layer's events after the hello: the hello settles what a restart left (it would merge an owed layer) and
        // forgets a waiting writer
        hello(b, &mut s);
        let mut reg = crate::sync::register::Register::open(b, &root).unwrap();
        let owner = Owner {
            stage: build.name.clone(),
            share: "compiled".into(),
            worktree: "w".into(),
        };
        reg.folder_event(b, &id, None, |_| Ev::LayerOpen {
            id: "l1".into(),
            owner,
            over: None,
        })
        .unwrap();
        reg.folder_event(b, &id, None, |_| Ev::LayerClose {
            id: "l1".into(),
            source: None,
            good: true,
        })
        .unwrap();
        reg.folder_event(b, &id, None, |_| Ev::WriterWaits).unwrap();
        drop(reg);
        out.take();
        s.handle(
            b,
            Frame::Job {
                r: jr(),
                est: crate::serve::warm_est(follower.mem_mib.min),
                spec: Box::new(follower),
                priority: forseti::Priority::P3,
                expected: None,
                input_key: String::new(),
                head: None,
            },
        );
        let frames = out.take();
        assert!(
            matches!(
                frames.first(),
                Some(Frame::Refuse { reason: Some(forseti::WaitReason::MergeWaiting { output }), .. })
                    if output == "target"
            ),
            "{frames:?}"
        );
    })
    .unwrap();
}

/// [D] (desktop, 2026-12-21: two `nextest` jobs built cold while the only folder of their share settled) A job whose
/// share's only folder owes its walk is refused with `MergeWaiting`, not started in an empty folder. The settle's end
/// says `outputs-free` to the hub (the event that gives the job back, no timer), and the job's next offer is not refused
/// for its output.
#[test]
fn a_job_waits_for_its_shares_folder_that_settles_and_the_settles_end_says_so() {
    saman::entry(|b| {
        use crate::sync::outputs::{Pool, key_of};
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, _, _) = serve(b, d.path());
        let (tx, rx) = mpsc::channel();
        s.events = Some(tx);
        let root = d.path().join("root");
        let decl = forseti::OutputDecl {
            name: "target".into(),
            path: "target".into(),
            point: forseti::Point::Env("OUT_DIR".into()),
            mtime: true,
            reuse: forseti::Reuse::Always,
            trim: forseti::TrimDecl::default(),
        };
        let mut build = super::super::tests_spec();
        build.derived.outputs = vec![decl.clone()];
        build.derived.outputs_share = "compiled".into();
        let mut suite = build.clone();
        suite.name = "suite".into();
        // the build stage's folder, released: its walk is owed after the hello (the hello settles what a restart left)
        let mut pool = Pool::open(b, &root, 6).unwrap();
        let l = pool
            .borrow_all(
                b,
                &[(key_of(&build, &decl, &[]), decl.clone())],
                d.path(),
                ("w", &build.name, "compiled"),
                &[],
            )
            .unwrap()
            .remove(0);
        let id = l.id.clone();
        pool.release_with(b, l, "w", &[], None).unwrap();
        hello(b, &mut s);
        pool.owe_writable(b, &id).unwrap();
        out.take();
        let offer = |spec: &forseti::JobSpec| Frame::Job {
            r: jr(),
            est: crate::serve::warm_est(spec.mem_mib.min),
            spec: Box::new(spec.clone()),
            priority: forseti::Priority::P3,
            expected: None,
            input_key: String::new(),
            head: None,
        };
        s.handle(b, offer(&suite));
        let frames = out.take();
        assert!(
            matches!(
                frames.first(),
                Some(Frame::Refuse { reason: Some(forseti::WaitReason::MergeWaiting { output }), .. })
                    if output == "target"
            ),
            "the job waits for the folder: {frames:?}"
        );
        assert!(s.settle_folders(b) == Next::Go);
        let mut sent = vec![];
        while !sent.iter().any(|f| matches!(f, Frame::OutputsFree { .. })) {
            match saman::recv_timeout(b, &rx, Duration::from_secs(10)) {
                Ok(Event::Done(id, done)) => {
                    assert!(s.call_done(b, id, done) == Next::Go);
                }
                Ok(_) => {}
                Err(_) => panic!("no outputs-free after the settle: {sent:?}"),
            }
            sent.extend(out.take());
        }
        assert!(
            sent.iter()
                .any(|f| matches!(f, Frame::OutputsFree { folders } if *folders >= 1)),
            "{sent:?}"
        );
        s.handle(b, offer(&suite));
        let sent = answers(b, &mut s, &out, &rx, 1);
        assert!(
            !sent.iter().any(|f| matches!(
                f,
                Frame::Refuse {
                    reason: Some(
                        forseti::WaitReason::MergeWaiting { .. }
                            | forseti::WaitReason::OutputBusy { .. }
                    ),
                    ..
                }
            )),
            "the folder is free: {sent:?}"
        );
    })
    .unwrap();
}
