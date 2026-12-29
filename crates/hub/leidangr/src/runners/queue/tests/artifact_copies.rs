//! Artifacts across machines in the queue (artifact placement spec §5, §8, §12): a copy's state is the artifact store's
//! (`runners::artifact`), fed by the runners' frames of their current link; a consumer is held on the machine placement
//! chose while its inputs are made present there, by a build there or a copy from another machine.
//!
//! test-pattern: [D] pure: a queue fed by hand (`test_queue`), links fed by hand, frames as a runner would send them.

use super::disk_pins::frames_heard;
use super::*;
use crate::runners::artifact::store as astore;
use crate::runners::artifact::{CopyId, CopyState, GoneWhy, Variant};
use hofr::{AttemptInfo, AttemptState};

/// The project of every consumer here.
const P: &str = "p";

/// The key of letter C: 64 times it.
fn key(c: char) -> String {
    c.to_string().repeat(64)
}

/// The content digest the runners report for key K here.
pub(super) fn digest_of(k: &str) -> String {
    format!("sha256:{}", &k[..k.len().min(64)])
}

/// The `committed` frame of PROJECT's artifact K of VARIANT and KIND, with its digest ([`digest_of`]).
pub(super) fn committed(project: &str, k: &str, variant: Variant, kind: &str) -> Frame {
    Frame::Committed {
        project: project.into(),
        key: k.into(),
        variant,
        kind: kind.into(),
        digest: digest_of(k),
        bytes: 1 << 20,
        cost_s: 60.0,
    }
}

/// One `inventory` entry: PROJECT's artifact K of VARIANT and KIND, with DIGEST.
pub(super) fn held(
    project: &str,
    k: &str,
    variant: Variant,
    kind: &str,
    digest: &str,
) -> hofr::Held {
    hofr::Held {
        project: project.into(),
        key: k.into(),
        variant,
        kind: kind.into(),
        digest: digest.into(),
        bytes: 1 << 20,
    }
}

/// The spec of the build of artifact K of KIND.
fn build_spec(k: &forseti::ArtifactKey, kind: &str) -> JobSpec {
    let mut b = blank_spec("build");
    b.derived.build = Some(forseti::ArtifactBuild {
        kind: kind.into(),
        key: k.clone(),
        name: "tool".into(),
        steps: vec![vec!["make".into()]],
        keep: None,
        image: None,
    });
    b
}

/// Stage ID of project `p` (a runner job), on ON, using the artifact `tool` of key C and KIND, which its build makes.
fn consumer(id: &str, c: char, kind: &str, on: Machine) -> Submit {
    let k = forseti::ArtifactKey(key(c));
    let mut s = stage_job(id, Priority::P3, 64);
    s.place.machine = on;
    s.spec.project = ProjectId::from(P);
    s.spec.artifacts = vec![forseti::ArtifactUse {
        name: "tool".into(),
        kind: kind.into(),
        use_: "ro".into(),
        at: None,
        key: k.clone(),
        route: None,
        build: Some(Box::new(build_spec(&k, kind))),
    }]
    .into();
    s
}

/// The artifact row of `p`'s key C of VARIANT and KIND, with no build passed yet.
fn row(c: char, variant: Variant, kind: &str) -> astore::ArtifactRow {
    astore::ArtifactRow {
        project: P.into(),
        key: key(c),
        variant,
        kind: kind.into(),
        use_: "ro".into(),
        digest: None,
        bytes: 0,
        cost_s: 0.0,
        trust: forseti::JobTrust::Private,
        pins: Default::default(),
        last_used: 100,
    }
}

/// Artifact row ROW kept, as a consumer's entry keeps it.
fn ensure(q: &Queue, row: astore::ArtifactRow) {
    q.core(move |st| astore::ensure(&mut st.store, &row).unwrap());
}

/// Every copy of `p`'s key C of VARIANT, by machine.
fn copies(q: &Queue, c: char, variant: Variant) -> Vec<(String, CopyState)> {
    let k = key(c);
    q.core(move |st| astore::copies(&st.store, P, &k, variant))
}

/// The state of the copy of key C of VARIANT on MACHINE.
fn copy_on(q: &Queue, c: char, variant: Variant, machine: &str) -> Option<CopyState> {
    copies(q, c, variant)
        .into_iter()
        .find(|(m, _)| m == machine)
        .map(|(_, s)| s)
}

/// The build job that makes key C of VARIANT on MACHINE now.
fn building(q: &Queue, c: char, variant: Variant, machine: &str) -> String {
    match copy_on(q, c, variant, machine) {
        Some(CopyState::Building { job, .. }) => job,
        other => panic!("no build of {c} on {machine}: {other:?}"),
    }
}

/// Job ID's phase.
fn phase(q: &Queue, id: &str) -> Phase {
    q.job_on_owner(id)
        .map(|j| j.phase)
        .unwrap_or_else(|| panic!("no job {id}"))
}

/// The machine job ID is held on for its inputs, and what it waits for there.
fn held_on(q: &Queue, id: &str) -> Option<(String, Vec<String>)> {
    match phase(q, id) {
        Phase::Held(Held::Inputs { machine, waits }) => Some((machine, waits)),
        _ => None,
    }
}

/// The variant a stage's command artifact is.
fn variant_of(s: &Submit, kind: &str) -> Variant {
    forseti::artifact::variant_of(kind, s.spec.role)
}

/// Runner NAME linked, said hello and is ready.
fn up(q: &Arc<Queue>, name: &str) {
    add(q, name, 600);
    hello(q, name, true, 100);
    ready(q, name, 8000, &[], &[], 100);
}

/// The build of key C on RUNNER commits and passes at NOW.
fn build_passes(q: &Queue, runner: &str, c: char, variant: Variant, kind: &str, now: u64) {
    let b = building(q, c, variant, runner);
    frame(q, runner, committed(P, &key(c), variant, kind), now);
    finished_on(q, runner, &b, "Pass", now);
}

// [D] pure (F3 of the review, 2026-12-29): the build that a consumer's inputs start in a pass is placed after the others
// of it, and beside a kept room it is counted like them
#[test]
fn a_build_placed_late_is_counted_beside_a_kept_room() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            up(&q, "r1");
            say_state(&q, "r1", 100, false, None, |s| {
                s.free_mib = 12_000;
                s.ceiling_mib = 30_000;
                s.when_empty = Some(forseti::control::WhenEmpty {
                    free_mib: 30_000,
                    settled: false,
                });
            });
            q.submit_on_owner(job("big", Priority::P2, 20_000), 100);
            q.tick(100);
            let stage = consumer("x2", 'c', "command", Machine::Runner("r1".into()));
            let v = variant_of(&stage, "command");
            q.submit_on_owner(stage, 101);
            q.tick(101);
            let build = building(&q, 'c', v, "r1");
            let (kept, beside) = q.core(|st| {
                let kept = st.rooms["r1"].kept.as_ref().expect("a kept room");
                let beside: Vec<String> = kept.beside.iter().map(|(j, _)| j.0.clone()).collect();
                (kept.job.0.clone(), beside)
            });
            assert_eq!(kept, "big");
            assert!(
                beside.contains(&build),
                "{build} runs beside {kept}: {beside:?}, {:?}",
                phase(&q, &build)
            );
        })
    })
    .unwrap();
}

// ---- Task 4: the store, its frames, restart and hello

// [D] pure (spec §12, Review Focus 4): a frame read on a link the runner's newer link replaced is old news: it changes
// no copy; the same frame on the current link does
#[test]
fn a_stale_session_frame_changes_nothing() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            add(&q, "r1", 600);
            hello(&q, "r1", true, 100);
            let old = link_of(&q, "r1");
            assert!(q.set_session_on_owner(
                "r1",
                Session::start("r1", Default::default(), idle(), q.route(), q.link_events())
            ));
            hello(&q, "r1", true, 101);
            assert_ne!(old, link_of(&q, "r1"), "a new link has a new number");
            ensure(&q, row('c', Variant::Gate, "command"));
            q.on_link(
                LinkEvent::Frame {
                    runner: "r1".into(),
                    link: old,
                    frame: committed(P, &key('c'), Variant::Gate, "command"),
                },
                102,
            );
            assert_eq!(
                copies(&q, 'c', Variant::Gate),
                vec![],
                "the old link's frame"
            );
            frame(
                &q,
                "r1",
                committed(P, &key('c'), Variant::Gate, "command"),
                103,
            );
            assert!(
                matches!(
                    copy_on(&q, 'c', Variant::Gate, "r1"),
                    Some(CopyState::Present { ref digest, .. }) if *digest == digest_of(&key('c'))
                ),
                "{:?}",
                copies(&q, 'c', Variant::Gate)
            );
        })
    })
    .unwrap();
}

