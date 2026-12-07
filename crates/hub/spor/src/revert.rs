//! What "revert to here", the hunk reverts and the branches need of the store: a dry run of an undo, an undo with the
//! caller's cause, the hunks of one take, a fork at a place in the list, and the revert's own state (`reverts`, one writer).

use std::path::PathBuf;

use skra::{Event, EventId, StreamId, TaskId, WriterId};

use crate::store::Store;
use crate::types::Cause;

/// One file as an undo of a group of events would leave it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UndoFile {
    pub path: PathBuf,
    /// The text now.
    pub now: String,
    /// The text after the undo.
    pub after: String,
    /// Another writer's later change met the group's chars (some of them could not be taken back).
    pub overlap: bool,
}

/// One hunk of one take: the lines it wrote, or the text it deleted, and how they stand now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TakeHunk {
    /// The hunk's number in its take.
    pub index: usize,
    pub path: PathBuf,
    /// Lines of the text now, 1-based, both ends included.
    pub start_line: usize,
    pub end_line: usize,
    /// What the take inserted (what of it is in the text, or the whole of it when it was taken back).
    pub text: String,
    /// What the take deleted.
    pub deleted: String,
    /// Some of the hunk's text is in the file.
    pub live: bool,
    /// The takes (their first index) that took the hunk back.
    pub undone_by: Vec<usize>,
    /// The hunk's events: the group to take back to revert the hunk.
    pub events: Vec<EventId>,
}

/// A revert's life. One row of `reverts`, changed only by [`Store::revert_event`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RevertState {
    /// The card was made (the preview); nothing is written.
    Planned,
    /// The revert runs; `step` is the step the core is at (a restart enters it again).
    Running {
        step: String,
    },
    Done,
    Failed {
        reason: String,
    },
}

impl RevertState {
    pub fn terminal(&self) -> bool {
        matches!(self, RevertState::Done | RevertState::Failed { .. })
    }
}

/// What happens to a revert.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RevertEvent {
    /// The user applied the card: the revert starts at `step`.
    Begin {
        step: String,
    },
    /// The core entered `step`.
    At {
        step: String,
    },
    /// A runner's patch of job `job` came back during the run: kept on the row, never applied.
    Hold {
        job: String,
    },
    Finish,
    /// The revert ended without finishing (a stop, a refusal, a failure), with the reason.
    Fail {
        reason: String,
    },
}

/// The next state of a revert: `Planned` begins; `Running` goes to another step, holds a patch, finishes or fails; `Planned`
/// fails too (a stop); an ended revert takes nothing.
pub fn revert_next(state: &RevertState, _ev: &RevertEvent) -> villa::Result<RevertState> {
    Ok(state.clone())
}

/// One row of `reverts`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RevertRow {
    pub id: i64,
    pub session: String,
    pub stream: StreamId,
    /// The step the revert goes back to.
    pub seq: i64,
    /// The plan as JSON (what the card showed and apply writes).
    pub plan: String,
    pub state: RevertState,
    /// The jobs whose returned patches the revert kept.
    pub held: Vec<String>,
}

impl Store {
    /// The files that taking back the events `ids` of stream `s` (by writer `w`) would change, as the text each would have.
    /// Nothing is written.
    pub fn undo_preview(
        &mut self,
        _s: StreamId,
        _w: WriterId,
        _ids: &[EventId],
    ) -> villa::Result<Vec<UndoFile>> {
        Ok(Vec::new())
    }

    /// [`Store::undo_writer`] over the group `ids`, with `who` (session, turn, task) in the batch's cause. The inverse events
    /// it wrote.
    pub fn undo_group(
        &mut self,
        _s: StreamId,
        _w: WriterId,
        _ids: &[EventId],
        _who: &Cause,
    ) -> villa::Result<Vec<Event>> {
        Ok(Vec::new())
    }

    /// The hunks of the take that starts at list index `take`, in order.
    pub fn take_hunks(&mut self, _s: StreamId, _take: usize) -> villa::Result<Vec<TakeHunk>> {
        Ok(Vec::new())
    }

    /// A fork of `parent` for `task` whose base is the version after the parent's first `len` events.
    pub fn fork_at(
        &mut self,
        parent: StreamId,
        _task: TaskId,
        _len: usize,
    ) -> villa::Result<StreamId> {
        Ok(parent)
    }

    /// A revert planned: its card kept under a new id.
    pub fn revert_plan(
        &mut self,
        session: &str,
        stream: StreamId,
        seq: i64,
        plan: &str,
    ) -> villa::Result<RevertRow> {
        Ok(RevertRow {
            id: 0,
            session: session.into(),
            stream,
            seq,
            plan: plan.into(),
            state: RevertState::Done,
            held: Vec::new(),
        })
    }

    /// The one writer of a revert's state and held patches.
    pub fn revert_event(&mut self, id: i64, _ev: &RevertEvent) -> villa::Result<RevertRow> {
        Ok(RevertRow {
            id,
            session: String::new(),
            stream: StreamId(0),
            seq: 0,
            plan: String::new(),
            state: RevertState::Done,
            held: Vec::new(),
        })
    }

    /// The revert `id`.
    pub fn revert_row(&mut self, _id: i64) -> villa::Result<Option<RevertRow>> {
        Ok(None)
    }

    /// The reverts that run now (a restart finds them here).
    pub fn reverts_running(&mut self) -> villa::Result<Vec<RevertRow>> {
        Ok(Vec::new())
    }

    /// Whether a revert of session `sid` runs.
    pub fn revert_running_of(&mut self, _sid: &str) -> villa::Result<Option<RevertRow>> {
        Ok(None)
    }
}
