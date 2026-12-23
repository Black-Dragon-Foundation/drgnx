//! The session overlays on the streams service (agent workbench spec §5.3 and §5.4, plan Tasks 9, 10 and 12): the glue
//! between the one state table of `spor::overlay`, the fork's texts, the disk and `hefill::apply`.
//!
//! - An overlay is a fork of the branch's trunk for one `(key, worktree)`. On the first touch of a path, the fork's text is
//!   made equal to the disk's text, and `base[path]` is the hash of that text; the session's changes are takes of the agent's
//!   writer made with `whole_text_events`.
//! - **One writer of the state:** every change of an overlay's state goes through `Store::overlay_event`. This module sends
//!   events; it keeps no copy of a state.
//! - [`commit`] writes the files and ends the overlay; it does not merge the fork into the trunk by the CRDT (the trunk
//!   takes the disk's text through the disk's outside writer, as for any other write).
//! - No timer: an overlay stays until `commit` or `discard`. The end of its session ([`Service::overlay_session_gone`])
//!   changes nothing and names what stays, so the hub tells the manager.

pub mod check;
pub mod commit;

use std::path::PathBuf;

use hefill::apply::{Change, Outcome};
use hrafn::chunk::ParserSet;
use spor::overlay::OverlayState;

use self::check::{Changed, Commands, Verdict};
use self::commit::Refusal;
use crate::streams::Service;

/// Where a session's overlay is: its key (the agent's bridge identity), the worktree's folder and its branch.
#[derive(Clone, Debug)]
pub struct Seat {
    pub key: String,
    pub root: PathBuf,
    pub branch: String,
}

/// An overlay that stays after its session ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Left {
    pub key: String,
    pub root: PathBuf,
    pub files: Vec<String>,
}

/// What a rebase left: the files whose changes met a change of the disk on the same lines. Their overlay text is as it was.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rebased {
    pub conflicts: Vec<String>,
}

/// What a commit wrote.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Committed {
    pub files: Vec<String>,
    /// The git commit, when the call had a message.
    pub commit: Option<String>,
}

impl Service {
    /// CHANGES in order, into the overlay of SEAT (made when it has none): one outcome for each, as `hefill::apply` judges
    /// them against the texts of the overlay. The disk is not written.
    pub async fn overlay_edit(
        &self,
        _seat: &Seat,
        _changes: Vec<Change>,
    ) -> villa::Result<Vec<Outcome>> {
        Ok(Vec::new())
    }

    /// Each file that the overlay of SEAT touched: its text on the disk when it was first touched, and its text now.
    pub async fn overlay_files(&self, _seat: &Seat) -> villa::Result<Vec<Changed>> {
        Ok(Vec::new())
    }

    /// The state of the overlay of SEAT (`Empty` when it has none).
    pub async fn overlay_state(&self, _seat: &Seat) -> villa::Result<OverlayState> {
        Ok(OverlayState::Ended {
            why: spor::overlay::EndWhy::Discarded,
        })
    }

    /// `check` over the overlay of SEAT; its token is kept in the state (`Checked`).
    pub async fn overlay_check(
        &self,
        _seat: &Seat,
        _set: std::sync::Arc<ParserSet>,
        _commands: Commands,
    ) -> villa::Result<Verdict> {
        Ok(Verdict {
            token: String::new(),
            problems: Vec::new(),
            no_parser: Vec::new(),
            not_set: Vec::new(),
        })
    }

    /// `commit` of the overlay of SEAT with TOKEN (and a git commit of the files when MESSAGE is given). A refusal leaves the
    /// overlay as it was, except that a disk that differs makes it `Diverged`.
    pub async fn overlay_commit(
        &self,
        _seat: &Seat,
        _token: String,
        _message: Option<String>,
    ) -> villa::Result<Result<Committed, Refusal>> {
        Ok(Err(Refusal::StaleToken))
    }

    /// `rebase`: the overlay's changes applied again on the disk's text now.
    pub async fn overlay_rebase(&self, _seat: &Seat) -> villa::Result<Rebased> {
        Ok(Rebased {
            conflicts: vec!["stub".to_owned()],
        })
    }

    /// The session KEY ended: each of its overlays that is not over, which stays.
    pub async fn overlay_session_gone(&self, _key: &str) -> villa::Result<Vec<Left>> {
        Ok(Vec::new())
    }

    /// `discard`: the overlay of SEAT ends and its texts go.
    pub async fn overlay_discard(&self, _seat: &Seat) -> villa::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests;
