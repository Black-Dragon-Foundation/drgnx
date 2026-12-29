//! `serve` by hand with deferred calls (the runner model, prevention D, door 2).

use super::*;
use crate::serve::{Hand, PendingCall};

/// A `serve` by hand on the fake in D, writing to the returned output, with the fake's calls.
fn hand(b: &saman::Blocking, d: &Path) -> (Hand<Out>, Out, Shared<Calls>) {
    let calls = Shared::<Calls>::default();
    let runtime = d.join("run");
    eitri::fs::create_dir_all(b, &runtime).unwrap();
    let fake = Fake {
        calls: calls.clone(),
        ..Fake::new(runtime)
    };
    let cfg = Config {
        root: d.join("root"),
        prefix: "t".into(),
        hub_id: "hubA".into(),
        name: "fake".into(),
        watchdog: None,
        allow: Default::default(),
        io_pct: None,
        island: None,
        features: vec![],
        exe: None,
        light: false,
    };
    let out = Out::default();
    let h = Hand::start(b, cfg, out.clone(), Box::new(fake)).unwrap();
    (h, out, calls)
}

/// Every call that waits runs, oldest first, until none waits (the calls their ends make too).
fn run_all(b: &saman::Blocking, h: &mut Hand<Out>) {
    for _ in 0..64 {
        let Some(c) = h.pending_calls().into_iter().next() else {
            return;
        };
        assert!(h.run_call(b, c.id));
    }
    panic!("the calls never end: {:?}", h.pending_calls());
}

fn offer_of(r: JobRef) -> Frame {
    Frame::Job {
        r,
        spec: Box::new(super::super::tests_spec()),
        priority: forseti::Priority::P3,
        expected: None,
        input_key: String::new(),
        head: None,
        est: Default::default(),
    }
}

fn start_of(r: JobRef) -> Frame {
    Frame::Start {
        r,
        image: Some(TESTS_IMAGE.into()),
        env: vec![],
        net_hosts: vec![],
        net: vec![],
        pins: vec![],
        parser: String::new(),
    }
}

/// The waiting call that holds attempt KEY.
fn holding(h: &Hand<Out>, key: (&str, u32)) -> Option<PendingCall> {
    let key = Some((key.0.to_string(), key.1));
    h.pending_calls().into_iter().find(|c| c.key == key)
}

// [D] pure (prevention D, door 2): driven by hand, an offer's admission is a call that waits for the driver; the start
// that comes for the same attempt waits behind it and runs nothing; when the driver runs the admission its answer goes
// and the start is handed on as a call of its own. A call the driver refuses ends as a full class's refusal (`busy`)
#[test]
fn a_deferred_call_keeps_its_attempts_frames_waiting() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut h, out, calls) = hand(b, d.path());
        // the hub's `machine` frame comes before its `hello`
        assert!(h.frame(
            b,
            Frame::Machine {
                role: MachineRole::Dedicated,
                sizing: Box::default(),
            },
        ));
        assert!(h.frame(
            b,
            Frame::Hello {
                version: PROTO_VERSION,
                hub_id: "hubA".into(),
            },
        ));
        run_all(b, &mut h);
        out.take();
        assert!(h.frame(b, offer_of(jr())));
        let admit = holding(&h, ("j1", 1)).expect("the offer's admission waits as a call");
        assert!(
            !out.take().iter().any(|f| matches!(f, Frame::Admit { .. })),
            "no answer before its call runs"
        );
        let waiting = h.pending_calls().len();
        assert!(h.frame(b, start_of(jr())));
        assert_eq!(
            h.pending_calls().len(),
            waiting,
            "the start waits behind the admission"
        );
        assert!(saman::lock(&calls).launched.is_empty());
        assert!(h.run_call(b, admit.id));
        let frames = out.take();
        assert!(
            frames.iter().any(|f| matches!(f, Frame::Admit { .. })),
            "{frames:?}"
        );
        let next = holding(&h, ("j1", 1)).expect("the start was handed on as a call");
        assert_ne!(next.id, admit.id);
        run_all(b, &mut h);
        assert_eq!(saman::lock(&calls).launched.len(), 1, "the start ran once");
        out.take();
        // a refused admission: the hub hears `busy`
        let j2 = JobRef {
            job: "j2".into(),
            ..jr()
        };
        assert!(h.frame(b, offer_of(j2)));
        let admit2 = holding(&h, ("j2", 1)).expect("the second offer's admission waits");
        assert!(h.refuse_call(b, admit2.id));
        let frames = out.take();
        assert!(
            frames.iter().any(|f| matches!(
                f,
                Frame::Refuse {
                    reason: Some(forseti::WaitReason::Busy),
                    ..
                }
            )),
            "{frames:?}"
        );
        assert!(holding(&h, ("j2", 1)).is_none());
        h.end(b);
    })
    .unwrap();
}

