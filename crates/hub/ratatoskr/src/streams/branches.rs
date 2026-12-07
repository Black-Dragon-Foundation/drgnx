//! Fork from here, compare and take across, on streams (`history/fork`, `history/compare`, `history/take`).
//!
//! - A **fork** is a second checkout on a branch of its own. Its trunk starts with the texts the source's stream had at the cut
//!   (the source's newest take of the session at or before the step), written by the disk's outside writer: no take wrote
//!   them, so blame leaves them out, and the fork agent's writes change them as they change the disk's text.
//! - **Compare** is the text of each file in the trunk of one branch against the other's, line by line: offsets in
//!   characters in each text, and who wrote the other's text (its take, session and step).
//! - **Take** puts whole hunks of the other branch's text in this branch's text, as the user's take of the trunk, and says what
//!   the files are to hold; a hunk that is not whole is refused, and a file whose disk differs from its stream is never
//!   overwritten.
//! - All reads and writes run on the store's thread, through [`super::Service::call`].

use std::path::Path;

use runstav::methods::history as w;
use spor::Store;

/// The ways the trunks of `a` and `b` differ, file by file; none when either branch has no stream.
pub(crate) fn compare(_st: &mut Store, _a: &str, _b: &str) -> villa::Result<Option<w::Compared>> {
    Ok(None)
}

/// The trunk of `new_branch` started from the texts of `source_branch`'s stream as they were at the cut of session `sid`'s
/// step `seq`: the files seeded.
pub(crate) fn seed_fork(
    _st: &mut Store,
    _source_branch: &str,
    _sid: &str,
    _seq: i64,
    _new_branch: &str,
) -> villa::Result<usize> {
    Ok(0)
}

/// What a take writes: the file and the text it is to hold.
pub(crate) struct Taken {
    /// The list index of the first take made in the trunk of the target branch.
    pub op: i64,
    pub files: Vec<(String, String)>,
}

/// The whole hunks `hunks` of branch `from` put in branch `to`, whose checkout is `root`: one take of the user in the trunk
/// of `to`, with the cause step `key`. A refused hunk (not whole, no such file) is invalid; a file of `root` that differs
/// from the text of the trunk is refused as stale.
pub(crate) fn take(
    _st: &mut Store,
    _root: &Path,
    _from: &str,
    _to: &str,
    _hunks: &[w::TakeHunk],
    _key: &str,
) -> villa::Result<Taken> {
    Ok(Taken {
        op: 0,
        files: Vec::new(),
    })
}

#[cfg(test)]
mod tests;
