//! The output pool's scratch lease in a planned check (docs/develop/ci.md, "Scratch followers"; cache design P3 and P5).

use super::*;
use forseti::OutputsMode::{Keep, Scratch};

fn pack() -> String {
    format!(
        r#"jobs = 1
project = "hello"

[toolchains.gcc]
image = "registry.example/fedora:45@sha256:{D}"

[[artifact]]
name = "fixtures"
kind = "command"
toolchain = "gcc"
inputs = ["src/**"]
steps = [["make", "O={{build}}"]]
keep = {{ from = "{{build}}", paths = ["bin/**"] }}
outputs-share = "objects"
outputs-mode = "scratch"
after = ["compile"]

[[stage]]
name = "compile"
preset = "cargo"
toolchain = "gcc"
outputs-share = "objects"
run = ["true"]

[[stage]]
name = "suite"
preset = "cargo"
toolchain = "gcc"
needs = ["compile"]
outputs-share = "objects"
outputs-mode = "scratch"
run = ["true"]

[[stage]]
name = "shard"
toolchain = "gcc"
uses = [{{ artifact = "fixtures", use = "ro" }}]
run = ["true"]
"#
    )
}

fn plan_pack(w: &[&str]) -> Vec<Planned> {
    let mut out = vec![];
    saman::entry(|b| {
        let f = jobpack::discover(b, Role::Author, &Text(pack()))
            .unwrap()
            .unwrap();
        out = plan_with(b, &f, Role::Author, false, "stamp-a", w).unwrap();
    })
    .unwrap();
    out
}

fn stage<'a>(p: &'a [Planned], name: &str) -> &'a Planned {
    p.iter().find(|x| x.stage == name).unwrap()
}

// [D] A stage's `outputs-mode` reaches its job: the producer keeps its folder (the default), the follower views it.
#[test]
fn a_stages_outputs_mode_reaches_its_job() {
    let p = plan_pack(&["suite"]);
    assert_eq!(stage(&p, "compile").job.derived.outputs_mode, Keep);
    assert_eq!(stage(&p, "suite").job.derived.outputs_mode, Scratch);
}

// [D] (cache design P5: the conformance artifact built 26 GB in a cold folder) A command artifact with `outputs-share` and
// `outputs-mode = "scratch"` builds as a view of the pool folder of its share: its job carries the share, the mode and the
// output folders the producer's preset declares (the folder the producer built in, found by its name and role), so the
// runner lends it the producer's newest folder and the build compiles what the producer did not.
#[test]
fn a_scratch_artifact_builds_in_the_share_of_its_producer() {
    let p = plan_pack(&["shard"]);
    let used = &stage(&p, "shard").job.artifacts;
    let build = used
        .iter()
        .find(|u| u.name == "fixtures")
        .and_then(|u| u.build.as_ref())
        .expect("the use carries the job that builds the artifact");
    assert_eq!(build.derived.outputs_share, "objects");
    assert_eq!(build.derived.outputs_mode, Scratch);
    let producer: Vec<&str> = stage(&p, "compile")
        .job
        .derived
        .outputs
        .iter()
        .map(|o| o.name.as_str())
        .collect();
    let lent: Vec<&str> = build
        .derived
        .outputs
        .iter()
        .map(|o| o.name.as_str())
        .collect();
    assert!(!lent.is_empty(), "no output folder to view");
    assert_eq!(
        lent, producer,
        "the artifact views the producer's output folders"
    );
}

// [D] An artifact's `after` is an order of the check: the stage that uses it comes after the stage, and the check plans the
// stage with it, though the words name only the consumer.
#[test]
fn a_stage_that_uses_a_scratch_artifact_comes_after_its_after_stage() {
    let p = plan_pack(&["shard"]);
    assert_eq!(stage(&p, "shard").needs, ["compile"]);
    assert!(
        p.iter().any(|x| x.stage == "compile"),
        "the check plans `compile` too"
    );
}

fn scoped_artifact_pack() -> String {
    format!(
        r#"jobs = 1
project = "hello"

[toolchains.gcc]
image = "registry.example/fedora:45@sha256:{D}"

[[artifact]]
name = "fixtures"
kind = "command"
toolchain = "gcc"
inputs = ["src/**"]
steps = [["make", "O={{build}}"]]
keep = {{ from = "{{build}}", paths = ["bin/**"] }}
outputs-share = "compiled"
outputs-mode = "scratch"
after = ["build"]

[[stage]]
name = "build"
toolchain = "gcc"
scope-from = "nextest"
outputs-share = "compiled"
run = ["cargo", "build", "{{scope}}"]

[[stage]]
name = "nextest"
toolchain = "gcc"
needs = ["build"]
scope-from = "nextest"
outputs-share = "compiled"
run = ["cargo", "nextest", "run", "{{scope}}", "{{rows}}"]
select = "args:--filterset={{?expr:{{expr}}:?}}{{?test:test(={{test}}):?}}"
parser = "exit"

[[stage]]
name = "shard"
toolchain = "gcc"
uses = [{{ artifact = "fixtures", use = "ro" }}]
run = ["true"]
"#
    )
}

/// The share of the scratch artifact `fixtures` and the share of the stage `build` that produces it, in a check of WORDS.
fn shares_of(w: &[&str]) -> (String, String) {
    let mut out = (String::new(), String::new());
    saman::entry(|b| {
        let f = jobpack::discover(b, Role::Author, &Text(scoped_artifact_pack()))
            .unwrap()
            .unwrap();
        let p = plan_with(b, &f, Role::Author, false, "stamp-a", w).unwrap();
        let build = stage(&p, "shard")
            .job
            .artifacts
            .iter()
            .find(|u| u.name == "fixtures")
            .and_then(|u| u.build.as_ref())
            .expect("the use carries the job that builds the artifact");
        out = (
            build.derived.outputs_share.clone(),
            stage(&p, "build").job.derived.outputs_share.clone(),
        );
    })
    .unwrap();
    out
}

// [D] (cache design P3, the scoped gap) A scoped check builds in a pool folder of its own: the stage's share carries the
// salt of the scope. The scratch artifact views the folder of that stage, so its share carries the same salt; with no scope
// both carry none.
#[test]
fn a_scratch_artifact_carries_the_scope_salt_of_its_producer() {
    let (artifact, producer) = shares_of(&["shard", "nextest=package(sleipnir)"]);
    assert!(
        producer.starts_with("compiled-") && producer.len() > "compiled-".len(),
        "the producer is salted: {producer}"
    );
    assert_eq!(artifact, producer, "the artifact views the scoped folder");
    let (artifact, producer) = shares_of(&["shard"]);
    assert_eq!(
        (artifact.as_str(), producer.as_str()),
        ("compiled", "compiled")
    );
}
