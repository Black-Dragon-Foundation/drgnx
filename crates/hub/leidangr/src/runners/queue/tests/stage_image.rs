//! The image that the hub names in a `start`: the one of the job's key, for a stage and for an artifact's build
//! (docs/guide/job-packs.md, "The image of a stage"), and the project's `image` list that it must be on.
//!
//! test-pattern: [D] pure: a queue fed by hand (`test_queue`), frames as a runner would send them.

use super::*;
use runstav::methods::runners::NeedsUser;

/// The project of every job here.
const P: &str = "p";

fn digest(c: char) -> String {
    format!("sha256:{}", c.to_string().repeat(64))
}

fn reference(c: char) -> String {
    format!("registry.example/{c}@{}", digest(c))
}

/// Stage ID of `p` whose toolchain is the image of digest C, on hubs whose `runners.image` is [`IMG`].
fn on_digest(id: &str, c: char) -> Submit {
    let mut s = stage_job(id, Priority::P3, 64);
    s.spec.project = ProjectId::from(P);
    s.spec.name = "lint".into();
    s.spec.derived.toolchain = Some(digest(c));
    s.place.images = BTreeMap::from([(digest(c), reference(c))]);
    s
}

/// S with a command artifact in the image of digest C.
fn with_artifact(mut s: Submit, c: char) -> Submit {
    let key = forseti::ArtifactKey("f".repeat(64));
    let mut b = blank_spec("build");
    b.derived.toolchain = Some(digest(c));
    b.derived.build = Some(forseti::ArtifactBuild {
        kind: "command".into(),
        key: key.clone(),
        name: "tool".into(),
        steps: vec![vec!["make".into()]],
        keep: None,
        image: None,
    });
    s.spec.artifacts = vec![forseti::ArtifactUse {
        name: "tool".into(),
        kind: "command".into(),
        use_: "ro".into(),
        at: None,
        key,
        route: None,
        build: Some(Box::new(b)),
    }]
    .into();
    s.place.images.insert(digest(c), reference(c));
    s
}

/// A queue with the runner `r1`, on whose `image` list of `p` are the digests ALLOWED.
fn with_r1(b: &saman::Blocking, dir: &std::path::Path, allowed: &[char]) -> TestQueue {
    let (q, _rx) = test_queue(b, dir, None, true);
    add(&q, "r1", 600);
    hello(&q, "r1", true, 100);
    ready(&q, "r1", 8000, &[], &[], 100);
    for c in allowed {
        q.set_allow_on_owner(&ProjectId::from(P), "image", &digest(*c), true)
            .unwrap();
    }
    q
}

/// The image in the `start` of job ID on `r1`.
fn started_in(q: &Queue, id: &str) -> Option<String> {
    let r = current(q, id);
    q.core(move |st| match Queue::start_frame(st, "r1", &r) {
        Frame::Start { image, .. } => image,
        f => panic!("{f:?}"),
    })
}

fn needs_user(q: &Arc<Queue>, id: &str) -> Vec<NeedsUser> {
    let (q2, id) = (q.clone(), id.to_string());
    q.core(move |st| q2.needs_user_in(st, &id))
}

// [D] pure (the fixture rows on a real runner: a stage on a digest toolchain ran in `runners.image`, and its pass was
// recorded under the key of its own image): the start names the stage's own image, whatever `runners.image` is
#[test]
fn a_stage_starts_in_its_own_toolchains_image() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            for setting in [Some(IMG.to_string()), None] {
                let dir = tempfile::tempdir().unwrap();
                let q = with_r1(b, dir.path(), &['a']);
                let mut s = on_digest("x1", 'a');
                s.place.image = setting.clone();
                q.submit_on_owner(s, 101);
                q.tick(101);
                assert_eq!(started_in(&q, "x1"), Some(reference('a')), "{setting:?}");
            }
        })
    })
    .unwrap();
}

