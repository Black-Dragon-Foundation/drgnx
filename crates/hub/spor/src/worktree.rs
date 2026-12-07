//! A stream's worktree as one state: a row of `stream_worktree`, written by the one `transition`.

use skra::StreamId;

use crate::store::Store;
use crate::types::{WorktreeState, WtEvent};

impl WorktreeState {
    /// Whether the disk register may remove the worktree now: nothing is attached, every edit on the disk is in the log, and
    /// there is something to remove. A worktree of a stream that is merged or closed (`stream_open` false) goes at once.
    pub fn evictable(&self, _stream_open: bool) -> bool {
        false
    }
}

impl Store {
    /// The state of stream `s`'s worktree.
    pub fn worktree_state(&self, _s: StreamId) -> villa::Result<WorktreeState> {
        Ok(WorktreeState::Dropped {
            why: crate::types::DropWhy::Evicted,
        })
    }

    /// Applies `ev` to stream `s`'s worktree (one commit); the state after it. A change that the state does not allow is a
    /// conflict and changes nothing.
    pub fn worktree_event(&mut self, _s: StreamId, _ev: &WtEvent) -> villa::Result<WorktreeState> {
        Ok(WorktreeState::Absent)
    }

    /// Every stream whose worktree is not `Absent` or `Dropped`.
    pub fn worktrees(&self) -> villa::Result<Vec<(StreamId, WorktreeState)>> {
        Ok(Vec::new())
    }
}
