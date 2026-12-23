//! A job that must wait for an output folder waits in the hub, never in the runner (docs/develop/sleipnir.md, "The output
//! pool"): the runner gives it back with `refuse` after its `admit`, and says `outputs-free` when the folder can be used.
//! And the folder of a scratch lease that `job-exec` still held at the job's end goes when it lets go.
//!
//! test-pattern: [D] `serve` driven by hand over the fake platform; a folder's state is set by its record's events, and the
//! lock that the test takes stands for job-exec's.

use super::*;
use crate::sync::outputs::{MARK, Pool, hold_for_job, key_of};
use forseti::WaitReason;
use forseti::disk::folder::{Event as Ev, Owner};

/// The stage `build` of share `compiled`, and a stage `suite` of that share whose leases are of MODE.
fn stages(mode: forseti::OutputsMode) -> (forseti::JobSpec, forseti::JobSpec) {
    let mut build = spec_with_target();
    build.derived.outputs_share = "compiled".into();
    let mut suite = build.clone();
    suite.name = "suite".into();
    suite.derived.outputs_mode = mode;
    (build, suite)
}

/// A folder that BUILD filled at the tree of the test's jobs, free and with its walk done. Its id.
fn built(b: &saman::Blocking, root: &Path, src: &Path, build: &forseti::JobSpec) -> String {
    let decl = build.derived.outputs[0].clone();
    let mut pool = Pool::open(b, root, 6).unwrap();
    let l = pool
        .borrow_all(
            b,
            &[(key_of(build, &decl, &[]), decl)],
            src,
            ("w", &build.name, "compiled"),
            &[],
        )
        .unwrap()
        .remove(0);
    let id = l.id.clone();
    eitri::fs::write(b, l.path.join("built"), b"1").unwrap();
    pool.release_with(b, l, "w", &[], None).unwrap();
    pool.settle_writable(b);
    id
}

fn offer(b: &saman::Blocking, s: &mut Serve<Out>, spec: &forseti::JobSpec) {
    s.handle(
        b,
        Frame::Job {
            r: jr(),
            spec: Box::new(spec.clone()),
            priority: forseti::Priority::P3,
            expected: None,
            input_key: String::new(),
            head: None,
            est: Default::default(),
        },
    );
}

fn start(b: &saman::Blocking, s: &mut Serve<Out>) {
    s.handle(
        b,
        Frame::Start {
            r: jr(),
            image: Some(TESTS_IMAGE.into()),
            env: vec![],
            net_hosts: vec![],
            net: vec![],
            pins: vec![],
            parser: String::new(),
        },
    );
}

/// The folders that a `refuse` in FRAMES says the job waits for.
fn refused_for(frames: &[Frame]) -> Vec<String> {
    frames
        .iter()
        .find_map(|f| match f {
            Frame::Refuse {
                reason: Some(WaitReason::MergeWaiting { folders, .. }),
                ..
            } => Some(folders.clone()),
            _ => None,
        })
        .unwrap_or_default()
}

/// The folders that FRAMES say are free.
fn free_in(frames: &[Frame]) -> Vec<String> {
    frames
        .iter()
        .filter_map(|f| match f {
            Frame::OutputsFree { folders } => Some(folders.clone()),
            _ => None,
        })
        .flatten()
        .collect()
}

/// [D] (the shards of the c56 and c57 gates, 2026-12-22: 701 crates compiled again) A job of the build's share is admitted,
/// then the merge of the build's folder starts, then the job starts: both kinds of lease are given back with
/// `merge-waiting`. Nothing of the job stays here: no empty folder, no attempt folder, no room.
#[test]
fn a_job_whose_folder_merges_after_its_admission_is_given_back() {
    saman::entry(|b| {
        for mode in [forseti::OutputsMode::Keep, forseti::OutputsMode::Scratch] {
            let d = tempfile::tempdir().unwrap();
            let (mut s, out, calls, _) = serve(b, d.path());
            let root = d.path().join("root");
            let (build, suite) = stages(mode);
            let id = built(b, &root, d.path(), &build);
            hello(b, &mut s);
            out.take();
            offer(b, &mut s, &suite);
            let frames = out.take();
            assert!(
                matches!(frames.first(), Some(Frame::Admit { .. })),
                "{mode:?}: {frames:?}"
            );
            // the build's next layer closes well and its merge starts, between the admission and the borrow
            let owner = Owner {
                stage: build.name.clone(),
                share: "compiled".into(),
                worktree: "w".into(),
            };
            let mut reg = Register::open(b, &root).unwrap();
            let source = reg
                .folder(&id)
                .and_then(|f| f.content.source().map(str::to_string));
            for e in [
                Ev::LayerOpen {
                    id: "l1".into(),
                    owner,
                    over: None,
                },
                Ev::LayerClose {
                    id: "l1".into(),
                    source,
                    good: true,
                    entries: 0,
                },
                Ev::MergeBegin { id: "l1".into() },
            ] {
                reg.folder_event(b, &id, None, |_| e).unwrap();
            }
            drop(reg);
            start(b, &mut s);
            let frames = out.take();
            assert_eq!(refused_for(&frames), [id], "{mode:?}: {frames:?}");
            assert!(
                saman::lock(&calls).launched.is_empty(),
                "{mode:?}: it is not launched"
            );
            assert!(s.live.is_empty(), "{mode:?}: it holds no room");
            assert!(
                !eitri::fs::present(b, attempts::dir(&root, "j1", 1)),
                "{mode:?}: its folder is gone, as its next offer has the same number"
            );
        }
    })
    .unwrap();
}

/// [D] The folder that a job waits for comes free before its `refuse` goes: the runner still says so after the `refuse`, or
/// the hub would hold the job for an event that is past.
#[test]
fn a_folder_that_came_free_before_the_refusal_is_said_after_it() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, _calls, _) = serve(b, d.path());
        let root = d.path().join("root");
        let (build, suite) = stages(forseti::OutputsMode::Keep);
        let id = built(b, &root, d.path(), &build);
        hello(b, &mut s);
        out.take();
        offer(b, &mut s, &suite);
        out.take();
        let mut pool = Pool::open(b, &root, 6).unwrap();
        pool.owe_writable(b, &id).unwrap();
        start(b, &mut s);
        assert_eq!(refused_for(&out.take()), std::slice::from_ref(&id));
        // the walk ends, and not by the look that the give-back owes: that look finds nothing to walk
        pool.settle_writable(b);
        drop(pool);
        assert!(s.settle_due, "a give-back owes one look");
        assert!(s.settle_folders(b) == Next::Go);
        assert_eq!(free_in(&out.take()), [id], "the folder is said free");
        s.settle_due = true;
        assert!(s.settle_folders(b) == Next::Go);
        assert!(free_in(&out.take()).is_empty(), "said one time only");
    })
    .unwrap();
}

