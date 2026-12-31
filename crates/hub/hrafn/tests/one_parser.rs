//! Only hrafn parses in the hub (task bl-x2trc): a grammar reads a text of an action in its worker first, and the
//! probe is at one place. A crate that makes its own parser goes past it.
//!
//! test-pattern: pure (D): the sources of the hub's crates are read.

use std::path::Path;

/// The crates that hold a parser: the gate is in hrafn; skald tries a grammar in a child process of its own.
const PARSERS: [&str; 2] = ["hrafn", "skald"];

fn rust_files(b: &saman::Blocking, dir: &Path, out: &mut Vec<std::path::PathBuf>) {
    for entry in eitri::fs::read_dir(b, dir).expect("a source folder") {
        let path = entry.expect("an entry").path();
        if eitri::fs::is_dir(b, &path) {
            rust_files(b, &path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

#[test]
fn no_other_crate_of_the_hub_makes_a_parser() {
    saman::entry(|b| {
        let hub = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .expect("crates/hub");
        let mut files = Vec::new();
        for entry in eitri::fs::read_dir(b, hub).expect("crates/hub") {
            let path = entry.expect("an entry").path();
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            let src = path.join("src");
            if !PARSERS.contains(&name) && eitri::fs::is_dir(b, &src) {
                rust_files(b, &src, &mut files);
            }
        }
        assert!(files.len() > 100, "the sources were not found");
        let found: Vec<String> = files
            .iter()
            .filter(|f| {
                let text = eitri::fs::read_to_string(b, f).expect("a source");
                text.contains("set_language(") || text.contains("tree_sitter::Parser")
            })
            .map(|f| f.display().to_string())
            .collect();
        assert_eq!(found, Vec::<String>::new(), "parse in hrafn (ParserSet)");
    })
    .expect("a thread of a test");
}
