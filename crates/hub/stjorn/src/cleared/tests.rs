//! The door's text type: what may fill a fixed text, and which places make a text that nobody judges.

use std::collections::BTreeMap;
use std::path::Path;

use super::*;

#[test]
fn a_fixed_text_takes_ids_and_numbers_only() {
    let out = Out::fixed(
        "task {} card {} of {}",
        &[
            Id::record("task:J#1"),
            Id::number(7),
            Id::record("notes/secret.md"),
        ],
    );
    assert_eq!(out.text(), "task task:J#1 card 7 of ?");
    for word in ["a title", "job/x-1", "secret.md", ""] {
        assert_eq!(Id::record(word).0, "?", "{word}");
    }
}

/// Every place in the hub that makes a text which the deny list is not asked about, with how many it makes. A new one is
/// added here by hand, after a look at where its words come from.
const UNJUDGED: &[(&str, usize)] = &[
    ("einherjar/src/deliver.rs", 2),
    ("einherjar/src/lib.rs", 1),
    ("einherjar/src/rewind.rs", 1),
    ("einherjar/src/session/files.rs", 4),
    ("einherjar/src/session/resume.rs", 1),
    ("einherjar/src/session.rs", 1),
    ("laekr/src/undo/revert.rs", 1),
    ("stjorn/src/hook_points.rs", 1),
    ("stjorn/src/manager.rs", 3),
    ("stjorn/src/runner/huddle.rs", 2),
    ("stjorn/src/runner/review.rs", 4),
    ("stjorn/src/say.rs", 1),
];

/// The `.rs` files under DIR that are no tests.
fn sources(b: &saman::Blocking, dir: &Path, out: &mut Vec<std::path::PathBuf>) {
    for entry in eitri::fs::read_dir(b, dir).expect("a source folder") {
        let path = entry.expect("an entry").path();
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if eitri::fs::is_dir(b, &path) {
            if !["tests", "target"].contains(&name) {
                sources(b, &path, out);
            }
        } else if name.ends_with(".rs") && !name.contains("test") {
            out.push(path);
        }
    }
}

#[test]
fn the_places_that_make_an_unjudged_text_are_known() {
    let hub = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("crates/hub");
    let found = saman::entry(|b| {
        let mut files = Vec::new();
        sources(b, hub, &mut files);
        let mut found = BTreeMap::new();
        for file in files {
            let at = file.strip_prefix(hub).expect("under the hub");
            if at.ends_with("cleared.rs") {
                continue;
            }
            let text = eitri::fs::read_to_string(b, &file).expect("a source file");
            let made = ["Out::fixed(", "Out::relayed(", "Out::user("]
                .iter()
                .map(|way| text.matches(way).count())
                .sum::<usize>();
            if made > 0 {
                found.insert(at.to_string_lossy().into_owned(), made);
            }
        }
        found
    })
    .expect("the runtime");
    let known: BTreeMap<String, usize> = UNJUDGED
        .iter()
        .map(|(file, n)| ((*file).to_owned(), *n))
        .collect();
    assert_eq!(found, known);
}
