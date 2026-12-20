//! The ratatoskr test build links the whole hub once for each test executable, and the 11 executables of the package
//! were the peak of the build's memory (A2, docs/develop/testing.md, "ratatoskr's `it`"). So the package has one
//! integration binary, `it` (the lib's and the bin's unit tests are the other two), and the fleet binaries that only
//! build with `--features fleet`. These tests keep it so: the manifest names exactly those, and no run, script or doc of
//! the repository names a `--test` target that is a module of `it` now.
//!
//! The same holds for every package of the workspace (docs/develop/testing.md, "One test program per crate"): each test
//! program links the crate and its dependencies again, so the files of `tests/` are modules of one program, `it`
//! (`tests/main.rs`). A file that needs a program of its own (a global allocator, a build of its own with other features,
//! a binary that a fake runner runs by name) is a `[[test]]` with its reason in a comment above it.

use std::path::{Path, PathBuf};

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..")
}

/// The member folders of the workspace: `workspace.members` of the root manifest (a `*` is every folder there with a
/// `Cargo.toml`), less `workspace.exclude`.
fn members(b: &saman::Blocking) -> Vec<PathBuf> {
    let manifest = eitri::fs::read_to_string(b, root().join("Cargo.toml")).unwrap();
    let doc: toml::Table = manifest.parse().unwrap();
    let ws = doc["workspace"].as_table().unwrap();
    let list = |key: &str| -> Vec<String> {
        ws.get(key)
            .and_then(|v| v.as_array())
            .map(|a| a.iter().map(|x| x.as_str().unwrap().to_string()).collect())
            .unwrap_or_default()
    };
    let exclude = list("exclude");
    let mut out = Vec::new();
    for m in list("members") {
        let found: Vec<String> = match m.strip_suffix("/*") {
            Some(dir) => {
                let mut v = Vec::new();
                for e in eitri::fs::read_dir(b, root().join(dir)).unwrap().flatten() {
                    if eitri::fs::is_file(b, e.path().join("Cargo.toml")) {
                        v.push(format!("{dir}/{}", e.file_name().to_string_lossy()));
                    }
                }
                v
            }
            None => vec![m],
        };
        out.extend(
            found
                .into_iter()
                .filter(|f| !exclude.contains(f))
                .map(PathBuf::from),
        );
    }
    out.sort();
    out
}

/// The test programs of the package in DIR (relative to the root) that break the rule, as `DIR: reason` lines.
fn program_faults(b: &saman::Blocking, dir: &Path) -> Vec<String> {
    let at = root().join(dir);
    let tests = at.join("tests");
    // what cargo finds on its own: `tests/NAME.rs` and `tests/NAME/main.rs`, as (the path, the line of tests/main.rs
    // that makes it a module)
    let mut sources: Vec<(String, String)> = Vec::new();
    if eitri::fs::is_dir(b, &tests) {
        for e in eitri::fs::read_dir(b, &tests).unwrap().flatten() {
            let p = e.path();
            let name = e.file_name().to_string_lossy().into_owned();
            if p.extension().is_some_and(|x| x == "rs") && eitri::fs::is_file(b, &p) {
                let stem = name.trim_end_matches(".rs").to_string();
                sources.push((format!("tests/{name}"), format!("mod {stem};")));
            } else if eitri::fs::is_file(b, p.join("main.rs")) {
                sources.push((
                    format!("tests/{name}/main.rs"),
                    format!("#[path = \"{name}/main.rs\"]"),
                ));
            }
        }
    }
    sources.sort();
    let text = eitri::fs::read_to_string(b, at.join("Cargo.toml")).unwrap();
    let doc: toml::Table = text.parse().unwrap();
    let auto = doc["package"]
        .get("autotests")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);
    let declared: Vec<(String, String)> = doc
        .get("test")
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .map(|t| {
                    let name = t["name"].as_str().unwrap().to_string();
                    let path = t
                        .get("path")
                        .and_then(|p| p.as_str())
                        .map_or(format!("tests/{name}.rs"), str::to_string);
                    (name, path)
                })
                .collect()
        })
        .unwrap_or_default();
    let shown = dir.display();
    let mut faults = Vec::new();
    if auto {
        // each file is a program of its own: a few are cheaper than the move; past three, they are modules of `it`
        let programs = sources.len()
            + declared
                .iter()
                .filter(|(_, p)| !sources.iter().any(|(s, _)| p == s))
                .count();
        if programs > 3 {
            faults.push(format!(
                "{shown}: {programs} test programs; make tests/main.rs the one program `it` (autotests = false)"
            ));
        }
        return faults;
    }
    if sources.is_empty() {
        return faults;
    }
    let main = eitri::fs::read_to_string(b, tests.join("main.rs")).unwrap_or_default();
    if !declared
        .iter()
        .any(|(n, p)| n == "it" && p == "tests/main.rs")
    {
        faults.push(format!("{shown}: no [[test]] `it` at tests/main.rs"));
    }
    // the roots of the programs of their own; a file one of them loads by `#[path = "…/NAME.rs"]` is a module of it
    let roots: Vec<String> = declared
        .iter()
        .filter(|(_, p)| p != "tests/main.rs")
        .map(|(_, p)| eitri::fs::read_to_string(b, at.join(p)).unwrap_or_default())
        .collect();
    for (path, line) in sources.iter().filter(|(p, _)| p != "tests/main.rs") {
        let apart = declared.iter().any(|(_, p)| p == path);
        let module = main.lines().any(|l| l.trim() == line);
        let base = path.strip_prefix("tests/").unwrap_or(path);
        let loaded = roots.iter().any(|r| {
            r.lines().any(|l| {
                let l = l.trim();
                l.starts_with("#[path = \"")
                    && (l.ends_with(&format!("/{base}\"]")) || l.ends_with(&format!("\"{base}\"]")))
            })
        });
        if !apart && !module && !loaded {
            faults.push(format!(
                "{shown}: {path} is no module of tests/main.rs (`{line}`), no [[test]] and no module of one"
            ));
        }
    }
    // a program of its own says why, in the comment line above its `[[test]]`
    let lines: Vec<&str> = text.lines().collect();
    for (i, l) in lines.iter().enumerate() {
        if l.trim() != "[[test]]" {
            continue;
        }
        let name = lines[i + 1..]
            .iter()
            .find_map(|x| x.trim().strip_prefix("name = "))
            .unwrap_or("")
            .trim_matches('"');
        let reason = i > 0 && lines[i - 1].trim_start().starts_with('#');
        if name != "it" && !reason {
            faults.push(format!(
                "{shown}: [[test]] `{name}` has no comment line above it that says why it is a program of its own"
            ));
        }
    }
    faults
}

/// [D] pure: every package of the workspace has one integration test program, `it`, and only the `[[test]]`s that say why
/// beside it; a package that keeps autotests has at most three test files.
#[test]
fn every_package_has_one_integration_test_program() {
    saman::entry(|b| {
        let ms = members(b);
        assert!(
            ms.iter().any(|m| m == Path::new("xtask")),
            "the members list is read: {ms:?}"
        );
        let faults: Vec<String> = ms.iter().flat_map(|m| program_faults(b, m)).collect();
        assert!(
            faults.is_empty(),
            "test programs (docs/develop/testing.md, \"One test program per crate\"):\n{}",
            faults.join("\n")
        );
    })
    .unwrap();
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