/// The hub's frames that open a session, and the offer of j1 admitted.
fn admitted_j1(b: &saman::Blocking, h: &mut Hand<Out>) {
    assert!(h.frame(
        b,
        Frame::Machine {
            role: MachineRole::Dedicated,
            sizing: Box::default(),
        },
    ));
    assert!(h.frame(
        b,
        Frame::Hello {
            version: PROTO_VERSION,
            hub_id: "hubA".into(),
        },
    ));
    run_all(b, h);
    assert!(h.frame(b, offer_of(jr())));
    run_all(b, h);
}

// [D] pure (c60): an import of a bundle whose mirror another writer never lets go is not waited for past its limit:
// the attempt ends as a fault of the runner (`infra: setup`), never as a red
#[test]
fn a_bundle_import_that_cannot_lock_its_mirror_ends_as_a_runner_fault() {
    use sha2::Digest as _;
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut h, out, _calls) = hand(b, d.path());
        h.set_lock_limit(std::time::Duration::from_millis(50));
        admitted_j1(b, &mut h);
        // the mirror is made first: what takes its writer here is then the bundle's import alone
        let root = d.path().join("root");
        crate::sync::mirror::Mirror::ensure(b, &root, "r1").unwrap();
        let writer = crate::sync::mirror::Mirror::writer(b, &root, "r1").unwrap();
        assert!(h.frame(
            b,
            Frame::SyncHave {
                r: jr(),
                repo: "r1".into(),
                input_key: String::new(),
                commit: "0".repeat(40),
                tree: String::new(),
                manifest: vec![],
            },
        ));
        run_all(b, &mut h);
        out.take();
        let bytes = vec![1, 2, 3, 4];
        let sha = sha2::Sha256::digest(&bytes).into();
        assert!(h.frame(
            b,
            Frame::Bundle {
                r: jr(),
                id: "b1".into(),
                offset: 0,
                total: 4,
                sha256: Some(hofr::Sha256(sha)),
                bytes,
            },
        ));
        let began = stund::real::instant();
        run_all(b, &mut h);
        assert!(
            began.elapsed() < std::time::Duration::from_secs(10),
            "the given bound ended the wait: {:?}",
            began.elapsed()
        );
        // the loop's tick pumps the ended attempt's result
        assert!(h.tick(b));
        run_all(b, &mut h);
        let frames = out.take();
        let ended = frames.iter().find_map(|f| match f {
            Frame::Finished { result, .. } => Some(result.clone()),
            _ => None,
        });
        let ended = ended.unwrap_or_else(|| panic!("no end: {frames:?}"));
        assert!(ended["verdict"].to_string().contains("Infra"), "{ended}");
        drop(writer);
        h.end(b);
    })
    .unwrap();
}

/// The phase of j1's record in its folder under D.
fn phase_on_disk(b: &saman::Blocking, d: &Path) -> forseti::attempt::Phase {
    let dir = crate::serve::attempts::dir(&d.join("root"), "j1", 1);
    crate::serve::attempts::read_meta(b, &dir)
        .unwrap()
        .record
        .phase
}

// [D] pure (a Mac row, c60): a stop reaches an admitted attempt while a call that brings its inputs is held (a fetch
// of the bundle that does not come back). The attempt ends as cancelled at once and its record leaves `Admitted`; the
// held call's late end asks the hub for nothing and leaves no part of a bundle, and no start runs
#[test]
fn a_stop_reaches_an_attempt_whose_sync_is_held() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut h, out, calls) = hand(b, d.path());
        admitted_j1(b, &mut h);
        assert!(h.frame(
            b,
            Frame::SyncHave {
                r: jr(),
                repo: "r1".into(),
                input_key: String::new(),
                commit: "0".repeat(40),
                tree: String::new(),
                manifest: vec![],
            },
        ));
        run_all(b, &mut h);
        out.take();
        // the first chunk of two
        assert!(h.frame(
            b,
            Frame::Bundle {
                r: jr(),
                id: "b1".into(),
                offset: 0,
                total: 8,
                sha256: Some(hofr::Sha256([7; 32])),
                bytes: vec![1, 2, 3, 4],
            },
        ));
        let held = holding(&h, ("j1", 1)).expect("the chunk is taken by a call");
        let admitted = phase_on_disk(b, d.path());
        assert!(h.frame(b, Frame::Cancel { r: jr() }));
        // every call but the held one runs, as its classes would
        for _ in 0..64 {
            assert!(h.tick(b));
            let Some(c) = h.pending_calls().into_iter().find(|c| c.id != held.id) else {
                break;
            };
            assert!(h.run_call(b, c.id));
        }
        let frames = out.take();
        let ended = frames.iter().find_map(|f| match f {
            Frame::Finished { result, .. } => Some(result.clone()),
            _ => None,
        });
        let ended = ended.unwrap_or_else(|| panic!("no end while its sync is held: {frames:?}"));
        assert_eq!(ended["verdict"], "Cancelled", "{ended}");
        assert_ne!(phase_on_disk(b, d.path()), admitted);
        // the held call comes back after all
        assert!(h.run_call(b, held.id));
        run_all(b, &mut h);
        let frames = out.take();
        assert!(
            !frames.iter().any(|f| matches!(f, Frame::SyncNeed { .. })),
            "{frames:?}"
        );
        let parts: Vec<_> = eitri::fs::read_dir(b, d.path().join("root/bundles"))
            .unwrap()
            .flatten()
            .map(|e| e.file_name())
            .collect();
        assert!(parts.is_empty(), "{parts:?}");
        assert!(h.frame(b, start_of(jr())));
        run_all(b, &mut h);
        assert!(saman::lock(&calls).launched.is_empty());
        h.end(b);
    })
    .unwrap();
}

