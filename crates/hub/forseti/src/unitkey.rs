//! Unit keys: output-addressed pass records of a test unit (`docs/develop/testing.md`, "Output keys"). Pure: the
//! hub resolves each unit's view once ([`resolve_view`]); the key and the binds of the runner both come from that one
//! value. Nothing here names a language or a tool.
//!
//! Two keys exist for each unit:
//! - the **tree key** ([`tree_key`]) holds the frozen tree's id: it hits only for the same tree, so a hit needs no build;
//! - the **output key** ([`output_key`]) holds the fixed part, the scheme, the digest of what the unit's view shows of
//!   the tree and the digests of the programs the build made for it.

use std::collections::{BTreeMap, BTreeSet};

use sha2::{Digest, Sha256};

use crate::cachekey::Feed;
use crate::passkey::TreeFile;
use crate::recorded::Fact;

/// The version of the key rules: raised by hand in each change of them, so that every old record misses once.
pub const UNIT_KEYS_SCHEME: &str = "unit-keys-v1";

/// The word under which a runner's view program digest rides in its key facts (the hub's one copy of a runner's facts):
/// present only when the runner can make views.
pub const VIEW_DIGEST_FACT: &str = "unit-view-digest";

/// The scheme of the runner whose key facts are FACTS: its view program's digest, or the empty one for a runner with no
/// views (its tree keys are its own).
pub fn scheme_of(facts: &BTreeMap<String, String>) -> String {
    scheme(facts.get(VIEW_DIGEST_FACT).map_or("", String::as_str))
}

/// Whether a runner with key facts FACTS can make views.
pub fn can_view(facts: &BTreeMap<String, String>) -> bool {
    facts.contains_key(VIEW_DIGEST_FACT)
}

/// The scheme of a runner whose view program has the digest VIEW_PROGRAM_DIGEST: a different wrapper misses every old
/// record.
pub fn scheme(view_program_digest: &str) -> String {
    let mut f = Feed(Sha256::new());
    f.str("unit-keys-scheme");
    f.str(UNIT_KEYS_SCHEME);
    f.str(view_program_digest);
    hex(f)
}

fn hex(f: Feed) -> String {
    f.0.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

/// What the stage's pack says about the views of an output-keyed stage: the facts, the stage files and the extras.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct OutputCfg {
    /// The machine facts that enter the fixed part.
    pub facts: Vec<Fact>,
    /// The tree files that steer every test of the stage (the preset's `stage-files` and the files the stage's `build`
    /// and `run` name): in every unit's view and key.
    pub stage_files: Vec<String>,
    /// `view-extra-all`: entries of every unit's view.
    pub extra_all: Vec<ViewPath>,
    /// `view-extra`: `(unit, entries)`.
    pub extra: Vec<(String, Vec<ViewPath>)>,
    /// `view-git`: the units with `git = true`.
    pub git: Vec<String>,
}

/// One entry of a view that the pack names: a tree path (a file or a folder) or an output path (relative to the output
/// folder that holds the programs).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ViewPath {
    Tree(String),
    Output(String),
}

/// What one unit's view is made of before it is resolved.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ViewSpec {
    pub unit: String,
    /// The unit's folder (the DIR column of the `[units]` listing).
    pub folder: String,
    pub extra: Vec<ViewPath>,
    pub git: bool,
    pub stage_files: Vec<String>,
}

/// The kind of a program that the build made.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
#[serde(rename_all = "kebab-case")]
pub enum ProgramKind {
    /// A test executable of the unit.
    Test,
    /// A non-test executable.
    Bin,
    /// A folder of build output that a test may read (a build script's `OUT_DIR`).
    Out,
}

/// One file that the build made, with its digest.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Program {
    pub kind: ProgramKind,
    pub path: String,
    pub sha256: String,
}

/// The programs of each unit, as phase A of the attempt listed and hashed them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UnitPrograms {
    pub by_unit: BTreeMap<String, Vec<Program>>,
}

/// What a unit's test processes see, resolved by the hub: the one source of the key and of the runner's binds.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct UnitView {
    pub unit: String,
    /// The tree entries (folders and files), relative to the project root.
    pub tree: Vec<String>,
    /// Whether the git folders are in the view.
    pub git: bool,
    /// The output entries (paths relative to the output folder).
    pub outputs: Vec<String>,
    /// The executables the view shows: `(path, sha256)`.
    pub exes: Vec<(String, String)>,
}