// [D] pure (spec §12): at a runner's hello its inventory is the truth: a copy it lists with the digest stays present, one
// it does not list is gone (not held at hello), one listed with another digest is present with that digest (the runner
// verified what it holds), and one the hub never knew becomes a row and a present copy with the listed digest
#[test]
fn a_hello_lists_held_copies_and_ends_the_rest() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            add(&q, "r1", 600);
            hello(&q, "r1", true, 100);
            for c in ['a', 'b', 'c'] {
                ensure(&q, row(c, Variant::Gate, "command"));
                frame(
                    &q,
                    "r1",
                    committed(P, &key(c), Variant::Gate, "command"),
                    101,
                );
            }
            lost(&q, "r1", 110);
            assert!(q.set_session_on_owner(
                "r1",
                Session::start("r1", Default::default(), idle(), q.route(), q.link_events())
            ));
            hello(&q, "r1", true, 111);
            let listed = vec![
                held(
                    P,
                    &key('a'),
                    Variant::Gate,
                    "command",
                    &digest_of(&key('a')),
                ),
                held(P, &key('c'), Variant::Gate, "command", "sha256:other"),
                held(P, &key('d'), Variant::Any, "fetch", &digest_of(&key('d'))),
            ];
            frame(&q, "r1", Frame::Inventory { artifacts: listed }, 112);
            assert!(
                matches!(
                    copy_on(&q, 'a', Variant::Gate, "r1"),
                    Some(CopyState::Present { .. })
                ),
                "a: {:?}",
                copies(&q, 'a', Variant::Gate)
            );
            assert!(
                matches!(
                    copy_on(&q, 'b', Variant::Gate, "r1"),
                    Some(CopyState::Gone {
                        why: GoneWhy::NotHeldAtHello,
                        ..
                    })
                ),
                "b: {:?}",
                copies(&q, 'b', Variant::Gate)
            );
            assert!(
                matches!(
                    copy_on(&q, 'c', Variant::Gate, "r1"),
                    Some(CopyState::Present { ref digest, .. }) if digest == "sha256:other"
                ),
                "c: {:?}",
                copies(&q, 'c', Variant::Gate)
            );
            assert!(
                matches!(
                    copy_on(&q, 'd', Variant::Any, "r1"),
                    Some(CopyState::Present { .. })
                ),
                "d: {:?}",
                copies(&q, 'd', Variant::Any)
            );
            let d = key('d');
            let found = q.core(move |st| astore::row(&st.store, P, &d, Variant::Any));
            assert_eq!(
                found.and_then(|r| r.digest),
                Some(digest_of(&key('d'))),
                "the runner's word is the row's anchor"
            );
        })
    })
    .unwrap();
}

// [D] pure (spec §12, Review Focus 4): the hub restarts while a consumer is held for its input and the input's build
// runs on r1. The restarted hub keeps both: the consumer stays held on r1, the build is the same job, and when the
// runner's hello lists the attempt and the build then commits and passes, the consumer runs on r1
#[test]
fn a_hub_restart_keeps_held_consumers_and_their_builds() {
    held_across_a_restart(None);
}

// [D] pure: the same with the copy's row lost: the hub makes a new row for the wait, which takes the build that goes on.
// The held job never waits on a copy that nothing makes
#[test]
fn a_held_consumer_whose_copy_row_is_lost_waits_on_the_same_build() {
    held_across_a_restart(Some("update artifact_copy set body = '{'"));
}

/// Consumer x1 is held on r1 for an input whose build runs there; the hub restarts, after DAMAGE (SQL) of the file.
fn held_across_a_restart(damage: Option<&'static str>) {
    saman::entry(|b2| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let s = consumer("x1", 'c', "command", Machine::Runner("r1".into()));
            let v = variant_of(&s, "command");
            let (q, _rx) = test_queue(b2, dir.path(), None, true);
            up(&q, "r1");
            q.submit_on_owner(s, 100);
            q.tick(100);
            assert_eq!(
                held_on(&q, "x1"),
                Some(("r1".to_string(), vec!["tool".to_string()]))
            );
            let b = building(&q, 'c', v, "r1");
            let rb = current(&q, &b);
            admitted(&q, "r1", &rb, 64, 101);
            started(&q, "r1", &rb, 102);
            assert!(
                q.end(b2).is_some(),
                "the queue ended and gave its file's end"
            );
            if let Some(sql) = damage {
                use super::super::super::job::store::{Store, db, row_op};
                let mut s = Store::open(b2, &dir.path().join("jobs.db")).unwrap();
                s.write_rows(row_op(move |c| c.execute_batch(sql).map_err(db)))
                    .unwrap();
                assert_eq!(s.failure(), None, "the damage is written");
            }
            // the hub restarts
            let (q, _rx) = test_queue_unrestored(b2, dir.path(), None, true);
            let alive = ["xbusy".to_string()].into_iter().collect();
            // bounded: a load that fails leaves the queue with no store, and the restore waits for it
            let restored = q.restore_owned(Kept::default(), alive);
            stund::real::timeout(std::time::Duration::from_secs(20), restored)
                .await
                .expect("the store loads")
                .unwrap();
            add(&q, "r1", 600);
            frame(
                &q,
                "r1",
                Frame::HelloOk {
                    version: PROTO_VERSION,
                    bundle: String::new(),
                    hub_id: "h".into(),
                    runner_id: String::new(),
                    boot_id: String::new(),
                    linger: true,
                    attempts: vec![AttemptInfo {
                        r: rb.clone(),
                        state: AttemptState::Running,
                        log_offset: 0,
                        frozen: None,
                    }],
                    missing: vec![],
                    ceiling_mib: 0,
                },
                120,
            );
            ready(&q, "r1", 8000, &[], &[], 120);
            q.tick(121);
            assert_eq!(
                held_on(&q, "x1"),
                Some(("r1".to_string(), vec!["tool".to_string()])),
                "held across the restart"
            );
            assert_eq!(building(&q, 'c', v, "r1"), b, "the same build");
            frame(&q, "r1", committed(P, &key('c'), v, "command"), 122);
            frame(
                &q,
                "r1",
                Frame::Finished {
                    r: rb,
                    result: json!({ "verdict": "Pass" }),
                },
                123,
            );
            q.tick(124);
            assert_eq!(q.row_on_owner("x1").unwrap().machine.as_deref(), Some("r1"));
        })
    })
    .unwrap();
}

// [D] pure (spec §12): a runner that has said no hello to this hub is no candidate, its copies are no source, and it
// hears no pins: the consumer is held on the runner that did, its input built there; the pins come with the hello
#[test]
fn no_placement_and_no_pins_before_a_runners_first_hello() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let (mut heard, _answer) = add_heard(&q, "r1");
            up(&q, "r2");
            let s = consumer("x1", 'c', "command", Machine::Auto);
            let v = variant_of(&s, "command");
            // the store says r1 holds it (from before a restart): no source until r1 says so again
            ensure(&q, row('c', v, "command"));
            let ck = CopyId {
                project: P.into(),
                key: key('c'),
                variant: v,
                machine: "r1".into(),
            };
            let digest = digest_of(&key('c'));
            q.core(move |st| {
                astore::apply(
                    &mut st.store,
                    &ck,
                    crate::runners::artifact::Event::Held { digest },
                    99,
                )
                .unwrap();
            });
            q.submit_on_owner(s, 100);
            q.tick(100);
            assert_eq!(
                held_on(&q, "x1"),
                Some(("r2".to_string(), vec!["tool".to_string()]))
            );
            assert!(
                matches!(copy_on(&q, 'c', v, "r2"), Some(CopyState::Building { .. })),
                "{:?}",
                copies(&q, 'c', v)
            );
            assert!(
                frames_heard(&q, "r1", &mut heard, 1, "pins")
                    .await
                    .is_empty(),
                "pins before the hello"
            );
            hello(&q, "r1", true, 101);
            assert!(
                !frames_heard(&q, "r1", &mut heard, 2, "pins")
                    .await
                    .is_empty(),
                "no pins at the hello"
            );
        })
    })
    .unwrap();
}

// ---- Task 7: consumer-first placement

