//! The nested workspaces' lock files (the root's `exclude`: hrista, the fuzz crates, the plugin fixtures and template).
//! Each has its own `Cargo.lock`, and the runner's `deps-cargo` fetch vendors from it with `--locked`: a lock that does
//! not agree with the manifests fails that fetch, a proof run later. This rule finds it at the gate. It reads the lock
//! and the manifests as text (no cargo, no network, no lock written) and compares what `--locked` compares: for the
//! workspace's package and each path package it reaches, the package's version and the dependency names the lock lists
//! against the ones its manifest names. Registry versions are cargo's to check; a stale one is fixed by `cargo update`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use super::Finding;
use super::table::{Member, rel};

const KINDS: [&str; 2] = ["dependencies", "build-dependencies"];

/// What a lock says of one package without a source (a path package).
struct Locked {
    version: String,
    deps: BTreeSet<String>,
}

/// What a manifest says of its package.
struct Package {
    name: String,
    version: Option<String>,
    /// Each dependency: its package name, its path (a path dependency), whether it is optional.
    deps: Vec<(String, Option<PathBuf>, bool)>,
}

/// The manifests of one run of the rule: each path is read and parsed once.
#[derive(Default)]
struct Manifests(BTreeMap<PathBuf, Option<Rc<toml::Table>>>);

impl Manifests {
    fn of(&mut self, b: &saman::Blocking, dir: &Path) -> Option<Rc<toml::Table>> {
        self.0
            .entry(dir.join("Cargo.toml"))
            .or_insert_with_key(|path| read_toml(b, path).map(Rc::new))
            .clone()
    }
}

pub fn check(b: &saman::Blocking, root: &Path, separate: &[Member]) -> Vec<Finding> {
    check_with(b, root, separate, &mut Manifests::default())
}

fn check_with(
    b: &saman::Blocking,
    root: &Path,
    separate: &[Member],
    manifests: &mut Manifests,
) -> Vec<Finding> {
    let mut out = Vec::new();
    for m in separate {
        let lock_file = m.dir.join("Cargo.lock");
        let finding = |message: String| Finding {
            file: rel(root, &lock_file).into(),
            line: 1,
            id: "standards".into(),
            rule: "nested-lock".into(),
            message,
            krate: None,
        };
        let Some(lock) = read_toml(b, &lock_file).map(|t| locked(&t)) else {
            out.push(finding(format!(
                "`{}`: no Cargo.lock that reads: `--locked` makes none; make it with cargo",
                m.name
            )));
            continue;
        };
        let mut seen = BTreeSet::new();
        let mut stack = vec![(m.dir.clone(), true)];
        while let Some((dir, is_root)) = stack.pop() {
            if !seen.insert(dir.clone()) {
                continue;
            }
            let Some(pkg) = package(b, manifests, &dir, is_root) else {
                continue;
            };
            let Some(entry) = lock.get(&pkg.name) else {
                out.push(finding(format!(
                    "`{}` is not in Cargo.lock: update the lock with cargo",
                    pkg.name
                )));
                continue;
            };
            if let Some(v) = &pkg.version
                && *v != entry.version
            {
                out.push(finding(format!(
                    "`{}` is {v} in its Cargo.toml and {} in Cargo.lock: update the lock with cargo",
                    pkg.name, entry.version
                )));
            }
            let named: BTreeSet<&String> = pkg.deps.iter().map(|d| &d.0).collect();
            // an optional dependency of a package that is not the workspace's is in the lock only when a feature
            // brings it, so it is not required there
            let missing: Vec<String> = pkg
                .deps
                .iter()
                .filter(|(n, _, optional)| (is_root || !optional) && !entry.deps.contains(n))
                .map(|(n, _, _)| format!("`{n}`"))
                .collect();
            if !missing.is_empty() {
                out.push(finding(format!(
                    "`{}` lists no {} in Cargo.lock, which its Cargo.toml names: update the lock with cargo",
                    pkg.name,
                    missing.join(", ")
                )));
            }
            let extra: Vec<String> = entry
                .deps
                .iter()
                .filter(|n| !named.contains(n))
                .map(|n| format!("`{n}`"))
                .collect();
            if !extra.is_empty() {
                out.push(finding(format!(
                    "`{}` lists {} in Cargo.lock, which its Cargo.toml no longer names: update the lock with cargo",
                    pkg.name,
                    extra.join(", ")
                )));
            }
            stack.extend(
                pkg.deps
                    .into_iter()
                    .filter_map(|(_, p, _)| p.map(|p| (p, false))),
            );
        }
    }
    out
}