/// The reason a unit, or a whole stage, gets no record.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "reason", content = "detail", rename_all = "kebab-case")]
pub enum Unkeyed {
    /// Phase A of the attempt ended with a code that is not zero.
    BuildFailed,
    /// The executables command failed or printed nothing for the unit.
    ProgramsUnknown(String),
    /// One listed path cannot be hashed: outside the outputs, unreadable, a folder.
    ProgramUnknown(String),
    /// A `drgnx view:` failure line is in the log: the step and the error, or a program that does not match.
    ViewFailed(String),
    /// The runner cannot make views.
    ViewUnavailable,
    /// The runner's facts at the end differ from those of the lookup.
    FactsChanged,
    /// No `units-plan` came in time: the attempt ran whole.
    PlanTimeout,
    /// A filtered run never records.
    Filtered,
    /// The stage's listing of its units failed, or it does not read.
    UnitsUnknown(String),
    /// The key facts of the runner that the stage names and the hub does not have (empty: it has none of that runner).
    FactsUnknown(Vec<String>),
    /// The hub does not have the files of the job's tree.
    TreeUnknown,
    /// The stage's dialect makes no selector for the units to run.
    NoSelector,
    /// The report has rows of these suites, and no unit of the listing owns them: the listing is short, so what the keys of
    /// the listed units cover is not known.
    NotListed(Vec<String>),
}

impl std::fmt::Display for Unkeyed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Unkeyed::BuildFailed => write!(f, "the build failed"),
            Unkeyed::ProgramsUnknown(e) => {
                write!(f, "the programs of the build could not be listed: {e}")
            }
            Unkeyed::ProgramUnknown(p) => write!(f, "a program of the build has no digest: {p}"),
            Unkeyed::ViewFailed(e) => write!(f, "the view could not be made: {e}"),
            Unkeyed::ViewUnavailable => write!(f, "the runner makes no view for this stage"),
            Unkeyed::FactsChanged => {
                write!(
                    f,
                    "the runner's facts changed between the lookup and the end"
                )
            }
            Unkeyed::PlanTimeout => write!(f, "the job ran without the hub's plan"),
            Unkeyed::Filtered => write!(f, "a filtered run records nothing"),
            Unkeyed::UnitsUnknown(e) => write!(f, "the units could not be listed: {e}"),
            Unkeyed::FactsUnknown(names) if names.is_empty() => {
                write!(f, "the facts of the runner are not known")
            }
            Unkeyed::FactsUnknown(names) => write!(
                f,
                "the runner does not say these facts of its machine: {}",
                names.join(", ")
            ),
            Unkeyed::TreeUnknown => write!(f, "the files of the job's tree are not known"),
            Unkeyed::NoSelector => write!(f, "the stage's dialect cannot select the units"),
            Unkeyed::NotListed(suites) => write!(
                f,
                "the report has tests of {}, which the listing does not name",
                suites.join(", ")
            ),
        }
    }
}

/// The parts of an output key, kept with the record so that `jobs why` can name the part that differs.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct KeyParts {
    pub fixed: String,
    pub scheme: String,
    /// The digest of the view: its entries, what the tree holds under them and, with `git`, the commit id.
    pub view: String,
    /// The sorted `(path, sha256)` pairs of every output file that the view shows.
    pub programs: Vec<(String, String)>,
    /// The key: a hash of the four parts.
    pub key: String,
}

