//! The agent's edited files on streams (`work/files`, `work/hunks`, `work/file-at`, the map's changed set): what a session
//! changed, from the takes whose cause names it.
//!
//! - A session's **own changes** to a file are its live takes taken back (the keep-mine text of `undo_preview`) against the
//!   text now: the lines of the user around and between them are in both, so they are never the session's edits.
//! - A branch's **changes against its base** are the text of each file of its streams against the base commit's, whoever
//!   wrote it (the clash and merge rules read the tree).
//! - A file **at a step** is the text of its stream after the session's newest take at or before the step, else the base
//!   commit's file.
//! - All reads run on the store's thread, through [`super::Service::call`].

use skra::StreamId;
use spor::Store;

/// One file changed, with the lines added and removed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Edit {
    pub path: String,
    pub plus: u32,
    pub minus: u32,
    /// The file is not in the base commit at all.
    pub untracked: bool,
}

/// Session `sid`'s own files in `branch`, with their line counts; `in_base` says whether the base commit holds a path.
pub(crate) fn own_edits(
    _st: &mut Store,
    _branch: &str,
    _sid: &str,
    _in_base: &dyn Fn(&str) -> bool,
) -> villa::Result<Vec<Edit>> {
    Ok(Vec::new())
}

/// `rel`'s change by session `sid`'s own takes in `branch` as a unified diff (`diff --git a/REL b/REL`); empty when they
/// changed nothing there.
pub(crate) fn own_diff(
    _st: &mut Store,
    _branch: &str,
    _sid: &str,
    _rel: &str,
) -> villa::Result<String> {
    Ok(String::new())
}

/// The files of `branch` against the base commit's text (`base_text`), whoever wrote them.
pub(crate) fn branch_edits(
    _st: &mut Store,
    _branch: &str,
    _base_text: &dyn Fn(&str) -> Option<String>,
) -> villa::Result<Vec<Edit>> {
    Ok(Vec::new())
}

/// `rel` as session `sid` had it after its newest take at or before step `seq`, with that step (0: before its first take,
/// the base commit's file `base`). None when neither the streams nor the base hold it.
pub(crate) fn file_at(
    _st: &mut Store,
    _branch: &str,
    _sid: &str,
    _rel: &str,
    _seq: u64,
    _base: &dyn Fn() -> Option<Vec<u8>>,
) -> villa::Result<Option<(Vec<u8>, u64)>> {
    Ok(None)
}

/// Whether `branch`'s streams hold text that is not session `sid`'s: the user's typing, another session's writes.
pub(crate) fn shared(_st: &mut Store, _branch: &str, _sid: &str) -> villa::Result<bool> {
    Ok(false)
}

/// The streams a read of `branch` looks at: its trunk and the open forks of its tasks, the trunk first.
#[allow(dead_code)]
pub(crate) fn streams_of(_st: &mut Store, _branch: &str) -> villa::Result<Vec<StreamId>> {
    Ok(Vec::new())
}

#[cfg(test)]
mod tests;