/// The loop's events by hand (each followed by the pump and an owed settle, as a tick does) until DONE; ten seconds with no
/// event, or 500 events, fail the test with WHAT.
fn drive(
    b: &saman::Blocking,
    s: &mut Serve<Out>,
    rx: &mpsc::Receiver<Event>,
    what: &str,
    done: impl Fn(&Serve<Out>) -> bool,
) {
    let mut events = 0;
    while !done(s) {
        events += 1;
        assert!(events < 500, "500 events: {what}");
        match saman::recv_timeout(b, rx, Duration::from_secs(10)) {
            Ok(Event::Done(id, end)) => assert!(s.call_done(b, id, end) == Next::Go),
            Ok(Event::Cleaned) => s.cleaned(b),
            Ok(Event::OutputLet(id)) => s.output_let(&id),
            Ok(_) => {}
            Err(_) => panic!("no event for ten seconds: {what}"),
        }
        // a loop with no folder watch paces its passes by a clock: here each event is followed by one
        s.last_pump = None;
        assert!(s.pump(b, true) == Next::Go);
        if s.settle_due {
            assert!(s.settle_folders(b) == Next::Go);
        }
    }
}

/// [D] (the desktop, 2026-12-21 and 22: 26 "a scratch folder stays" lines; two folders of 17 and 23 GB stayed until the disk
/// guard) At the end of a job `job-exec` still holds the folder of its scratch lease, so its removal is refused. When the
/// holder goes, the kernel gives the lock and the folder goes: no restart, no timer.
#[test]
fn a_scratch_folder_that_the_job_still_holds_at_its_end_goes_when_it_lets_go() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, _calls, up) = serve(b, d.path());
        let root = d.path().join("root");
        let (_, suite) = stages(forseti::OutputsMode::Scratch);
        hello(b, &mut s);
        out.take();
        // no folder of its share is there: the scratch gets a new folder of its own
        offer_and_start(b, &mut s, &out, &suite);
        let k = ("j1".to_string(), 1);
        let folder = {
            let lent = s.live[&k].pool.as_ref().expect("a lease");
            lent.leases[0].path.parent().unwrap().to_path_buf()
        };
        assert!(eitri::fs::present(b, folder.join(MARK)));
        let dir = attempts::dir(&root, "j1", 1);
        let job = hold_for_job(b, &dir).unwrap();
        let (tx, rx) = mpsc::channel();
        s.events = Some(tx);
        eitri::replace_file(b, &dir.join(RESULT), br#"{"verdict":"Pass"}"#).unwrap();
        saman::lock(&up).clear();
        assert!(s.pump(b, true) == Next::Go);
        drive(b, &mut s, &rx, "the job's end", |s| {
            !s.live.contains_key(&k) && !s.settle_due && !s.running("settle")
        });
        assert!(
            eitri::fs::present(b, &folder),
            "job-exec holds the folder: it stays"
        );
        drop(job);
        drive(b, &mut s, &rx, "the scratch folder stays", |_| {
            !eitri::fs::present(b, &folder)
        });
    })
    .unwrap();
}

/// [D] The start call of an attempt that is given back does not remove its files (a checkout is thousands of them, and the
/// call holds a thread of the starts): one rename frees the name, and the files go later, on the guard's class or at the
/// runner's next start. An attempt that took the name again loses nothing.
#[test]
fn the_folder_of_a_given_back_attempt_moves_at_once_and_its_files_go_later() {
    saman::entry(|b| {
        for restarts in [false, true] {
            let d = tempfile::tempdir().unwrap();
            let (mut s, out, _calls, _) = serve(b, d.path());
            let root = d.path().join("root");
            let (_, suite) = stages(forseti::OutputsMode::Keep);
            hello(b, &mut s);
            out.take();
            offer(b, &mut s, &suite);
            let dir = attempts::dir(&root, "j1", 1);
            let meta = s.live[&("j1".to_string(), 1)].meta.clone();
            eitri::fs::create_dir_all(b, dir.join("tree")).unwrap();
            eitri::fs::write(b, dir.join("tree/source.rs"), b"1").unwrap();
            // the attempts' files that are in the trash
            let trashed = || {
                eitri::fs::read_dir(b, root.join("trash")).map_or(0, |all| {
                    all.flatten()
                        .filter(|t| eitri::fs::present(b, t.path().join("tree/source.rs")))
                        .count()
                })
            };
            let ctx = s.ctx();
            ctx.drop_given_back(b, &dir, &meta);
            assert!(!eitri::fs::present(b, &dir), "the name is free");
            assert_eq!(trashed(), 1, "the start call removed no file");
            // the job is offered again with the same attempt number
            ctx.register_job(b, &dir, &suite).unwrap();
            eitri::fs::create_dir_all(b, &dir).unwrap();
            eitri::fs::write(b, dir.join("again"), b"1").unwrap();
            if restarts {
                crate::sync::guard::restart(b, &mut Register::open(b, &root).unwrap());
                assert_eq!(trashed(), 1, "the start waits for no removal");
            }
            // a look's end, also the one that each hello starts
            ctx.remove_gone(b);
            assert_eq!(trashed(), 0, "the files went (a restart: {restarts})");
            assert!(eitri::fs::present(b, dir.join("again")));
            let jobs: Vec<String> = Register::open(b, &root)
                .unwrap()
                .items()
                .into_iter()
                .filter(|i| i.kind == ItemKind::JobFolder)
                .map(|i| i.id)
                .collect();
            assert_eq!(
                jobs,
                ["jobs/j1.1"],
                "the register holds the new folder only"
            );
        }
    })
    .unwrap();
}