// [D] pure (c60): a stop that comes while the start is in its call waits for it, then ends the started job
#[test]
fn a_stop_during_the_start_ends_the_started_job() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut h, _out, calls) = hand(b, d.path());
        admitted_j1(b, &mut h);
        assert!(h.frame(b, start_of(jr())));
        holding(&h, ("j1", 1)).expect("the start runs as a call");
        assert!(h.frame(b, Frame::Cancel { r: jr() }));
        assert!(saman::lock(&calls).killed.is_empty());
        run_all(b, &mut h);
        assert_eq!(saman::lock(&calls).launched.len(), 1);
        assert_eq!(saman::lock(&calls).killed, vec!["j1_1".to_string()]);
        h.end(b);
    })
    .unwrap();
}

// [D] pure (the idle minute: `register.json` changed after the attempt was closed): the hub's `done` closes the record
// first; then the scratch goes and the register reads the folder's size again. So a closed record does not say that the runner
// writes nothing more: `serve` rests only when all of that is done, and from then on it writes no register.
#[test]
fn a_closed_attempt_is_not_the_runners_last_write() {
    use forseti::attempt::Phase;
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut h, out, _calls) = hand(b, d.path());
        admitted_j1(b, &mut h);
        assert!(h.frame(b, Frame::Cancel { r: jr() }));
        assert!(!h.at_rest(), "an attempt ends here");
        for _ in 0..4 {
            run_all(b, &mut h);
            assert!(h.tick(b));
        }
        run_all(b, &mut h);
        let frames = out.take();
        assert!(
            frames.iter().any(|f| matches!(f, Frame::Finished { .. })),
            "{frames:?}"
        );
        assert!(h.at_rest(), "{:?}", h.pending_calls());
        let register = || eitri::fs::read(b, d.path().join("root/register.json")).unwrap();
        assert!(h.frame(b, Frame::Done { r: jr() }));
        let done = holding(&h, ("j1", 1)).expect("the record is closed by a call");
        let before = register();
        assert!(h.run_call(b, done.id));
        assert!(matches!(phase_on_disk(b, d.path()), Phase::Closed { .. }));
        assert_eq!(register(), before, "the closed record comes first");
        let (mut writes, mut turns) = (0, 0);
        // a call's end can owe a look, which the loop's next turn starts
        while !h.at_rest() {
            turns += 1;
            assert!(turns < 100, "it never rests: {:?}", h.pending_calls());
            let Some(c) = h.pending_calls().into_iter().next() else {
                assert!(h.tick(b));
                continue;
            };
            let was = register();
            assert!(h.run_call(b, c.id));
            writes += usize::from(register() != was);
        }
        assert!(
            writes > 0,
            "the register is written after the record is closed"
        );
        let last = register();
        for _ in 0..4 {
            assert!(h.tick(b));
            run_all(b, &mut h);
        }
        assert_eq!(register(), last, "a runner at rest writes no register");
        h.end(b);
    })
    .unwrap();
}

