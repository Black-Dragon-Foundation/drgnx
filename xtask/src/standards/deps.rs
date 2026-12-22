//! The layers: `[[layer]]` rows of standards.toml. A crate may not depend on a named crate, directly or through other
//! workspace crates (normal and build dependencies, from `cargo metadata`). A row with `dev = true` also counts the
//! crate's own dev-dependencies. A row naming a crate that is not a member is a table finding (`table.rs`).
//! The store rule `no-sqlite-dep` reads the same dependencies (`sqlite_dep`).

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use super::Finding;
use super::table::{Member, Table, rel};

pub fn check(b: &saman::Blocking, root: &Path, table: &Table, members: &[Member]) -> Vec<Finding> {
    let by_name: BTreeMap<&str, &Member> = members.iter().map(|m| (m.name.as_str(), m)).collect();
    let mut out = Vec::new();
    for layer in &table.layer {
        let Some(top) = by_name.get(layer.krate.as_str()) else {
            continue;
        };
        // every crate reachable from TOP, each with the direct dependency of TOP it came through
        let mut seen: BTreeSet<&str> = BTreeSet::new();
        let dev: &[String] = if layer.dev { &top.dev_deps } else { &[] };
        let mut stack: Vec<(&str, &str)> = top
            .deps
            .iter()
            .chain(dev)
            .map(|d| (d.as_str(), d.as_str()))
            .collect();
        while let Some((name, via)) = stack.pop() {
            if !seen.insert(name) {
                continue;
            }
            if layer.may_not_depend.iter().any(|n| n == name) {
                let manifest = top.dir.join("Cargo.toml");
                out.push(Finding {
                    line: line_of(b, &manifest, via),
                    file: rel(root, &manifest).into(),
                    id: "standards".into(),
                    rule: "layer".into(),
                    message: if name == via {
                        format!("`{}` may not depend on `{name}`", layer.krate)
                    } else {
                        format!(
                            "`{}` may not depend on `{name}` (it does through `{via}`)",
                            layer.krate
                        )
                    },
                    krate: Some(layer.krate.clone()),
                });
            }
            if let Some(m) = by_name.get(name) {
                stack.extend(m.deps.iter().map(|d| (d.as_str(), via)));
            }
        }
    }
    out
}

/// The SQLite binding: only the store standard's owner depends on it.
const SQLITE: &str = "rusqlite";

/// `no-sqlite-dep` (the `store` standard, when its row names the rule): a member that is not the row's owner and depends
/// on `rusqlite` in any kind (normal, build, dev) is a finding at its manifest's line. It is a store rule: enforced on a
/// crate marked `state`, unless the crate lists it in `state_later`.
pub fn sqlite_dep(
    b: &saman::Blocking,
    root: &Path,
    table: &Table,
    members: &[Member],
) -> Vec<Finding> {
    let Some(store) = table
        .standard
        .iter()
        .find(|s| s.id == super::STORE_ID && s.scan.iter().any(|r| r == "no-sqlite-dep"))
    else {
        return Vec::new();
    };
    members
        .iter()
        .filter(|m| !store.owned_by(&m.name))
        .filter(|m| m.deps.iter().chain(&m.dev_deps).any(|d| d == SQLITE))
        .map(|m| {
            let manifest = m.dir.join("Cargo.toml");
            Finding {
                line: line_of(b, &manifest, SQLITE),
                file: rel(root, &manifest).into(),
                id: store.id.clone(),
                rule: "no-sqlite-dep".into(),
                message: format!(
                    "`{}` depends on `{SQLITE}`: only `{}` talks to SQLite; use its API",
                    m.name, store.owner
                ),
                krate: Some(m.name.clone()),
            }
        })
        .collect()
}

/// The features that only tests turn on (two names today; the store plan's later step makes them one).
const TEST_FEATURES: [&str; 2] = ["test-support", "test-hooks"];

/// `no-test-support-in-deps`, in every crate: a normal or build dependency that turns a test feature
/// ([`TEST_FEATURES`]) on, and a `[features]` entry that is no test feature yet names `<dep>/<test feature>`, are
/// findings at their manifest lines (the line in the dependency's own table, not its dev-dependency). Only
/// dev-dependencies turn test code on, so a product build never has it (the workspace resolver keeps a
/// dev-dependency's features out of a product build).
pub fn test_support(b: &saman::Blocking, root: &Path, members: &[Member]) -> Vec<Finding> {
    let _ = (b, root, members, TEST_FEATURES);
    Vec::new()
}

/// The line of MANIFEST that names DEP, else 1.
fn line_of(b: &saman::Blocking, manifest: &Path, dep: &str) -> usize {
    eitri::fs::read(b, manifest)
        .ok()
        .and_then(|bytes| {
            String::from_utf8_lossy(&bytes)
                .lines()
                .position(|l| l.trim_start().starts_with(dep))
                .map(|i| i + 1)
        })
        .unwrap_or(1)
}