/// [D] A refusal with `output-busy` ends at the hub with the next end of an attempt here. When the last one ended between the
/// choice and the refusal, no such end comes: the runner says after the refusal that nothing holds a folder. While another
/// attempt lives, its end is the event, and the runner says nothing (or the job would come back at the speed of the link).
#[test]
fn a_busy_refusal_with_no_other_attempt_here_says_that_nothing_holds_a_folder() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, _calls, _) = serve(b, d.path());
        let (_, suite) = stages(forseti::OutputsMode::Keep);
        hello(b, &mut s);
        out.take();
        let other = JobRef {
            job: "j2".into(),
            ..jr()
        };
        for r in [jr(), other.clone()] {
            s.handle(
                b,
                Frame::Job {
                    r,
                    spec: Box::new(suite.clone()),
                    priority: forseti::Priority::P3,
                    expected: None,
                    input_key: String::new(),
                    head: None,
                    est: Default::default(),
                },
            );
        }
        assert_eq!(s.live.len(), 2);
        out.take();
        let busy = || WaitReason::OutputBusy {
            output: "target".into(),
        };
        let ends = |frames: &[Frame]| -> Vec<usize> {
            frames
                .iter()
                .enumerate()
                .filter(|(_, f)| matches!(f, Frame::OutputsFree { folders } if folders.is_empty()))
                .map(|(i, _)| i)
                .collect()
        };
        let at = s.ends;
        assert!(s.give_back(&other, busy(), None, at) == Next::Go);
        assert!(ends(&out.take()).is_empty(), "j1 lives: its end is said");
        assert!(s.give_back(&jr(), busy(), None, at) == Next::Go);
        let frames = out.take();
        let refused = frames
            .iter()
            .position(|f| matches!(f, Frame::Refuse { .. }))
            .expect("a refusal");
        assert_eq!(ends(&frames), [refused + 1], "after the refusal, once");
    })
    .unwrap();
}

/// [D] (manager, 2026-12-23) The job that held the folder ended between the choice and the refusal, and an unrelated long job
/// lives: the end that the hub would wait for is past, so the runner says it after the refusal, and the job does not wait for
/// the long one.
#[test]
fn a_busy_refusal_after_an_attempts_end_says_that_the_end_is_past() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, _calls, up) = serve(b, d.path());
        let root = d.path().join("root");
        let (_, suite) = stages(forseti::OutputsMode::Keep);
        hello(b, &mut s);
        out.take();
        offer_and_start(b, &mut s, &out, &suite);
        let refused = JobRef {
            job: "j2".into(),
            ..jr()
        };
        let long = JobRef {
            job: "j3".into(),
            ..jr()
        };
        let admit = |s: &mut Serve<Out>, r: &JobRef| {
            s.handle(
                b,
                Frame::Job {
                    r: r.clone(),
                    spec: Box::new(suite.clone()),
                    priority: forseti::Priority::P3,
                    expected: None,
                    input_key: String::new(),
                    head: None,
                    est: Default::default(),
                },
            );
        };
        admit(&mut s, &refused);
        // the refused job's start reads the pool here; then the holder ends
        let chosen = s.ends;
        let result = attempts::dir(&root, "j1", 1).join(RESULT);
        eitri::replace_file(b, &result, br#"{"verdict":"Pass"}"#).unwrap();
        saman::lock(&up).clear();
        let holder = ("j1".to_string(), 1);
        for _ in 0..50 {
            s.last_pump = None;
            assert!(s.pump(b, true) == Next::Go);
        }
        assert!(!s.live.contains_key(&holder), "the holder ended");
        admit(&mut s, &long);
        assert_eq!(s.live.len(), 2, "the refused job and the long one");
        out.take();
        let busy = WaitReason::OutputBusy {
            output: "target".into(),
        };
        assert!(s.give_back(&refused, busy, None, chosen) == Next::Go);
        let last = out.take().pop();
        assert!(
            matches!(&last, Some(Frame::OutputsFree { folders }) if folders.is_empty()),
            "the end is past, and nothing says so: {last:?}"
        );
    })
    .unwrap();
}

/// [D] A job waits for the build of its own tree, whose folder is free on record but still held by the build's `job-exec`.
/// Nothing else happens on the runner: the end of that process alone says that the folder is free.
#[test]
fn a_folder_that_a_job_still_holds_is_said_free_when_it_lets_go() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, _calls, _) = serve(b, d.path());
        let root = d.path().join("root");
        let (build, suite) = stages(forseti::OutputsMode::Keep);
        let id = built(b, &root, d.path(), &build);
        let folder = root.join("pool").join(id.strip_prefix("output:").unwrap());
        let job = eitri::open_lock(b, &folder.join("hold"), 0o600).unwrap();
        rustix::fs::flock(&job, rustix::fs::FlockOperation::LockShared).unwrap();
        hello(b, &mut s);
        out.take();
        offer(b, &mut s, &suite);
        out.take();
        start(b, &mut s);
        assert_eq!(refused_for(&out.take()), std::slice::from_ref(&id));
        let (tx, rx) = mpsc::channel();
        s.events = Some(tx);
        s.settle_due = true;
        assert!(s.settle_folders(b) == Next::Go);
        drive(b, &mut s, &rx, "the look", |s| {
            !s.settle_due && !s.running("settle")
        });
        assert!(free_in(&out.take()).is_empty(), "the job holds the folder");
        drop(job);
        drive(b, &mut s, &rx, "no word that the folder is free", |_| {
            free_in(&out.take()) == std::slice::from_ref(&id)
        });
    })
    .unwrap();
}

/// [D] The same with a folder that owes its walk: the walk of the build's files leaves a folder that `job-exec` still holds.
/// Nothing else happens on the runner: the end of that process alone starts the walk, and the folder is said free.
#[test]
fn a_folder_whose_walk_met_a_live_job_is_said_free_when_the_job_lets_go() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, _calls, _) = serve(b, d.path());
        let root = d.path().join("root");
        let (build, suite) = stages(forseti::OutputsMode::Keep);
        let id = built(b, &root, d.path(), &build);
        let folder = root.join("pool").join(id.strip_prefix("output:").unwrap());
        let job = eitri::open_lock(b, &folder.join("hold"), 0o600).unwrap();
        rustix::fs::flock(&job, rustix::fs::FlockOperation::LockShared).unwrap();
        hello(b, &mut s);
        out.take();
        let pool = Pool::open(b, &root, 6).unwrap();
        pool.owe_writable(b, &id).unwrap();
        drop(pool);
        offer(b, &mut s, &suite);
        start(b, &mut s);
        assert_eq!(refused_for(&out.take()), std::slice::from_ref(&id));
        let (tx, rx) = mpsc::channel();
        s.events = Some(tx);
        s.settle_due = true;
        assert!(s.settle_folders(b) == Next::Go);
        drive(b, &mut s, &rx, "the look", |s| {
            !s.settle_due && !s.running("settle")
        });
        assert!(free_in(&out.take()).is_empty(), "the job holds the folder");
        drop(job);
        drive(b, &mut s, &rx, "no word that the folder is free", |_| {
            free_in(&out.take()) == std::slice::from_ref(&id)
        });
    })
    .unwrap();
}

