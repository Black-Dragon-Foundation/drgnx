//! The hub's line limit has one definition: `runstav::line::MAX_HUB_LINE`. Every reader of the hub's lines (the CLI
//! client, the MCP bridges, the hub's own senders) imports it; a constant of its own for a line limit in these crates is
//! a second definition that cut a `jobs peaks` answer in two (Batch 14a).

use std::path::{Path, PathBuf};

/// The crates that read or write the hub's lines.
const CRATES: [&str; 5] = ["kvedja", "mimir", "ratatoskr", "holl", "kall"];

fn sources(dir: &Path, out: &mut Vec<PathBuf>, b: &saman::Blocking) {
    for e in eitri::fs::read_dir(b, dir).unwrap().flatten() {
        let path = e.path();
        if eitri::fs::is_dir(b, &path) {
            sources(&path, out, b);
        } else if path.extension().is_some_and(|x| x == "rs") {
            out.push(path);
        }
    }
}

/// A line that declares a constant of a size (`1 << 20`, `16 << 20`, ...) whose name says it limits a line.
fn is_a_line_limit(line: &str) -> bool {
    let t = line.trim_start();
    let declares = t.starts_with("const ")
        || t.starts_with("pub const ")
        || t.starts_with("pub(crate) const ");
    let name = t.split(':').next().unwrap_or("");
    // a word of the name is LINE (`MAX_LINE`), not a part of one (`OUTLINE_MAX`)
    declares && name.split(['_', ' ']).any(|w| w == "LINE") && line.contains("<<")
}

#[test]
fn no_hub_crate_defines_a_line_limit_of_its_own() {
    saman::entry(|b| {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../crates/hub");
        let mut files = Vec::new();
        for c in CRATES {
            sources(&root.join(c).join("src"), &mut files, b);
        }
        assert!(files.len() > 20, "the scan found {} files", files.len());
        let mut own = Vec::new();
        for f in files {
            let text = eitri::fs::read_to_string(b, &f).unwrap();
            for (i, line) in text.lines().enumerate() {
                if is_a_line_limit(line) {
                    own.push(format!("{}:{}: {}", f.display(), i + 1, line.trim()));
                }
            }
        }
        assert!(
            own.is_empty(),
            "a line limit of its own: import runstav::line::MAX_HUB_LINE instead:\n{}",
            own.join("\n")
        );
    })
    .unwrap();
}

#[test]
fn the_scan_finds_a_second_definition() {
    assert!(is_a_line_limit("const MAX_LINE: u64 = 1 << 20;"));
    assert!(is_a_line_limit(
        "pub const MAX_PRELUDE_LINE: u64 = 1 << 20;"
    ));
    assert!(!is_a_line_limit("const MAX_LINES: usize = 30;"));
    assert!(!is_a_line_limit("pub const OUTLINE_MAX: usize = 1 << 20;"));
    assert!(!is_a_line_limit("let max_line = 1 << 20;"));
}
