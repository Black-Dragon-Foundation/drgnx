//! The data rule `no-emacs-era-data`: no Emacs Lisp data in the repository (docs/develop/standards/README.md).
//!
//! The Emacs framework is retired. Settings and data files are TOML. So no tracked `.eld` or `.elc` file exists, and no
//! `.el` file exists, except the grammar fixtures of Hrafn's Emacs Lisp chunker (Emacs Lisp is a language the editor
//! indexes). The rule runs in a full run only (the gate's `cargo xtask standards`), never in `--changed`.

use std::path::{Path, PathBuf};

use super::Finding;

/// The one folder that may hold `.el` files: the grammar fixtures of the Emacs Lisp chunker.
const ELISP_FIXTURES: &str = "crates/hub/hrafn/tests/fixtures/";

/// Why the file at REL (relative to the repository) may not exist, or none when it may.
pub(super) fn refused(rel: &str) -> Option<&'static str> {
    // stub: the rule is written after the red run
    if rel.is_empty() {
        return Some(ELISP_FIXTURES);
    }
    None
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
                rule: "no-emacs-era-data".into(),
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

    /// A `.eld` or `.elc` file is refused wherever it is; a `.el` file too, but not in the chunker's fixture folder.
    #[test]
    fn emacs_lisp_data_is_refused_except_the_chunkers_fixtures() {
        for rel in [
            "packs/rust/pack.eld",
            "etc/debug-adapters.eld",
            "crates/std/mot/themes/dark.eld",
            "x/y.elc",
            "test/fixtures/clock-fixture.el",
            "crates/hub/hrafn/src/x.el",
        ] {
            assert!(refused(rel).is_some(), "{rel}");
        }
        for rel in [
            "crates/hub/hrafn/tests/fixtures/elisp/basic.el",
            "crates/hub/hrafn/tests/fixtures/golden/memo.el",
            "packs/rust/pack.toml",
            "crates/std/lykill/keys/emacs.toml",
            "docs/develop/hub.md",
            "test/fixtures/workers/corpus.eld.gz",
            "crates/hub/hrafn/tests/fixtures/x.eld",
        ] {
            let got = refused(rel);
            // the chunker's fixtures may be `.el` only: a `.eld` there is refused like anywhere
            assert_eq!(got.is_some(), rel.ends_with(".eld"), "{rel}");
        }
    }

    /// The walk finds the files the path rule refuses, and passes over `target`, `.git` and `node_modules`.
    #[test]
    fn the_walk_lists_each_refused_file_once() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            for rel in [
                "a.el",
                "b/c.eld",
                "b/ok.toml",
                "target/x.el",
                ".git/y.eld",
                "node_modules/z.el",
                "crates/hub/hrafn/tests/fixtures/elisp/basic.el",
            ] {
                let p = d.path().join(rel);
                eitri::fs::create_dir_all(b, p.parent().unwrap()).unwrap();
                eitri::fs::write(b, &p, "x\n").unwrap();
            }
            let found: Vec<String> = check(b, d.path())
                .into_iter()
                .map(|f| f.file.display().to_string())
                .collect();
            assert_eq!(found, ["a.el", "b/c.eld"]);
        })
        .unwrap();
    }
}
