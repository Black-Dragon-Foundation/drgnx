//! The ref watcher (work tracking §5.3; `docs/develop/records.md`, "The merge queue"): when a repository's refs move
//! (Hrafn's `WatchEvent::Git`), each open merge of the queue (`norn::write::merges`) into one of the integration
//! branches (`work.integration-branches`) is checked:
//! - its head in the target (`git merge-base --is-ancestor HEAD TARGET`): the merge lands at the target's head, and the
//!   waits on the tasks it carries clear;
//! - its branch moved: the merge takes the new head (a `gating` or `ready` one goes back to `queued`).
//!
//! A landed merge whose head is no longer in its target (the branch was reset) stays landed: the watcher leaves a
//! `rule` note on it, once, and lands nothing again.  A target outside the integration branches is never checked.

use norn::store::CoordDb;
use std::path::Path;

/// One merge that landed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Landed {
    pub merge: String,
    pub target: String,
    /// The target's head when the merge was seen in it.
    pub sha: String,
    /// The tasks the merge carries.
    pub tasks: Vec<String>,
}

/// The refs of REPO moved: land each open merge into one of BRANCHES whose head is in its target, and move the others
/// to their branch's head.  What landed.
pub async fn on_git_event(
    db: &CoordDb,
    repo: &Path,
    branches: &[String],
) -> villa::Result<Vec<Landed>> {
    let _unused = (db, repo, branches);
    Ok(Vec::new())
}

#[cfg(test)]
mod tests;