// [D] pure (switch-rel10, spec §1, §5.3 step 5): the image a stage ran in is evicted after its build passed; the next
// stage that uses it is held, a rebuild starts on its machine, and it runs there: it never ends for the eviction
#[test]
fn the_switch_rel10_case_rebuilds_and_never_ends() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            up(&q, "r1");
            let s = consumer("x1", 'c', "command", Machine::Runner("r1".into()));
            let v = variant_of(&s, "command");
            q.submit_on_owner(s, 100);
            q.tick(100);
            build_passes(&q, "r1", 'c', v, "command", 105);
            q.tick(106);
            assert_eq!(q.row_on_owner("x1").unwrap().machine.as_deref(), Some("r1"));
            finished_on(&q, "r1", "x1", "Pass", 110);
            // the runner's guard takes it: it says so first, then removes it
            let id = forseti::artifact::item_id(v, P, &forseti::ArtifactKey(key('c')));
            frame(
                &q,
                "r1",
                Frame::Evicting {
                    items: vec![(id.clone(), forseti::disk::plan::Why::Step(1))],
                },
                111,
            );
            frame(
                &q,
                "r1",
                Frame::Evicted {
                    order: None,
                    done: vec![forseti::disk::Evicted {
                        id,
                        kind: forseti::disk::ItemKind::Artifact,
                        bytes: 1 << 20,
                        why: forseti::disk::Why::Floor,
                        at: 112,
                        refused: None,
                        freed: Some(1 << 20),
                    }],
                },
                112,
            );
            assert!(
                matches!(
                    copy_on(&q, 'c', v, "r1"),
                    Some(CopyState::Gone {
                        why: GoneWhy::Evicted(_),
                        ..
                    })
                ),
                "{:?}",
                copies(&q, 'c', v)
            );
            q.submit_on_owner(
                consumer("x2", 'c', "command", Machine::Runner("r1".into())),
                120,
            );
            q.tick(120);
            assert_eq!(
                held_on(&q, "x2"),
                Some(("r1".to_string(), vec!["tool".to_string()]))
            );
            build_passes(&q, "r1", 'c', v, "command", 125);
            q.tick(126);
            assert!(phase(&q, "x2").ended().is_none(), "{:?}", phase(&q, "x2"));
            assert_eq!(q.row_on_owner("x2").unwrap().machine.as_deref(), Some("r1"));
        })
    })
    .unwrap();
}

// [D] pure (spec §10, Review Focus 2): a fetch is shared by key (`any`): a gate's stage on r1 and an author's on r2 use
// it, and only r1 may build it (its build needs `kvm`, which only r1 offers). It is built once, on r1, then copied to
// r2; neither stage ends
#[test]
fn a_fetch_with_one_grant_builds_once_and_is_copied() {
    saman::entry(|b2| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b2, dir.path(), None, true);
            up(&q, "r1");
            up(&q, "r2");
            q.set_features_on_owner("r1", vec!["podman".into(), "kvm".into()]);
            q.set_features_on_owner("r2", vec!["podman".into()]);
            let with_kvm = |mut s: Submit, role| {
                s.spec.role = role;
                if let Some(b) = std::sync::Arc::make_mut(&mut s.spec.artifacts)[0]
                    .build
                    .as_mut()
                {
                    b.features = vec!["kvm".into()];
                }
                s
            };
            let gate = with_kvm(
                consumer("x1", 'f', "fetch", Machine::Runner("r1".into())),
                forseti::Role::Gate,
            );
            let author = with_kvm(
                consumer("x2", 'f', "fetch", Machine::Runner("r2".into())),
                forseti::Role::Author,
            );
            q.submit_on_owner(gate, 100);
            q.submit_on_owner(author, 100);
            q.tick(100);
            let v = Variant::Any;
            assert!(
                matches!(copy_on(&q, 'f', v, "r1"), Some(CopyState::Building { .. })),
                "{:?}",
                copies(&q, 'f', v)
            );
            assert!(
                !matches!(copy_on(&q, 'f', v, "r2"), Some(CopyState::Building { .. })),
                "r2 may not build it: {:?}",
                copies(&q, 'f', v)
            );
            build_passes(&q, "r1", 'f', v, "fetch", 105);
            q.tick(106);
            assert!(
                matches!(
                    copy_on(&q, 'f', v, "r2"),
                    Some(CopyState::Copying { ref from, .. }) if from == "r1"
                ),
                "{:?}",
                copies(&q, 'f', v)
            );
            let builds = q.core(|st| {
                st.store
                    .live()
                    .iter()
                    .filter(|j| j.kind == jb::Kind::Build)
                    .count()
            });
            assert_eq!(builds, 0, "one build, ended");
            for id in ["x1", "x2"] {
                assert!(phase(&q, id).ended().is_none(), "{id}: {:?}", phase(&q, id));
            }
        })
    })
    .unwrap();
}

// [D] pure (F13): the artifact that a later stage of a check needs is asked when the stage it waits for is placed, on that
// machine: its build starts then, not when the later stage is placed after the first one ended; the later stage stays held
// for its job
#[test]
fn a_later_stages_artifact_starts_with_the_stage_it_waits_for() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            up(&q, "r1");
            let mut later = consumer("x2", 'c', "command", Machine::Auto);
            later.spec.needs = vec![forseti::JobId("x1".into())];
            let v = variant_of(&later, "command");
            let mut first = stage_job("x1", Priority::P3, 64);
            first.place.machine = Machine::Runner("r1".into());
            first.spec.project = ProjectId::from(P);
            q.submit_on_owner(first, 100);
            q.submit_on_owner(later, 100);
            q.tick(100);
            let copy = copy_on(&q, 'c', v, "r1");
            assert!(matches!(copy, Some(CopyState::Building { .. })), "{copy:?}");
            assert!(matches!(phase(&q, "x2"), Phase::Held(Held::Needs(_))));
        })
    })
    .unwrap();
}

// [D] pure (spec §5.3 step 4): two stages that want one input on one machine share its way: one build, both held
// for it, both run when it is there
#[test]
fn two_consumers_share_one_way() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            up(&q, "r1");
            let a = consumer("x1", 'c', "command", Machine::Runner("r1".into()));
            let v = variant_of(&a, "command");
            q.submit_on_owner(a, 100);
            q.submit_on_owner(
                consumer("x2", 'c', "command", Machine::Runner("r1".into())),
                100,
            );
            q.tick(100);
            for id in ["x1", "x2"] {
                assert_eq!(
                    held_on(&q, id),
                    Some(("r1".to_string(), vec!["tool".to_string()])),
                    "{id}"
                );
            }
            let builds = q.core(|st| {
                st.store
                    .live()
                    .iter()
                    .filter(|j| j.kind == jb::Kind::Build)
                    .count()
            });
            assert_eq!(builds, 1);
            match copy_on(&q, 'c', v, "r1") {
                Some(CopyState::Building { by, .. }) => {
                    assert_eq!(by, ["x1", "x2"].map(String::from).into_iter().collect())
                }
                other => panic!("{other:?}"),
            }
            build_passes(&q, "r1", 'c', v, "command", 105);
            q.tick(106);
            for id in ["x1", "x2"] {
                assert!(held_on(&q, id).is_none(), "{id}: {:?}", phase(&q, id));
            }
        })
    })
    .unwrap();
}

// [D] pure (runners repair batch 1): the one build that two held consumers wait for goes with the higher of their
// priorities, though the first consumer (P3) made it; when the higher one is gone, it goes with the one left
#[test]
fn a_build_goes_with_the_highest_priority_of_the_consumers_that_wait_for_it() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            up(&q, "r1");
            let a = consumer("x1", 'c', "command", Machine::Runner("r1".into()));
            let v = variant_of(&a, "command");
            let mut high = consumer("x2", 'c', "command", Machine::Runner("r1".into()));
            high.own = Priority::P2;
            // the P3 consumer starts the build; the P2 one joins it a tick later
            q.submit_on_owner(a, 100);
            q.tick(100);
            // the runner pulled again after the build was admitted
            pull_now(&q, "r1", 101);
            q.submit_on_owner(high, 101);
            q.tick(101);
            let build = forseti::JobId(building(&q, 'c', v, "r1"));
            let lifted = |q: &Queue| {
                let build = build.clone();
                q.core(move |st| {
                    let all: Vec<forseti::Job> =
                        st.store.live().iter().map(Queue::forseti_job).collect();
                    forseti::effective_priorities(&all, &[], &[], &Queue::input_makes(st))[&build]
                })
            };
            assert_eq!(lifted(&q), Priority::P2);
            // the consumers that wait for it are the only thing that lifts it
            q.core(|st| st.store.edit("x2", |j| j.own = Priority::P4).unwrap());
            assert_eq!(lifted(&q), Priority::P3);
        })
    })
    .unwrap();
}