/// [D] (a runner that starts again and does not take a lease up) The folder's build waits for its merge, and a layer beside it
/// is open with no lease here: its `job-exec` still holds the layer's lock. The end of that process closes the layer, the
/// merge runs, and the job that waits hears that the folder is free. No other event comes.
#[test]
fn a_layer_with_no_lease_here_ends_when_its_job_lets_go() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, _calls, _) = serve(b, d.path());
        let root = d.path().join("root");
        let (build, suite) = stages(forseti::OutputsMode::Keep);
        let id = built(b, &root, d.path(), &build);
        let folder = root.join("pool").join(id.strip_prefix("output:").unwrap());
        hello(b, &mut s);
        out.take();
        for l in ["l1", "l2"] {
            for sub in ["upper", "work"] {
                eitri::fs::create_dir_all(b, folder.join("layers").join(l).join(sub)).unwrap();
            }
        }
        let job = eitri::open_lock(b, &folder.join("layers/l2/lock"), 0o600).unwrap();
        rustix::fs::flock(&job, rustix::fs::FlockOperation::LockShared).unwrap();
        let mut reg = Register::open(b, &root).unwrap();
        let source = reg
            .folder(&id)
            .and_then(|f| f.content.source().map(str::to_string));
        let open = |l: &str| Ev::LayerOpen {
            id: l.into(),
            owner: Owner {
                stage: build.name.clone(),
                share: "compiled".into(),
                worktree: "w".into(),
            },
            over: None,
        };
        let close = Ev::LayerClose {
            id: "l1".into(),
            source,
            good: true,
            entries: 0,
        };
        for e in [open("l1"), open("l2"), close] {
            reg.folder_event(b, &id, None, |_| e).unwrap();
        }
        drop(reg);
        offer(b, &mut s, &suite);
        start(b, &mut s);
        assert_eq!(refused_for(&out.take()), std::slice::from_ref(&id));
        let (tx, rx) = mpsc::channel();
        s.events = Some(tx);
        // the hub's word for the refusal: a job waits for this folder's merge
        s.handle(
            b,
            Frame::Demand {
                folders: vec![forseti::settle::Demand {
                    folder: id.clone(),
                    priority: forseti::Priority::P3,
                    dependents: 0,
                    waiting: 1,
                }],
            },
        );
        drive(b, &mut s, &rx, "the look", |s| {
            !s.settle_due && !s.running("settle")
        });
        let open = |b: &saman::Blocking| {
            Register::open(b, &root)
                .unwrap()
                .folder(&id)
                .is_some_and(|f| f.layer_open())
        };
        assert!(open(b), "the job holds its layer");
        drop(job);
        drive(b, &mut s, &rx, "no word that the folder is free", |_| {
            free_in(&out.take()) == std::slice::from_ref(&id)
        });
        assert!(!open(b));
    })
    .unwrap();
}

/// [D] The walk of a folder meets a file error (its lock cannot be opened; a full disk is another). No event says that a disk
/// works again: one deadline starts the next look, and the hub hears the error for the job that waits. An idle runner with no
/// such error has no deadline, before it and after it.
#[test]
fn a_walk_that_met_a_file_error_is_tried_again_at_one_deadline() {
    saman::entry(|b| {
        let clock = stund::Manual::default();
        clock.advance(Duration::from_secs(3600));
        let _clock = clock.on_this_thread();
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, _calls, _) = serve(b, d.path());
        let root = d.path().join("root");
        let (build, suite) = stages(forseti::OutputsMode::Keep);
        let id = built(b, &root, d.path(), &build);
        let hold = root
            .join("pool")
            .join(id.strip_prefix("output:").unwrap())
            .join("hold");
        hello(b, &mut s);
        out.take();
        assert!(s.look_again.is_none(), "no error: no deadline");
        let pool = Pool::open(b, &root, 6).unwrap();
        pool.owe_writable(b, &id).unwrap();
        drop(pool);
        // a folder in the place of the lock file: it cannot be opened as one
        eitri::fs::remove_file(b, &hold).unwrap();
        eitri::fs::create_dir(b, &hold).unwrap();
        offer(b, &mut s, &suite);
        start(b, &mut s);
        assert_eq!(refused_for(&out.take()), std::slice::from_ref(&id));
        assert!(s.settle_folders(b) == Next::Go);
        let first = s.look_again;
        assert!(first.is_some(), "nothing starts the next look");
        assert!(s.next_wait() <= Duration::from_secs(60));
        let said = out.take().into_iter().rev().find_map(|f| match f {
            Frame::Settle { folders } => folders.into_iter().find(|w| w.folder == id),
            _ => None,
        });
        assert_eq!(
            said.map(|w| (w.action, w.reason)),
            Some(("wait".to_string(), "file-error".to_string())),
            "the hub hears why the job waits"
        );
        // another look before the deadline that meets the error too: still the one deadline
        clock.advance(Duration::from_secs(20));
        assert!(s.settle_folders(b) == Next::Go);
        assert_eq!(s.look_again, first);
        eitri::fs::remove_dir(b, &hold).unwrap();
        out.take();
        clock.advance(Duration::from_secs(40));
        s.last_frame = stund::Instant::now();
        assert!(s.tick(b) == Next::Go);
        assert_eq!(free_in(&out.take()), [id], "the look after the deadline");
        assert!(s.look_again.is_none(), "a good look ends the deadline");
    })
    .unwrap();
}

/// A good layer of a job of BUILD closed over folder ID: its merge is owed. BEGUN: the merge has begun on record.
fn layer_closed(b: &saman::Blocking, root: &Path, id: &str, build: &forseti::JobSpec, begun: bool) {
    let upper = root
        .join("pool")
        .join(id.strip_prefix("output:").unwrap())
        .join("layers/l1/upper");
    eitri::fs::create_dir_all(b, &upper).unwrap();
    eitri::fs::write(b, upper.join("new"), b"2").unwrap();
    let owner = Owner {
        stage: build.name.clone(),
        share: "compiled".into(),
        worktree: "w".into(),
    };
    let mut reg = Register::open(b, root).unwrap();
    let source = reg
        .folder(id)
        .and_then(|f| f.content.source().map(str::to_string));
    let begin = begun.then(|| Ev::MergeBegin { id: "l1".into() });
    for e in [
        Ev::LayerOpen {
            id: "l1".into(),
            owner,
            over: None,
        },
        Ev::LayerClose {
            id: "l1".into(),
            source,
            good: true,
            entries: 1,
        },
    ]
    .into_iter()
    .chain(begin)
    {
        reg.folder_event(b, id, None, |_| e).unwrap();
    }
}

