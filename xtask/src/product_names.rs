//! The runners' generic core names no project, language or tool of ours: the crates that schedule and key jobs hold no
//! word of drgnx's own pack (its toolchain image, its test features, its `DRGNX_` variables). Those live in the
//! project's `.drgnx/jobs.toml` and its overlay, never in product code.

use std::path::{Path, PathBuf};

/// Names that belong to drgnx's pack, never to the core that runs any pack.
const DENIED: &[&str] = &["drgnx-test-rust", "ratatoskr/test-hooks", "DRGNX_"];

/// The core's folders and files, from the repository root: the scheduler, the pack reader, the key and image code and the
/// check graph. (The hub's own `DRGNX_` variables, such as the runners' bundle folder, are the hub's, not a pack's.)
const CORE: &[&str] = &[
    "crates/hub/forseti/src",
    "crates/hub/vordr/src/jobs.rs",
    "crates/hub/sleipnir/src/artifact",
    "crates/hub/leidangr/src/runners/artifact",
    "crates/hub/leidangr/src/runners/check.rs",
    "crates/hub/leidangr/src/runners/checks.rs",
    "crates/hub/leidangr/src/runners/frozen.rs",
    "crates/hub/leidangr/src/runners/images.rs",
    "crates/hub/leidangr/src/runners/jobpack.rs",
];

fn rust_files(b: &saman::Blocking, dir: &Path, out: &mut Vec<PathBuf>) {
    if eitri::fs::is_file(b, dir) {
        out.push(dir.to_path_buf());
        return;
    }
    let Ok(read) = eitri::fs::read_dir(b, dir) else {
        return;
    };
    for e in read.flatten() {
        let p = e.path();
        if eitri::fs::is_dir(b, &p) {
            rust_files(b, &p, out);
        } else if p.extension().is_some_and(|x| x == "rs") {
            out.push(p);
        }
    }
}

/// The product part of a source file: everything before its first test module, with comments left out.
fn product_lines(text: &str) -> Vec<(usize, &str)> {
    let end = text.find("#[cfg(test)]").unwrap_or(text.len());
    text[..end]
        .lines()
        .enumerate()
        .map(|(i, l)| (i + 1, l))
        .filter(|(_, l)| !l.trim_start().starts_with("//"))
        .collect()
}

/// [D] pure (reads the tree)
#[test]
fn no_drgnx_name_in_product_code() {
    saman::entry(|b2| {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
        let mut files = vec![];
        for d in CORE {
            let before = files.len();
            rust_files(b2, &root.join(d), &mut files);
            assert!(
                files.len() > before,
                "`{d}` is listed and holds no source file: the list is stale"
            );
        }
        let mut found = vec![];
        saman::entry(|b| {
            for f in files {
                let text = eitri::fs::read_to_string(b, &f).unwrap_or_default();
                for (n, line) in product_lines(&text) {
                    if let Some(d) = DENIED.iter().find(|d| line.contains(**d)) {
                        found.push(format!("{}:{n}: {d}", f.display()));
                    }
                }
            }
        })
        .unwrap();
        assert!(
            found.is_empty(),
            "drgnx's own names are in the generic core (they belong in .drgnx/jobs.toml):\n{}",
            found.join("\n")
        );
    })
    .unwrap();
}

/// [D] pure: the scan sees a name in product code and leaves a test module and a comment alone
#[test]
fn the_scan_reads_product_lines_only() {
    let text =
        "// DRGNX_ in a comment\nlet a = \"DRGNX_X\";\n#[cfg(test)]\nmod t { \"DRGNX_Y\" }\n";
    let lines = product_lines(text);
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0].0, 2);
    assert!(lines[0].1.contains("DRGNX_X"));
}
