//! The table (`standards.toml`), the workspace's members (`cargo metadata`), the table's own checks and the clippy
//! configs generated from it.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use stofn::proc::Command;

use serde::Deserialize;

use super::Finding;
use super::schema;
use super::stores::{self, RawGraph, Store, StorePaths};

/// The rule ids the scanner implements (`scan.rs`).
pub const SCAN_RULES: &[&str] = &[
    "no-string-error",
    "no-let-underscore-result",
    "no-print",
    "no-env-home",
    "no-subscriber-init",
    "no-bare-exit",
    "no-calendar-math",
    "no-timeout-verdict",
    "no-blocking-recv-on-ui",
    "no-runtime-under-token",
    "join-in-drop",
    "no-token-in-drop",
    "no-lazy-open",
    "no-guard-across-token",
    "secret-has-redact",
    "no-hand-luau-binding",
    "no-raw-key-event",
    "no-colour-literal",
    "no-raw-scale-mul",
    "command-has-doc",
    "no-ui-observer",
    "no-dependency-list-api",
    "prim-outside-owner",
    "no-tree-walk",
    "no-fsync-outside-owner",
    // the places rule (`scan.rs`): enforced on a crate marked `places`
    "no-system-place",
    // the state rules (`state.rs`, data-flow design §5): enforced on a crate marked `state`
    "no-global-state",
    "no-poll",
    "no-ttl",
    "no-blocking-in-async",
    "blocking-without-token",
    "sync-transition",
    "publish-in-transition",
    "one-writer",
    "one-door",
    "store-path",
    "raw-graph-write",
    "no-sqlite-open",
    "no-checkpoint-outside-sync",
    "reopen-without-end",
    "no-raw-connection",
    "no-pragma",
    // the store's dependency rule (`deps.rs`): enforced on a crate marked `state`, as the store rules are
    "no-sqlite-dep",
    "no-content-length-framing",
    "no-listener-outside-owner",
    // the state types' rule (`state_types.rs`): the `[[state_type]]` rows, always enforced
    "state-owner",
    "act-then-record",
    // the control plane's rule (`plane.rs`): the `[control_plane]` entries, always enforced
    "no-blocking-on-plane",
    // the one-caller rule (`one_caller.rs`): the `[[one_caller]]` rows, enforced in every crate
    "one-caller",
    // the rule of what a view keeps (`kept_fields.rs`), enforced in every crate
    "kept-names-each-field",
    // the safe write's rule (`project_writes.rs`): the `[project_writes]` modules, enforced in every crate
    "project-write-past-safe-write",
];

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Table {
    #[serde(default)]
    pub crates: BTreeMap<String, Mark>,
    #[serde(default)]
    pub standard: Vec<Standard>,
    #[serde(default)]
    pub layer: Vec<Layer>,
    /// The store map (`stores.rs`).
    #[serde(default)]
    pub store: Vec<Store>,
    #[serde(default)]
    pub raw_graph: RawGraph,
    /// The one owner of the stores' paths (`stores.rs`, rule `store-path`).
    #[serde(default)]
    pub store_paths: StorePaths,
    /// The state types with one owner module (`state_types.rs`, rule `state-owner`).
    #[serde(default)]
    pub state_type: Vec<super::state_types::StateType>,
    /// The control plane's threads and the calls that wait (`plane.rs`, rule `no-blocking-on-plane`).
    #[serde(default)]
    pub control_plane: super::plane::ControlPlane,
    /// The APIs that one function only may call (`one_caller.rs`, rule `one-caller`).
    #[serde(default)]
    pub one_caller: Vec<super::one_caller::OneCaller>,
    /// The modules that write files of a project (`project_writes.rs`, rule `project-write-past-safe-write`).
    #[serde(default)]
    pub project_writes: ProjectWrites,
    /// The hub's connections to its crates (`ports.rs`, rule `host-port`).
    #[serde(default)]
    pub ports: super::ports::Ports,
    /// The concurrency standard's tables.
    #[serde(default)]
    pub concurrency: Concurrency,
    /// The control loops (`loops.rs`, rules `loop-*`).
    #[serde(default)]
    pub control_loop: Vec<super::loops::ControlLoop>,
    /// The machine signals and their one reader (`loops.rs`, rule `one-signal-reader`).
    #[serde(default)]
    pub signal: Vec<super::loops::Signal>,
    /// The control-loops rules' tree-wide entries (`loops.rs`, rule `one-backoff`).
    #[serde(default)]
    pub control_loops: super::loops::LoopsTable,
}

