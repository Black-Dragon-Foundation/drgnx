//! The image that runs a stage is the image that its key names (docs/guide/job-packs.md, "The image of a stage"): what the
//! plan of a check says of it.

use super::*;

/// A pack of a stage `s` on the toolchain `one` (digest D) that uses the command artifact `tool`, made on the toolchain
/// `two` (digest E), and of a stage `bare` with no toolchain that uses the artifact `made`, which has none either.
fn pack() -> Found {
    let text = format!(
        r#"jobs = 1
project = "hello"

[toolchains.one]
image = "registry.example/one:1@sha256:{D}"

[toolchains.two]
image = "registry.example/two@sha256:{E}"

[[artifact]]
name = "tool"
kind = "command"
toolchain = "two"
inputs = ["src/**"]
steps = [["make", "O={{out}}"]]

[[artifact]]
name = "made"
kind = "command"
inputs = ["src/**"]
steps = [["make", "O={{out}}"]]

[[stage]]
name = "s"
toolchain = "one"
uses = [{{ artifact = "tool", use = "ro" }}]
run = ["true"]

[[stage]]
name = "bare"
uses = [{{ artifact = "made", use = "ro" }}]
run = ["true"]
"#
    );
    let mut out = None;
    saman::entry(|b| {
        out = jobpack::discover(b, Role::Author, &Text(text)).unwrap();
    })
    .unwrap();
    out.expect("a pack")
}

/// Stage S of the pack, planned where `runners.image` is IMAGE.
fn planned(s: &str, image: Option<&str>) -> Planned {
    let mut out = None;
    saman::entry(|b| {
        out = plan_in(b, &pack(), Role::Author, false, ("stamp-a", image), &[s])
            .unwrap()
            .into_iter()
            .find(|p| p.stage == s);
    })
    .unwrap();
    out.expect("the stage")
}

/// The keys of P's records at one tree: its whole-tree unit's.
fn keys(p: &Planned) -> BTreeMap<String, String> {
    p.job
        .stage_id
        .unit_keys(&[], &files_of(&[("src/a.c".to_string(), "b1".to_string())]))
}

// [D] pure: the plan gives the reference of each digest that the stage or a build of its artifacts runs in: the job's spec
// has the digest only, and the runner needs the name too
#[test]
fn a_stages_plan_has_the_reference_of_each_image_it_needs() {
    let p = planned("s", None);
    let want = BTreeMap::from([
        (
            format!("sha256:{D}"),
            format!("registry.example/one:1@sha256:{D}"),
        ),
        (
            format!("sha256:{E}"),
            format!("registry.example/two@sha256:{E}"),
        ),
    ]);
    assert_eq!(p.images, want);
}

// [D] pure: a stage with no toolchain runs in the runners' own image (`runners.image`), so that image is in its key: the
// setting changes, and the pass that the old image made does not answer. The same for an artifact with no toolchain.
#[test]
fn a_stage_with_no_toolchain_is_keyed_by_the_runners_image() {
    let (one, two) = (
        format!("registry.example/x@sha256:{D}"),
        format!("registry.example/x@sha256:{E}"),
    );
    let (a, b) = (planned("bare", Some(&one)), planned("bare", Some(&two)));
    assert_ne!(keys(&a), keys(&b), "the old image's pass answers");
    assert_ne!(a.job.identity, b.job.identity, "a job in flight is joined");
    assert_ne!(
        a.job.artifacts[0].key, b.job.artifacts[0].key,
        "the old image's artifact is used"
    );
    // the start and the runner's check read the same digest and the same reference
    assert_eq!(
        a.job.derived.toolchain.as_deref(),
        Some(format!("sha256:{D}").as_str())
    );
    assert_eq!(a.images.get(&format!("sha256:{D}")), Some(&one));
    assert_eq!(keys(&a), keys(&planned("bare", Some(&one))));
    // a stage that names its toolchain does not read the setting
    assert_eq!(
        keys(&planned("s", Some(&one))),
        keys(&planned("s", Some(&two)))
    );
}

// [D] pure: a tag says nothing of what runs, so a stage in an image named by a tag records no pass, and the check says why
#[test]
fn a_stage_in_an_image_named_by_a_tag_records_no_pass() {
    let p = planned("bare", Some("registry.example/x:latest"));
    assert!(p.job.units.is_none(), "a pass would be recorded");
    assert_eq!(p.job.identity, "", "a job in flight would be joined");
    let note = p.note.unwrap_or_default();
    assert!(
        note.contains("runners.image") && note.contains("registry.example/x:latest"),
        "{note}"
    );
    // with no image set, no real runner runs the stage: it is keyed as it was
    assert!(planned("bare", None).job.units.is_some());
}

// [D] pure: an artifact that an older hub built in another image than its toolchain's lies under its old key. The key of an
// artifact on a digest toolchain is a new one, so it is built again; one on an image artifact keeps its key.
#[test]
fn an_artifact_on_a_digest_toolchain_has_a_new_key() {
    let p = planned("s", None);
    let build = p.job.artifacts[0].build.as_ref().expect("a build");
    assert_eq!(
        build.derived.toolchain.as_deref(),
        Some(format!("sha256:{E}").as_str())
    );
    let mut old = String::new();
    saman::entry(|_| {
        let f = pack();
        let listing = [
            ("src/a.c".to_string(), "b1".to_string()),
            ("Cargo.lock".to_string(), "b2".to_string()),
        ];
        let ki = jobpack::key_inputs(
            &f,
            "tool",
            &listing,
            None,
            &format!("sha256:{E}"),
            vec![],
            &[],
        )
        .unwrap();
        old = forseti::artifact_key(&ki).0;
    })
    .unwrap();
    assert_ne!(p.job.artifacts[0].key.0, old);
}
