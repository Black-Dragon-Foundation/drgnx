//! test-pattern: pure (D): pack texts are values the test gives. The pack keys `outputs-mode` and `after` (the output pool's
//! scratch lease and the artifact's order; docs/guide/job-packs.md) parse, are refused when they are wrong, expand into the
//! stages that use the artifact, and are scheduling-only. The last tests are the pack's own rule for a scratch follower, on a
//! small pack and on drgnx's own pack as it will be with the keys (`.claude/tmp/cache-b-pack.patch`).

use forseti::Canon;
use toml_edit::{Array, DocumentMut, value};
use vordr::jobs::{FILE, JobPack, lint, load};

const D: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const REAL: &str = include_str!("../../../../.drgnx/jobs.toml");

/// A small pack: the stage `build` (share `compiled`), the stage `suite` (the same share, EXTRA lines), the artifact `bin`
/// (EXTRA_ARTIFACT lines) and the stage `shard`, which uses `bin` and names no `needs`.
fn pack(build_run: &str, suite_run: &str, extra: &str, extra_artifact: &str) -> String {
    format!(
        r#"jobs = 1
project = "demo"

[toolchains.t]
image = "registry.fedoraproject.org/fedora:45@sha256:{D}"

[[artifact]]
name = "bin"
kind = "command"
toolchain = "t"
inputs = ["**"]
steps = [["true", "{{build}}"]]
keep = {{ from = "{{build}}", paths = ["bin/**"] }}
{extra_artifact}

[[stage]]
name = "build"
toolchain = "t"
run = [{build_run}]
parser = "exit"
outputs-share = "compiled"

[[stage]]
name = "suite"
toolchain = "t"
needs = ["build"]
run = [{suite_run}]
parser = "exit"
outputs-share = "compiled"
{extra}

[[stage]]
name = "shard"
toolchain = "t"
uses = [{{ artifact = "bin", use = "ro" }}]
run = ["true"]
parser = "exit"
"#
    )
}

const ARTIFACT_SCRATCH: &str =
    "outputs-share = \"compiled\"\noutputs-mode = \"scratch\"\nafter = [\"build\"]";

fn scratch_pack() -> String {
    pack(
        "\"true\"",
        "\"true\"",
        "outputs-mode = \"scratch\"",
        ARTIFACT_SCRATCH,
    )
}

fn loaded(text: &str) -> JobPack {
    load(text, FILE).unwrap_or_else(|e| panic!("{e:?}"))
}

fn errs(text: &str) -> String {
    lint(text, FILE)
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("\n")
}

// [D] The new keys parse into the entry: a stage and a command artifact may say `scratch`; the default is `keep`; an
// artifact's `after` is the list of stages.
#[test]
fn outputs_mode_and_after_parse() {
    use forseti::OutputsMode::{Keep, Scratch};
    let p = loaded(&scratch_pack());
    assert_eq!(p.entry("build").unwrap().outputs_mode, Keep);
    assert_eq!(p.entry("suite").unwrap().outputs_mode, Scratch);
    let bin = p.entry("bin").unwrap();
    assert_eq!(bin.outputs_mode, Scratch);
    assert_eq!(bin.outputs_share, "compiled");
    assert_eq!(bin.after, ["build"]);
    // they are in the resolved entry, as the runner reads it
    let r = p.resolve("suite").unwrap();
    assert!(
        format!("{:?}", r.get("outputs-mode")).contains("scratch"),
        "{r:?}"
    );
}

// [D] A scratch with no share has nothing to view; a word that is no mode, an `after` that names no stage and an `after` on
// a stage are refused.
#[test]
fn a_wrong_scratch_or_after_is_refused() {
    let no_share = scratch_pack().replacen(
        "outputs-share = \"compiled\"\noutputs-mode = \"scratch\"",
        "outputs-mode = \"scratch\"",
        1,
    );
    assert!(
        errs(&no_share).contains("outputs-share"),
        "{}",
        errs(&no_share)
    );
    let bad_word = scratch_pack().replace("outputs-mode = \"scratch\"", "outputs-mode = \"temp\"");
    assert!(
        errs(&bad_word).contains("outputs-mode"),
        "{}",
        errs(&bad_word)
    );
    let unknown = scratch_pack().replace("after = [\"build\"]", "after = [\"nothing\"]");
    assert!(errs(&unknown).contains("nothing"), "{}", errs(&unknown));
    let on_stage = pack("\"true\"", "\"true\"", "after = [\"build\"]", "");
    assert!(errs(&on_stage).contains("after"), "{}", errs(&on_stage));
}