// [D] pure (spec §5.3 step 5): a stage on r2 waits for its input's copy from r1; r1 goes (its link is lost): the copy
// fails, the stage stays held, and the next plan rebuilds the input on r2
#[test]
fn a_failed_way_replans() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            up(&q, "r1");
            up(&q, "r2");
            let s = consumer("x1", 'c', "command", Machine::Runner("r2".into()));
            let v = variant_of(&s, "command");
            ensure(&q, row('c', v, "command"));
            frame(&q, "r1", committed(P, &key('c'), v, "command"), 100);
            // 1 MiB at the static rate is a second's copy: cheaper than a build with no history (ten minutes)
            q.submit_on_owner(s, 101);
            q.tick(101);
            assert!(
                matches!(
                    copy_on(&q, 'c', v, "r2"),
                    Some(CopyState::Copying { ref from, .. }) if from == "r1"
                ),
                "{:?}",
                copies(&q, 'c', v)
            );
            lost(&q, "r1", 110);
            q.tick(111);
            assert!(phase(&q, "x1").ended().is_none(), "{:?}", phase(&q, "x1"));
            assert_eq!(held_on(&q, "x1").map(|(m, _)| m).as_deref(), Some("r2"));
            assert!(
                matches!(copy_on(&q, 'c', v, "r2"), Some(CopyState::Building { .. })),
                "{:?}",
                copies(&q, 'c', v)
            );
        })
    })
    .unwrap();
}

// [D] pure (spec §6.3 verify, Review Focus 5; the manager's ruling, 2026-12-08): a copy from r1 to r2 whose target
// computes another digest is gone (a mismatch); r1's copy is marked in the store. The hub restarts; the stage stays
// held, and the next plan rebuilds on r2: r1 is never its source again, though it is cheaper
#[test]
fn a_digest_mismatch_rebuilds_and_never_copies_from_that_source_again() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            up(&q, "r1");
            up(&q, "r2");
            let s = consumer("x1", 'c', "command", Machine::Runner("r2".into()));
            let v = variant_of(&s, "command");
            ensure(&q, row('c', v, "command"));
            frame(&q, "r1", committed(P, &key('c'), v, "command"), 100);
            q.submit_on_owner(s, 101);
            q.tick(101);
            let job = match copy_on(&q, 'c', v, "r2") {
                Some(CopyState::Copying { job, from, .. }) if from == "r1" => job,
                other => panic!("no copy from r1: {other:?}"),
            };
            frame(
                &q,
                "r2",
                Frame::Imported {
                    copy: job,
                    digest: Some("sha256:bad".into()),
                    error: None,
                },
                110,
            );
            assert!(
                matches!(
                    copy_on(&q, 'c', v, "r2"),
                    Some(CopyState::Gone {
                        why: GoneWhy::DigestMismatch { .. },
                        ..
                    })
                ),
                "{:?}",
                copies(&q, 'c', v)
            );
            assert!(
                copy_on(&q, 'c', v, "r1").is_some_and(|c| c.suspect()),
                "{:?}",
                copies(&q, 'c', v)
            );
            // the hub restarts: the mark is the store's, so it stays
            assert!(
                q.end(b).is_some(),
                "the queue ended and gave its file's end"
            );
            let (q, _rx) = test_queue_unrestored(b, dir.path(), None, true);
            assert!(
                super::super::hand::block(q.restore_owned(Kept::default(), Default::default()))
                    .is_ok()
            );
            up(&q, "r1");
            up(&q, "r2");
            for now in [111, 112] {
                q.tick(now);
                assert!(
                    matches!(copy_on(&q, 'c', v, "r2"), Some(CopyState::Building { .. })),
                    "{now}: {:?}",
                    copies(&q, 'c', v)
                );
            }
            assert!(phase(&q, "x1").ended().is_none(), "{:?}", phase(&q, "x1"));
        })
    })
    .unwrap();
}

// [D] pure (spec §5.4): the consumer of a copy in flight is stopped: the copy is stopping until its job's end, then gone
// (unwanted); no consumer is left waiting on it
#[test]
fn a_stopped_consumer_ends_its_copy_stopping_then_gone() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            up(&q, "r1");
            up(&q, "r2");
            let s = consumer("x1", 'c', "command", Machine::Runner("r2".into()));
            let v = variant_of(&s, "command");
            ensure(&q, row('c', v, "command"));
            frame(&q, "r1", committed(P, &key('c'), v, "command"), 100);
            q.submit_on_owner(s, 101);
            q.tick(101);
            assert!(
                matches!(copy_on(&q, 'c', v, "r2"), Some(CopyState::Copying { .. })),
                "{:?}",
                copies(&q, 'c', v)
            );
            q.stop_on_owner("x1", "test", 102).unwrap();
            let job = match copy_on(&q, 'c', v, "r2") {
                Some(CopyState::Stopping { job, .. }) => job,
                other => panic!("not stopping: {other:?}"),
            };
            frame(
                &q,
                "r2",
                Frame::Imported {
                    copy: job,
                    digest: None,
                    error: Some("cancelled".into()),
                },
                103,
            );
            q.tick(104);
            assert!(
                matches!(copy_on(&q, 'c', v, "r2"), Some(CopyState::Gone { .. })),
                "{:?}",
                copies(&q, 'c', v)
            );
        })
    })
    .unwrap();
}

// [D] pure (spec §8, F2): a stage whose two inputs are on two machines is held on one of them while the other is made
// present there; no text says "different machines"
#[test]
fn no_text_says_different_machines() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            up(&q, "r1");
            up(&q, "r2");
            let mut s = consumer("x1", 'a', "command", Machine::Auto);
            let mut second = s.spec.artifacts[0].clone();
            second.name = "lib".into();
            second.key = forseti::ArtifactKey(key('b'));
            second.build = Some(Box::new(build_spec(&second.key, "command")));
            std::sync::Arc::make_mut(&mut s.spec.artifacts).push(second);
            let v = variant_of(&s, "command");
            for (c, on) in [('a', "r1"), ('b', "r2")] {
                ensure(&q, row(c, v, "command"));
                frame(&q, on, committed(P, &key(c), v, "command"), 100);
            }
            q.submit_on_owner(s, 101);
            q.tick(101);
            let (machine, waits) = held_on(&q, "x1").expect("held on one machine");
            assert!(machine == "r1" || machine == "r2", "{machine}");
            assert_eq!(waits.len(), 1, "{waits:?}");
            let lines = q.wait_lines_on_owner("x1", 102);
            let text = format!(
                "{lines:?} {:?}",
                q.row_on_owner("x1").and_then(|r| r.waiting)
            );
            assert!(!text.contains("different machines"), "{text}");
        })
    })
    .unwrap();
}

// [D] pure: a consumer held on one machine for an input that another machine has is told the input's way, a copy from that
// machine, and not that it is made there
#[test]
fn a_held_consumer_is_told_the_way_of_its_input() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            up(&q, "r1");
            up(&q, "r2");
            let s = consumer("x1", 'a', "command", Machine::Runner("r1".into()));
            let (name, v) = (s.spec.artifacts[0].name.clone(), variant_of(&s, "command"));
            ensure(&q, row('a', v, "command"));
            frame(&q, "r2", committed(P, &key('a'), v, "command"), 100);
            q.submit_on_owner(s, 101);
            q.tick(101);
            assert!(
                matches!(copy_on(&q, 'a', v, "r1"), Some(CopyState::Copying { .. })),
                "{:?}",
                copies(&q, 'a', v)
            );
            let words = told(&q, "x1");
            let way = format!("held on r1 until its inputs are there: {name} is copied from r2 (");
            assert!(words.starts_with(&way), "{words}");
        })
    })
    .unwrap();
}

