//! The trace tables of a real cargo build (recorded keys, audit 2026-12-18 B5, F6). The pack's `trace-tables.sh` turns
//! cargo's JSON messages into the tables that the recorder reads: this runs real cargo on a small crate (a build script,
//! a library, an integration test that `include_str!`s a file above its folder) and checks the tables against what rustc
//! and cargo really wrote: a `.d` file for every row, the hash of a unit's files equal to the `-C extra-filename` of its
//! rustc, a build script's compile and run in one row under the hash of the running program's path. No hand-written
//! lines: the rows come from the tools.

#![cfg(all(feature = "linux", target_os = "linux"))]

use std::collections::BTreeSet;
use std::path::Path;
use std::time::Duration;

const SCRIPT: &str = include_str!("../../../../../test/jobs/trace-tables.sh");

fn write(b: &saman::Blocking, p: &Path, text: &str) {
    if let Some(d) = p.parent() {
        eitri::fs::create_dir_all(b, d).unwrap();
    }
    eitri::replace_file(b, p, text.as_bytes()).unwrap();
}

fn sh(b: &saman::Blocking, cwd: &Path, home: &Path, script: &str) -> draugr::Output {
    // the image's rustup keeps its toolchains under RUSTUP_HOME (the image sets it): a tool's environment lacks it
    let rustup: Vec<(String, String)> = ["RUSTUP_HOME", "RUSTUP_TOOLCHAIN"]
        .iter()
        .filter_map(|k| stig::var(k).map(|v| (k.to_string(), v)))
        .collect();
    let mut env: Vec<(&str, &str)> = rustup
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    env.push(("CARGO_HOME", home.to_str().unwrap()));
    let mut spec = sleipnir::tool::spec(b, Path::new("sh"), &["-c", script], &env);
    spec.cwd = Some(cwd.to_path_buf());
    draugr::run(b, spec, Duration::from_secs(280)).unwrap()
}

/// The text between `NEEDLE` and the next space of each line of VERBOSE that holds it.
fn words_after(verbose: &str, needle: &str) -> Vec<String> {
    verbose
        .lines()
        .filter_map(|l| l.split_once(needle))
        .map(|(_, rest)| rest.split_whitespace().next().unwrap_or("").to_string())
        .collect()
}

