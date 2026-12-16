//! The ratatoskr test build links the whole hub once for each test executable, and the 11 executables of the package
//! were the peak of the build's memory (A2, docs/develop/testing.md, "ratatoskr's `it`"). So the package has one
//! integration binary, `it` (the lib's and the bin's unit tests are the other two), and the fleet binaries that only
//! build with `--features fleet`. These tests keep it so: the manifest names exactly those, and no run, script or doc of
//! the repository names a `--test` target that is a module of `it` now.

use std::path::{Path, PathBuf};

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..")
}

/// The integration test targets of ratatoskr.
#[test]
fn ratatoskr_has_the_it_binary_and_the_fleet_ones_only() {
    saman::entry(|b| {
        let manifest =
            eitri::fs::read_to_string(b, root().join("crates/hub/ratatoskr/Cargo.toml")).unwrap();
        let doc: toml::Table = manifest.parse().unwrap();
        let mut names: Vec<&str> = doc["test"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        names.sort();
        assert_eq!(
            names,
            ["fleet", "fleet_cloud", "fleet_drills", "fleet_link", "it"],
            "a new test file is a module of `it` (a process of its own is nextest's, not a binary's)"
        );
    })
    .unwrap();
}

/// The `--test` targets that existed only in ratatoskr and are modules of `it` now.
const GONE: &[&str] = &[
    "mac_runner",
    "macos",
    "browser_real",
    "search_index",
    "search_engine",
    "search_fresh",
    "sandbox",
];

/// Text files of the repository that can name a run: sources (their doc comments say how to run a file), scripts, docs,
/// the job pack, the workflows and the lists.
fn runs_in(path: &Path) -> bool {
    matches!(
        path.extension().and_then(|e| e.to_str()),
        Some("rs" | "md" | "sh" | "toml" | "yml" | "yaml" | "txt")
    )
}

fn walk(b: &saman::Blocking, dir: &Path, out: &mut Vec<PathBuf>) {
    for e in eitri::fs::read_dir(b, dir).unwrap().flatten() {
        let (path, name) = (e.path(), e.file_name());
        let name = name.to_string_lossy();
        if matches!(
            name.as_ref(),
            "target" | ".git" | ".claude" | "node_modules" | "eval"
        ) {
            continue;
        }
        if eitri::fs::is_dir(b, &path) {
            walk(b, &path, out);
        } else if runs_in(&path) {
            out.push(path);
        }
    }
}

/// `--test NAME` with NAME ending there (`--test macos_x` is another name).
fn names_target(line: &str, name: &str) -> bool {
    let key = format!("--test {name}");
    line.match_indices(&key).any(|(at, _)| {
        !line[at + key.len()..]
            .chars()
            .next()
            .is_some_and(|c| c.is_alphanumeric() || c == '_')
    })
}

#[test]
fn no_run_script_or_doc_names_a_test_target_that_is_a_module_of_it_now() {
    saman::entry(|b| {
        let mut files = Vec::new();
        walk(b, &root(), &mut files);
        let me = Path::new(file!()).file_name().unwrap().to_owned();
        let mut found = Vec::new();
        for path in files {
            if path.file_name() == Some(&me) {
                continue;
            }
            let Ok(text) = eitri::fs::read_to_string(b, &path) else {
                continue;
            };
            let shown = path.strip_prefix(root()).unwrap_or(&path).display().to_string();
            for (i, line) in text.lines().enumerate() {
                let by_name = GONE.iter().any(|n| names_target(line, n));
                // `timing` is also a target of other crates: ratatoskr's is the one named with it
                let timing = names_target(line, "timing") && line.contains("ratatoskr");
                // the timing lane's list: `CRATE TARGET TEST`
                let row = line.starts_with("ratatoskr timing ");
                if by_name || timing || row {
                    found.push(format!("{shown}:{}: {}", i + 1, line.trim()));
                }
            }
        }
        assert!(
            found.is_empty(),
            "these name a ratatoskr test target that is a module of `it` now (use a nextest filter on `it`, or `--test it` \
             with the module's name):\n{}",
            found.join("\n")
        );
    })
    .unwrap();
}