// [D] pure (spec §5.3 step 5, §8): an input no machine may make (an image built from the tree needs build-net, which
// this machine lacks for the project, and there is no other) refuses the stage with a typed reason whose class names
// the consent; no build job is made
#[test]
fn an_input_no_machine_may_make_names_the_consent() {
    saman::entry(|b2| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b2, dir.path(), None, false);
            local_runner(&q, &["podman"]);
            let mut s = consumer("x1", 'i', "image", Machine::Auto);
            if let Some(b) = std::sync::Arc::make_mut(&mut s.spec.artifacts)[0]
                .build
                .as_mut()
                && let Some(ab) = b.derived.build.as_mut()
            {
                ab.steps = vec![];
                ab.image = Some(forseti::ImageBuild {
                    containerfile: "Containerfile".into(),
                    context: ".".into(),
                    repo: "localhost/ci".into(),
                    digest: None,
                    index: None,
                    allow: vec![],
                });
            }
            std::sync::Arc::make_mut(&mut s.spec.artifacts)[0].use_ = "toolchain".into();
            q.submit_on_owner(s, 100);
            q.tick(100);
            // no machine is transient: it ends at once, as any job no machine can take, and its end names the consent
            let refusals = match phase(&q, "x1") {
                Phase::Ended(End {
                    how: How::NoMachine(each),
                    ..
                }) => each,
                p => panic!("{p:?}"),
            };
            let local = refusals
                .iter()
                .find(|r| r.machine == LOCAL)
                .unwrap_or_else(|| panic!("{refusals:?}"));
            assert!(
                matches!(local.reason, WaitReason::InputUnreachable { .. }),
                "{local:?}"
            );
            assert_eq!(
                local.class,
                Class::NeedsUser("drgnx jobs allow p build-net mine".into())
            );
            let builds = q.core(|st| {
                st.store
                    .live()
                    .iter()
                    .filter(|j| j.kind == jb::Kind::Build)
                    .count()
            });
            assert_eq!(builds, 0, "no build that can't run");
        })
    })
    .unwrap();
}

// [D] pure (the grammars' load check is sandbox work): an input whose build asks for the `sandbox` feature is made only
// on a machine that has it for the project. Where none has it, the stage is refused with a typed reason naming the
// grant, and no build job is made (the check never runs unsandboxed)
#[test]
fn a_build_that_needs_the_sandbox_is_made_only_where_it_is_granted() {
    saman::entry(|b2| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b2, dir.path(), None, false);
            local_runner(&q, &["podman"]);
            let mut s = consumer("x1", 's', "command", Machine::Auto);
            if let Some(b) = std::sync::Arc::make_mut(&mut s.spec.artifacts)[0].build.as_mut() {
                b.features = vec!["sandbox".into()];
            }
            q.submit_on_owner(s, 100);
            q.tick(100);
            let refusals = match phase(&q, "x1") {
                Phase::Ended(End {
                    how: How::NoMachine(each),
                    ..
                }) => each,
                p => panic!("{p:?}"),
            };
            let local = refusals
                .iter()
                .find(|r| r.machine == LOCAL)
                .unwrap_or_else(|| panic!("{refusals:?}"));
            assert!(
                matches!(
                    &local.reason,
                    WaitReason::InputUnreachable { why, .. }
                        if matches!(**why, forseti::Unreach::NoGrant { ref feature, .. } if feature == "sandbox")
                ),
                "{local:?}"
            );
            assert_eq!(
                local.class,
                Class::NeedsUser(format!(
                    "drgnx runner feature {LOCAL} sandbox on --project p"
                ))
            );
            let builds = q.core(|st| {
                st.store
                    .live()
                    .iter()
                    .filter(|j| j.kind == jb::Kind::Build)
                    .count()
            });
            assert_eq!(builds, 0, "no build that can't run sandboxed");
        })
    })
    .unwrap();
}

// ---- Task 11: base images are pull artifacts

/// The base inputs of a Containerfile whose one `FROM` names `registry.example/fedora` by the digest of key C, for an
/// author ([`crate::runners::check::bases`]), with `p`'s IMAGE allow-list.
fn base_of(c: char, allow: &[String]) -> Vec<forseti::ArtifactUse> {
    let text = format!("FROM registry.example/fedora@sha256:{}\nRUN true\n", key(c));
    crate::runners::check::bases(&text, forseti::Role::Author, false, allow)
}

/// Stage ID of project `p` on ON, whose inputs are BASES.
fn base_consumer(id: &str, on: Machine, bases: Vec<forseti::ArtifactUse>) -> Submit {
    let mut s = stage_job(id, Priority::P3, 64);
    s.place.machine = on;
    s.spec.project = ProjectId::from(P);
    s.spec.artifacts = bases.into();
    s
}

// [D] pure (spec §11 M2): a base image a Containerfile names by digest is an `image` input of kind pull. Present on r1
// (pulled there before), it is copied to r2, where its user runs: no one pulls it there by hand.
#[test]
fn a_base_on_one_runner_is_copied_to_the_other() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            up(&q, "r1");
            up(&q, "r2");
            let bases = base_of('b', &[]);
            assert_eq!(bases.len(), 1, "{bases:?}");
            let s = base_consumer("x1", Machine::Runner("r2".into()), bases);
            let v = variant_of(&s, "image");
            ensure(&q, row('b', v, "image"));
            frame(&q, "r1", committed(P, &key('b'), v, "image"), 100);
            q.submit_on_owner(s, 101);
            q.tick(101);
            assert!(
                matches!(
                    copy_on(&q, 'b', v, "r2"),
                    Some(CopyState::Copying { ref from, .. }) if from == "r1"
                ),
                "{:?}",
                copies(&q, 'b', v)
            );
        })
    })
    .unwrap();
}

// [D] pure (spec §11 M2, M4): a base no machine holds is pulled only where its digest is on the project's `image` list:
// off it, the stage waits naming the command that allows it, and no pull is made
#[test]
fn a_base_not_allowed_names_the_allow_command() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            up(&q, "r1");
            add(&q, "r9", 600);
            let bases = base_of('c', &[]);
            assert_eq!(bases.len(), 1, "{bases:?}");
            let s = base_consumer("x1", Machine::Auto, bases);
            let v = variant_of(&s, "image");
            q.submit_on_owner(s, 101);
            q.tick(101);
            let w = q.row_on_owner("x1").unwrap().waiting.unwrap_or_default();
            let digest = digest_of(&key('c'));
            assert!(
                w.contains(&format!("drgnx jobs allow p image {digest}")),
                "{w}"
            );
            assert_eq!(copy_on(&q, 'c', v, "r1"), None, "no pull off the list");
            // and the second way, after the exact one
            let any = w.find("`drgnx jobs allow p image any`");
            assert!(any.is_some() && w.find(&digest) < any, "{w}");
        })
    })
    .unwrap();
}

// [D] pure (the fleet row `an_image_digest_waits_not_allowed_until_the_user_allows_it`): the same for a plain job, which
// may also run in place on this machine: no machine may take it before the user allows the digest, so it ends at once as
// infra, each machine's refusal with the command, and nothing is pulled; after the allow the next job enters the pull
#[test]
fn a_plain_job_with_a_digest_not_allowed_names_the_allow_command() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            up(&q, "r1");
            let plain = |id: &str| {
                let mut s = job(id, Priority::P3, 64);
                s.spec.project = ProjectId::from(P);
                s.spec.artifacts = base_of('c', &[]).into();
                s
            };
            let v = variant_of(&plain("x1"), "image");
            q.submit_on_owner(plain("x1"), 101);
            q.tick(101);
            let digest = digest_of(&key('c'));
            let command = format!("drgnx jobs allow p image {digest}");
            let refusals = match phase(&q, "x1") {
                Phase::Ended(End {
                    how: How::NoMachine(each),
                    ..
                }) => each,
                p => panic!("{p:?}"),
            };
            let machines: Vec<&str> = refusals.iter().map(|r| r.machine.as_str()).collect();
            assert_eq!(machines, [LOCAL, "r1"], "{refusals:?}");
            for r in &refusals {
                assert_eq!(r.class, Class::NeedsUser(command.clone()), "{r:?}");
            }
            assert_eq!(copy_on(&q, 'c', v, "r1"), None, "no pull off the list");
            q.set_allow_on_owner(&P.into(), "image", &digest, true)
                .unwrap();
            q.submit_on_owner(plain("x2"), 102);
            q.tick(102);
            assert!(
                matches!(copy_on(&q, 'c', v, "r1"), Some(CopyState::Building { .. })),
                "{:?}",
                copies(&q, 'c', v)
            );
        })
    })
    .unwrap();
}

// [D] pure: the job that waits on an input shows why the input's build waits, from the build's own phase (no copy of the
// text): a build whose network entry is new and not allowed names the `jobs allow` command in its consumer's wait too
#[test]
fn a_job_waiting_on_a_build_held_for_an_allow_names_the_allow_command() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            up(&q, "r1");
            let mut s = consumer("x1", 'n', "fetch", Machine::Runner("r1".into()));
            if let Some(build) = std::sync::Arc::make_mut(&mut s.spec.artifacts)[0]
                .build
                .as_mut()
            {
                build.derived.hosts = vec!["crates.io:443".into()];
                build.derived.net_hash = "a".repeat(64);
                build.derived.net_base = Some("b".repeat(64));
            }
            let v = variant_of(&s, "fetch");
            q.submit_on_owner(s, 100);
            q.tick(100);
            q.tick(101);
            let maker = building(&q, 'n', v, "r1");
            let command = "drgnx jobs allow p net crates.io:443";
            let own = q.row_on_owner(&maker).unwrap().waiting.unwrap_or_default();
            assert!(own.contains(command), "the build's own wait: {own}");
            let w = q.row_on_owner("x1").unwrap().waiting.unwrap_or_default();
            assert!(w.contains(&maker), "names the build: {w}");
            assert!(w.contains(command), "names the allow command: {w}");
        })
    })
    .unwrap();
}