// [D] pure: an artifact's build starts in its own toolchain's image, not in its consumer's: its result lies under the key of
// the first
#[test]
fn an_artifacts_build_starts_in_its_own_image() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let q = with_r1(b, dir.path(), &['a', 'b']);
            q.submit_on_owner(with_artifact(on_digest("x1", 'a'), 'b'), 101);
            tick_pulling(&q, "r1", 101, 3);
            let maker = q
                .core(|st| {
                    st.store
                        .live()
                        .iter()
                        .map(|j| j.id.clone())
                        .find(|id| id != "x1")
                })
                .expect("the artifact's build");
            assert_eq!(started_in(&q, &maker), Some(reference('b')));
        })
    })
    .unwrap();
}

// [D] pure: a stage whose image is an artifact (it runs by image ID), and one whose key names no image, start with the
// hub's own setting as before
#[test]
fn a_stage_with_no_digest_of_its_own_starts_with_the_runners_image() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let q = with_r1(b, dir.path(), &[]);
            let mut by_id = on_digest("x1", 'a');
            by_id.spec.artifacts = vec![forseti::ArtifactUse {
                name: "ci".into(),
                kind: "image".into(),
                use_: "image".into(),
                at: None,
                key: forseti::ArtifactKey("a".repeat(64)),
                route: None,
                build: None,
            }]
            .into();
            by_id.place.images.clear();
            let spec = by_id.spec.clone();
            assert_eq!(by_id.place.image_of(&spec), Some(IMG));
            q.submit_on_owner(stage_job("x2", Priority::P3, 64), 101);
            q.tick(101);
            assert_eq!(started_in(&q, "x2").as_deref(), Some(IMG));
        })
    })
    .unwrap();
}

// [D] pure: a stage on a digest toolchain that a hub before c59 queued: its kept placement has no `images`. It is read, and
// its `start` names no image, so no other image stands in for it (the runner refuses it and says "start it again")
#[test]
fn a_digest_job_that_an_older_hub_queued_starts_in_no_other_image() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let q = with_r1(b, dir.path(), &['a']);
            let mut s = on_digest("x1", 'a');
            let mut kept = serde_json::to_value(&s.place).unwrap();
            assert!(kept.as_object_mut().unwrap().remove("images").is_some());
            s.place = serde_json::from_value(kept).expect("an older placement is read");
            assert_eq!(s.place.image.as_deref(), Some(IMG));
            q.submit_on_owner(s, 101);
            q.tick(101);
            assert_eq!(started_in(&q, "x1"), None);
        })
    })
    .unwrap();
}

// [D] pure: a stage's image must be on its project's `image` list. Off it, the stage waits: the words name the project, the
// stage, the whole reference and the command; it needs the user (so a check with no terminal ends, exit 1); another
// project's list is no help, and other jobs go on. The user's own `runners.image` needs no entry.
#[test]
fn a_stages_image_not_on_the_list_waits_with_the_command() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let q = with_r1(b, dir.path(), &[]);
            q.submit_on_owner(on_digest("x1", 'a'), 101);
            assert_eq!(placed(&q, 101), None, "it was placed");
            let command = format!("ratatoskr jobs allow p image {}", digest('a'));
            let why = q.row_on_owner("x1").unwrap().waiting.unwrap_or_default();
            for word in ["lint", reference('a').as_str(), "which p does", &command] {
                assert!(why.contains(word), "{word}: {why}");
            }
            let entry = NeedsUser::Allow {
                entry: format!("image {}", digest('a')),
                command,
            };
            assert_eq!(needs_user(&q, "x1"), vec![entry]);
            q.submit_on_owner(stage_job("x2", Priority::P3, 64), 102);
            let mut own = on_digest("x3", 'c');
            own.place.image = Some(reference('c'));
            q.submit_on_owner(own, 102);
            tick_pulling(&q, "r1", 102, 3);
            for id in ["x2", "x3"] {
                assert!(q.row_on_owner(id).unwrap().machine.is_some(), "{id}");
            }
            q.set_allow_on_owner(&ProjectId::from("other"), "image", &digest('a'), true)
                .unwrap();
            assert_eq!(placed(&q, 103), None, "another project's list");
            q.set_allow_on_owner(&ProjectId::from(P), "image", &digest('a'), true)
                .unwrap();
            tick_pulling(&q, "r1", 104, 3);
            assert_eq!(placed(&q, 105).as_deref(), Some("r1"));
        })
    })
    .unwrap();
}

