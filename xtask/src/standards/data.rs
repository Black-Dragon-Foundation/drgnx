//! The data rule `no-lisp-data`: no Lisp data file in the repository (docs/develop/standards/README.md).
//!
//! Every data file drgnx ships, reads or writes is TOML with a `schema` number and one typed reader in its owner crate.
//! So no tracked `.eld` or `.elc` file exists. The rule runs in a full run only (the gate's `cargo xtask standards`),
//! never in `--changed`.

use std::path::{Path, PathBuf};

use super::Finding;

/// Why the file at REL (relative to the repository) may not exist, or none when it may.
pub(super) fn refused(rel: &str) -> Option<&'static str> {
    (rel.ends_with(".eld") || rel.ends_with(".elc")).then_some(
        "a Lisp data file: drgnx's data is TOML with a `schema` number and one typed reader in its owner crate",
    )
}

/// Every file of the tree that the rule refuses.
pub(super) fn check(b: &saman::Blocking, root: &Path) -> Vec<Finding> {
    let mut out = Vec::new();
    walk(b, root, root, &mut out);
    out
}

fn walk(b: &saman::Blocking, root: &Path, dir: &Path, out: &mut Vec<Finding>) {
    let Ok(entries) = eitri::fs::read_dir(b, dir) else {
        return;
    };
    let mut entries: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    entries.sort();
    for p in entries {
        let name = p
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        if eitri::fs::is_dir(b, &p) {
            if name != "target" && name != "node_modules" && !name.starts_with('.') {
                walk(b, root, &p, out);
            }
            continue;
        }
        let rel = p
            .strip_prefix(root)
            .unwrap_or(&p)
            .to_string_lossy()
            .into_owned();
        if let Some(why) = refused(&rel) {
            out.push(Finding {
                file: rel.into(),
                line: 1,
                id: "standards".into(),
                rule: "no-lisp-data".into(),
                message: why.into(),
                krate: None,
            });
        }
    }
}

/// test-pattern: pure (D) for the path rule, and a temp tree for the walk.
#[cfg(test)]
mod tests {
    use super::*;

    /// A `.eld` or `.elc` file is refused wherever it is; every other file passes.
    #[test]
    fn lisp_data_files_are_refused() {
        for rel in [
            "packs/rust/pack.eld",
            "etc/debug-adapters.eld",
            "crates/std/mot/themes/dark.eld",
            "x/y.elc",
        ] {
            assert!(
                refused(rel).is_some_and(|why| why.contains("TOML")),
                "{rel}"
            );
        }
        for rel in [
            "packs/rust/pack.toml",
            "crates/std/lykill/keys/emacs.toml",
            "docs/develop/hub.md",
            "test/fixtures/workers/corpus.eld.gz",
            "x/eld",
        ] {
            assert_eq!(refused(rel), None, "{rel}");
        }
    }

    /// The walk finds the files the path rule refuses, and passes over `target`, `.git` and `node_modules`.
    #[test]
    fn the_walk_lists_each_refused_lisp_file_once() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            for rel in [
                "a.elc",
                "b/c.eld",
                "b/ok.toml",
                "target/x.eld",
                ".git/y.eld",
                "node_modules/z.eld",
            ] {
                let p = d.path().join(rel);
                eitri::fs::create_dir_all(b, p.parent().unwrap()).unwrap();
                eitri::fs::write(b, &p, "x\n").unwrap();
            }
            let found: Vec<String> = check(b, d.path())
                .into_iter()
                .map(|f| f.file.display().to_string())
                .collect();
            assert_eq!(found, ["a.elc", "b/c.eld"]);
        })
        .unwrap();
    }
}
