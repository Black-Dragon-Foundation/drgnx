//! test-pattern: pure (D): pack texts and schemas built in memory; the one file read is drgnx's own pack and its contract,
//! included at build time.

use super::*;

/// A schema that knows the keys these packs use, less the ones each test leaves out.
fn prior() -> PackSchema {
    let words = |w: &[&str]| w.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    PackSchema {
        version: 1,
        top: words(&[
            "jobs",
            "project",
            "toolchains",
            "caches",
            "stage",
            "artifact",
            "defaults",
        ]),
        stage: words(&[
            "name",
            "run",
            "needs",
            "uses",
            "toolchain",
            "caches",
            "parser",
            "preset",
            "env",
            "host",
        ]),
        artifact: words(&["name", "kind", "run", "toolchain", "inputs", "path"]),
        toolchain: words(&["image", "env"]),
        cache: words(&["kind", "env"]),
        parsers: words(&["exit", "regex"]),
        presets: words(&["cargo"]),
        placeholders: words(&["rows", "jobs", "art", "cache"]),
    }
}

fn pack(install_extra: &str, base_extra: &str, other_extra: &str) -> String {
    format!(
        r#"jobs = 1
project = "p"

[toolchains.tc]
image = {{ artifact = "img" }}

[caches.cc]
kind = "compiler"

[[artifact]]
name = "img"
kind = "image"
path = "Containerfile"

[[artifact]]
name = "tarballs"
kind = "fetch"
run = ["true"]
{base_extra}

[[stage]]
name = "base"
run = ["true"]
toolchain = "tc"

[[stage]]
name = "install"
needs = ["base"]
toolchain = "tc"
caches = ["cc"]
uses = [{{ artifact = "tarballs", use = "ro" }}]
run = ["sh", "-c", "build {{rows}}", "{{art:tarballs}}"]
parser = "exit"
preset = "cargo"
{install_extra}

[[stage]]
name = "unrelated"
run = ["true"]
{other_extra}
"#
    )
}

// [D] pure: a pack whose install stage keeps to the schema has nothing to say
#[test]
fn an_install_stage_that_keeps_to_the_previous_schema_is_clean() {
    assert_eq!(
        install_contract(&pack("", "", ""), "install", &prior()),
        Vec::<String>::new()
    );
}

// [D] pure: a new key on the install stage, on a stage it needs or on an artifact it uses is named with its table; a new
// key on a stage it never reaches is not
#[test]
fn a_key_the_previous_release_lacks_is_named_where_the_install_stage_reaches_it() {
    let found = install_contract(
        &pack(
            "progress = \"nextest\"",
            "after = [\"base\"]",
            "trace = true",
        ),
        "install",
        &prior(),
    );
    assert!(
        found
            .iter()
            .any(|l| l.contains("`progress`") && l.contains("install")),
        "{found:?}"
    );
    assert!(
        found
            .iter()
            .any(|l| l.contains("`after`") && l.contains("tarballs")),
        "{found:?}"
    );
    assert!(!found.iter().any(|l| l.contains("`trace`")), "{found:?}");
}

// [D] pure: a parser, a preset or a placeholder the previous release lacks is named; so is a newer format
#[test]
fn a_parser_a_preset_a_placeholder_or_a_format_the_previous_release_lacks_is_named() {
    let text = pack("", "", "")
        .replace("parser = \"exit\"", "parser = \"junit\"")
        .replace("preset = \"cargo\"", "preset = \"npm\"")
        .replace("build {rows}", "build {rows} {deadline}")
        .replace("jobs = 1", "jobs = 2");
    let found = install_contract(&text, "install", &prior());
    for word in ["junit", "npm", "deadline", "format 2"] {
        assert!(found.iter().any(|l| l.contains(word)), "{word}: {found:?}");
    }
}

// [D] pure: a stage the pack does not have is named, never passed as clean
#[test]
fn an_install_stage_the_pack_lacks_is_named() {
    let found = install_contract(&pack("", "", ""), "missing", &prior());
    assert!(found.iter().any(|l| l.contains("missing")), "{found:?}");
}

// [D] pure: the schema is this reader's own: its format, its parsers, its presets and the keys `load` takes
#[test]
fn the_schema_is_what_this_reader_takes() {
    let s = schema();
    assert_eq!(s.version, crate::jobs::VERSION);
    assert_eq!(s.parsers, crate::jobs::PARSERS.map(String::from).to_vec());
    assert_eq!(
        s.presets,
        crate::preset::builtin_names()
            .map(String::from)
            .collect::<Vec<_>>()
    );
    for k in [
        "run",
        "needs",
        "preset",
        "progress",
        "outputs-share",
        "flaky",
    ] {
        assert!(s.stage.iter().any(|x| x == k), "stage {k}");
    }
    for k in ["kind", "after", "closure", "name"] {
        assert!(s.artifact.iter().any(|x| x == k), "artifact {k}");
    }
    assert!(!s.stage.iter().any(|x| x == "after"));
    assert_eq!(s.toolchain, vec!["image".to_string(), "env".into()]);
    assert!(s.cache.iter().any(|x| x == "budget-gib"));
    for p in ["rows", "jobs", "art", "key", "scope-features"] {
        assert!(s.placeholders.iter().any(|x| x == p), "placeholder {p}");
    }
    let back: PackSchema = serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
    assert_eq!(back, s);
}

// [D] pure: drgnx's own install stage keeps to the contract the repository holds (the previous release's schema,
// `test/jobs/install-contract.json`; docs/guide/update.md says when it is written again)
#[test]
fn drgnx_s_install_stage_keeps_to_its_install_contract() {
    let text = include_str!("../../../../../.drgnx/jobs.toml");
    let prior: PackSchema = serde_json::from_str(include_str!(
        "../../../../../test/jobs/install-contract.json"
    ))
    .unwrap();
    assert!(prior.version >= 1 && !prior.stage.is_empty(), "{prior:?}");
    assert_eq!(
        install_contract(text, "install-bundle", &prior),
        Vec::<String>::new()
    );
}