// [D] pure (the second review of the flat folder, 2026-12-28: the hub waited for an answer that never came) The guard's class is
// full, so it refuses the pass of the hub's order. The order waits, not lost and not asked again at once: the end of the next
// call of the class runs it, and the hub has its answer.
#[test]
fn an_order_that_the_full_class_refuses_runs_after_the_next_call() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut h, out, _calls) = hand(b, d.path());
        assert!(h.frame(
            b,
            Frame::Hello {
                version: PROTO_VERSION,
                hub_id: "hubA".into(),
            },
        ));
        run_all(b, &mut h);
        put(b, d.path(), "artifacts/a", ItemKind::Artifact, 0);
        let waits = |h: &Hand<Out>, label: &str| {
            let mut all = h.pending_calls().into_iter();
            all.find(|c| c.label == label).map(|c| c.id)
        };
        assert!(h.frame(
            b,
            Frame::JobWaiting {
                yes: true,
                head: None,
                disk_mib: Some(1),
            },
        ));
        let event = waits(&h, "disk-event").expect("the event's reads wait");
        assert!(h.frame(
            b,
            Frame::Evict {
                order: 7,
                ids: vec!["artifacts/a".into()],
                why: "reclaim".into(),
            },
        ));
        let pass = waits(&h, "guard").expect("the order's pass waits");
        assert!(h.refuse_call(b, pass));
        assert_eq!(waits(&h, "guard"), None, "not at once");
        assert!(!h.at_rest());
        assert!(h.run_call(b, event));
        run_all(b, &mut h);
        let frames = out.take();
        let answer = frames.iter().find_map(|f| match f {
            Frame::Evicted {
                order: Some(7),
                done,
            } => Some(done.len()),
            _ => None,
        });
        assert_eq!(answer, Some(1), "{frames:?}");
        assert!(!eitri::fs::present(b, d.path().join("root/artifacts/a")));
        h.end(b);
    })
    .unwrap();
}

// [D] pure (the third review of the flat folder, 2026-12-28) An order waits for the end of the event's reads, and that event fails. Its
// end starts the order all the same: no other call may come.
#[test]
fn an_order_that_waits_runs_when_the_disk_event_fails() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut h, out, _calls) = hand(b, d.path());
        admitted_j1(b, &mut h);
        put(b, d.path(), "artifacts/a", ItemKind::Artifact, 0);
        let waits = |h: &Hand<Out>, label: &str| {
            let mut all = h.pending_calls().into_iter();
            all.find(|c| c.label == label).map(|c| c.id)
        };
        assert!(h.frame(
            b,
            Frame::JobWaiting {
                yes: true,
                head: None,
                disk_mib: Some(1),
            },
        ));
        let event = waits(&h, "disk-event").expect("the event's reads wait");
        assert!(h.frame(
            b,
            Frame::Evict {
                order: 7,
                ids: vec!["artifacts/a".into()],
                why: "reclaim".into(),
            },
        ));
        let pass = waits(&h, "guard").expect("the order's pass waits");
        assert!(h.refuse_call(b, pass));
        out.take();
        assert!(h.refuse_call(b, event));
        run_all(b, &mut h);
        let frames = out.take();
        let answered = |f: &Frame| matches!(f, Frame::Evicted { order: Some(7), .. });
        assert!(frames.iter().any(answered), "{frames:?}");
        h.end(b);
    })
    .unwrap();
}

// [D] pure (the same review) A job wrote in a cache while its size was on record. The end of the job makes that size unknown, and the
// event of the end reads it again.
#[test]
fn the_end_of_a_job_reads_the_size_of_its_caches_again() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut h, _out, _calls) = hand(b, d.path());
        let mut offer = offer_of(jr());
        let Frame::Job { spec, .. } = &mut offer else {
            panic!("an offer");
        };
        spec.derived.caches = vec![forseti::CacheSpec {
            name: "cargo-home".into(),
            inside: "/cargo-home".into(),
            kind: None,
            sharing: forseti::Sharing::Shared,
            budget_gib: Some(1),
            env: vec![],
            readonly_env: vec![],
            size_env: None,
            stats: None,
        }];
        let id = crate::sync::cache::mounted_item_ids(spec, "j1.1").remove(0);
        let rel = id.strip_prefix("cache:").unwrap().to_string();
        assert!(h.frame(
            b,
            Frame::Machine {
                role: MachineRole::Dedicated,
                sizing: Box::default(),
            },
        ));
        assert!(h.frame(
            b,
            Frame::Hello {
                version: PROTO_VERSION,
                hub_id: "hubA".into(),
            },
        ));
        run_all(b, &mut h);
        assert!(h.frame(b, offer));
        run_all(b, &mut h);
        let root = d.path().join("root");
        let mut reg = Register::open(b, &root).unwrap();
        let item = crate::sync::register::tests::item(&id, ItemKind::Cache);
        reg.add(b, item, Path::new(&rel)).unwrap();
        eitri::fs::create_dir_all(b, root.join(&rel)).unwrap();
        while reg.measure(b, Duration::from_secs(60)) > 0 {}
        let before = reg.get(&id).unwrap().0;
        assert!(before.sizing.settled(), "{before:?}");
        let at = root.join(&rel).join("written");
        eitri::replace_file(b, &at, &vec![1; 1 << 20]).unwrap();
        assert!(h.frame(b, Frame::Cancel { r: jr() }));
        for _ in 0..4 {
            run_all(b, &mut h);
            assert!(h.tick(b));
        }
        run_all(b, &mut h);
        let after = Register::open(b, &root).unwrap().get(&id).unwrap().0;
        assert!(after.bytes >= 1 << 20, "{after:?}");
        h.end(b);
    })
    .unwrap();
}