// [D] pure (a temp crate, the image's cargo, jq)
#[test]
fn the_tables_of_a_real_cargo_build_name_existing_dep_files() {
    saman::entry(|b| {
        let t = tempfile::tempdir().unwrap();
        let root = eitri::fs::canonicalize(b, t.path()).unwrap().join("fix");
        let home = root.join(".cargo-home");
        write(
            b,
            &root.join("Cargo.toml"),
            "[package]\nname = \"fix\"\nversion = \"0.1.0\"\nedition = \"2021\"\nbuild = \"build.rs\"\n\n[workspace]\n",
        );
        write(
            b,
            &root.join("build.rs"),
            "fn main() { println!(\"cargo:rerun-if-changed=data.txt\"); }\n",
        );
        write(b, &root.join("data.txt"), "x\n");
        write(
            b,
            &root.join("src/lib.rs"),
            "pub fn f() -> i32 { 1 }\n#[cfg(test)]\nmod t { #[test] fn x() { assert_eq!(super::f(), 1); } }\n",
        );
        write(
            b,
            &root.join("tests/it.rs"),
            "#[test]\nfn y() { assert_eq!(include_str!(\"../data.txt\").len(), 2); }\n",
        );
        write(b, &root.join("tables.sh"), SCRIPT);
        let build = sh(
            b,
            &root,
            &home,
            "mkdir -p target/drgnx-trace && cargo build --tests -v --message-format json-render-diagnostics \
             > target/drgnx-trace/cargo.jsonl 2> target/drgnx-trace/verbose.txt",
        );
        assert!(build.status.success(), "cargo build: {}", build.stderr_text());
        let made = sh(b, &root, &home, "bash tables.sh target/drgnx-trace");
        assert!(
            made.status.success(),
            "trace-tables.sh: {}",
            made.stderr_text()
        );
        let dir = root.join("target/drgnx-trace");
        let rows: Vec<Vec<String>> = eitri::read_string(b, &dir.join("compile-units.tsv"), 1 << 20)
            .unwrap()
            .lines()
            .map(|l| l.split('\t').map(String::from).collect())
            .collect();
        let messages = eitri::read_string(b, &dir.join("cargo.jsonl"), 8 << 20).unwrap();
        let script_messages: Vec<&str> = messages
            .lines()
            .filter(|l| l.contains("custom-build") || l.contains("build-script-executed"))
            .collect();
        assert!(
            rows.len() >= 4,
            "build script, lib, lib test, integration test: {rows:?}; cargo said {script_messages:?}"
        );
        // every row names a `.d` that exists, and its hash is in the file's name
        for r in &rows {
            assert_eq!(r.len(), 4, "{r:?}");
            assert_ne!(r[2], "-", "no dep file for {r:?}");
            assert!(
                eitri::fs::present(b, Path::new(&r[2])),
                "{r:?}: the dep file is not there"
            );
            // the hash is in the file's name, or (a build script in the folder layout) in its own folder's name
            assert!(
                r[2].ends_with(&format!("-{}.d", r[0])) || r[2].contains(&format!("/{}/out/", r[0])),
                "{r:?}"
            );
        }
        // the hash of each rustc's `-C extra-filename` is a row (B5 c: `-C metadata` is not what names the files)
        let verbose = eitri::read_string(b, &dir.join("verbose.txt"), 8 << 20).unwrap();
        let extra: BTreeSet<String> = words_after(&verbose, "extra-filename=-")
            .into_iter()
            .collect();
        let hashes: BTreeSet<String> = rows.iter().map(|r| r[0].clone()).collect();
        assert!(!extra.is_empty(), "no rustc line in the verbose output: {verbose}");
        for h in &extra {
            assert!(hashes.contains(h), "a rustc has hash {h}, which no row has: {hashes:?}");
        }
        // the build script: one row, under the hash of the path of the running program, with its output file
        let script_row = rows
            .iter()
            .find(|r| r[3] != "-")
            .unwrap_or_else(|| panic!("no row has a build script's output: {rows:?}"));
        // the programs that run the build script are in the exe table, under that row's hash, and they exist
        let exes = eitri::read_string(b, &dir.join("compile-exes.tsv"), 1 << 20).unwrap();
        let mine: Vec<&str> = exes
            .lines()
            .filter_map(|l| l.split_once('\t'))
            .filter(|(_, h)| *h == script_row[0])
            .map(|(e, _)| e)
            .collect();
        assert!(!mine.is_empty(), "no program for the build script: {exes}");
        for e in &mine {
            assert!(
                eitri::fs::present(b, Path::new(e)),
                "the build script's program {e} is not there: {exes}"
            );
        }
        let out = eitri::read_string(b, Path::new(&script_row[3]), 1 << 20).unwrap();
        assert!(out.contains("rerun-if-changed=data.txt"), "{out}");
        // the lines of the integration test's `.d` are relative to the workspace root, and the `include_str!` path has
        // its `..` taken out by rustc or left for the reader: either way the reader finds the file
        let it = rows
            .iter()
            .find(|r| r[2].contains("/it-"))
            .unwrap_or_else(|| panic!("no row for the integration test: {rows:?}"));
        let d = eitri::read_string(b, Path::new(&it[2]), 1 << 20).unwrap();
        let lines = sleipnir::helper::tables::depfile_paths(&d);
        let rel: Vec<String> = lines
            .iter()
            .filter_map(|l| sleipnir::helper::tables::depfile_rel(&root, &it[1], l))
            .collect();
        assert!(rel.contains(&"tests/it.rs".to_string()), "{lines:?} -> {rel:?}");
        assert!(rel.contains(&"data.txt".to_string()), "{lines:?} -> {rel:?}");
        // the exec table names each test binary, and the outputs table names it too
        let execs = eitri::read_string(b, &dir.join("exec-units.tsv"), 1 << 20).unwrap();
        let outputs = eitri::read_string(b, &dir.join("outputs.tsv"), 1 << 20).unwrap();
        assert!(!execs.is_empty());
        for l in execs.lines() {
            let (exe, unit) = l.split_once('\t').unwrap();
            assert_eq!(unit, "fix");
            assert!(eitri::fs::present(b, Path::new(exe)), "{exe}");
            assert!(outputs.lines().any(|o| o == exe), "{exe} is not in the outputs table");
            // L3: the program names the compile unit that made it, and that unit is a row
            let made = eitri::read_string(b, &dir.join("output-units.tsv"), 1 << 20).unwrap();
            let hash = made
                .lines()
                .filter_map(|m| m.split_once('\t'))
                .find(|(p, _)| *p == exe)
                .map(|(_, h)| h)
                .unwrap_or_else(|| panic!("{exe} is not in output-units: {made}"));
            assert!(rows.iter().any(|r| r[0] == hash), "{exe}: no row has hash {hash}");
        }
        let edges = eitri::read_string(b, &dir.join("unit-edges.tsv"), 1 << 20).unwrap();
        for l in edges.lines() {
            let (unit, h) = l.split_once('\t').unwrap();
            assert_eq!(unit, "fix");
            assert!(hashes.contains(h), "an edge names the hash {h}, which no row has");
        }
    })
    .unwrap();
}

const NEXTEST: &str = include_str!("../../../../../test/jobs/nextest.sh");

/// The code lines of a script: no comment, no empty line.
fn code(script: &str) -> Vec<&str> {
    script
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .collect()
}

// [D] pure (2026-12-20: the nextest stage wrote its test programs three times: cargo's build, an archive with zstd over
// 16 GB, and an extract folder of 16 GB more that no file system shared; a warm pool folder held 48 GB) The stage's script
// builds the programs once, with cargo (its JSON messages are the file the tables are made from), and runs them from the
// target folder: no archive, no extract folder, no remap of the workspace.
#[test]
fn the_nextest_script_makes_no_archive_and_no_extract_folder() {
    let lines = code(NEXTEST).join("\n");
    for banned in [
        "nextest archive",
        "--archive-file",
        "--extract-to",
        "--workspace-remap",
        "tests.tar.zst",
    ] {
        assert!(!lines.contains(banned), "the script still has `{banned}`");
    }
    assert!(
        lines.contains("cargo test --no-run")
            && lines.contains("--message-format json-render-diagnostics"),
        "the build step: cargo's JSON messages"
    );
    assert!(lines.contains("cargo nextest run"), "the run step");
    // the messages are cargo's own, on stdout, into the file that `trace-tables.sh` reads: nextest's own output is not in it
    assert!(
        lines.contains("> \"$trace/cargo.jsonl\""),
        "the messages go to cargo.jsonl"
    );
}