// [D] An artifact that is built after the build stage is built after it for every stage that uses it: `shard` names no
// `needs`, and it gets the artifact's `after` stages, once.
#[test]
fn a_stage_that_uses_an_artifact_needs_the_stages_the_artifact_comes_after() {
    let p = loaded(&scratch_pack());
    assert_eq!(p.entry("shard").unwrap().needs, ["build"]);
    let plain = loaded(&pack("\"true\"", "\"true\"", "", ""));
    assert!(plain.entry("shard").unwrap().needs.is_empty());
    let named = scratch_pack().replace(
        "uses = [{ artifact = \"bin\", use = \"ro\" }]",
        "needs = [\"build\"]\nuses = [{ artifact = \"bin\", use = \"ro\" }]",
    );
    assert_eq!(loaded(&named).entry("shard").unwrap().needs, ["build"]);
}

// [D] The two keys change what is scheduled and never what is built: they are scheduling-only, so they are in no key.
#[test]
fn outputs_mode_and_after_are_scheduling_only() {
    for f in ["outputs-mode", "after"] {
        assert!(forseti::SCHEDULING_ONLY.contains(&f), "{f}");
        assert!(forseti::artifact::FIELDS.contains(&f), "{f}");
    }
}

/// The compile-affecting words of WORDS, each with its value: what a follower must share with the producer of its share, else
/// its view of the producer's folder holds units built for other features, and it compiles them in a view that is dropped.
fn compile_words(words: &[String]) -> Vec<String> {
    let mut out = vec![];
    let mut it = words.iter();
    // the profile of a test runner's own configuration (`--profile ci`) is no cargo build profile
    let runner = words.iter().any(|w| w == "nextest");
    while let Some(w) = it.next() {
        match w.as_str() {
            "--features" | "-F" | "--profile" | "--target" => {
                if let Some(v) = it.next()
                    && !(runner && w == "--profile")
                {
                    out.push(format!("{w} {v}"));
                }
            }
            "--all-features" | "--no-default-features" | "--release" | "--locked" => {
                out.push(w.clone());
            }
            _ => {}
        }
    }
    out.sort();
    out
}

/// Every string of a resolved value, in order.
fn strings_of(c: &Canon, out: &mut Vec<String>) {
    match c {
        Canon::Str(s) => out.push(s.clone()),
        Canon::List(l) => l.iter().for_each(|x| strings_of(x, out)),
        Canon::Plist(kv) => kv.iter().for_each(|(_, x)| strings_of(x, out)),
        Canon::Int(_) | Canon::Bool(_) => {}
    }
}

/// The words of a resolved entry's KEY (`run`, or `steps`): each string is a word, and a script's words are split.
fn words_of(p: &JobPack, name: &str, key: &str) -> Vec<String> {
    let r = p.resolve(name).unwrap();
    let mut strings = vec![];
    if let Some(c) = r.get(key) {
        strings_of(c, &mut strings);
    }
    strings
        .iter()
        .flat_map(|s| s.split_whitespace().map(str::to_string))
        .collect()
}

/// The words of the first `cargo build` line of an artifact's steps (the steps are a script).
fn first_build_words(p: &JobPack, name: &str) -> Vec<String> {
    let r = p.resolve(name).unwrap();
    let mut strings = vec![];
    if let Some(c) = r.get("steps") {
        strings_of(c, &mut strings);
    }
    strings
        .iter()
        .flat_map(|s| s.lines())
        .find(|l| l.contains("cargo build"))
        .unwrap_or_default()
        .split_whitespace()
        .map(str::to_string)
        .collect()
}

