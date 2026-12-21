//! Unit keys: output-addressed pass records of a test unit (`docs/develop/testing.md`, "Output keys"). Pure: the
//! hub resolves each unit's view once ([`resolve_view`]); the key and the binds of the runner both come from that one
//! value. Nothing here names a language or a tool.
//!
//! Two keys exist for each unit:
//! - the **tree key** ([`tree_key`]) holds the frozen tree's id: it hits only for the same tree, so a hit needs no build;
//! - the **output key** ([`output_key`]) holds the fixed part, the scheme, the digest of what the unit's view shows of
//!   the tree and the digests of the programs the build made for it.

use std::collections::{BTreeMap, BTreeSet};

use crate::passkey::TreeFile;
use crate::recorded::Fact;

/// The version of the key rules: raised by hand in each change of them, so that every old record misses once.
pub const UNIT_KEYS_SCHEME: &str = "unit-keys-v1";

/// The scheme of a runner whose view program has the digest VIEW_PROGRAM_DIGEST: a different wrapper misses every old
/// record.
pub fn scheme(_view_program_digest: &str) -> String {
    String::new()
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

/// The reason a unit gets no record.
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
    _programs: &UnitPrograms,
    _closure: &BTreeSet<String>,
) -> UnitView {
    UnitView {
        unit: spec.unit.clone(),
        ..UnitView::default()
    }
}

/// The tree key of UNIT at the tree TREE: it holds the scheme and the fixed part, so a hit needs the same tree.
pub fn tree_key(_scheme: &str, _fixed: &str, _tree: &str, _unit: &str) -> String {
    String::new()
}

/// The output key of the unit whose view is VIEW, at the tree FILES. OUT_DIGESTS are the digests of the output entries
/// of the view; COMMIT is the job's commit id, which a view with `git` needs. None when a part cannot be known: an
/// output entry with no digest, or `git` with no commit.
pub fn output_key(
    _scheme: &str,
    _fixed: &str,
    _view: &UnitView,
    _files: &[TreeFile],
    _out_digests: &[(String, String)],
    _commit: Option<&str>,
) -> Option<KeyParts> {
    Some(KeyParts::default())
}

#[cfg(test)]
mod tests;