/// `[project_writes]`: the modules that write files of a project, and the writes that do not compare.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectWrites {
    #[serde(default)]
    pub files: Vec<String>,
    /// Paths as a call is written (`eitri::replace_file`).
    #[serde(default)]
    pub apis: Vec<String>,
    /// The files that hold texts, where a file is removed in one function only.
    #[serde(default)]
    pub removal: Removal,
}

/// `[project_writes.removal]`: in FILES, a call of one of APIS is a finding outside the functions FNS, and a call of
/// one of MOVES (a rename, an exchange or a write, each of which can end a text) outside the functions MOVERS.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Removal {
    #[serde(default)]
    pub files: Vec<String>,
    #[serde(default)]
    pub apis: Vec<String>,
    #[serde(default)]
    pub fns: Vec<String>,
    #[serde(default)]
    pub moves: Vec<String>,
    #[serde(default)]
    pub movers: Vec<String>,
}

/// `[concurrency]`: the concurrency standard's tables.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Concurrency {
    #[serde(default)]
    pub opens: Opens,
    #[serde(default)]
    pub await_holding: AwaitHolding,
}

/// The calls that open a resource (`no-lazy-open`): APIs, never call sites.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Opens {
    /// Paths as a call is written (`urdr::open_store`); the last segment may end in `*` (`eitri::open_*`).
    #[serde(default)]
    pub apis: Vec<String>,
}