/// The deferred calls that wait run, oldest first, with the calls that their ends make: their labels. It stops at 40.
fn run_calls(b: &saman::Blocking, s: &mut Serve<Out>) -> Vec<&'static str> {
    let mut ran = vec![];
    while ran.len() < 40
        && let Some((id, label, _)) = s.calls.pending().into_iter().next()
    {
        let (_, work) = s.calls.take_deferred(id, true).unwrap();
        let done = work(b);
        assert!(s.call_done(b, id, Ok(done)) == Next::Go);
        ran.push(label);
    }
    ran
}

fn merges(ran: &[&str]) -> usize {
    ran.iter().filter(|l| **l == "merge").count()
}

/// [D] (the look design, D) A merge whose begin or end cannot be recorded was tried again at once, for as long as the error
/// lasted. It waits for the runner's one deadline, whatever happens in between; the hub hears the error, and a job that needs
/// the folder waits for it. The try after the deadline ends the merge, and the folder is said free.
#[test]
fn a_merge_that_cannot_be_recorded_is_tried_again_at_one_deadline() {
    saman::entry(|b| {
        for begun in [false, true] {
            let clock = stund::Manual::default();
            clock.advance(Duration::from_secs(3600));
            let _clock = clock.on_this_thread();
            let d = tempfile::tempdir().unwrap();
            let (mut s, out, _calls, _) = serve(b, d.path());
            let root = d.path().join("root");
            let (build, suite) = stages(forseti::OutputsMode::Keep);
            let id = built(b, &root, d.path(), &build);
            hello(b, &mut s);
            layer_closed(b, &root, &id, &build, begun);
            // a folder in the place of the register's lock file: nothing can be recorded
            let lock = root.join("register.lock");
            eitri::fs::remove_file(b, &lock).unwrap();
            eitri::fs::create_dir(b, &lock).unwrap();
            out.take();
            s.calls.defer();
            assert!(s.settle_folders(b) == Next::Go);
            let ran = run_calls(b, &mut s);
            assert_eq!(merges(&ran), 1, "begun {begun}: one try: {ran:?}");
            let first = s.look_again;
            assert!(
                first.is_some(),
                "begun {begun}: nothing starts the next try"
            );
            assert!(s.next_wait() <= Duration::from_secs(60));
            let said = out.take().into_iter().rev().find_map(|f| match f {
                Frame::Settle { folders } => folders.into_iter().find(|w| w.folder == id),
                _ => None,
            });
            assert_eq!(
                said.map(|w| (w.action, w.reason)),
                Some(("wait".to_string(), "file-error".to_string())),
                "begun {begun}: the hub hears why a job waits"
            );
            // the error ends and other looks come: the folder still waits for the deadline, and a job for the folder
            clock.advance(Duration::from_secs(20));
            eitri::fs::remove_dir(b, &lock).unwrap();
            offer(b, &mut s, &suite);
            start(b, &mut s);
            let mut ran = run_calls(b, &mut s);
            assert!(s.settle_folders(b) == Next::Go);
            ran.extend(run_calls(b, &mut s));
            assert_eq!(merges(&ran), 0, "begun {begun}: {ran:?}");
            assert_eq!(s.look_again, first, "begun {begun}: still the one deadline");
            assert_eq!(
                refused_for(&out.take()),
                std::slice::from_ref(&id),
                "begun {begun}: the job waits for the folder"
            );
            clock.advance(Duration::from_secs(40));
            s.last_frame = stund::Instant::now();
            assert!(s.tick(b) == Next::Go);
            let ran = run_calls(b, &mut s);
            assert_eq!(merges(&ran), 1, "begun {begun}: the try: {ran:?}");
            assert_eq!(free_in(&out.take()), std::slice::from_ref(&id));
            assert!(
                s.look_again.is_none(),
                "begun {begun}: no error, no deadline"
            );
            let data = root
                .join("pool")
                .join(id.strip_prefix("output:").unwrap())
                .join("data");
            for (file, text) in [("built", "1"), ("new", "2")] {
                let got = eitri::fs::read_to_string(b, data.join(file)).unwrap();
                assert_eq!(got, text, "begun {begun}: {file}");
            }
        }
    })
    .unwrap();
}

/// [D] (the look design, D) A merge call that its class refuses never ran: the next look waits for a call's end, or for the
/// deadline when no call runs. A look at once would ask the full class again and again.
#[test]
fn a_merge_that_its_class_refused_waits_for_an_event() {
    saman::entry(|b| {
        let clock = stund::Manual::default();
        clock.advance(Duration::from_secs(3600));
        let _clock = clock.on_this_thread();
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, _calls, _) = serve(b, d.path());
        let root = d.path().join("root");
        let (build, _) = stages(forseti::OutputsMode::Keep);
        let id = built(b, &root, d.path(), &build);
        hello(b, &mut s);
        layer_closed(b, &root, &id, &build, false);
        out.take();
        s.calls.defer();
        assert!(s.settle_folders(b) == Next::Go);
        let mut refused = 0;
        while refused < 40
            && let Some((call, label, _)) = s.calls.pending().into_iter().next()
        {
            let run = label != "merge";
            let (_, work) = s.calls.take_deferred(call, run).unwrap();
            let done = if run {
                Ok(work(b))
            } else {
                refused += 1;
                Err(villa::Error::unavailable("the class is full"))
            };
            assert!(s.call_done(b, call, done) == Next::Go);
        }
        assert_eq!(refused, 1, "the refused merge is not asked again at once");
        clock.advance(Duration::from_secs(60));
        s.last_frame = stund::Instant::now();
        assert!(s.tick(b) == Next::Go);
        let ran = run_calls(b, &mut s);
        assert_eq!(merges(&ran), 1, "{ran:?}");
    })
    .unwrap();
}

