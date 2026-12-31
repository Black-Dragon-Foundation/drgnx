//! The features a job needs and the runners that offer them: a probe's facts, the user's opt-ins per project and
//! machine, and the reasons a job waits for them.
//! test-pattern: [D] pure: a queue fed by hand (`feature_queue`, `test_queue`), no runner process.

use super::*;

// [D] pure: a Linux runner has the features its probe offered, not the job's: a `gpu` job is
// not placed on a runner whose probe lacks it, and is once its probe offers it
#[test]
fn a_linux_runner_has_only_its_probes_features() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let feature = "gpu";
            {
                let dir = tempfile::tempdir().unwrap();
                let (q, _rx) = test_queue(b, dir.path(), None, true);
                add(&q, "r1", 600);
                hello(&q, "r1", true, 100);
                settle_room(&q, "r1", 8000, 100);
                let probe = |features: &[&str]| Frame::ProbeResult {
                    facts: None,
                    missing: vec![],
                    limits: None,
                    features: features.iter().map(|f| f.to_string()).collect(),
                    mem_available_mib: 16_384,
                };
                frame(&q, "r1", probe(&["podman"]), 100);
                let mut s = job("x1", Priority::P3, 64);
                s.spec.features = vec![feature.into()];
                q.submit_on_owner(s, 100);
                q.tick(100);
                let row = q.row_on_owner("x1").unwrap();
                assert_eq!(row.machine, None, "{feature}: {row:?}");
                frame(&q, "r1", probe(&["podman", feature]), 101);
                q.tick(101);
                let row = q.row_on_owner("x1").unwrap();
                assert_eq!(row.machine.as_deref(), Some("r1"), "{feature}: {row:?}");
            }
        })
    })
    .unwrap();
}

// [D] pure (Task 33): a job no machine can take for a missing device waits saying, per machine, what is missing
#[test]
fn a_job_waits_naming_the_missing_device_per_runner() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let (_d, q) = feature_queue(b, &["podman"], &["kvm"], "drgnx");
            q.tick(100);
            let waiting = q.row_on_owner("x1").unwrap().waiting.unwrap_or_default();
            assert!(waiting.contains("r1: no /dev/kvm"), "{waiting}");
        })
    })
    .unwrap();
}

// [D] pure: a job whose tree is in no registered project never goes to a runner, even one that is free while this
// machine is busy: it waits saying why; the same job of a registered project goes
#[test]
fn an_unregistered_job_waits_as_not_registered() {
    saman::entry(|b| {
    saman::block_on_current(async move {
        let dir = tempfile::tempdir().unwrap();
        let (q, _rx) = test_queue(b, dir.path(), None, true);
        add(&q, "r1", 600);
        hello(&q, "r1", true, 100);
        let mut s = job("x1", Priority::P3, 64);
        s.place.unregistered = Some("its tree is in no registered project".into());
        q.submit_on_owner(s, 100);
        assert_eq!(placed(&q, 100), None);
        // the wait names every machine with its refusal (this one busy, the runner refusing the unregistered tree)
        assert_eq!(
            q.row_on_owner("x1").unwrap().waiting.as_deref(),
            Some(
                "local: every job slot of the machine is in use; r1: its tree is in no registered project"
            )
        );
        let mut s = job("x2", Priority::P3, 64);
        s.spec.project = ProjectId::from("p1");
        q.submit_on_owner(s, 101);
        q.tick(101);
        assert_eq!(q.row_on_owner("x2").unwrap().machine.as_deref(), Some("r1"));
    });
}).unwrap();
}

// [D] pure: an opt-in feature (`render`, with the GPU its probe found) is offered to a job of the project it was
// enabled for, on a `mine` runner only; the same enabling on `my-cloud` or `shared` offers nothing
#[test]
fn a_feature_is_offered_only_when_enabled_on_a_mine_runner() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let (_d, q) = feature_queue(b, &["podman", "gpu"], &["render"], "drgnx");
            assert_eq!(placed(&q, 100), None, "nothing enabled");
            enable(&q, &[(Feature::Render, "drgnx")]);
            for trust in [RunnerTrust::MyCloud, RunnerTrust::Shared] {
                q.set_runner_on_owner("r1", trust, Accept::All);
                assert_eq!(placed(&q, 101), None, "{trust:?}");
            }
            q.set_runner_on_owner("r1", RunnerTrust::Mine, Accept::All);
            assert_eq!(placed(&q, 102).as_deref(), Some("r1"));
        })
    })
    .unwrap();
}

