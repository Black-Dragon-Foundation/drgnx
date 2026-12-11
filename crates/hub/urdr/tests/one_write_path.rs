//! The graph tables have one write path: no Rust file outside `urdr/src/graph/` writes them (storage §5.2).

use std::path::{Path, PathBuf};

const TABLES: [&str; 9] = [
    "tx",
    "entity",
    "entity_hist",
    "link",
    "link_stat",
    "entity_fts",
    "entity_vec",
    "project_alias",
    "excise_log",
];

fn rust_files(b: &saman::Blocking, dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = eitri::fs::read_dir(b, dir) else {
        return;
    };
    for entry in rd.flatten() {
        let path = entry.path();
        let name = entry.file_name();
        if eitri::fs::is_dir(b, &path) {
            if name != "target" && name != ".git" && name != "node_modules" {
                rust_files(b, &path, out);
            }
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

fn is_ident(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// The write statements in TEXT (lowercased, whitespace collapsed) that name one of the nine tables.
fn hits(text: &str) -> Vec<String> {
    hits_of(text, &TABLES)
}

/// The write statements in TEXT (lowercased, whitespace collapsed) that name one of TABLES.
fn hits_of(text: &str, tables: &[&str]) -> Vec<String> {
    let text = text
        .to_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    // Built from pieces so that this file does not match itself.
    let verbs = [
        ["insert", " into "].concat(),
        ["insert or replace", " into "].concat(),
        ["replace", " into "].concat(),
        ["upd", "ate "].concat(),
        ["delete", " from "].concat(),
    ];
    let mut found = Vec::new();
    for verb in &verbs {
        for (at, _) in text.match_indices(verb.as_str()) {
            if text[..at].chars().next_back().is_some_and(is_ident) {
                continue;
            }
            let rest = &text[at + verb.len()..];
            let word: String = rest.chars().take_while(|c| is_ident(*c)).collect();
            if tables.contains(&word.as_str()) {
                found.push(format!("{verb}{word}"));
            }
        }
    }
    found
}

#[test]
fn no_other_code_writes_graph_tables() {
    saman::entry(|b| {
        let crates = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
        let graph = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("src")
            .join("graph");
        let mut files = Vec::new();
        rust_files(b, &crates, &mut files);
        assert!(
            files.len() > 10,
            "found only {} Rust files: wrong root?",
            files.len()
        );
        let mut bad = Vec::new();
        for file in files {
            let canon = eitri::fs::canonicalize(b, &file).unwrap_or(file.clone());
            let in_graph = eitri::fs::canonicalize(b, &graph).is_ok_and(|g| canon.starts_with(g));
            // Test fixtures (unit test modules, `tests/`, the fuzz harness) seed tables on purpose: only product code
            // must go through the graph's writer.
            let in_tests = canon
                .components()
                .any(|c| c.as_os_str() == "tests" || c.as_os_str() == "hrista")
                || canon.file_name().is_some_and(|n| n == "tests.rs");
            if in_graph || in_tests {
                continue;
            }
            let Ok(text) = eitri::read_string(b, &file, 1 << 20) else {
                continue;
            };
            for h in hits(non_test_code(&text)) {
                bad.push(format!("{}: {h}", file.display()));
            }
        }
        assert!(
            bad.is_empty(),
            "graph tables written outside urdr/src/graph:\n{}",
            bad.join("\n")
        );
    })
    .unwrap();
}

/// The code before a file's first `#[cfg(test)]` (its unit tests sit at the end).
fn non_test_code(text: &str) -> &str {
    let mark = ["#[cfg", "(test)]"].concat();
    text.find(&mark).map_or(text, |at| &text[..at])
}

#[test]
fn only_the_event_writer_inserts_events() {
    saman::entry(|b| {
        let crates = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
        let writer = crates.join("norn/src/write/event.rs");
        let writer = eitri::fs::canonicalize(b, &writer).unwrap_or(writer);
        let mut files = Vec::new();
        rust_files(b, &crates, &mut files);
        let mut bad = Vec::new();
        for file in files {
            let canon = eitri::fs::canonicalize(b, &file).unwrap_or(file.clone());
            let in_tests = canon.components().any(|c| c.as_os_str() == "tests")
                || canon.file_name().is_some_and(|n| n == "tests.rs");
            if canon == writer || in_tests {
                continue;
            }
            let Ok(text) = eitri::read_string(b, &file, 1 << 20) else {
                continue;
            };
            for h in hits_of(non_test_code(&text), &["event"]) {
                if h.starts_with("insert") || h.starts_with("replace") {
                    bad.push(format!("{}: {h}", file.display()));
                }
            }
        }
        assert!(
            bad.is_empty(),
            "events inserted outside norn::write::event::event:\n{}",
            bad.join("\n")
        );
    })
    .unwrap();
}

#[test]
fn the_scanner_sees_a_write() {
    let stmt = ["insert", " into entity (id) values (1)"].concat();
    assert_eq!(hits(&stmt).len(), 1);
    let stmt = ["delete", "\n   from  link where id = 1"].concat();
    assert_eq!(hits(&stmt).len(), 1);
    assert!(hits("select * from entity").is_empty());
}