/// How a folder stands that a job of `suite` waits for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stands {
    /// Built and free.
    Built,
    /// The stage's own, free, and nothing says what is in it: its last job did not end well.
    OwnUnknown,
    /// It owes its walk.
    Walk,
    /// The end of its prune is not on record.
    Prune,
    /// A good layer waits for its merge.
    MergeOwed,
    /// Its merge has begun and is not ended.
    MergeBegun,
}

/// What keeps a look from the folder.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Trouble {
    None,
    /// The `job-exec` of an ended job holds the folder.
    Held,
    /// Its lock file cannot be opened.
    NoLock,
    /// Nothing can be recorded.
    NoRecord,
}

/// [D] (the look design, 1 and 2) A folder that a look leaves has the event that starts the next look for it, whatever kept the
/// look from it: the job that waits for the folder hears that it is free after that one event. An own folder with no known
/// content that `job-exec` still holds (E), and a prune whose end is not on record (F), are two of them.
#[test]
fn every_folder_that_a_look_leaves_has_its_event() {
    use Stands::*;
    let cases = [
        (Built, Trouble::Held),
        (OwnUnknown, Trouble::Held),
        (Walk, Trouble::None),
        (Walk, Trouble::Held),
        (Walk, Trouble::NoLock),
        (Walk, Trouble::NoRecord),
        (Prune, Trouble::None),
        (Prune, Trouble::Held),
        (Prune, Trouble::NoLock),
        (Prune, Trouble::NoRecord),
        (MergeOwed, Trouble::None),
        (MergeOwed, Trouble::NoRecord),
        (MergeBegun, Trouble::None),
        (MergeBegun, Trouble::NoRecord),
    ];
    saman::entry(|b| {
        let mut wrong = vec![];
        for (stands, trouble) in cases {
            if let Err(e) = left_and_freed(b, stands, trouble) {
                wrong.push(format!("{stands:?}, {trouble:?}: {e}"));
            }
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
    })
    .unwrap();
}

/// One case of [`every_folder_that_a_look_leaves_has_its_event`].
fn left_and_freed(b: &saman::Blocking, stands: Stands, trouble: Trouble) -> Result<(), String> {
    let clock = stund::Manual::default();
    clock.advance(Duration::from_secs(3600));
    let _clock = clock.on_this_thread();
    let d = tempfile::tempdir().unwrap();
    let (mut s, out, _calls, _) = serve(b, d.path());
    let root = d.path().join("root");
    let (build, suite) = stages(forseti::OutputsMode::Keep);
    let id = match stands {
        Stands::OwnUnknown => {
            let id = built(b, &root, d.path(), &suite);
            let mut reg = Register::open(b, &root).unwrap();
            reg.folder_event(b, &id, None, |_| Ev::SourceLost).unwrap();
            id
        }
        _ => built(b, &root, d.path(), &build),
    };
    // the hello's own look comes before the folder stands as the case says
    hello(b, &mut s);
    out.take();
    match stands {
        Stands::Built | Stands::OwnUnknown => {}
        Stands::Walk => Pool::open(b, &root, 6)
            .unwrap()
            .owe_writable(b, &id)
            .unwrap(),
        Stands::Prune => {
            let mut reg = Register::open(b, &root).unwrap();
            reg.folder_event(b, &id, None, |_| Ev::PruneBegin).unwrap();
        }
        Stands::MergeOwed => layer_closed(b, &root, &id, &build, false),
        Stands::MergeBegun => layer_closed(b, &root, &id, &build, true),
    }
    let folder = root.join("pool").join(id.strip_prefix("output:").unwrap());
    let (hold, lock) = (folder.join("hold"), root.join("register.lock"));
    let mut job = None;
    if trouble == Trouble::Held {
        let f = eitri::open_lock(b, &hold, 0o600).unwrap();
        rustix::fs::flock(&f, rustix::fs::FlockOperation::LockShared).unwrap();
        job = Some(f);
    }
    offer(b, &mut s, &suite);
    start(b, &mut s);
    let refused = refused_for(&out.take());
    if refused != std::slice::from_ref(&id) {
        return Err(format!("the refusal names {refused:?}"));
    }
    let (tx, rx) = mpsc::channel();
    s.events = Some(tx);
    s.calls.defer();
    // a folder in the place of a lock file: it cannot be opened as one
    let blocked = match trouble {
        Trouble::NoLock => Some(&hold),
        Trouble::NoRecord => Some(&lock),
        Trouble::None | Trouble::Held => None,
    };
    if let Some(at) = blocked {
        eitri::fs::remove_file(b, at).unwrap();
        eitri::fs::create_dir(b, at).unwrap();
    }
    assert!(s.settle_folders(b) == Next::Go);
    run_calls(b, &mut s);
    if s.settle_due {
        assert!(s.settle_folders(b) == Next::Go);
        run_calls(b, &mut s);
    }
    let said = free_in(&out.take());
    if trouble == Trouble::None {
        return if said == [id] {
            Ok(())
        } else {
            Err("no trouble, and it is not said free".to_string())
        };
    }
    if !said.is_empty() {
        return Err("it is said free too early".to_string());
    }
    // the trouble ends, and its one event comes
    if let Some(job) = job.take() {
        if s.output_waits.is_empty() {
            return Err("nothing waits for the process that holds it".to_string());
        }
        drop(job);
        while !s.output_waits.is_empty() {
            match saman::recv_timeout(b, &rx, Duration::from_secs(10)) {
                Ok(Event::OutputLet(lock)) => s.output_let(&lock),
                Ok(_) => {}
                Err(_) => return Err("the waiter says nothing".to_string()),
            }
        }
        assert!(s.settle_folders(b) == Next::Go);
    }
    if let Some(at) = blocked {
        if s.look_again.is_none() {
            return Err("no deadline for the next look".to_string());
        }
        eitri::fs::remove_dir(b, at).unwrap();
        clock.advance(Duration::from_secs(60));
        s.last_frame = stund::Instant::now();
        assert!(s.tick(b) == Next::Go);
    }
    settle_all(b, &mut s);
    if free_in(&out.take()) != [id] {
        return Err("it is not said free after the event".to_string());
    }
    if s.look_again.is_some() {
        return Err("a deadline with no error".to_string());
    }
    Ok(())
}

/// [D] (the look design, F) A prune whose end is not on record is over when no process holds the folder: the look records it as
/// interrupted, so no job reads the folder as a whole build.
#[test]
fn a_prune_that_is_not_ended_on_record_is_interrupted_by_the_look() {
    use forseti::disk::folder::{Content, Op, Phase, Why};
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, _out, _calls, _) = serve(b, d.path());
        let root = d.path().join("root");
        let (build, _) = stages(forseti::OutputsMode::Keep);
        let id = built(b, &root, d.path(), &build);
        let mut reg = Register::open(b, &root).unwrap();
        reg.folder_event(b, &id, None, |_| Ev::PruneBegin).unwrap();
        drop(reg);
        hello(b, &mut s);
        assert!(s.settle_folders(b) == Next::Go);
        let f = Register::open(b, &root).unwrap().folder(&id).unwrap();
        assert_eq!(
            (f.phase, f.content),
            (
                Phase::Free,
                Content::Unknown {
                    why: Why::Interrupted(Op::Prune)
                }
            )
        );
    })
    .unwrap();
}