// [D] pure: an opt-in for one project does not reach a job of another (the waiting reason is `features`)
#[test]
fn an_opt_in_for_one_project_refuses_another() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let (_d, q) = feature_queue(b, &["podman", "gpu"], &["render"], "b");
            enable(&q, &[(Feature::Render, "a")]);
            assert_eq!(placed(&q, 100), None);
            enable(&q, &[(Feature::Render, "a"), (Feature::Render, "b")]);
            assert_eq!(placed(&q, 101).as_deref(), Some("r1"));
        })
    })
    .unwrap();
}

// [D] pure: `fuse` is offered only with the device and the user's opt-in for the job's project, and on a `mine` runner
#[test]
fn fuse_needs_the_device_the_opt_in_and_a_mine_runner() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let (_d, q) = feature_queue(b, &["podman", "fuse"], &["fuse"], "drgnx");
            assert_eq!(placed(&q, 100), None, "no opt-in");
            enable(&q, &[(Feature::Fuse, "other")]);
            assert_eq!(placed(&q, 101), None, "another project's");
            enable(&q, &[(Feature::Fuse, "drgnx")]);
            assert_eq!(placed(&q, 102).as_deref(), Some("r1"));
            let (_d, q) = feature_queue(b, &["podman"], &["fuse"], "drgnx");
            enable(&q, &[(Feature::Fuse, "drgnx")]);
            assert_eq!(placed(&q, 100), None, "no device");
            let (_d, q) = feature_queue(b, &["podman", "fuse"], &["fuse"], "drgnx");
            q.set_runner_on_owner("r1", RunnerTrust::MyCloud, Accept::All);
            enable(&q, &[(Feature::Fuse, "drgnx")]);
            assert_eq!(placed(&q, 100), None, "not the user's own machine");
        })
    })
    .unwrap();
}

// [D] pure: `kvm` on a `my-cloud` runner (a `shared` one takes no private job at all) needs the hub's opt-in and the runner's own, both naming the job's project
#[test]
fn kvm_on_a_shared_runner_needs_both_opt_ins() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            // the hub's opt-in only
            let (_d, q) = feature_queue(b, &["podman", "kvm"], &["kvm"], "drgnx");
            q.set_runner_on_owner("r1", RunnerTrust::MyCloud, Accept::All);
            enable(&q, &[(Feature::Kvm, "drgnx")]);
            assert_eq!(placed(&q, 100), None, "hub only");
            // the runner's only
            let (_d, q) = feature_queue(b, &["podman", "kvm", "kvm-for:drgnx"], &["kvm"], "drgnx");
            q.set_runner_on_owner("r1", RunnerTrust::MyCloud, Accept::All);
            assert_eq!(placed(&q, 100), None, "runner only");
            // the runner's names another project
            let (_d, q) = feature_queue(b, &["podman", "kvm", "kvm-for:other"], &["kvm"], "drgnx");
            q.set_runner_on_owner("r1", RunnerTrust::MyCloud, Accept::All);
            enable(&q, &[(Feature::Kvm, "drgnx")]);
            assert_eq!(
                placed(&q, 100),
                None,
                "the runner's opt-in is for another project"
            );
            // both
            let (_d, q) = feature_queue(b, &["podman", "kvm", "kvm-for:drgnx"], &["kvm"], "drgnx");
            q.set_runner_on_owner("r1", RunnerTrust::MyCloud, Accept::All);
            enable(&q, &[(Feature::Kvm, "drgnx")]);
            assert_eq!(placed(&q, 100).as_deref(), Some("r1"), "both");
        })
    })
    .unwrap();
}

// [D] pure: on a `mine` runner `kvm` is a probe fact, offered to any project with nothing enabled
#[test]
fn kvm_on_a_mine_runner_is_a_probe_fact() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let (_d, q) = feature_queue(b, &["podman", "kvm"], &["kvm"], "anything");
            assert_eq!(placed(&q, 100).as_deref(), Some("r1"));
        })
    })
    .unwrap();
}

// [D] pure: a job that needs `udmabuf` is not placed on a runner whose probe found the device until the user
// enables it for the job's project
#[test]
fn a_job_needing_an_unoffered_feature_waits_as_features() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let (_d, q) = feature_queue(b, &["podman", "udmabuf"], &["udmabuf"], "drgnx");
            assert_eq!(placed(&q, 100), None);
            enable(&q, &[(Feature::Udmabuf, "drgnx")]);
            assert_eq!(placed(&q, 101).as_deref(), Some("r1"));
        })
    })
    .unwrap();
}
