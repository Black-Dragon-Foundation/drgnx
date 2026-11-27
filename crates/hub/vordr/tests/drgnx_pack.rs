//! drgnx's own job pack (`.drgnx/jobs.toml`, docs/guide/job-packs.md): it lints clean, it names no machine, and it has a
//! stage for every stage `tooling/drgnx-check.sh` offered.

use vordr::jobs::{FILE, JobPack, load};

const TEXT: &str = include_str!("../../../../.drgnx/jobs.toml");

fn pack() -> JobPack {
    load(TEXT, FILE).unwrap_or_else(|errs| {
        panic!(
            "{}",
            errs.iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join("\n")
        )
    })
}

/// [D] pure
#[test]
fn drgnx_project_file_lints_clean() {
    let p = pack();
    assert_eq!(p.project, "drgnx");
    // every stage resolves: its defaults, toolchain and caches inlined
    for s in &p.stages {
        p.resolve(&s.name)
            .unwrap_or_else(|e| panic!("stage {}: {e}", s.name));
    }
    for a in &p.artifacts {
        p.resolve(&a.name)
            .unwrap_or_else(|e| panic!("artifact {}: {e}", a.name));
    }
}

/// [D] pure: the file is public, so it holds no machine's name, no path of a home folder and no address
#[test]
fn the_public_project_file_names_no_machine() {
    for bad in [
        "/home/",
        "/Users/",
        "desktop",
        "laptop",
        "tailscale",
        ".ts.net",
        "machine =",
        "192.168.",
        "ssh ",
    ] {
        assert!(!TEXT.contains(bad), "the public pack mentions {bad:?}");
    }
    // the timing stage asks for its island by placeholder: the hub fills in whichever cores the runner's island has
    assert!(TEXT.contains("{island}"));
}

/// [D] pure: what `tooling/drgnx-check.sh` offered each has its stage here (`conformance` and `wincheck` come with the
/// gate's own tasks)
#[test]
fn every_drgnx_check_stage_has_a_stage() {
    let p = pack();
    for stage in [
        "fmt", "clippy", "build", "nextest", "doctest", "deny", "xtask", "measure",
    ] {
        assert!(p.entry(stage).is_some(), "no stage `{stage}`");
    }
    let quick = p.pipelines.iter().find(|x| x.name == "quick").unwrap();
    assert_eq!(quick.stages, ["fmt", "clippy", "build"]);
    assert!(p.pipelines.iter().any(|x| x.name == "full"));
    // the nextest stage selects its rows with an args template (one exact name an item) and reads them as JUnit
    let n = p.entry("nextest").unwrap();
    assert_eq!(n.select.as_deref(), Some("args:{name}"));
    assert_eq!(n.parser.as_deref(), Some("junit"));
    assert_eq!(n.class, vordr::jobs::Class::IoHeavy);
    // the toolchain is an image artifact of the pack, whose key follows the container build's inputs
    let t = p.toolchains.iter().find(|t| t.name == "ci-rust").unwrap();
    assert_eq!(
        t.image,
        vordr::jobs::ImageSrc::Artifact("ci-rust-image".into())
    );
    assert!(
        p.entry("ci-rust-image")
            .unwrap()
            .inputs
            .iter()
            .any(|i| i.ends_with("rust-packages.sh"))
    );
}
