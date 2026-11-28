//! The mirrors worker (`docs/develop/records.md`, "Who edits a mirror"): one task per hub takes every mirror event in
//! order (the OS watch, the follower's record changes, claims, adoption, the user's answers, the start-up pass), so no
//! two moves of one mirror ever run at once and no gate or timer map is kept.  Every move is broadcast as one
//! `mirror-state`.  The file changes come from the OS watch on the mirrors' folders ([`Watch`]), never from a poll.

use super::mirror::{Event, State};
use norn::store::CoordDb;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Who hears each move: the event's name and body (the hub broadcasts them).
pub type Emit = Arc<dyn Fn(&str, Value) + Send + Sync>;

/// The mirrors worker of one store.
#[derive(Clone)]
pub struct Worker {
    db: CoordDb,
    hub: PathBuf,
    emit: Emit,
}

impl Worker {
    /// The worker over DB, its mirrors list under HUB (the hub's state folder), telling EMIT of each move.
    pub fn start(db: CoordDb, hub: PathBuf, emit: Emit) -> Worker {
        Worker { db, hub, emit }
    }

    /// EVENT for the mirror at PATH, after every event sent before it: the mirror's state after it.
    pub async fn send(&self, path: &Path, event: Event) -> villa::Result<State> {
        let _unbuilt = (&self.db, &self.hub, &self.emit, path, event);
        Ok(State::Detached {
            why: super::mirror::DetachWhy::Forgot,
        })
    }
}

/// The OS watch on the folders of the mirrors: the files that changed, as the OS says (an overflow is every mirror).
pub struct Watch {
    files: Vec<PathBuf>,
}

/// What the watch saw.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Seen {
    /// These files changed.
    Changed(Vec<PathBuf>),
    /// The OS lost events: every mirror is looked at.
    Rescan,
}

impl Watch {
    /// A watch on the folders that hold FILES (not recursive).
    pub fn start(files: &[PathBuf]) -> villa::Result<Watch> {
        Ok(Watch {
            files: files.to_vec(),
        })
    }

    /// The watch now covers the folders of FILES (the mirror set changed).
    pub fn set(&mut self, files: &[PathBuf]) -> villa::Result<()> {
        self.files = files.to_vec();
        Ok(())
    }

    /// The next change; none when the watch ended.
    pub async fn next(&mut self) -> Option<Seen> {
        let _unbuilt = &self.files;
        None
    }
}

/// The mirrors list the hooks read (`<hub state>/records/mirrors.json`), written through by the move that adds or ends
/// a mirror: its path under HUB.
pub fn list_file(hub: &Path) -> PathBuf {
    hub.join("records/mirrors.json")
}

#[cfg(test)]
mod tests;
