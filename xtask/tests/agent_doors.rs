//! What an agent reads or writes is asked of the one door (`muninn::search::methods::agent_refusals`, which adds the names
//! of secret files to the deny-list), never of the deny-list alone. A door that asks nothing is not found here: that is
//! the all-ops test's part (`ratatoskr/tests/private_doors.rs`).

use std::path::{Path, PathBuf};

/// The doors that give an agent a file, a part of it or a fact about it.
const DOORS: &[&str] = &[
    "crates/hub/laekr/src/overlay",
    "crates/hub/holl/src/front/index/read.rs",
    "crates/hub/holl/src/server_reads.rs",
    "crates/hub/muninn/src/search/methods.rs",
];

/// The calls that ask the deny-list alone.
const PLAIN: &[&str] = &[".refusals(", "refuse_denied", ".refusal(b"];

/// The `.rs` files at AT (a file or a folder), but no tests.
fn sources(b: &saman::Blocking, at: &Path, out: &mut Vec<PathBuf>) {
    let name = at.file_name().and_then(|n| n.to_str()).unwrap_or_default();
    if name.starts_with("tests") || name.ends_with("_tests.rs") {
        return;
    }
    if eitri::fs::is_dir(b, at) {
        for entry in eitri::fs::read_dir(b, at).unwrap().flatten() {
            sources(b, &entry.path(), out);
        }
    } else if name.ends_with(".rs") {
        out.push(at.to_path_buf());
    }
}

/// test-pattern: scan. Catches: a door of an agent that asks the deny-list alone and so gives the text of a `.env`.
#[test]
fn no_door_of_an_agent_asks_the_deny_list_alone() {
    let top = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    saman::entry(|b| {
        let mut found = Vec::new();
        for door in DOORS {
            let mut files = Vec::new();
            sources(b, &top.join(door), &mut files);
            assert!(!files.is_empty(), "{door}: no such door");
            for file in files {
                let text = eitri::fs::read_to_string(b, &file).unwrap();
                // the unit tests of a file stand at its end
                let text = text.split("#[cfg(test)]\nmod ").next().unwrap_or_default();
                for (n, line) in text.lines().enumerate() {
                    if PLAIN.iter().any(|call| line.contains(call)) {
                        found.push(format!("{}:{}: {}", file.display(), n + 1, line.trim()));
                    }
                }
            }
        }
        assert!(
            found.is_empty(),
            "ask agent_refusals or refuse_private:\n{}",
            found.join("\n")
        );
    })
    .unwrap();
}
