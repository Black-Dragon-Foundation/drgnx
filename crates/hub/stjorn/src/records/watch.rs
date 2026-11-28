//! The view watcher (`docs/develop/records.md`, "Who edits a view"): a changed view file is read and, in order,
//! 1. the hub's own render is ignored, and a checkout of an earlier render is no edit (the current one is written);
//! 2. a change an agent claimed (a shell command that touched the file) is not applied: a rule note, then the render;
//! 3. a text that does not parse (a status word that is none, a task heading removed) is refused, every problem named;
//! 4. a piece the user changed whose record changed since the last render keeps the record: the file's text becomes
//!    a `records-conflict` note on the piece;
//! 5. anything else is applied as the user, and every status change runs the tracker's notices.
//! The view is rendered again after each outcome.  A deleted view is rendered again; its records stay.

use norn::store::CoordDb;
use saga::record::ParseProblem;
use std::path::{Path, PathBuf};

/// How long an agent's claim on a view file holds.
pub const CLAIM_SECS: f64 = 120.0;

/// What the watcher made of a change to a view file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ViewOutcome {
    /// The bytes are the hub's last render.
    Ours,
    /// The bytes are an earlier render (a git checkout): the current one was written.
    Checkout,
    /// The user's edit, applied in this tx.
    AppliedAsUser(u64),
    /// An agent's change: not applied, noted.
    AgentRefused,
    /// A record changed since the last render and the user's edit of it: the record kept (the first such piece).
    Conflict(String),
    /// The text does not parse: nothing applied.
    Refused(Vec<ParseProblem>),
    /// The file was gone: rendered again.
    Deleted,
}

/// The view at PATH changed (or may have): the rules above, then the render.
pub async fn on_view_changed(_db: &CoordDb, _path: &Path) -> villa::Result<ViewOutcome> {
    Ok(ViewOutcome::Refused(Vec::new()))
}

/// Every view against its last render, as at the hub's start (an edit made while it was down is applied then).
pub async fn reconcile_all(_db: &CoordDb) -> villa::Result<Vec<(PathBuf, ViewOutcome)>> {
    Ok(Vec::new())
}

#[cfg(test)]
mod tests;