/// A runner whose calls wait for the driver, on a disk that stays busy: a build's folder, and one of another share that a
/// look saw 30 s later. No sync covered them.
struct Uncovered {
    root: PathBuf,
    clock: stund::Manual,
    /// The older folder and the newer one.
    ids: [String; 2],
}

/// The disk is busy: the IO full share is far over the quiet band.
fn busy(s: &mut Serve<Out>) {
    let mut pressure = forseti::control::Pressure::default();
    pressure
        .pct
        .insert(forseti::control::Signal::IoFullSystem, 90.0);
    s.link.last = Some(super::super::control_link::Last {
        pressure,
        psi: true,
        ..Default::default()
    });
}

/// SECS pass on CLOCK and the loop takes a turn, on a busy disk.
fn turn(b: &saman::Blocking, s: &mut Serve<Out>, clock: &stund::Manual, secs: u64) {
    clock.advance(Duration::from_secs(secs));
    busy(s);
    s.last_frame = stund::Instant::now();
    assert!(s.tick(b) == Next::Go);
}

/// The calls that wait run, and those that the looks they owe make.
fn settle_all(b: &saman::Blocking, s: &mut Serve<Out>) -> Vec<&'static str> {
    let mut ran = run_calls(b, s);
    for _ in 0..5 {
        if s.settle_due {
            assert!(s.settle_folders(b) == Next::Go);
            ran.extend(run_calls(b, s));
        }
    }
    assert!(!s.settle_due, "the looks do not end: {ran:?}");
    ran
}

fn syncs(ran: &[&str]) -> usize {
    ran.iter().filter(|l| **l == "sync").count()
}

fn known_durable(b: &saman::Blocking, root: &Path, id: &str) -> bool {
    Register::open(b, root)
        .unwrap()
        .folder(id)
        .unwrap()
        .known_durable()
}

/// How long until the runner's look for a folder that waits too long for its sync, seconds.
fn sync_in(s: &Serve<Out>) -> Option<u64> {
    s.merges
        .sync_deadline()
        .map(|d| d.remaining(stund::Instant::now()).as_secs())
}

/// Two folders ([`Uncovered`]) in the runner S of folder D.
fn two_uncovered(
    b: &saman::Blocking,
    s: &mut Serve<Out>,
    d: &Path,
    clock: stund::Manual,
) -> Uncovered {
    let root = d.join("root");
    hello(b, s);
    s.calls.defer();
    let (build, _) = stages(forseti::OutputsMode::Keep);
    let mut other = build.clone();
    other.name = "other".into();
    other.derived.outputs_share = "other".into();
    let mut ids = vec![];
    for spec in [&build, &other] {
        turn(b, s, &clock, 30);
        ids.push(built(b, &root, d, spec));
        assert!(s.settle_folders(b) == Next::Go);
        let ran = settle_all(b, s);
        assert_eq!(syncs(&ran), 0, "the disk is busy: {ran:?}");
    }
    let ids: [String; 2] = ids.try_into().unwrap();
    assert_ne!(ids[0], ids[1]);
    Uncovered { root, clock, ids }
}

/// [D] (the desktop, 2026-12-22: 145 of 438 merges waited over 60 s for the sync that covers them, one for almost 3 hours) A
/// folder that no sync covered gets its sync 60 s after the look that saw it, however busy the disk is: the oldest alone,
/// then the next one at its own time. The deadline is there only while a folder waits.
#[test]
fn a_busy_disk_holds_the_sync_of_a_folder_for_a_minute_at_most() {
    saman::entry(|b| {
        let clock = stund::Manual::default();
        clock.advance(Duration::from_secs(3600));
        let _clock = clock.on_this_thread();
        let d = tempfile::tempdir().unwrap();
        let (mut s, _out, _calls, _) = serve(b, d.path());
        let two = two_uncovered(b, &mut s, d.path(), clock.clone());
        let durable =
            |b: &saman::Blocking| two.ids.each_ref().map(|id| known_durable(b, &two.root, id));
        assert_eq!(sync_in(&s), Some(30), "60 s after the first look saw it");
        turn(b, &mut s, &two.clock, 30);
        let ran = settle_all(b, &mut s);
        assert_eq!(syncs(&ran), 1, "{ran:?}");
        assert_eq!(durable(b), [true, false], "one folder, the oldest");
        assert_eq!(sync_in(&s), Some(30), "the other one's own time");
        turn(b, &mut s, &two.clock, 30);
        let ran = settle_all(b, &mut s);
        assert_eq!(syncs(&ran), 1, "{ran:?}");
        assert_eq!(durable(b), [true, true]);
        assert_eq!(sync_in(&s), None, "nothing waits: no deadline");
    })
    .unwrap();
}

