//! `exec/start`'s parameters that reach the job's spec: the guard limits, the container's memory and the lane.

use super::*;

/// [D] `stall_s` and `silent_s` on `exec/start` (1 to 86400 each) reach the job and, for a runner, its spec.
#[test]
fn the_guard_limits_reach_the_job_and_a_runner() {
    let p = params(json!({"stall_s": 60, "silent_s": 120}));
    let user = user_job(&None, CheckKind::Other, &p).unwrap();
    assert_eq!((user.stall_s, user.silent_s), (Some(60), Some(120)));
    let mut s = spec(
        Starter::User,
        Path::new("/p"),
        "true",
        Duration::from_secs(5),
    );
    s.user = user;
    let f = s.forseti_spec("x1", "1G", &Default::default());
    assert_eq!(
        (f.derived.stall_s, f.derived.silent_s),
        (Some(60), Some(120))
    );
    let decode = runstav::registry::find("exec/start").unwrap().decode;
    for bad in [json!({"stall_s": 0}), json!({"silent_s": 86_401})] {
        let mut v = json!({"argv": ["true"], "cwd": "/"});
        v.as_object_mut()
            .unwrap()
            .extend(bad.as_object().unwrap().clone());
        assert!(decode(&v).is_err(), "{v}");
    }
}

/// [D] `mem_mib` on `exec/start` (Task 31, `jobs run --mem`): the user's container job reserves that much in the
/// scheduler (its unit takes no `memory_max`), an agent's request for it is refused, and 0 is no size.
#[test]
fn a_container_jobs_mem_reaches_the_reservation_and_only_the_user_sets_it() {
    let p = params(json!({"kind": "container", "image": "ci", "mem_mib": 6144}));
    let user = user_job(&None, CheckKind::Container, &p).unwrap();
    assert_eq!(user.mem_mib, Some(6144));
    let mut s = spec(
        Starter::User,
        Path::new("/p"),
        "true",
        Duration::from_secs(5),
    );
    s.user = user;
    assert_eq!(
        s.forseti_spec("x1", "1G", &Default::default()).mem_mib.max,
        6144
    );
    let e = user_job(&Some("s1".into()), CheckKind::Container, &p).unwrap_err();
    assert!(e.message.starts_with("mem_mib:"), "{}", e.message);
    let decode = runstav::registry::find("exec/start").unwrap().decode;
    let zero = json!({"argv": ["true"], "cwd": "/", "mem_mib": 0});
    assert!(decode(&zero).is_err());
}

/// [D] `lane` and `whole_machine` on `exec/start` (design §5.6): a timing run is an island run unless it asks for the
/// whole machine, which needs the timing lane and a named machine; the lane reaches the job's spec.
#[test]
fn the_lane_reaches_the_spec() {
    let lane = |v| lane_of(&params(v));
    assert_eq!(lane(json!({})).unwrap(), forseti::Lane::Work);
    assert_eq!(
        lane(json!({"lane": "timing"})).unwrap(),
        forseti::Lane::Timing { pinned: Some(0) }
    );
    assert_eq!(
        lane(json!({"lane": "timing", "whole_machine": true, "machine": "desktop"})).unwrap(),
        forseti::Lane::Timing { pinned: None }
    );
    for bad in [
        json!({"whole_machine": true, "machine": "desktop"}),
        json!({"lane": "timing", "whole_machine": true}),
        json!({"lane": "timing", "whole_machine": true, "machine": "auto"}),
    ] {
        assert!(lane(bad.clone()).is_err(), "{bad}");
    }
    let mut s = spec(
        Starter::User,
        Path::new("/p"),
        "true",
        Duration::from_secs(5),
    );
    s.place.lane = forseti::Lane::Timing { pinned: None };
    assert_eq!(
        s.forseti_spec("x1", "1G", &Default::default()).lane,
        forseti::Lane::Timing { pinned: None }
    );
}

/// [D] (the escape rows `image-not-on-the-list` and `image-by-tag-not-digest`) a container job whose image is not on the
/// allow-list, or is on it by a tag and not a digest, is refused by the start itself, before the queue holds it: the
/// start answers the refusal, no job is left, and nothing waits to fail later.
#[test]
fn a_container_image_off_the_list_or_by_tag_is_refused_at_submit() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let d = tempfile::tempdir().unwrap();
            let r = open(b, d.path());
            let mut off = container_spec(d.path());
            off.container.as_mut().unwrap().image = "evil".into();
            let mut by_tag = container_spec(d.path());
            by_tag.container.as_mut().unwrap().caps.images[0].image =
                "registry.example/tools:1".into();
            for (what, spec) in [("off the list", off), ("by tag", by_tag)] {
                let e = r.start(spec).await.expect_err(what);
                assert!(!e.message.is_empty(), "{what}: the refusal says why");
            }
            assert!(
                r.list(None, false).await.unwrap().is_empty(),
                "a refused image leaves no job"
            );
        })
    })
    .unwrap();
}

/// [D] `jobs run --image NAME` runs in the image that the allow-list holds for NAME, also where `runners.image` names
/// another: that setting is for a job that names no image.
#[test]
fn a_named_image_is_the_jobs_whatever_the_runners_image_is() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let d = tempfile::tempdir().unwrap();
            let r = open(b, d.path());
            let mut s = container_spec(d.path());
            s.place.image = Some(format!("registry.example/other@sha256:{}", "b".repeat(64)));
            let id = r.start(s).await.unwrap();
            let job = r.queue().unwrap().job(&id).await.unwrap().unwrap();
            assert_eq!(job.place.image.as_deref(), Some(REF));
        })
    })
    .unwrap();
}
