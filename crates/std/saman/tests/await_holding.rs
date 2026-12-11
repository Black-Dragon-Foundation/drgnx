//! The guards that no `.await` may sit under (docs/develop/standards/concurrency.md, "A lock across an await"): clippy's
//! `await_holding_invalid_type` reads them from the generated clippy.toml, so every clippy.toml of the workspace (the
//! root's and each crate's, the owner's too) must list each one. The list here is the standard's; the table
//! (`standards.toml`, `[concurrency.await_holding]`) must give at least these.
//!
//! test-pattern: pure (D): the test reads the generated files, with no clock, no thread and no network.

use std::io::Read;
use std::path::{Path, PathBuf};

/// The guard types of the standard.
const REQUIRED: &[&str] = &[
    "tokio::sync::MutexGuard",
    "tokio::sync::OwnedMutexGuard",
    "tokio::sync::RwLockReadGuard",
    "tokio::sync::RwLockWriteGuard",
    "tokio::sync::OwnedRwLockReadGuard",
    "tokio::sync::OwnedRwLockWriteGuard",
    "saman::stall::OwnWork",
];

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..")
}

/// Every clippy.toml under DIR, but those of the xtask's fixture workspace, of its fix tool's input trees and of build
/// output.
fn find(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for e in entries.flatten() {
        let p = e.path();
        let name = e.file_name();
        if p.is_dir() {
            if name == "target"
                || name == "node_modules"
                || p.ends_with("tests/fixtures/ws")
                || p.ends_with("tests/fix")
            {
                continue;
            }
            find(&p, out);
        } else if name == "clippy.toml" {
            out.push(p);
        }
    }
}

fn read(p: &Path) -> String {
    let mut s = String::new();
    std::fs::File::open(p)
        .and_then(|mut f| f.read_to_string(&mut s))
        .unwrap_or_else(|e| panic!("{}: {e}", p.display()));
    s
}

#[test]
fn every_clippy_config_lists_each_guard_type() {
    let root = root();
    let mut files = vec![root.join("clippy.toml")];
    for top in ["crates", "app", "xtask"] {
        find(&root.join(top), &mut files);
    }
    assert!(
        files.len() > 10,
        "too few clippy.toml files found under {}: {}",
        root.display(),
        files.len()
    );
    let mut missing = Vec::new();
    for f in &files {
        let text = read(f);
        let list = text
            .split("await-holding-invalid-types")
            .nth(1)
            .unwrap_or_default();
        for t in REQUIRED {
            if !list.contains(&format!("path = \"{t}\"")) {
                missing.push(format!("{}: {t}", f.display()));
            }
        }
    }
    assert!(missing.is_empty(), "not listed:\n{}", missing.join("\n"));
}