/// `[concurrency.await_holding]`: the guard types clippy's `await_holding_invalid_type` refuses across an `.await`, in
/// every generated clippy.toml (the owner's too).
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AwaitHolding {
    #[serde(default)]
    pub types: Vec<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Mark {
    #[serde(default)]
    pub clean: bool,
    #[serde(default)]
    pub ui: bool,
    /// The crate has no finding of the state rules (`one-writer`, `no-global-state`, …): they are enforced on it. A
    /// crate not marked yet has them listed, with a count, and its plan's batch fixes them.
    #[serde(default)]
    pub state: bool,
    /// State rules of a `state` crate that still have findings (`no-poll`): listed, with a count, and not enforced. The
    /// owner plan's batch fixes the findings and drops the entry; an entry whose rule has no finding is itself a
    /// finding, so the list can only shrink.
    #[serde(default)]
    pub state_later: Vec<String>,
    /// The crate names no system place (`no-system-place`): the rule is enforced on it. A crate not marked yet has the
    /// findings listed, with a count, and the audit's task fixes them (docs/develop/standards/places.md).
    #[serde(default)]
    pub places: bool,
    /// The `clippy-lean` stage builds the crate with its features off (`cargo clippy -p P --all-targets
    /// --no-default-features`): the crate may have `cfg(not(feature = ..))` code, the rule `feature-off-built` refuses it
    /// in any other crate.
    #[serde(default)]
    pub lean: bool,
    /// The crate keeps every condition on the operating system in its platform modules (the rule `platform-boundary`,
    /// docs/develop/standards/platform.md): enforced on it. A crate not marked is not read by the rule.
    #[serde(default)]
    pub platform: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Standard {
    pub id: String,
    pub owner: String,
    /// Crates that own the standard with `owner`: the layer under it that the owner is built on.
    #[serde(default)]
    pub co_owners: Vec<String>,
    #[serde(default)]
    pub clippy: Vec<String>,
    #[serde(default)]
    pub clippy_types: Vec<String>,
    #[serde(default)]
    pub lints: Vec<String>,
    #[serde(default)]
    pub scan: Vec<String>,
    pub conformance: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Layer {
    #[serde(rename = "crate")]
    pub krate: String,
    pub may_not_depend: Vec<String>,
    /// Dev-dependencies of the crate itself count too (a test back-edge); those of its dependencies never do.
    #[serde(default)]
    pub dev: bool,
}

impl Standard {
    /// Whether KRATE owns this standard, as its owner or a co-owner.
    pub fn owned_by(&self, krate: &str) -> bool {
        self.owner == krate || self.co_owners.iter().any(|c| c == krate)
    }
}

impl Table {
    pub fn load(b: &saman::Blocking, root: &Path) -> villa::Result<Table> {
        let path = root.join("standards.toml");
        let text = eitri::fs::read_to_string(b, &path)
            .map_err(|e| villa::Error::from(e).with_detail(path.display().to_string()))?;
        toml::from_str(&text).map_err(|e| villa::Error::invalid(format!("standards.toml: {e}")))
    }

    pub fn is_clean(&self, krate: &str) -> bool {
        self.crates.get(krate).is_some_and(|m| m.clean)
    }

    pub fn is_ui(&self, krate: &str) -> bool {
        self.crates.get(krate).is_some_and(|m| m.ui)
    }

    /// Whether the state rules are enforced on KRATE.
    pub fn is_state(&self, krate: &str) -> bool {
        self.crates.get(krate).is_some_and(|m| m.state)
    }

    /// Whether the state rule RULE is listed with a count on KRATE, not enforced (`state_later`).
    pub fn is_state_later(&self, krate: &str, rule: &str) -> bool {
        self.crates
            .get(krate)
            .is_some_and(|m| m.state_later.iter().any(|r| r == rule))
    }

    /// Every (crate, rule) pair of `state_later`.
    pub fn state_laters(&self) -> Vec<(String, String)> {
        self.crates
            .iter()
            .flat_map(|(k, m)| m.state_later.iter().map(move |r| (k.clone(), r.clone())))
            .collect()
    }

    /// Whether the places rule is enforced on KRATE.
    pub fn is_places(&self, krate: &str) -> bool {
        self.crates.get(krate).is_some_and(|m| m.places)
    }

    /// Whether the platform-boundary rule is enforced on KRATE.
    pub fn is_platform(&self, krate: &str) -> bool {
        self.crates.get(krate).is_some_and(|m| m.platform)
    }

    /// Whether the `clippy-lean` stage builds KRATE with its features off.
    pub fn is_lean(&self, krate: &str) -> bool {
        self.crates.get(krate).is_some_and(|m| m.lean)
    }

    /// Every clippy lint the table denies: the rows' `lints`, and the disallowed-* lints when any row feeds them.
    pub fn all_lints(&self) -> BTreeSet<String> {
        let mut all: BTreeSet<String> =
            self.standard.iter().flat_map(|s| s.lints.clone()).collect();
        if self.standard.iter().any(|s| !s.clippy.is_empty()) {
            all.insert("disallowed_methods".into());
        }
        if self.standard.iter().any(|s| !s.clippy_types.is_empty()) {
            all.insert("disallowed_types".into());
        }
        all
    }

    /// The standard whose lint LINT is, if one row names it (the disallowed-* lints belong to no single row).
    pub fn lint_owner(&self, lint: &str) -> Option<&Standard> {
        self.standard
            .iter()
            .find(|s| s.lints.iter().any(|l| l == lint))
    }

    /// Whether KRATE may silence LINT: it owns a standard that denies it.
    pub fn may_silence(&self, krate: &str, lint: &str) -> bool {
        self.standard.iter().filter(|s| s.owned_by(krate)).any(|s| {
            s.lints.iter().any(|l| l == lint)
                || (lint == "disallowed_methods" && !s.clippy.is_empty())
                || (lint == "disallowed_types" && !s.clippy_types.is_empty())
        })
    }
}

/// A workspace member, from `cargo metadata`.
#[derive(Debug, Clone, Default)]
pub struct Member {
    pub name: String,
    pub dir: PathBuf,
    /// Its normal and build dependencies, by package name.
    pub deps: Vec<String>,
    /// Its dev-dependencies, by package name.
    pub dev_deps: Vec<String>,
    /// The features that its normal and build dependencies turn on: (package name, kind: none or `build`, features).
    pub dep_features: Vec<(String, Option<String>, Vec<String>)>,
    /// Its own `[features]`: name and what each turns on.
    pub features: BTreeMap<String, Vec<String>>,
}

#[derive(Deserialize)]
struct Metadata {
    packages: Vec<Package>,
}

#[derive(Deserialize)]
struct Package {
    name: String,
    manifest_path: PathBuf,
    dependencies: Vec<Dep>,
    #[serde(default)]
    features: BTreeMap<String, Vec<String>>,
}

#[derive(Deserialize)]
struct Dep {
    name: String,
    kind: Option<String>,
    #[serde(default)]
    features: Vec<String>,
}

/// The workspace's members (`cargo metadata --no-deps`: no resolution, no network, no lock written).
pub fn members(b: &saman::Blocking, root: &Path) -> villa::Result<Vec<Member>> {
    let cargo = stig::var("CARGO").unwrap_or_else(|| "cargo".into());
    let out = Command::new(cargo)
        .args([
            "metadata",
            "--format-version",
            "1",
            "--no-deps",
            "--offline",
            "--manifest-path",
        ])
        .arg(root.join("Cargo.toml"))
        .output(b)
        .map_err(|e| villa::Error::io(format!("cargo metadata: {e}")))?;
    if !out.status.success() {
        return Err(villa::Error::internal(format!(
            "cargo metadata failed: {}",
            String::from_utf8_lossy(&out.stderr)
        )));
    }
    let meta: Metadata = serde_json::from_slice(&out.stdout)
        .map_err(|e| villa::Error::invalid(format!("cargo metadata: {e}")))?;
    Ok(meta
        .packages
        .into_iter()
        .map(|p| Member {
            name: p.name,
            dir: p
                .manifest_path
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or_default(),
            deps: p
                .dependencies
                .iter()
                .filter(|d| d.kind.as_deref() != Some("dev"))
                .map(|d| d.name.clone())
                .collect(),
            dev_deps: p
                .dependencies
                .iter()
                .filter(|d| d.kind.as_deref() == Some("dev"))
                .map(|d| d.name.clone())
                .collect(),
            dep_features: p
                .dependencies
                .iter()
                .filter(|d| d.kind.as_deref() != Some("dev") && !d.features.is_empty())
                .map(|d| (d.name.clone(), d.kind.clone(), d.features.clone()))
                .collect(),
            features: p.features,
        })
        .collect())
}

fn table_finding(file: &str, message: String) -> Finding {
    Finding {
        file: PathBuf::from(file),
        line: 1,
        id: "standards".into(),
        rule: "table".into(),
        message,
        krate: None,
    }
}

/// The table's own checks: every row's owner, doc page, conformance file and scan rules exist; every marked crate is a
/// member; every member takes the workspace's lints; Cargo.toml denies every lint of the table.
pub fn check(
    b: &saman::Blocking,
    root: &Path,
    table: &Table,
    members: &[Member],
    separate: &[Member],
) -> Vec<Finding> {
    let mut out = Vec::new();
    let names: BTreeSet<&str> = members
        .iter()
        .chain(separate)
        .map(|m| m.name.as_str())
        .collect();
    let mut ids = BTreeSet::new();
    for s in &table.standard {
        if !ids.insert(s.id.as_str()) {
            out.push(table_finding(
                "standards.toml",
                format!("the id `{}` is in two rows", s.id),
            ));
        }
        if !names.contains(s.owner.as_str()) {
            out.push(table_finding(
                "standards.toml",
                format!(
                    "`{}`: its owner `{}` is not a workspace crate",
                    s.id, s.owner
                ),
            ));
        }
        for c in s.co_owners.iter().filter(|c| !names.contains(c.as_str())) {
            out.push(table_finding(
                "standards.toml",
                format!("`{}`: its co-owner `{c}` is not a workspace crate", s.id),
            ));
        }
        let doc = format!("docs/develop/standards/{}.md", s.id);
        if !eitri::fs::is_file(b, root.join(&doc)) {
            out.push(table_finding(
                "standards.toml",
                format!("`{}`: its doc page {doc} is missing", s.id),
            ));
        }
        if !eitri::fs::is_file(b, root.join(&s.conformance)) {
            out.push(table_finding(
                "standards.toml",
                format!(
                    "`{}`: its conformance test {} is missing",
                    s.id, s.conformance
                ),
            ));
        }
        for rule in &s.scan {
            if !SCAN_RULES.contains(&rule.as_str()) {
                out.push(table_finding(
                    "standards.toml",
                    format!("`{}`: the scan rule `{rule}` does not exist", s.id),
                ));
            }
        }
    }
    for name in table.crates.keys() {
        if !names.contains(name.as_str()) {
            out.push(table_finding(
                "standards.toml",
                format!("[crates] `{name}` is not a workspace crate"),
            ));
        }
    }
    for l in &table.layer {
        if !names.contains(l.krate.as_str()) {
            out.push(table_finding(
                "standards.toml",
                format!("[[layer]] `{}` is not a workspace crate", l.krate),
            ));
        }
    }
    let lints = workspace_lints(b, root);
    for lint in table.all_lints() {
        if lints.get(&lint).map(String::as_str) != Some("deny") {
            out.push(table_finding(
                "Cargo.toml",
                format!("[workspace.lints.clippy] must deny `{lint}` (standards.toml names it)"),
            ));
        }
    }
    for m in members {
        if !takes_workspace_lints(b, &m.dir) {
            let rel = rel(root, &m.dir.join("Cargo.toml"));
            out.push(table_finding(
                &rel,
                format!("`{}` must have `[lints] workspace = true`", m.name),
            ));
        }
    }
    out.extend(stores::check(
        b,
        root,
        &table.store,
        &table.raw_graph,
        &table.store_paths,
        &names,
    ));
    out.extend(schema::check(b, root, &table.store));
    out
}

/// The separate workspaces (the root's `exclude`: fuzz crates, plugin fixtures): each package is found. Its manifest
/// must deny every lint of the table in `[lints.clippy]`, or in `[workspace.lints.clippy]` with `[lints] workspace =
/// true`, since the root's lints do not reach it.
pub fn separate(b: &saman::Blocking, root: &Path) -> Vec<Member> {
    let Some(table) = read_toml(b, &root.join("Cargo.toml")) else {
        return Vec::new();
    };
    let excluded: Vec<PathBuf> = table
        .get("workspace")
        .and_then(|w| w.get("exclude"))
        .and_then(|e| e.as_array())
        .into_iter()
        .flatten()
        .filter_map(|e| e.as_str())
        .map(|e| root.join(e))
        .collect();
    let mut out = Vec::new();
    for dir in excluded {
        manifests_under(b, &dir, &mut out);
    }
    out.sort_by(|x, y| x.dir.cmp(&y.dir));
    out
}

/// The packages at DIR or in the folders under it (a folder with a Cargo.toml is one; it is not searched further).
fn manifests_under(b: &saman::Blocking, dir: &Path, out: &mut Vec<Member>) {
    if let Some(name) = read_toml(b, &dir.join("Cargo.toml"))
        .and_then(|t| Some(t.get("package")?.get("name")?.as_str()?.to_string()))
    {
        out.push(Member {
            name,
            dir: dir.to_path_buf(),
            ..Member::default()
        });
        return;
    }
    let Ok(entries) = eitri::fs::read_dir(b, dir) else {
        return;
    };
    let mut subs: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    subs.sort();
    for p in subs.iter().filter(|p| eitri::fs::is_dir(b, p)) {
        let name = p.file_name().map(|n| n.to_string_lossy().into_owned());
        if name.is_some_and(|n| n != "target" && !n.starts_with('.')) {
            manifests_under(b, p, out);
        }
    }
}

/// The findings of the separate workspaces' own manifests (see `separate`).
pub fn check_separate(
    b: &saman::Blocking,
    root: &Path,
    table: &Table,
    separate: &[Member],
) -> Vec<Finding> {
    let mut out = Vec::new();
    for m in separate {
        let Some(manifest) = read_toml(b, &m.dir.join("Cargo.toml")) else {
            continue;
        };
        let own = manifest
            .get("lints")
            .and_then(|l| l.get("clippy"))
            .and_then(|c| c.as_table());
        let shared = manifest
            .get("workspace")
            .and_then(|w| w.get("lints"))
            .and_then(|l| l.get("clippy"))
            .and_then(|c| c.as_table())
            .filter(|_| takes_workspace_lints(b, &m.dir));
        let lints = own.or(shared);
        let missing: Vec<String> = table
            .all_lints()
            .into_iter()
            .filter(|l| {
                let level = lints.and_then(|t| t.get(l));
                let level = level.and_then(|v| v.as_str().or_else(|| v.get("level")?.as_str()));
                level != Some("deny")
            })
            .collect();
        if !missing.is_empty() {
            out.push(table_finding(
                &rel(root, &m.dir.join("Cargo.toml")),
                format!(
                    "`{}` must have its own `[lints]` that deny the standards' lints (missing: {})",
                    m.name,
                    missing.join(", ")
                ),
            ));
        }
    }
    out
}

fn read_toml(b: &saman::Blocking, path: &Path) -> Option<toml::Table> {
    eitri::fs::read_to_string(b, path).ok()?.parse().ok()
}

/// [workspace.lints.clippy] of the root Cargo.toml, as lint → level.
fn workspace_lints(b: &saman::Blocking, root: &Path) -> BTreeMap<String, String> {
    let Some(t) = read_toml(b, &root.join("Cargo.toml")) else {
        return BTreeMap::new();
    };
    let Some(clippy) = t
        .get("workspace")
        .and_then(|w| w.get("lints"))
        .and_then(|l| l.get("clippy"))
        .and_then(|c| c.as_table())
    else {
        return BTreeMap::new();
    };
    clippy
        .iter()
        .filter_map(|(k, v)| {
            let level = v
                .as_str()
                .or_else(|| v.get("level").and_then(|l| l.as_str()))?;
            Some((k.clone(), level.to_string()))
        })
        .collect()
}

fn takes_workspace_lints(b: &saman::Blocking, dir: &Path) -> bool {
    read_toml(b, &dir.join("Cargo.toml"))
        .and_then(|t| t.get("lints")?.get("workspace")?.as_bool())
        .unwrap_or(false)
}

pub fn rel(root: &Path, p: &Path) -> String {
    p.strip_prefix(root)
        .unwrap_or(p)
        .to_string_lossy()
        .into_owned()
}

const HEADER: &str = "# Generated by `cargo xtask standards --write` from standards.toml: do not edit (docs/develop/standards/README.md).\n";

fn entry(path: &str, id: &str, owner: &str) -> String {
    // a std path always resolves; another crate's only where the crate depends on it
    let invalid = if ["std::", "core::", "alloc::"]
        .iter()
        .any(|p| path.starts_with(p))
    {
        ""
    } else {
        ", allow-invalid = true"
    };
    format!(
        "    {{ path = \"{path}\", reason = \"{id}: through {owner} (docs/develop/standards/{id}.md)\"{invalid} }},\n"
    )
}

/// Clippy paths that an external crate's own macro expands to, by the dependency that brings the macro: `disallowed_methods`
/// reports such a call at the macro call's span and cannot tell it from our code (it has no check for an expansion
/// of another crate), so it is left out of the clippy.toml of a crate that depends on that crate. Nothing is exempted
/// otherwise: the scanner (`scan.rs`) reads the same paths from the table and still bans them in the crate's own
/// source, macro arguments included, so our own `File::create` in a fuzz target fails the scan.
///
/// libfuzzer-sys's `fuzz_target!` expands to `std::fs::File::create` (it opens the debug-output file named by
/// `RUST_LIBFUZZER_DEBUG_PATH`), once at every target.
const EXTERNAL_EXPANSIONS: &[(&str, &str)] = &[("libfuzzer-sys", "std::fs::File::create")];

/// The paths of EXTERNAL_EXPANSIONS that the crate in DIR depends on the macro crate for.
fn external_expansions(b: &saman::Blocking, dir: &Path) -> Vec<&'static str> {
    let Some(manifest) = read_toml(b, &dir.join("Cargo.toml")) else {
        return Vec::new();
    };
    EXTERNAL_EXPANSIONS
        .iter()
        .filter(|(dep, _)| {
            ["dependencies", "dev-dependencies", "build-dependencies"]
                .iter()
                .any(|kind| manifest.get(*kind).and_then(|t| t.get(*dep)).is_some())
        })
        .map(|(_, path)| *path)
        .collect()
}

/// The clippy.toml of a crate (KRATE) or of the root (None): every row's paths but those of the rows KRATE owns, and
/// but DROPPED (see EXTERNAL_EXPANSIONS).
fn clippy_config(table: &Table, krate: Option<&str>, dropped: &[&str]) -> String {
    let mut s = String::from(HEADER);
    for p in dropped {
        s.push_str(&format!(
            "# `{p}` is not listed: a macro of an external dependency expands to it, which clippy cannot tell from our code; the scanner still bans it in this crate's source (xtask/src/standards/table.rs, EXTERNAL_EXPANSIONS).\n"
        ));
    }
    let rows: Vec<&Standard> = table
        .standard
        .iter()
        .filter(|r| !krate.is_some_and(|k| r.owned_by(k)))
        .collect();
    s.push_str("disallowed-methods = [\n");
    for r in &rows {
        for p in r.clippy.iter().filter(|p| !dropped.contains(&p.as_str())) {
            s.push_str(&entry(p, &r.id, &r.owner));
        }
    }
    s.push_str("]\ndisallowed-types = [\n");
    for r in &rows {
        for p in &r.clippy_types {
            s.push_str(&entry(p, &r.id, &r.owner));
        }
    }
    s.push_str("]\n");
    // no crate is excepted: the owner's file lists them too
    let held = &table.concurrency.await_holding.types;
    if !held.is_empty() {
        s.push_str("await-holding-invalid-types = [\n");
        for p in held {
            s.push_str(&await_entry(p));
        }
        s.push_str("]\n");
    }
    s
}

fn await_entry(path: &str) -> String {
    format!(
        "    {{ path = \"{path}\", reason = \"a guard across an await: one owner, or the lock taken after the await (docs/develop/standards/concurrency.md)\", allow-invalid = true }},\n"
    )
}

/// The generated files: one clippy.toml in each clean crate, and the root's, and `docs/develop/store-map.md`. Clippy reads the nearest clippy.toml
/// above a crate, so the root's carries the lists only once every member is clean; until then a crate not yet clean
/// sees none (its findings are the scanner's report, and the freeze holds it).
pub fn clippy_files(
    b: &saman::Blocking,
    root: &Path,
    table: &Table,
    members: &[Member],
) -> Vec<(PathBuf, String)> {
    let mut files = Vec::new();
    let all_clean = members.iter().all(|m| table.is_clean(&m.name));
    let root_text = if all_clean {
        clippy_config(table, None, &[])
    } else {
        // the guard types apply to every crate, clean or not: a crate that is not clean reads this file
        let mut s = format!(
            "{HEADER}# Not every crate is clean yet: the lists are in each clean crate's own clippy.toml, and reach this file\n# once every member is clean.\n"
        );
        let held = &table.concurrency.await_holding.types;
        if !held.is_empty() {
            s.push_str("await-holding-invalid-types = [\n");
            for p in held {
                s.push_str(&await_entry(p));
            }
            s.push_str("]\n");
        }
        s
    };
    files.push((root.join("clippy.toml"), root_text));
    for m in members.iter().filter(|m| table.is_clean(&m.name)) {
        files.push((
            m.dir.join("clippy.toml"),
            clippy_config(table, Some(&m.name), &external_expansions(b, &m.dir)),
        ));
    }
    // the store map's page, a registry: it is written from the rows and compared like the configs
    if !table.store.is_empty() {
        files.push((
            root.join("docs/develop/store-map.md"),
            stores::doc(&table.store, &table.raw_graph, &schema::targets(b, root)),
        ));
    }
    files
}