// [D] pure (the install proof: `jobs check --wait` waited 55 minutes): a check's follow stops when what is left waits only
// on the user. A build held for a missing `jobs allow` needs the user, and so does the job held for its input: each has the
// typed entry and the command
#[test]
fn a_job_held_for_a_build_that_needs_an_allow_needs_the_user_too() {
    use runstav::methods::runners::NeedsUser;
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            up(&q, "r1");
            let mut s = consumer("x1", 'n', "fetch", Machine::Runner("r1".into()));
            if let Some(build) = std::sync::Arc::make_mut(&mut s.spec.artifacts)[0]
                .build
                .as_mut()
            {
                build.derived.hosts = vec!["crates.io:443".into()];
            }
            let v = variant_of(&s, "fetch");
            q.submit_on_owner(s, 100);
            q.tick(100);
            q.tick(101);
            let maker = building(&q, 'n', v, "r1");
            let want = NeedsUser::Allow {
                entry: "net crates.io:443".into(),
                command: "drgnx jobs allow p net crates.io:443".into(),
            };
            for id in [maker.as_str(), "x1"] {
                let (q2, id2) = (q.clone(), id.to_string());
                let got = q.core(move |st| q2.needs_user_in(st, &id2));
                assert_eq!(got, vec![want.clone()], "{id}");
            }
            // a job that waits for no one needs no one
            q.set_allow_on_owner(&ProjectId::from("p"), "net", "crates.io:443", true)
                .unwrap();
            q.tick(102);
            let (q2, id2) = (q.clone(), maker.clone());
            let got = q.core(move |st| q2.needs_user_in(st, &id2));
            assert!(got.is_empty(), "{got:?}");
        })
    })
    .unwrap();
}

// ---- An input's build goes where it can start (the W3 row's fault 2)

/// S with its input's build marked heavy: a light runner (this machine's) never starts it.
fn heavy_build(mut s: Submit) -> Submit {
    if let Some(b) = std::sync::Arc::make_mut(&mut s.spec.artifacts)[0]
        .build
        .as_mut()
    {
        b.weight = forseti::Weight::Heavy;
    }
    s
}

/// S with its input's build needing MIB of memory to start.
fn build_needs(mut s: Submit, mib: u64) -> Submit {
    if let Some(b) = std::sync::Arc::make_mut(&mut s.spec.artifacts)[0]
        .build
        .as_mut()
    {
        b.mem_mib = forseti::Range {
            min: mib,
            max: mib * 2,
        };
    }
    s
}

/// Consumer X1 is held on this machine for input C, whose build can't start here: the build runs on r1 (its copy there
/// is building, none here), and once r1 commits it, the copy comes here from r1; X1 never ends.
fn built_on_r1_and_copied_here(q: &Arc<Queue>, c: char, v: Variant) {
    assert!(
        !matches!(copy_on(q, c, v, LOCAL), Some(CopyState::Building { .. })),
        "a build here that can't start: {:?}",
        copies(q, c, v)
    );
    assert!(
        matches!(copy_on(q, c, v, "r1"), Some(CopyState::Building { .. })),
        "{:?}",
        copies(q, c, v)
    );
    assert_eq!(held_on(q, "x1").map(|(m, _)| m).as_deref(), Some(LOCAL));
    build_passes(q, "r1", c, v, "command", 105);
    q.tick(106);
    assert!(
        matches!(
            copy_on(q, c, v, LOCAL),
            Some(CopyState::Copying { ref from, .. }) if from == "r1"
        ),
        "{:?}",
        copies(q, c, v)
    );
    assert!(phase(q, "x1").ended().is_none(), "{:?}", phase(q, "x1"));
}

// [D] pure (placement spec §5.3 step 2; the W3 row, try 3): a consumer pinned to this machine needs an input whose build
// is heavy; this machine is a light runner, so the build can never start here. It is built on r1 and copied here; the
// consumer never waits on a build pinned where it can't run
#[test]
fn a_heavy_build_the_light_runner_cant_start_is_made_on_another_and_copied() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            local_runner(&q, &[]);
            up(&q, "r1");
            let s = heavy_build(consumer(
                "x1",
                'h',
                "command",
                Machine::Runner(LOCAL.into()),
            ));
            let v = variant_of(&s, "command");
            q.submit_on_owner(s, 100);
            q.tick(100);
            built_on_r1_and_copied_here(&q, 'h', v);
        })
    })
    .unwrap();
}

// [D] pure (placement spec §5.3 step 2): the same when this machine lacks the memory the build needs to start (its last
// `ready`): the build runs on r1, which has it, and is copied here
#[test]
fn a_build_short_of_memory_here_is_made_on_another_and_copied() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            local_runner(&q, &[]);
            // room for the consumer (a job with no history counts 1 GiB and the 1 GiB cache margin), not for the build
            ready(&q, LOCAL, 2100, &[], &[], 100);
            up(&q, "r1");
            let s = build_needs(
                consumer("x1", 'm', "command", Machine::Runner(LOCAL.into())),
                4000,
            );
            let v = variant_of(&s, "command");
            q.submit_on_owner(s, 100);
            q.tick(100);
            built_on_r1_and_copied_here(&q, 'm', v);
        })
    })
    .unwrap();
}

// [D] pure (`runner switch --jobs off`): no artifact is made on this machine while its jobs are off. A consumer fixed to
// this machine's runner is held nowhere and has no build; one free to move is held on r1, which builds there (this
// machine's build and its copy are never made)
#[test]
fn no_artifact_is_made_here_while_jobs_are_off() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            local_runner(&q, &[]);
            up(&q, "r1");
            q.switches_on_owner(
                runstav::methods::runners::SwitchParams {
                    jobs: Some(false),
                    ..Default::default()
                },
                100,
            );
            let pinned = consumer("x1", 'o', "command", Machine::Runner(LOCAL.into()));
            let v = variant_of(&pinned, "command");
            q.submit_on_owner(pinned, 100);
            let free = consumer("x2", 'p', "command", Machine::Auto);
            let w = variant_of(&free, "command");
            q.submit_on_owner(free, 100);
            q.tick(100);
            assert!(copies(&q, 'o', v).is_empty(), "{:?}", copies(&q, 'o', v));
            assert_eq!(held_on(&q, "x1"), None);
            assert!(
                !copies(&q, 'p', w).iter().any(|(m, _)| m == LOCAL),
                "{:?}",
                copies(&q, 'p', w)
            );
            assert_eq!(held_on(&q, "x2").map(|(m, _)| m).as_deref(), Some("r1"));
        })
    })
    .unwrap();
}

// [D] pure (placement spec §5.3 step 2, the pick): a consumer free to move, whose heavy input this machine can't build,
// goes to r1 with its build there (a build there costs less than the build there and a copy here); nothing is built
// here
#[test]
fn a_consumer_free_to_move_goes_where_its_input_can_be_built() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            local_runner(&q, &[]);
            up(&q, "r1");
            let s = heavy_build(consumer("x1", 'g', "command", Machine::Auto));
            let v = variant_of(&s, "command");
            q.submit_on_owner(s, 100);
            q.tick(100);
            assert!(
                !matches!(copy_on(&q, 'g', v, LOCAL), Some(CopyState::Building { .. })),
                "{:?}",
                copies(&q, 'g', v)
            );
            assert!(
                matches!(copy_on(&q, 'g', v, "r1"), Some(CopyState::Building { .. })),
                "{:?}",
                copies(&q, 'g', v)
            );
            assert_eq!(held_on(&q, "x1").map(|(m, _)| m).as_deref(), Some("r1"));
        })
    })
    .unwrap();
}

