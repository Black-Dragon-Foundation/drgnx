//! The edit history (`verdandi`, its Loro documents and `history.db`) is gone: the stream log is the history. No crate of
//! the workspace depends on it, and the workspace does not name it.
//!
//! test-pattern: pure (D): the manifests are read, nothing runs.

use std::path::{Path, PathBuf};

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(3)
        .expect("the workspace root is three folders up")
        .to_path_buf()
}

fn manifests(b: &saman::Blocking, dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(read) = eitri::fs::read_dir(b, dir) else {
        return;
    };
    for e in read.flatten() {
        let p = e.path();
        let name = e.file_name();
        if eitri::fs::is_dir(b, &p)
            && name != "target"
            && name != ".claude"
            && name != "node_modules"
        {
            manifests(b, &p, out);
        } else if name == "Cargo.toml" {
            out.push(p);
        }
    }
}

/// The dependency keys of a manifest's text: the first word of each `name = ...` or `name.workspace = ...` line.
fn keys(text: &str) -> Vec<String> {
    text.lines()
        .map(str::trim_start)
        .filter(|l| !l.starts_with('#') && !l.starts_with('['))
        .filter_map(|l| l.split(['=', '.', ' ']).next())
        .map(str::to_owned)
        .collect()
}

#[test]
fn no_workspace_crate_depends_on_verdandi_or_loro() {
    saman::entry(|b| {
        let root = root();
        let mut found = Vec::new();
        for top in ["crates", "app", "xtask", "test"] {
            manifests(b, &root.join(top), &mut found);
        }
        found.push(root.join("Cargo.toml"));
        let mut bad = Vec::new();
        for m in &found {
            let text = eitri::fs::read_to_string(b, m).unwrap_or_default();
            for k in keys(&text) {
                if k == "verdandi" || k == "loro" || k.starts_with("loro-") {
                    bad.push(format!(
                        "{} names {k}",
                        m.strip_prefix(&root).unwrap_or(m).display()
                    ));
                }
            }
        }
        assert!(bad.is_empty(), "{bad:#?}");
        assert!(
            !eitri::fs::present(b, root.join("crates/hub/verdandi")),
            "the crate verdandi is still in the tree"
        );
    })
    .unwrap();
}
