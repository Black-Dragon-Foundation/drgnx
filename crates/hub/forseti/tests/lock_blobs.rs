//! test-pattern: pure (D). The lock files' blob ids that the hub puts into a job (`derived.lock_blobs`): the one input of
//! the runner's pool key at admission and at launch (the manager's call, 2026-12-21).

use forseti::outputs::{OutputDecl, Point, Reuse, TrimDecl, lock_blobs};

fn decl(name: &str, reuse: Reuse) -> OutputDecl {
    OutputDecl {
        name: name.into(),
        path: name.into(),
        point: Point::Mount,
        mtime: false,
        reuse,
        trim: TrimDecl::default(),
    }
}

/// [D] pure: only the files a `lock` output names, sorted, once each; a file the tree lacks is left out.
#[test]
fn the_lock_blobs_are_the_lock_files_of_the_outputs_from_the_tree() {
    let outputs = [
        decl(
            "target",
            Reuse::Lock(vec!["Cargo.lock".into(), "rust-toolchain.toml".into()]),
        ),
        decl(
            "node",
            Reuse::Lock(vec!["Cargo.lock".into(), "absent.lock".into()]),
        ),
        decl("tree", Reuse::Always),
    ];
    let listing = vec![
        ("src/main.rs".to_string(), "aa".to_string()),
        ("rust-toolchain.toml".to_string(), "bb".to_string()),
        ("Cargo.lock".to_string(), "cc".to_string()),
    ];
    assert_eq!(
        lock_blobs(&outputs, &listing),
        vec![
            ("Cargo.lock".to_string(), "cc".to_string()),
            ("rust-toolchain.toml".to_string(), "bb".to_string()),
        ]
    );
    assert!(
        lock_blobs(&outputs[2..], &listing).is_empty(),
        "an `always` output reads no lock file"
    );
}