// [D] pure (install proof of 2026-12-15: the producer's `committed` came at 00:06, the hub released the consumers at
// 00:15) A consumer held for an input leaves `Held` when the producer runner's `committed` frame is applied: no tick
// between, and the producer's attempt has not ended.
#[test]
fn a_committed_frame_releases_the_consumers_held_for_it_without_a_tick() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            up(&q, "r1");
            let a = consumer("x1", 'c', "command", Machine::Runner("r1".into()));
            let v = variant_of(&a, "command");
            q.submit_on_owner(a, 100);
            q.tick(100);
            assert!(held_on(&q, "x1").is_some(), "{:?}", phase(&q, "x1"));
            // the build's artifact is committed; its attempt has not ended (no `finished`), and no tick runs
            frame(&q, "r1", committed(P, &key('c'), v, "command"), 105);
            assert!(
                held_on(&q, "x1").is_none(),
                "still held after `committed`: {:?}",
                phase(&q, "x1")
            );
        })
    })
    .unwrap();
}

// [D] pure (batch 10, item 3b; proof run ipf5: a 6 GB image copied to `local` on battery, which then refused the job): a
// plan that adds a copy of an input to a machine first passes that machine's "can take this job now" check; `local` on
// battery, with the user's pause for it, makes no copy, and the job goes to the runner that holds the input
#[test]
fn no_copy_goes_to_a_machine_that_cannot_take_the_job() {
    saman::entry(|b2| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b2, dir.path(), None, true);
            up(&q, "r1");
            local_runner(&q, &["podman"]);
            q.set_battery_pause_on_owner(LOCAL, true);
            super::canary_hold::ready_battery(&q, LOCAL, true, 100);
            let v = Variant::Any;
            ensure(&q, row('i', v, "fetch"));
            frame(&q, "r1", committed(P, &key('i'), v, "fetch"), 100);
            q.submit_on_owner(consumer("x1", 'i', "fetch", Machine::Auto), 101);
            q.tick(101);
            assert_eq!(copy_on(&q, 'i', v, LOCAL), None, "{:?}", copies(&q, 'i', v));
            let on = held_on(&q, "x1").map(|(m, _)| m);
            assert_ne!(on.as_deref(), Some(LOCAL), "held for inputs on local");
            let row = q.row_on_owner("x1").unwrap();
            assert_eq!(row.machine.as_deref(), Some("r1"), "{row:?}");
            // the rule itself: `local` on battery is no candidate and says why, whatever the pick would have chosen
            let q2 = q.clone();
            let (cands, off) = q.core(move |st| {
                let qj = st.job("x1").unwrap();
                let at = Some((101, forseti::Priority::P3));
                q2.candidates(st, &Queue::forseti_job(&qj), &qj, at)
            });
            assert!(cands.iter().all(|c| c.name != LOCAL), "{cands:?}");
            assert!(
                off.iter()
                    .any(|r| r.machine == LOCAL && r.reason == forseti::WaitReason::OnBattery),
                "{off:?}"
            );
        })
    })
    .unwrap();
}

// [D] pure (C18 of the concurrency audit) A build whose job did not enter the store (the last build of that id is still
// stopping) is no build under way: the copy stays wanted and the consumer waits for a build that exists, never for a
// `BuildEnded` of a job that was never made. (A build of that id that goes on is taken:
// `a_held_consumer_whose_copy_row_is_lost_waits_on_the_same_build`.)
#[test]
fn a_build_that_did_not_enter_leaves_the_copy_wanted() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            up(&q, "r1");
            let a = consumer("x1", 'c', "command", Machine::Runner("r1".into()));
            let v = variant_of(&a, "command");
            // a job of the build's own id stops on r1: the build's job can't enter beside it
            let bid = crate::runners::queue::inputs::build_id(P, &key('c'), v, "r1");
            let mut old = stage_job(&bid, Priority::P3, 64);
            old.place.machine = Machine::Runner("r1".into());
            q.submit_on_owner(old, 100);
            q.tick(100);
            let p = q.stop_on_owner(&bid, "you", 101);
            assert!(matches!(p, Ok(Phase::Stopping { .. })), "{p:?}");
            q.submit_on_owner(a, 102);
            q.tick(102);
            assert!(
                matches!(copy_on(&q, 'c', v, "r1"), Some(CopyState::Wanted { .. })),
                "the copy has no build: {:?}",
                copy_on(&q, 'c', v, "r1")
            );
        })
    })
    .unwrap();
}

// [D] pure (C16 of the concurrency audit) The user moves a consumer that is held for its inputs on r1 to r2: the inputs
// it wanted on r1 are wanted no more (the move is the event), and it is held for the inputs on r2 only.
#[test]
fn a_held_consumer_that_is_moved_lets_go_of_its_inputs_on_the_old_machine() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            up(&q, "r1");
            up(&q, "r2");
            let a = consumer("x1", 'c', "command", Machine::Runner("r1".into()));
            let v = variant_of(&a, "command");
            q.submit_on_owner(a, 100);
            q.tick(100);
            assert_eq!(held_on(&q, "x1").map(|h| h.0).as_deref(), Some("r1"));
            q.move_job_on_owner("x1", Machine::Runner("r2".into()), "the user")
                .unwrap();
            q.tick(101);
            assert_eq!(
                held_on(&q, "x1").map(|h| h.0).as_deref(),
                Some("r2"),
                "{:?}",
                phase(&q, "x1")
            );
            let wanted_on_r1 = match copy_on(&q, 'c', v, "r1") {
                Some(CopyState::Wanted { by } | CopyState::Building { by, .. }) => {
                    by.contains("x1")
                }
                _ => false,
            };
            assert!(!wanted_on_r1, "{:?}", copy_on(&q, 'c', v, "r1"));
        })
    })
    .unwrap();
}

// ---- The look-ahead: every input a check needs is asked at once (speed step 1)

/// Runner NAME linked and ready with only FREE_MIB of memory free.
fn up_small(q: &Arc<Queue>, name: &str, free_mib: i64) {
    add(q, name, 600);
    hello(q, name, true, 100);
    ready(q, name, free_mib, &[], &[], 100);
}

/// The first stage X1 pinned to RUNNER (it uses no artifact).
fn first_stage(runner: &str) -> Submit {
    let mut first = stage_job("x1", Priority::P3, 64);
    first.place.machine = Machine::Runner(runner.into());
    first.spec.project = ProjectId::from(P);
    first
}

/// Stage ID that waits for job NEEDS and uses the artifact of key C (its build needs MIB of memory to start).
fn later_stage(id: &str, needs: &str, c: char, mib: u64) -> Submit {
    let mut s = build_needs(consumer(id, c, "command", Machine::Auto), mib);
    s.spec.needs = vec![forseti::JobId(needs.into())];
    s
}

// [D] pure: the machine of the stage a later stage waits for cannot start the artifact's build now (its memory is short:
// a heavy `build` holds it). The build is queued there at once, not only when it fits: the later stage is held, the build
// job exists and waits for its room
#[test]
fn an_artifact_that_cannot_start_now_is_queued_at_once() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            up_small(&q, "r1", 300);
            let later = later_stage("x2", "x1", 'm', 512);
            let v = variant_of(&later, "command");
            q.submit_on_owner(first_stage("r1"), 100);
            q.submit_on_owner(later, 100);
            q.tick(100);
            let copy = copy_on(&q, 'm', v, "r1");
            assert!(matches!(copy, Some(CopyState::Building { .. })), "{copy:?}");
            assert!(matches!(phase(&q, "x2"), Phase::Held(Held::Needs(_))));
        })
    })
    .unwrap();
}

// [D] pure: `jobs why` of a stage that is held for its build says what the build waits for, in the words of `jobs --once`
#[test]
fn why_of_a_held_stage_says_what_its_build_waits_for() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            // the stage's build (g) waits for an input of its own (d)
            up(&q, "r1");
            let mut stage = nested(64);
            stage.spec.needs = vec![];
            let v = variant_of(&stage, "command");
            q.submit_on_owner(stage, 100);
            q.tick(100);
            assert!(
                matches!(phase(&q, "x2"), Phase::Held(Held::Inputs { .. })),
                "{:?}",
                phase(&q, "x2")
            );
            let build = building(&q, 'g', v, "r1");
            let row = q.row_on_owner("x2").unwrap().waiting.unwrap_or_default();
            assert!(row.contains(&format!("its build {build} waits: ")), "{row}");
            let why = q.why("x2").await.unwrap();
            assert!(why[0].text.contains(&row), "{why:?} does not say: {row}");
        })
    })
    .unwrap();
}

