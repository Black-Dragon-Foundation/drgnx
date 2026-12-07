//! A stream's worktree: its files on disk under `<service folder>/<stream id>`, made from the stream's text on need, with
//! one state (`spor::WorktreeState`, a row of the store) and one owner of that state.

use std::path::PathBuf;

use skra::{StreamId, WriterId};

use super::{Agent, Service};

/// Why a worktree is wanted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Need {
    Build,
    Test,
    Index,
    Agent,
}

/// A write that an agent made in its worktree outside its task's declared paths.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Violation {
    pub agent: String,
    pub stream: StreamId,
    /// Relative to the worktree.
    pub path: PathBuf,
}

impl Service {
    /// The folder of stream `s`'s worktree (a pure function of the id).
    pub fn worktree_path(&self, _s: StreamId) -> PathBuf {
        PathBuf::new()
    }

    /// The worktree of stream `s`, made from the stream's text when it is not on disk.
    pub async fn worktree(&self, _s: StreamId, _why: Need) -> villa::Result<PathBuf> {
        Ok(PathBuf::new())
    }

    /// Writer `w` leaves the worktree; it is idle from now.
    pub async fn release(&self, _s: StreamId, _w: WriterId) -> villa::Result<()> {
        Ok(())
    }

    /// The files `changed` under stream `s`'s worktree, written by `who` directly on the disk: a file inside the task's
    /// declared paths is taken as `who`'s edit; one outside is restored from the stream (no event), and one notice and one
    /// hook call name the agent and the path.
    pub async fn check_worktree(
        &self,
        _s: StreamId,
        _who: &Agent,
        _changed: &[PathBuf],
    ) -> villa::Result<Vec<Violation>> {
        Ok(Vec::new())
    }
}
