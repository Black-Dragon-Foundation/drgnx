//! The agnosticism line (docs/plans: "Projects, stages, presets"): product code of the runner's machine and the hub's
//! pack holds no project name and no tool name. A tool's variable, flag, folder and output come from its preset
//! (`vordr/presets/`, which this scan never reads); the overlay below lists the only product files that may name a
//! tool, each with a reason and an owner. Tests, fixtures and presets are exempt.

use std::path::{Path, PathBuf};

/// The product trees (relative to `crates/hub/`).
const TREES: [&str; 6] = [
    "sleipnir/src",
    "forseti/src",
    "vordr/src",
    "leidangr/src/runners",
    "leidangr/src/exec",
    "holl/src/runners",
];

/// What product code must not hold: a tool's name, its variable prefixes and its build folder.
const DENY: [&str; 10] = [
    "cargo",
    "nextest",
    "CARGO_",
    "RUSTC",
    "RUSTUP",
    "sccache",
    "/target",
    "libtest",
    "Cargo.toml",
    "package.json",
];

/// The overlay: the files that may name a tool, each with the reason and its owner (path under `crates/hub/`). The
/// runner's own formats are generic (`exit`, `regex`, `tap`, `junit`, the `args` template, the `lines` unit listing);
/// a tool's output, selection and unit listing are turned into them by its preset.
const PLUGINS: [(&str, &str); 10] = [
    (
        "sleipnir/src/jobs/testrun.rs",
        "names the test-output readers a stage's `progress` picks, one per tool (owner: the jobs panel, J3; the next \
         reader goes in a file of its own beside it)",
    ),
    (
        "leidangr/src/exec/kind.rs",
        "the names of a local job's kind, one of them a tool's (owner: Task 26, which retires local jobs for the runners)",
    ),
    (
        "leidangr/src/exec/summary.rs",
        "reads a local job's log for failing names by its kind (owner: Task 26, with the kinds)",
    ),
    (
        "leidangr/src/exec/toolchain.rs",
        "this machine's tool versions and the tool variables a session's sandbox keeps (owner: Task 26, with the kinds)",
    ),
    (
        "forseti/src/dialect.rs",
        "refuses the removed tool-named dialects, naming the `args` template (owner: runners B4)",
    ),
    (
        "sleipnir/src/jobs/parse/mod.rs",
        "refuses the removed tool-named parsers, naming `junit` and `regex` (owner: runners B4)",
    ),
    (
        "vordr/src/jobs.rs",
        "the same refusal of the removed parser names, for a pack and a preset (owner: runners B4)",
    ),
    (
        "vordr/src/units.rs",
        "refuses the removed tool-named unit readers, naming `lines` (owner: runners B4)",
    ),
    (
        "vordr/src/rows.rs",
        "reads libtest's and ERT's own output for the hub's evidence rows (owner: Task 7, which moves it into the \
         parser registry)",
    ),
    (
        "leidangr/src/runners/cloud/user_data.rs",
        "the cloud machine's cache warm-up (owner: the cloud runner, after launch, which moves it into a preset)",
    ),
];

fn crates_hub() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..")
}

fn rs_files(b: &saman::Blocking, dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = eitri::fs::read_dir(b, dir) else {
        return;
    };
    for e in rd.flatten() {
        let p = e.path();
        let name = e.file_name().to_string_lossy().into_owned();
        if eitri::fs::is_dir(b, &p) {
            // the modules of a skipped `x_tests.rs` are in the folder `x_tests`
            if name != "tests" && !name.ends_with("_tests") {
                rs_files(b, &p, out);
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
fn hits(b: &saman::Blocking) -> Vec<String> {
    let root = crates_hub();
    let mut hits = vec![];
    for tree in TREES {
        let mut files = vec![];
        rs_files(b, &root.join(tree), &mut files);
        assert!(
            !files.is_empty(),
            "`{tree}` is listed and holds no source file: the list is stale"
        );
        for f in files {
            let rel = f
                .strip_prefix(&root)
                .map(|p| p.to_string_lossy().replace("/../", "/"))
                .unwrap_or_default();
            let rel = rel.trim_start_matches("../").to_string();
            if PLUGINS.iter().any(|(p, _)| *p == rel) {
                continue;
            }
            let text = eitri::read_string(b, &f, 16 << 20).unwrap_or_default();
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
    saman::entry(|b| {
        let hits = hits(b);
        assert!(
            hits.is_empty(),
            "product code names a tool (put it in a preset, or a named plugin file):\n{}",
            hits.join("\n")
        );
    })
    .unwrap();
}

#[test]
fn every_named_plugin_exists() {
    saman::entry(|b| {
        for (p, why) in PLUGINS {
            assert!(eitri::fs::is_file(b, crates_hub().join(p)), "{p}: {why}");
        }
    })
    .unwrap();
}