/// For each stage and artifact with `outputs-mode = "scratch"`, against the first stage of its `outputs-share` that keeps its
/// folder (the producer): the compile words that differ. Empty: the scratch views what it needs.
fn scratch_mismatches(p: &JobPack) -> Vec<String> {
    use forseti::OutputsMode::{Keep, Scratch};
    let mut bad = vec![];
    for s in p
        .stages
        .iter()
        .chain(&p.artifacts)
        .filter(|s| s.outputs_mode == Scratch)
    {
        let Some(producer) = p
            .stages
            .iter()
            .find(|x| x.outputs_share == s.outputs_share && x.outputs_mode == Keep)
        else {
            bad.push(format!(
                "{}: no producer of the share {:?}",
                s.name, s.outputs_share
            ));
            continue;
        };
        let theirs = if s.kind.is_some() {
            first_build_words(p, &s.name)
        } else {
            words_of(p, &s.name, "run")
        };
        let (a, b) = (
            compile_words(&theirs),
            compile_words(&words_of(p, &producer.name, "run")),
        );
        if a != b {
            bad.push(format!(
                "{}: {a:?} against {}: {b:?}",
                s.name, producer.name
            ));
        }
    }
    bad
}

// [D] The pack's rule for a scratch follower: its features and flags are those of the producer of its share. A follower that
// adds a feature finds, in the producer's folder, units built without it.
#[test]
fn a_scratch_follower_has_the_features_and_flags_of_the_producer_of_its_share() {
    let run = |f: &str| format!("\"x\", \"--features\", \"{f}\", \"--locked\"");
    let same = pack(&run("a/b"), &run("a/b"), "outputs-mode = \"scratch\"", "");
    assert_eq!(scratch_mismatches(&loaded(&same)), Vec::<String>::new());
    let other = pack(
        &run("a/b"),
        &run("a/b,c/d"),
        "outputs-mode = \"scratch\"",
        "",
    );
    let bad = scratch_mismatches(&loaded(&other));
    assert_eq!(bad.len(), 1, "{bad:?}");
    assert!(bad[0].starts_with("suite:"), "{bad:?}");
    // a scratch that no stage of its share produces views nothing
    let orphan = pack("\"x\"", "\"x\"", "outputs-mode = \"scratch\"", "").replacen(
        "outputs-share = \"compiled\"\n\n[[stage]]\nname = \"suite\"",
        "\n\n[[stage]]\nname = \"suite\"",
        1,
    );
    assert!(!scratch_mismatches(&loaded(&orphan)).is_empty());
}

/// Drgnx's own pack with the keys of the patch `.claude/tmp/cache-b-pack.patch` (the installed hub refuses keys it does not
/// know, so they wait for the install): the test stage and the doc-test stage view the build stage's folder, and the
/// conformance artifact builds in it after the build stage.
fn real_pack_with_scratch() -> String {
    let mut doc: DocumentMut = REAL.parse().unwrap();
    for t in doc["stage"].as_array_of_tables_mut().unwrap().iter_mut() {
        if matches!(t["name"].as_str(), Some("nextest" | "doctest")) {
            t["outputs-share"] = value("compiled");
            t["outputs-mode"] = value("scratch");
        }
    }
    for t in doc["artifact"].as_array_of_tables_mut().unwrap().iter_mut() {
        if t["name"].as_str() == Some("conformance-bin") {
            t["outputs-share"] = value("compiled");
            t["outputs-mode"] = value("scratch");
            t["after"] = value(Array::from_iter(["build"]));
        }
    }
    doc.to_string()
}

// [D] drgnx's pack with the scratch keys passes its own rule, and the conformance artifact is built after the build stage
// for each shard that uses it.
#[test]
fn drgnxs_pack_with_the_scratch_keys_has_followers_that_match_their_producer() {
    let text = real_pack_with_scratch();
    assert_eq!(errs(&text), "", "the pack with the keys lints clean");
    let p = loaded(&text);
    assert_eq!(scratch_mismatches(&p), Vec::<String>::new());
    for s in p
        .stages
        .iter()
        .filter(|s| s.uses.iter().any(|u| u.artifact == "conformance-bin"))
    {
        assert!(
            s.needs.iter().any(|n| n == "build"),
            "{} needs {:?}",
            s.name,
            s.needs
        );
    }
}