// [D] pure: the wait names the exact command first and `image any` as the second way, and the command a person must run
// stays the exact one. With `any` the stage goes, in the image of its key and no other
#[test]
fn a_waiting_stage_names_image_any_as_the_second_way_and_it_works() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let q = with_r1(b, dir.path(), &[]);
            q.submit_on_owner(on_digest("x1", 'a'), 101);
            assert_eq!(placed(&q, 101), None, "it was placed");
            let exact = format!("ratatoskr jobs allow p image {}", digest('a'));
            let why = q.row_on_owner("x1").unwrap().waiting.unwrap_or_default();
            let any = why.find("`ratatoskr jobs allow p image any`");
            assert!(any.is_some() && why.find(&exact) < any, "{why}");
            assert!(
                matches!(needs_user(&q, "x1").as_slice(), [NeedsUser::Allow { command, .. }] if *command == exact),
                "the exact command"
            );
            q.set_allow_on_owner(&ProjectId::from("other"), "image", "any", true)
                .unwrap();
            assert_eq!(placed(&q, 102), None, "another project's list");
            q.set_allow_on_owner(&ProjectId::from(P), "image", "any", true)
                .unwrap();
            tick_pulling(&q, "r1", 103, 3);
            assert_eq!(placed(&q, 104).as_deref(), Some("r1"));
            assert_eq!(started_in(&q, "x1"), Some(reference('a')));
        })
    })
    .unwrap();
}

// [D] pure: a pull that waited for the user goes to the runner with the list as it is at the offer, not as it was when the
// check was planned: the runner checks the same list again, and with the old one it refused what the user had allowed
#[test]
fn a_pull_is_offered_with_the_list_as_it_is_now() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let (mut heard, _link) = add_heard(&q, "r1");
            hello(&q, "r1", true, 100);
            ready(&q, "r1", 8000, &[], &[], 100);
            let mut s = job("x1", Priority::P3, 64);
            s.spec.project = ProjectId::from(P);
            s.spec.derived.build = Some(forseti::ArtifactBuild {
                kind: "image".into(),
                key: forseti::ArtifactKey("a".repeat(64)),
                name: "ci".into(),
                steps: vec![],
                keep: None,
                image: Some(forseti::ImageBuild {
                    containerfile: "Containerfile".into(),
                    context: ".".into(),
                    repo: "registry.example/a".into(),
                    digest: Some(digest('a')),
                    index: None,
                    allow: vec![digest('c')],
                }),
            });
            q.submit_on_owner(s, 100);
            assert_eq!(placed(&q, 100), None, "off the list");
            q.set_allow_on_owner(&ProjectId::from(P), "image", &digest('a'), true)
                .unwrap();
            assert_eq!(placed(&q, 101).as_deref(), Some("r1"));
            q.settle(b);
            let offers = super::writer::bounded(
                "the offer",
                super::disk_pins::frames_heard(&q, "r1", &mut heard, 1, "job"),
            )
            .await;
            // the runner's health check is offered too
            let ours: Vec<&Value> = offers.iter().filter(|f| f["r"]["job"] == "x1").collect();
            assert_eq!(ours.len(), 1, "{offers:?}");
            let list = &ours[0]["spec"]["derived"]["build"]["image"]["allow"];
            assert_eq!(*list, json!([digest('a')]));
        })
    })
    .unwrap();
}

// [D] pure: a stage that also reaches a host off the `net` list says both at once: one round for the user, not two
#[test]
fn a_stage_that_lacks_two_entries_names_both() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let q = with_r1(b, dir.path(), &[]);
            let mut s = on_digest("x1", 'a');
            s.spec.derived.hosts = vec!["crates.io:443".into()];
            q.submit_on_owner(s, 101);
            q.tick(101);
            let entries: Vec<String> = needs_user(&q, "x1")
                .into_iter()
                .map(|n| match n {
                    NeedsUser::Allow { entry, .. } => entry,
                    n => panic!("{n:?}"),
                })
                .collect();
            assert_eq!(
                entries,
                [
                    "net crates.io:443".to_string(),
                    format!("image {}", digest('a'))
                ]
            );
        })
    })
    .unwrap();
}