// [D] pure: a stage two steps behind the placed one (x3 needs x2, x2 needs x1) has its artifact asked at once too, from
// the machine of the placed stage at the end of the chain
#[test]
fn a_stage_two_steps_behind_has_its_artifact_asked_at_once() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            up(&q, "r1");
            let mut mid = stage_job("x2", Priority::P3, 64);
            mid.spec.project = ProjectId::from(P);
            mid.spec.needs = vec![forseti::JobId("x1".into())];
            let last = later_stage("x3", "x2", 'c', 64);
            let v = variant_of(&last, "command");
            q.submit_on_owner(first_stage("r1"), 100);
            q.submit_on_owner(mid, 100);
            q.submit_on_owner(last, 100);
            q.tick(100);
            let copy = copy_on(&q, 'c', v, "r1");
            assert!(matches!(copy, Some(CopyState::Building { .. })), "{copy:?}");
        })
    })
    .unwrap();
}

/// A stage X2 that waits for X1 and uses artifact G (key `g`), whose build in turn uses artifact D (key `d`, with its
/// own build). G's build needs more memory than r1 has free, so its job can't be placed now.
fn nested(g_mib: u64) -> Submit {
    let mut s = later_stage("x2", "x1", 'g', g_mib);
    let kd = forseti::ArtifactKey(key('d'));
    let dep = forseti::ArtifactUse {
        name: "dep".into(),
        kind: "command".into(),
        use_: "ro".into(),
        at: None,
        key: kd.clone(),
        route: None,
        build: Some(Box::new(build_spec(&kd, "command"))),
    };
    if let Some(g) = std::sync::Arc::make_mut(&mut s.spec.artifacts)[0]
        .build
        .as_mut()
    {
        g.artifacts = vec![dep].into();
    }
    s
}

// [D] pure: the inputs of an artifact's own build are asked with it, in the same pass (the chain image, deps, grammars is
// asked at once, each build held only for its own inputs), also when the first build cannot be placed now
#[test]
fn the_inputs_of_an_artifacts_build_are_asked_with_it() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            up_small(&q, "r1", 300);
            let s = nested(512);
            let v = variant_of(&s, "command");
            q.submit_on_owner(first_stage("r1"), 100);
            q.submit_on_owner(s, 100);
            q.tick(100);
            let g = copy_on(&q, 'g', v, "r1");
            assert!(matches!(g, Some(CopyState::Building { .. })), "{g:?}");
            let d = copy_on(&q, 'd', v, "r1");
            assert!(matches!(d, Some(CopyState::Building { .. })), "{d:?}");
        })
    })
    .unwrap();
}

// [D] pure: two checks want one artifact (x2 and x3 wait for x1). The one build is shared; the check that is stopped
// leaves it to the other; when the last one is stopped the build is unwanted (the existing rule: its copy ends)
#[test]
fn a_stopped_check_leaves_a_shared_look_ahead_build_to_the_other() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            up_small(&q, "r1", 300);
            let a = later_stage("x2", "x1", 'm', 512);
            let v = variant_of(&a, "command");
            q.submit_on_owner(first_stage("r1"), 100);
            q.submit_on_owner(a, 100);
            q.submit_on_owner(later_stage("x3", "x1", 'm', 512), 100);
            q.tick(100);
            match copy_on(&q, 'm', v, "r1") {
                Some(CopyState::Building { by, .. }) => {
                    assert_eq!(by, ["x2", "x3"].map(String::from).into_iter().collect())
                }
                other => panic!("{other:?}"),
            }
            q.stop_on_owner("x2", "test", 101).unwrap();
            match copy_on(&q, 'm', v, "r1") {
                Some(CopyState::Building { by, .. }) => {
                    assert_eq!(by, ["x3"].map(String::from).into_iter().collect())
                }
                other => panic!("the build of the other check went: {other:?}"),
            }
            q.stop_on_owner("x3", "test", 102).unwrap();
            q.tick(103);
            let left = copy_on(&q, 'm', v, "r1");
            assert!(
                !matches!(
                    left,
                    Some(CopyState::Building { .. } | CopyState::Wanted { .. })
                ),
                "{left:?}"
            );
        })
    })
    .unwrap();
}

// ---- A red build is the answer for the tree it ran on. A build may read files of the tree that its artifact's key does not
// hold (the script that builds the grammars compiles the hub), so another tree with the same key may pass

/// Consumer ID of the command artifact `c` on r1, from the tree whose inputs have the key TREE.
fn from_tree(id: &str, tree: &str) -> Submit {
    let mut s = consumer(id, 'c', "command", Machine::Runner("r1".into()));
    s.inputs = Some(frozen(tree, 0));
    s
}

/// The build that makes `c` for consumers of [`from_tree`].
fn build_of_c() -> String {
    let v = variant_of(&from_tree("x", "T"), "command");
    crate::runners::queue::inputs::build_id(P, &key('c'), v, "r1")
}

/// The attempt of `c`'s build that r1 has ends red at NOW, ERR the last line of its output.
fn build_is_red(q: &Queue, err: &str, now: u64) {
    let r = current(q, &build_of_c());
    admitted(q, "r1", &r, 256, now);
    sync_done(q, "r1", &r, now);
    started(q, "r1", &r, now);
    let result = json!({
        "verdict": "Red",
        "step": { "index": 1, "of": 1, "exit": 101, "signal": null, "tail": [err] },
    });
    frame(q, "r1", Frame::Finished { r, result }, now);
    q.tick(now + 1);
}

/// Consumer ID from TREE comes at NOW: whether `c`'s build goes on after it.
fn builds_for(q: &Queue, id: &str, tree: &str, now: u64) -> bool {
    q.submit_on_owner(from_tree(id, tree), now);
    q.tick(now);
    q.tick(now + 1);
    phase(q, &build_of_c()).ended().is_none()
}

/// The words that consumer ID is told: why it waits, or its end.
fn told(q: &Queue, id: &str) -> String {
    if let Some(end) = phase(q, id).ended() {
        return format!("{:?}", end.verdict);
    }
    let id = id.to_string();
    q.core(move |st| Queue::wait_words(st, &st.job(&id).expect("a live job")))
}

// [D] pure: the build ended red on tree A. A consumer from tree B builds it, one from tree A does not (b).
#[test]
fn a_red_build_of_one_tree_is_built_again_by_another() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            up(&q, "r1");
            assert!(builds_for(&q, "x1", "A", 100));
            build_is_red(&q, "error: A", 110);
            assert!(builds_for(&q, "x2", "B", 120), "{}", told(&q, "x2"));
        })
    })
    .unwrap();
}

// [D] pure: new consumers from the tree the build was red on do not start it again, and are told the build, its last error
// and that it is this tree's.
#[test]
fn a_red_build_is_not_built_again_by_its_own_tree() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            up(&q, "r1");
            assert!(builds_for(&q, "x1", "A", 100));
            build_is_red(&q, "error: A", 110);
            for (id, now) in [("x2", 120), ("x3", 130)] {
                assert!(!builds_for(&q, id, "A", now), "{id} started it again");
                let words = told(&q, id);
                for word in [build_of_c().as_str(), "error: A", "for this tree"] {
                    assert!(words.contains(word), "{word}: {words}");
                }
            }
        })
    })
    .unwrap();
}

// [D] pure: each tree's red end is kept, not only the last one: after A and B, neither builds it a second time, and each
// is told its own error.
#[test]
fn a_build_keeps_the_red_end_of_each_tree() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            up(&q, "r1");
            assert!(builds_for(&q, "x1", "A", 100));
            build_is_red(&q, "error: A", 110);
            assert!(builds_for(&q, "x2", "B", 120), "{}", told(&q, "x2"));
            build_is_red(&q, "error: B", 130);
            for (id, tree, now) in [("x3", "A", 140), ("x4", "B", 150)] {
                assert!(!builds_for(&q, id, tree, now), "{tree} built it again");
                let words = told(&q, id);
                assert!(words.contains(&format!("error: {tree}")), "{words}");
            }
        })
    })
    .unwrap();
}

// [D] pure: consumers from two trees wait on one build, which runs on the first one's tree. Its red ends the consumers of
// that tree only: the other one builds it on its own.
#[test]
fn a_red_build_ends_the_waiting_consumers_of_its_tree_only() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            up(&q, "r1");
            assert!(builds_for(&q, "x1", "A", 100));
            assert!(builds_for(&q, "x2", "B", 102));
            build_is_red(&q, "error: A", 110);
            q.tick(112);
            assert!(phase(&q, "x1").ended().is_some(), "the build was its own");
            let other = phase(&q, "x2");
            assert!(other.ended().is_none(), "{other:?}");
            assert!(phase(&q, &build_of_c()).ended().is_none(), "no new build");
        })
    })
    .unwrap();
}
