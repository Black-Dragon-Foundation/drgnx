//! `change edit` and `change patch` (spec §5.3, plan Task 10): ordered changes to the text of files, by handle. Pure: the
//! overlay's texts and the changes in, the new texts and one outcome for each change out.
//!
//! The changes of one call go in the order given, and every one of them is judged against the texts as the call found them:
//! its handle (or its lines) names lines of those texts. A later change needs no new read, because the lines of an earlier
//! change in the same call move it (this module knows them). A change whose range an earlier change of the call removed,
//! replaced or cut is refused (`RangeRemovedBy`); the rest go in.
//!
//! The request has no field for the old text: the hash of a handle is the proof that the agent saw the lines.

use std::collections::BTreeMap;

use crate::handle::Handle;

/// What a change is about.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    /// The lines a handle names (its hash must be the hash of those lines now).
    Handle(Handle),
    /// The lines START to END of a file (1-based, both in), with no hash.
    Range { path: String, start: u32, end: u32 },
    /// New lines after line AFTER of a file (0: at the start).
    Insert { path: String, after: u32 },
    /// A file that does not exist yet.
    NewFile { path: String },
}

/// One change: the new text for the target.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Change {
    pub at: Target,
    pub new: String,
}

/// Why a change did not go in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RefuseWhy {
    /// The lines are not what the handle's hash says.
    HashDiffers,
    /// The change before it (its place in the call, from 0) removed, replaced or cut these lines.
    RangeRemovedBy(usize),
    /// The path is absolute or leaves the worktree.
    PathOutsideWorktree,
    /// The file is not there.
    NoSuchFile,
    /// A new file named a file that is there.
    FileExists,
    /// The lines are past the end of the file.
    PastEnd,
}

/// What became of one change.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// The change went in; HANDLE names its new lines as the call leaves them (a deletion names an empty range at its place).
    In { handle: Handle },
    /// The change did not go in. CURRENT is the handle of the lines now (for a stale handle), DIFF what changed since the
    /// text the agent was sent (when the hub still has it).
    Refused {
        why: RefuseWhy,
        current: Option<Handle>,
        diff: Option<String>,
    },
}

impl Outcome {
    /// The one line (or the line and the diff) that tells the agent what became of the change.
    pub fn line(&self) -> String {
        String::new()
    }
}

/// Applies CHANGES, in order, to TEXTS (path to the text the call found): a file that a change made new is added. SEEN gives
/// the text that was sent for a handle, so that a refusal can show what changed. One outcome for each change.
pub fn apply(
    _texts: &mut BTreeMap<String, String>,
    _changes: &[Change],
    _seen: &dyn Fn(&Handle) -> Option<String>,
) -> Vec<Outcome> {
    Vec::new()
}

/// The changes that PATCH names, against TEXTS: hunks with context and no line numbers (`*** Begin Patch`, `*** Update File:
/// PATH` or `*** Add File: PATH`, hunks that start with `@@`, lines that start with a space, `-` or `+`). A hunk that matches no
/// place, or more than one, is an error that names it.
pub fn patch_to_changes(
    _texts: &BTreeMap<String, String>,
    _patch: &str,
) -> villa::Result<Vec<Change>> {
    Err(villa::Error::invalid("not made yet"))
}

/// The schema of the `args` of `change op=edit`: the changes, each with its place and its new text. It has no key for the old
/// text.
pub fn edit_args_schema() -> serde_json::Value {
    serde_json::json!({})
}

/// The changes that the `args` of `change op=edit` name, in the order given. A change names exactly one place (`handle`, or
/// `path` with `lines`, `after` or `create`) and has its `new` text; any other key is an error that names it.
pub fn changes_from_args(_args: &serde_json::Value) -> villa::Result<Vec<Change>> {
    Ok(Vec::new())
}

#[cfg(test)]
mod tests;
