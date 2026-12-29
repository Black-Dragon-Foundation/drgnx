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
pub(super) const TEST_FEATURES: [&str; 2] = ["test-support", "test-hooks"];

/// `no-test-support-in-deps`, in every crate: a normal or build dependency that turns a test feature
/// ([`TEST_FEATURES`]) on, and a `[features]` entry that is no test feature yet names `<dep>/<test feature>`, are
/// findings at their manifest lines (the line in the dependency's own table, not its dev-dependency). Only
/// dev-dependencies turn test code on, so a product build never has it (the workspace resolver keeps a
/// dev-dependency's features out of a product build). A member that is only ever a dev-dependency (a test harness such
/// as raun: some member's dev-dependency, no member's normal or build one) is test code as a whole and is skipped.
pub fn test_support(b: &saman::Blocking, root: &Path, members: &[Member]) -> Vec<Finding> {
    let is_test = |f: &str| TEST_FEATURES.contains(&f);
    let product: BTreeSet<&str> = members
        .iter()
        .flat_map(|m| m.deps.iter().map(String::as_str))
        .collect();
    let dev: BTreeSet<&str> = members
        .iter()
        .flat_map(|m| m.dev_deps.iter().map(String::as_str))
        .collect();
    let mut out = Vec::new();
    for m in members
        .iter()
        .filter(|m| product.contains(m.name.as_str()) || !dev.contains(m.name.as_str()))
    {
        let manifest = m.dir.join("Cargo.toml");
        let text = eitri::fs::read(b, &manifest)
            .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
            .unwrap_or_default();
        let finding = |line: usize, message: String| Finding {
            line,
            file: rel(root, &manifest).into(),
            id: "standards".into(),
            rule: "no-test-support-in-deps".into(),
            message,
            krate: Some(m.name.clone()),
        };
        for (dep, kind, features) in &m.dep_features {
            let Some(on) = features.iter().find(|f| is_test(f)) else {
                continue;
            };
            let section = match kind.as_deref() {
                Some("build") => "build-dependencies",
                _ => "dependencies",
            };
            out.push(finding(
                section_line(&text, section, dep),
                format!(
                    "`{}` turns `{dep}/{on}` on in its [{section}]: a test feature only in [dev-dependencies]",
                    m.name
                ),
            ));
        }
        for (name, enables) in &m.features {
            if is_test(name) {
                continue;
            }
            let Some(on) = enables.iter().find(|e| {
                e.split_once('/')
                    .is_some_and(|(_, feature)| is_test(feature))
            }) else {
                continue;
            };
            out.push(finding(
                section_line(&text, "features", name),
                format!(
                    "`{}` feature `{name}` turns `{on}` on: only a test feature may name another crate's test feature",
                    m.name
                ),
            ));
        }
    }
    out.sort_by(|a, b| (&a.file, a.line).cmp(&(&b.file, b.line)));
    out
}

/// The line of TEXT (a manifest) that names KEY inside a table of SECTION (`dependencies`, `build-dependencies`,
/// `features`; a `target.….SECTION` table counts, a `dev-dependencies` one never does for `dependencies`), or the header
/// of its own `[SECTION.KEY]` table; else 1.
fn section_line(text: &str, section: &str, key: &str) -> usize {
    let mut inside = false;
    for (i, raw) in text.lines().enumerate() {
        let l = raw.trim();
        if let Some(header) = l.strip_prefix('[').and_then(|h| h.strip_suffix(']')) {
            let header = header.trim();
            if header == format!("{section}.{key}") {
                return i + 1;
            }
            inside = header == section || header.ends_with(&format!(".{section}"));
            continue;
        }
        let names_key = l
            .strip_prefix(key)
            .is_some_and(|rest| rest.trim_start().starts_with(['=', '.']));
        if inside && names_key {
            return i + 1;
        }
    }
    1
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