/// The view of the unit SPEC.UNIT: its folder, its stage files and tree extras; its output extras and the output
/// folders of its closure; its own executables and the non-test executables of the units in CLOSURE (the unit itself is
/// in it). A program of a unit outside CLOSURE is in no view.
pub fn resolve_view(
    spec: &ViewSpec,
    programs: &UnitPrograms,
    closure: &BTreeSet<String>,
) -> UnitView {
    let mut tree: BTreeSet<String> = BTreeSet::from([spec.folder.clone()]);
    tree.extend(spec.stage_files.iter().cloned());
    let mut outputs = BTreeSet::new();
    for p in &spec.extra {
        match p {
            ViewPath::Tree(t) => tree.insert(t.clone()),
            ViewPath::Output(o) => outputs.insert(o.clone()),
        };
    }
    let mut exes = BTreeSet::new();
    for (unit, list) in &programs.by_unit {
        if !closure.contains(unit) {
            continue;
        }
        let own = *unit == spec.unit;
        for p in list {
            match p.kind {
                ProgramKind::Test if own => {
                    exes.insert((p.path.clone(), p.sha256.clone()));
                }
                ProgramKind::Bin => {
                    exes.insert((p.path.clone(), p.sha256.clone()));
                }
                ProgramKind::Out => {
                    outputs.insert(p.path.clone());
                }
                ProgramKind::Test => {}
            }
        }
    }
    UnitView {
        unit: spec.unit.clone(),
        tree: tree.into_iter().collect(),
        git: spec.git,
        outputs: outputs.into_iter().collect(),
        exes: exes.into_iter().collect(),
    }
}

/// The tree key of UNIT at the tree TREE: it holds the scheme and the fixed part, so a hit needs the same tree.
pub fn tree_key(scheme: &str, fixed: &str, tree: &str, unit: &str) -> String {
    let mut f = Feed(Sha256::new());
    f.str("unit-keys-tree-v1");
    f.str(scheme);
    f.str(fixed);
    f.str(tree);
    f.str(unit);
    hex(f)
}

/// Whether the tree path PATH is the view entry ENTRY or below it.
fn shown_by(entry: &str, path: &str) -> bool {
    let e = entry.trim_end_matches('/');
    path == e || path.strip_prefix(e).is_some_and(|r| r.starts_with('/'))
}

/// The digest of what a view shows of the tree: its entries and, for each file under them, the path, the mode and the
/// blob; with `git`, the commit id too.
fn view_digest(view: &UnitView, files: &[TreeFile], commit: Option<&str>) -> Option<String> {
    let mut f = Feed(Sha256::new());
    f.str("unit-keys-view-v1");
    f.0.update([view.git as u8]);
    if view.git {
        f.str(commit?);
    }
    f.0.update((view.tree.len() as u64).to_le_bytes());
    for e in &view.tree {
        f.str(e);
    }
    f.0.update((view.outputs.len() as u64).to_le_bytes());
    for o in &view.outputs {
        f.str(o);
    }
    let mut shown: Vec<&TreeFile> = files
        .iter()
        .filter(|t| view.tree.iter().any(|e| shown_by(e, &t.path)))
        .collect();
    shown.sort_by(|a, b| a.path.cmp(&b.path));
    f.0.update((shown.len() as u64).to_le_bytes());
    for t in shown {
        f.str(&t.path);
        f.0.update(t.mode.unwrap_or(0).to_le_bytes());
        f.str(&t.blob);
    }
    Some(hex(f))
}

/// The output key of the unit whose view is VIEW, at the tree FILES. OUT_DIGESTS are the digests of the output entries
/// of the view; COMMIT is the job's commit id, which a view with `git` needs. None when a part cannot be known: an
/// output entry with no digest, or `git` with no commit.
pub fn output_key(
    scheme: &str,
    fixed: &str,
    view: &UnitView,
    files: &[TreeFile],
    out_digests: &[(String, String)],
    commit: Option<&str>,
) -> Option<KeyParts> {
    let view_part = view_digest(view, files, commit)?;
    let mut programs: BTreeSet<(String, String)> = view.exes.iter().cloned().collect();
    for o in &view.outputs {
        let (_, digest) = out_digests.iter().find(|(p, _)| p == o)?;
        programs.insert((o.clone(), digest.clone()));
    }
    let programs: Vec<(String, String)> = programs.into_iter().collect();
    let mut f = Feed(Sha256::new());
    f.str("unit-keys-output-v1");
    f.str(scheme);
    f.str(fixed);
    f.str(&view_part);
    f.0.update((programs.len() as u64).to_le_bytes());
    for (path, sha) in &programs {
        f.str(path);
        f.str(sha);
    }
    Some(KeyParts {
        fixed: fixed.to_string(),
        scheme: scheme.to_string(),
        view: view_part,
        programs,
        key: hex(f),
    })
}

#[cfg(test)]
mod tests;
