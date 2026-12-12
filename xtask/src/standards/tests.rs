//! What `standards --changed` reads: a change costs what it touches (the user, 2026-12-12: a hook ran 100 s for one
//! changed data file).
//!
//! test-pattern: pure (D): the changed files and the crates are values; the files read are counted by the reader.

use super::table::Member;
use super::{Scope, crates_of, guard_helpers, rust_files};
use std::collections::BTreeSet;
use std::path::PathBuf;

fn changed(files: &[&str]) -> Vec<PathBuf> {
    files.iter().map(PathBuf::from).collect()
}

/// A file no rule reads (a conformance row, a doc) asks for no scan and no table check; a Rust file asks for its
/// crate's scan only; the table's inputs ask for the table's checks; a full run asks for everything.
#[test]
fn a_changed_file_asks_only_for_the_checks_that_read_it() {
    let none = Scope::of(
        Some(&changed(&["test/conformance/x/y.jsonl", "docs/a.md"])),
        false,
    );
    assert_eq!(
        none,
        Scope {
            tables: false,
            rust: false
        }
    );
    let rs = Scope::of(Some(&changed(&["crates/hub/norn/src/lib.rs"])), false);
    assert_eq!(
        rs,
        Scope {
            tables: false,
            rust: true
        }
    );
    for t in [
        "standards.toml",
        "crates/hub/norn/Cargo.toml",
        "crates/hub/norn/clippy.toml",
        "docs/develop/store-map.md",
    ] {
        assert!(Scope::of(Some(&changed(&[t])), false).tables, "{t}");
    }
    assert!(
        Scope::of(Some(&changed(&["x.jsonl"])), true).tables,
        "commit-msg needs the members"
    );
    assert_eq!(
        Scope::of(None, false),
        Scope {
            tables: true,
            rust: true
        }
    );
}

/// One changed file of a crate: only that crate's files are listed and read for the helper pre-pass, not the other
/// crates' (the pre-pass read and parsed every file of the workspace before).
#[test]
fn a_changed_rust_file_reads_only_its_crate() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let mut members = Vec::new();
        for (name, n) in [("alpha", 3), ("beta", 5)] {
            let dir = d.path().join("crates").join(name);
            eitri::fs::create_dir_all(b, dir.join("src")).unwrap();
            for i in 0..n {
                eitri::fs::write(b, dir.join(format!("src/f{i}.rs")), "fn f() {}\n").unwrap();
            }
            members.push(Member {
                name: name.into(),
                dir,
                deps: Vec::new(),
                dev_deps: Vec::new(),
            });
        }
        let ch = changed(&["crates/beta/src/f1.rs"]);
        let only = crates_of(d.path(), &members, &ch);
        assert_eq!(only, BTreeSet::from(["beta".to_string()]));
        let files = rust_files(b, &members, Some(&only));
        let mut reads = 0;
        guard_helpers(
            &mut |f| {
                reads += 1;
                eitri::fs::read_to_string(b, f).ok()
            },
            &files,
        );
        assert_eq!(reads, 5, "beta's five files and none of alpha's");
        let all = rust_files(b, &members, None);
        assert_eq!(all.len(), 8, "a full run lists every crate");
    })
    .unwrap();
}