/// The path packages of a lock, by name.
fn locked(lock: &toml::Table) -> BTreeMap<String, Locked> {
    let mut out = BTreeMap::new();
    for p in lock
        .get("package")
        .and_then(|p| p.as_array())
        .into_iter()
        .flatten()
    {
        if p.get("source").is_some() {
            continue;
        }
        let (Some(name), Some(version)) = (
            p.get("name").and_then(|n| n.as_str()),
            p.get("version").and_then(|v| v.as_str()),
        ) else {
            continue;
        };
        let deps = p
            .get("dependencies")
            .and_then(|d| d.as_array())
            .into_iter()
            .flatten()
            .filter_map(|d| d.as_str())
            .filter_map(|d| d.split_whitespace().next())
            .map(str::to_string)
            .collect();
        out.insert(
            name.to_string(),
            Locked {
                version: version.to_string(),
                deps,
            },
        );
    }
    out
}

/// The package of the manifest in DIR: its name and version, and its normal and build dependencies (the dev ones too
/// for the workspace's own package, DEV). Names in `[workspace.dependencies]` and `version.workspace` are read from the
/// nearest workspace above.
fn package(
    b: &saman::Blocking,
    manifests: &mut Manifests,
    dir: &Path,
    dev: bool,
) -> Option<Package> {
    let manifest = manifests.of(b, dir)?;
    let pkg = manifest.get("package")?;
    let name = pkg.get("name")?.as_str()?.to_string();
    let home = workspace_of(b, manifests, dir);
    let version = match pkg.get("version") {
        Some(v) if v.is_str() => v.as_str().map(str::to_string),
        _ => home.as_ref().and_then(|(_, w)| {
            w.get("package")?
                .get("version")?
                .as_str()
                .map(str::to_string)
        }),
    };
    let mut tables: Vec<&toml::Table> = Vec::new();
    let mut kinds = KINDS.to_vec();
    if dev {
        kinds.push("dev-dependencies");
    }
    for kind in kinds {
        tables.extend(manifest.get(kind).and_then(|t| t.as_table()));
        tables.extend(
            manifest
                .get("target")
                .and_then(|t| t.as_table())
                .into_iter()
                .flat_map(|t| t.values())
                .filter_map(|t| t.get(kind)?.as_table()),
        );
    }
    let mut deps = Vec::new();
    for (key, spec) in tables.iter().flat_map(|t| t.iter()) {
        let inherited = spec.get("workspace").and_then(|w| w.as_bool()) == Some(true);
        let (base, from) = if inherited {
            let entry = home
                .as_ref()
                .and_then(|(d, w)| Some((w.get("dependencies")?.get(key)?, d.as_path())));
            (entry.map(|e| e.0), entry.map(|e| e.1))
        } else {
            (Some(spec), Some(dir))
        };
        let package = base
            .and_then(|s| s.get("package"))
            .and_then(|p| p.as_str())
            .unwrap_or(key)
            .to_string();
        let path = base
            .and_then(|s| s.get("path"))
            .and_then(|p| p.as_str())
            .zip(from)
            // by name, so that two routes to one crate give one path: the walk visits it once
            .map(|(p, from)| stofn::gitdirs::tidy(&from.join(p)));
        let optional = spec.get("optional").and_then(|o| o.as_bool()) == Some(true);
        deps.push((package, path, optional));
    }
    Some(Package {
        name,
        version,
        deps,
    })
}

/// The `[workspace]` table of the nearest manifest at DIR or above that has one, with its folder.
fn workspace_of(
    b: &saman::Blocking,
    manifests: &mut Manifests,
    dir: &Path,
) -> Option<(PathBuf, toml::Table)> {
    let mut at = Some(dir);
    while let Some(d) = at {
        if let Some(w) = manifests
            .of(b, d)
            .and_then(|m| m.get("workspace")?.as_table().cloned())
        {
            return Some((d.to_path_buf(), w));
        }
        at = d.parent();
    }
    None
}

fn read_toml(b: &saman::Blocking, path: &Path) -> Option<toml::Table> {
    eitri::fs::read_to_string(b, path).ok()?.parse().ok()
}

#[cfg(test)]
mod tests;
