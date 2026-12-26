//! test-pattern: pure (D): pack texts are values the test gives. The pack keys `outputs-from` and `may-build`
//! (docs/guide/job-packs.md, "Start from a build") parse, need the stage they name, and are refused when they are wrong.

use vordr::jobs::{FILE, JobPack, lint, load};

const D: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

/// The stages `build` (BUILD lines) and `suite` (SUITE lines).
fn pack(build: &str, suite: &str) -> String {
    format!(
        r#"jobs = 1
project = "demo"

[toolchains.t]
image = "registry.fedoraproject.org/fedora:45@sha256:{D}"

[[stage]]
name = "build"
toolchain = "t"
run = ["true"]
parser = "exit"
{build}

[[stage]]
name = "suite"
toolchain = "t"
run = ["true"]
parser = "exit"
{suite}
"#
    )
}

fn loaded(text: &str) -> JobPack {
    load(text, FILE).unwrap_or_else(|e| panic!("{e:?}"))
}

fn errs(text: &str) -> String {
    let all = lint(text, FILE);
    all.iter().map(|e| format!("{e}\n")).collect()
}

// [D] The stage names the build, may compile only when it says so, and needs that build with no `needs` of its own.
#[test]
fn a_stage_that_starts_from_a_build_needs_it() {
    let p = loaded(&pack("", "outputs-from = \"build\""));
    let suite = p.entry("suite").unwrap();
    assert_eq!(suite.outputs_from.as_deref(), Some("build"));
    assert!(!suite.may_build);
    assert_eq!(suite.needs, ["build"]);
    let both = "needs = [\"build\"]\noutputs-from = \"build\"\nmay-build = true";
    let p = loaded(&pack("", both));
    let suite = p.entry("suite").unwrap();
    assert!(suite.may_build);
    assert_eq!(suite.needs, ["build"], "once");
}

// [D] No stage of that name, the stage itself, a chain, a stage with no pooled outputs, and `may-build` alone.
#[test]
fn a_wrong_start_is_refused() {
    let from = "outputs-from = \"build\"";
    let cases = [
        ("", "outputs-from = \"nothing\"", "is not a stage"),
        ("", "outputs-from = \"suite\"", "is the stage itself"),
        (
            "outputs-from = \"suite\"",
            from,
            "starts from another stage",
        ),
        ("outputs-pool = false", from, "outputs-pool"),
        ("", "may-build = true", "no `outputs-from`"),
    ];
    for (build, suite, why) in cases {
        let e = errs(&pack(build, suite));
        assert!(e.contains(why), "{build} {suite}: {e}");
    }
}

// [D] They say where a stage starts and never what it runs: they are in no key.
#[test]
fn the_start_is_scheduling_only() {
    for f in ["outputs-from", "may-build"] {
        assert!(forseti::SCHEDULING_ONLY.contains(&f), "{f}");
        assert!(forseti::artifact::FIELDS.contains(&f), "{f}");
    }
}
