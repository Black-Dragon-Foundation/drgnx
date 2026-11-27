//! The agnosticism line (docs/plans: "Projects, stages, presets"): product code of the runner's machine and the hub's
//! pack holds no project name and no tool name. A tool's variable, flag, folder and output come from its preset
//! (`vordr/presets/`, which this scan never reads); the named plugins below are the only product files that may name a
//! tool, each because it reads that tool's own format.

use std::path::{Path, PathBuf};

/// The product trees (relative to `crates/hub/`).
const TREES: [&str; 4] = [
    "sleipnir/src",
    "forseti/src",
    "vordr/src",
    "ratatoskr/src/runners",
];

/// What product code must not hold: a tool's name, its variable prefixes and its build folder.
const DENY: [&str; 6] = ["cargo", "nextest", "CARGO_", "RUSTC", "sccache", "/target"];

/// The named plugins, each with the reason it may name a tool (path under `crates/hub/`).
const PLUGINS: [(&str, &str); 8] = [
    (
        "forseti/src/dialect.rs",
        "the `nextest` selector dialect names its tool's syntax",
    ),
    (
        "vordr/src/units.rs",
        "the registry of the unit readers, one per named file",
    ),
    (
        "vordr/src/units/cargo_metadata.rs",
        "reads `cargo metadata`'s JSON",
    ),
    (
        "vordr/src/units/lines.rs",
        "a general reader: no tool is named, listed so a note never turns into a hit",
    ),
    (
        "vordr/src/units/npm_workspaces.rs",
        "reads the workspaces' package.json files",
    ),
    (
        "vordr/src/rows.rs",
        "reads libtest's and ERT's own output (Task 7 moves it into the parser registry)",
    ),
    (
        "sleipnir/src/darwin/tools.rs",
        "the macOS tool homes (Task 32's host stages move them into presets)",
    ),
    (
        "ratatoskr/src/runners/cloud/user_data.rs",
        "the cloud machine's cache warm-up (the cloud runner, after launch, moves it into a preset)",
    ),
];

fn crates_hub() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..")
}

fn rs_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for e in rd.flatten() {
        let p = e.path();
        let name = e.file_name().to_string_lossy().into_owned();
        if p.is_dir() {
            if name != "tests" {
                rs_files(&p, out);
            }
        } else if name.ends_with(".rs") && name != "tests.rs" && !name.ends_with("_tests.rs") {
            out.push(p);
        }
    }
}

/// The lines of SRC outside `#[cfg(test)]` items, with `(number, code before any //)`.
fn product_lines(src: &str) -> Vec<(usize, String)> {
    let lines: Vec<&str> = src.lines().collect();
    let mut out = vec![];
    let mut k = 0;
    while k < lines.len() {
        if lines[k].trim_start().starts_with("#[cfg(test)]") {
            // the item that follows: to its closing brace, or its `;`
            let (mut depth, mut opened) = (0i32, false);
            k += 1;
            while k < lines.len() {
                let t = lines[k];
                depth += t.matches('{').count() as i32 - t.matches('}').count() as i32;
                opened |= t.contains('{');
                k += 1;
                if (opened && depth <= 0) || (!opened && t.trim_end().ends_with(';')) {
                    break;
                }
            }
            continue;
        }
        let code = lines[k].split("//").next().unwrap_or("").to_string();
        out.push((k + 1, code));
        k += 1;
    }
    out
}

/// Every line of product code that names a tool, outside the named plugins: `file:line: text`.
fn hits() -> Vec<String> {
    let root = crates_hub();
    let mut hits = vec![];
    for tree in TREES {
        let mut files = vec![];
        rs_files(&root.join(tree), &mut files);
        for f in files {
            let rel = f
                .strip_prefix(&root)
                .map(|p| p.to_string_lossy().replace("/../", "/"))
                .unwrap_or_default();
            let rel = rel.trim_start_matches("../").to_string();
            if PLUGINS.iter().any(|(p, _)| *p == rel) {
                continue;
            }
            let text = eitri::read_string(&f, 16 << 20).unwrap_or_default();
            for (no, code) in product_lines(&text) {
                let is_build_var =
                    code.contains("CARGO_MANIFEST_DIR") || code.contains("CARGO_PKG");
                if !is_build_var && DENY.iter().any(|d| code.contains(d)) {
                    hits.push(format!("{rel}:{no}: {}", code.trim()));
                }
            }
        }
    }
    hits
}

#[test]
fn no_project_literal_in_product_code() {
    let hits = hits();
    assert!(
        hits.is_empty(),
        "product code names a tool (put it in a preset, or a named plugin file):\n{}",
        hits.join("\n")
    );
}

#[test]
fn every_named_plugin_exists() {
    for (p, why) in PLUGINS {
        assert!(crates_hub().join(p).is_file(), "{p}: {why}");
    }
}
