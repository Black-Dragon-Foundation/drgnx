//! test-pattern: sandbox (D): a runner folder in a temp folder (`saman::entry`). The conditions of the manager's
//! acceptance of the source records (1: the file is written whole before the transition that names it; 2: only the
//! register's digest finds it; 3: a missing record makes the folder unknown): their pure and register parts.

use super::register::Register;
use super::sources::{self, Source};
use std::collections::BTreeSet;

fn source(blob: &str) -> Source {
    Source {
        manifest: [("a.rs".to_string(), blob.to_string())].into(),
        times: [("a.rs".to_string(), (1000, 0))].into(),
    }
}

// [D] condition 1: a record is one file named by the digest of its bytes, written whole (no temp file stays), and the same
// value is the same digest and the same file.
#[test]
fn a_source_is_one_file_named_by_its_digest() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let d1 = sources::put(b, root.path(), &source("1")).unwrap();
        let d2 = sources::put(b, root.path(), &source("1")).unwrap();
        let d3 = sources::put(b, root.path(), &source("2")).unwrap();
        assert_eq!(d1, d2, "one value, one name");
        assert_ne!(d1, d3);
        assert_eq!(d1.len(), 64, "a sha256 in hex: {d1}");
        let names: BTreeSet<String> = eitri::fs::read_dir(b, root.path().join(sources::DIR))
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            names,
            [format!("{d1}.json"), format!("{d3}.json")].into(),
            "two files, no temp file"
        );
        assert_eq!(sources::get(b, root.path(), &d1), Some(source("1")));
    })
    .unwrap();
}

// [D] condition 3: a record that is missing or does not parse is none, never a panic.
#[test]
fn a_missing_or_broken_source_reads_as_none() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let d = sources::put(b, root.path(), &source("1")).unwrap();
        assert!(sources::get(b, root.path(), "0".repeat(64).as_str()).is_none());
        eitri::replace_file(b, &sources::path_of(root.path(), &d), b"{ not json").unwrap();
        assert!(sources::get(b, root.path(), &d).is_none());
    })
    .unwrap();
}

// [D] condition 1: a crash between the file and the transition leaves an unnamed file; the register's open removes it, and
// keeps the one an entry names.
#[test]
fn an_unnamed_source_is_removed_when_the_register_opens() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let stray = sources::put(b, root.path(), &source("1")).unwrap();
        assert!(eitri::fs::present(b, sources::path_of(root.path(), &stray)));
        let _reg = Register::open(b, root.path()).unwrap();
        assert!(
            !eitri::fs::present(b, sources::path_of(root.path(), &stray)),
            "no entry names it"
        );
        let kept = sources::put(b, root.path(), &source("2")).unwrap();
        let removed = sources::sweep(b, root.path(), &[kept.clone()].into());
        assert_eq!(removed, 0);
        assert!(eitri::fs::present(b, sources::path_of(root.path(), &kept)));
    })
    .unwrap();
}