/// [D] The sync of the oldest folder that fails is a file error, as any act of a look: the hub hears it, it is tried again at
/// the runner's one deadline, and the next folder gets its turn. It never writes the whole disk, whose pages are the jobs'.
#[test]
fn a_late_sync_that_fails_gives_the_next_folder_its_turn() {
    saman::entry(|b| {
        let clock = stund::Manual::default();
        clock.advance(Duration::from_secs(3600));
        let _clock = clock.on_this_thread();
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, _calls, _) = serve(b, d.path());
        let two = two_uncovered(b, &mut s, d.path(), clock.clone());
        let [old, new] = &two.ids;
        let data = two
            .root
            .join("pool")
            .join(old.strip_prefix("output:").unwrap())
            .join("data");
        let away = data.with_file_name("away");
        eitri::fs::rename(b, &data, &away).unwrap();
        out.take();
        let whole = eitri::fs_syncs();
        turn(b, &mut s, &two.clock, 60);
        let ran = settle_all(b, &mut s);
        assert_eq!(syncs(&ran), 2, "{ran:?}");
        assert_eq!(eitri::fs_syncs() - whole, 0, "no sync of the whole disk");
        assert!(!known_durable(b, &two.root, old));
        assert!(known_durable(b, &two.root, new), "the next folder's turn");
        let said = out.take().into_iter().rev().find_map(|f| match f {
            Frame::Settle { folders } => folders.into_iter().find(|w| w.folder == *old),
            _ => None,
        });
        assert_eq!(
            said.map(|w| (w.action, w.reason)),
            Some(("wait".to_string(), "file-error".to_string()))
        );
        assert!(s.look_again.is_some(), "nothing starts the next try");
        assert_eq!(sync_in(&s), None, "the try waits for that one deadline");
        eitri::fs::rename(b, &away, &data).unwrap();
        turn(b, &mut s, &two.clock, 60);
        let ran = settle_all(b, &mut s);
        assert_eq!(syncs(&ran), 1, "{ran:?}");
        assert!(known_durable(b, &two.root, old));
        assert!(s.look_again.is_none());
    })
    .unwrap();
}

/// [D] (the manager, 2026-12-23: a sync took 76 s on a busy disk) A job starts while the sync runs, in the very folder that it
/// writes. What the job changes is not covered by that sync, so the folder waits for its next one.
#[test]
fn a_sync_that_runs_delays_no_start() {
    saman::entry(|b| {
        let clock = stund::Manual::default();
        clock.advance(Duration::from_secs(3600));
        let _clock = clock.on_this_thread();
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, _calls, _) = serve(b, d.path());
        let two = two_uncovered(b, &mut s, d.path(), clock.clone());
        turn(b, &mut s, &two.clock, 30);
        // every call but the sync ends
        let rest = |b: &saman::Blocking, s: &mut Serve<Out>| {
            let mut n = 0;
            while n < 40
                && let Some((id, ..)) = s
                    .calls
                    .pending()
                    .into_iter()
                    .find(|(_, label, _)| *label != "sync")
            {
                let (_, work) = s.calls.take_deferred(id, true).unwrap();
                let done = work(b);
                assert!(s.call_done(b, id, Ok(done)) == Next::Go);
                n += 1;
            }
        };
        rest(b, &mut s);
        let sync = |s: &Serve<Out>| {
            let mut calls = s.calls.pending().into_iter();
            calls.find(|(_, label, _)| *label == "sync").map(|c| c.0)
        };
        let id = sync(&s).expect("the sync runs");
        out.take();
        let (build, _) = stages(forseti::OutputsMode::Keep);
        offer(b, &mut s, &build);
        rest(b, &mut s);
        start(b, &mut s);
        rest(b, &mut s);
        let frames = out.take();
        assert!(
            frames.iter().any(|f| matches!(f, Frame::Started { .. })),
            "{frames:?}"
        );
        assert_eq!(sync(&s), Some(id), "the sync runs still");
        let (_, work) = s.calls.take_deferred(id, true).unwrap();
        let done = work(b);
        assert!(s.call_done(b, id, Ok(done)) == Next::Go);
        assert!(!known_durable(b, &two.root, &two.ids[0]));
        assert_eq!(sync_in(&s), Some(30), "the changed folder waits from now");
    })
    .unwrap();
}

/// [D] The end of a merge is a change, so a folder whose merge runs gets no late sync: the next folder's time counts. When the
/// merge ends, the folder waits for a sync as before.
#[test]
fn a_folder_whose_merge_runs_waits_for_its_end_and_not_for_a_sync() {
    saman::entry(|b| {
        let clock = stund::Manual::default();
        clock.advance(Duration::from_secs(3600));
        let _clock = clock.on_this_thread();
        let d = tempfile::tempdir().unwrap();
        let (mut s, _out, _calls, _) = serve(b, d.path());
        let two = two_uncovered(b, &mut s, d.path(), clock.clone());
        let (build, _) = stages(forseti::OutputsMode::Keep);
        layer_closed(b, &two.root, &two.ids[0], &build, false);
        let demand = forseti::settle::Demand {
            folder: two.ids[0].clone(),
            priority: forseti::Priority::P3,
            dependents: 0,
            waiting: 1,
        };
        assert!(s.demand_told(b, vec![demand]) == Next::Go);
        let (look, label, _) = s.calls.pending().into_iter().next().unwrap();
        assert_eq!(label, "settle");
        let (_, work) = s.calls.take_deferred(look, true).unwrap();
        let done = work(b);
        assert!(s.call_done(b, look, Ok(done)) == Next::Go);
        let waits = s.calls.pending();
        assert!(waits.iter().any(|(_, l, _)| *l == "merge"), "{waits:?}");
        assert_eq!(sync_in(&s), Some(60), "the other folder's time");
        settle_all(b, &mut s);
        assert_eq!(sync_in(&s), Some(30), "the merged folder waits still");
    })
    .unwrap();
}

/// [D] A sync of all the folders on a quiet disk that cannot be recorded is tried again at the runner's one deadline, and not
/// at each look and not at the bound of a folder that waited too long.
#[test]
fn a_quiet_sync_that_cannot_be_recorded_waits_for_one_deadline() {
    saman::entry(|b| {
        let clock = stund::Manual::default();
        clock.advance(Duration::from_secs(3600));
        let _clock = clock.on_this_thread();
        let d = tempfile::tempdir().unwrap();
        let (mut s, _out, _calls, _) = serve(b, d.path());
        let two = two_uncovered(b, &mut s, d.path(), clock.clone());
        let lock = two.root.join("register.lock");
        eitri::fs::remove_file(b, &lock).unwrap();
        eitri::fs::create_dir(b, &lock).unwrap();
        // no pressure is read: the disk counts as quiet
        s.link.last = None;
        assert!(s.settle_folders(b) == Next::Go);
        let mut ran = settle_all(b, &mut s);
        assert!(s.settle_folders(b) == Next::Go);
        ran.extend(settle_all(b, &mut s));
        assert_eq!(syncs(&ran), 1, "{ran:?}");
        assert!(s.look_again.is_some() && sync_in(&s).is_none());
        eitri::fs::remove_dir(b, &lock).unwrap();
        turn(b, &mut s, &two.clock, 60);
        settle_all(b, &mut s);
        assert!(known_durable(b, &two.root, &two.ids[0]));
        assert!(s.look_again.is_none());
    })
    .unwrap();
}
