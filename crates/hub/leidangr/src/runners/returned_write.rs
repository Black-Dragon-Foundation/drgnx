//! The files of a returned patch written into the worktree that the job's inputs were frozen from: each by the safe
//! write, over the text that the patch was checked against.

use std::os::fd::BorrowedFd;
use std::path::Path;

use eitri::Kind;

use super::returned::{folders_for, never_returned, path_ok};

/// One file of a patch: its path in the tree, the text it was checked against (none: no file), its new text (none: it is
/// removed) and the mode of a written file.
pub(super) struct Change<'a> {
    pub rel: &'a str,
    pub had: Option<eitri::safe::Id>,
    pub new: Option<&'a [u8]>,
    pub mode: u32,
}

/// CHANGE made in TREE, whose open folder is ROOT: what to tell of a text that the write set aside.
pub(super) fn write(
    b: &saman::Blocking,
    tree: &Path,
    root: BorrowedFd<'_>,
    change: &Change<'_>,
) -> villa::Result<Option<String>> {
    let rel = path_ok(change.rel.as_bytes()).map_err(|r| villa::Error::refused(r.0))?;
    let at = tree.join(&rel);
    // no link in the folders on the way leads the write out of the tree
    if change.new.is_some() {
        if let Some(what) = never_returned(&rel) {
            return Err(villa::Error::refused(format!(
                "{}: {what}, never returned",
                rel.display()
            )));
        }
        folders_for(b, root, &rel).map_err(|r| villa::Error::refused(r.0))?;
    } else if change.had.is_none() {
        return Ok(None);
    } else if let Some(parent) = rel.parent().filter(|p| !p.as_os_str().is_empty()) {
        eitri::open_beneath(b, root, parent, Kind::Dir)
            .map_err(|e| villa::Error::refused(format!("{}: {e}", rel.display())))?;
    }
    let request = eitri::safe::Request {
        path: &at,
        expected: change.had,
        new: change.new,
        mode: change.new.map(|_| change.mode),
        op: "returned",
        root: Some(tree),
    };
    match eitri::safe::write(b, &request) {
        Ok(done) => Ok(eitri::safe::kept_note(&done.into_parts().1)),
        Err(r)
            if change
                .new
                .is_some_and(|n| r.is_saved_already(eitri::safe::id(n))) =>
        {
            Ok(None)
        }
        Err(r) => Err(villa::Error::from(*r)),
    }
}
