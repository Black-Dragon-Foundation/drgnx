//! The data the store's methods take and give: writers, causes, streams, merge reports, conflicts. No behaviour here.

use std::collections::BTreeSet;
use std::ops::Range;
use std::path::PathBuf;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use skra::{DocId, EventId, JournalPos, StreamId, TaskId, Version, WriterId};

use crate::coarse::MergeMode;

/// The `machine` of an editor's writer in the registry. Each editor run makes its own writer (a random id), and the
/// intake of its journal registers it.
pub const EDITOR_MACHINE: &str = "editor";

/// What a writer is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum WriterKind {
    Person,
    Agent,
    Outside,
    Git,
    Hub,
    Extension,
}

impl WriterKind {
    /// The word the registry stores.
    pub fn word(self) -> &'static str {
        match self {
            WriterKind::Person => "person",
            WriterKind::Agent => "agent",
            WriterKind::Outside => "outside",
            WriterKind::Git => "git",
            WriterKind::Hub => "hub",
            WriterKind::Extension => "extension",
        }
    }

    /// The kind a stored word names.
    pub fn of(word: &str) -> Option<WriterKind> {
        [
            WriterKind::Person,
            WriterKind::Agent,
            WriterKind::Outside,
            WriterKind::Git,
            WriterKind::Hub,
            WriterKind::Extension,
        ]
        .into_iter()
        .find(|k| k.word() == word)
    }
}

/// A writer as the registry of one hub names it: there the same spec is always the same [`WriterId`]. The id is also of the
/// person and the hub that the writer acts for, which nobody gives here: the store knows its own.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct WriterSpec {
    pub kind: WriterKind,
    pub name: String,
    pub machine: String,
}

/// Why a batch of events was taken: the agent session, turn and step, the decision and the task. One row for each taken
/// batch.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cause {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
    /// A session's claim that had no tree from before its call: some of the changes can be another's, so no revert takes
    /// them back without asking.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unsure: bool,
}

/// Where a batch came from. A journal take records how far the hub has read that journal, in the same transaction.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TakeFrom {
    Journal {
        root: PathBuf,
        doc: DocId,
        upto: JournalPos,
    },
    /// [`TakeFrom::Journal`], and the records of the journal that were skipped (`bad`): each is kept as a row of the
    /// `quarantine` table in the same transaction, with one notice for the document, and the document is in the change.
    JournalChecked {
        root: PathBuf,
        doc: DocId,
        upto: JournalPos,
        bad: Vec<skra::BadRecord>,
    },
    Tool,
    Ingest,
    Git,
    /// A merge of another stream (the events it had that this one had not).
    Merge,
}

/// What a take did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Taken {
    /// Events that were new.
    pub added: u32,
    /// Events the stream had already.
    pub duplicates: u32,
    /// The store's version after the commit (0 when nothing was written).
    pub version: u64,
}

/// Why a stream was closed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CloseWhy {
    TaskDone,
    TaskDropped,
    User,
}

impl CloseWhy {
    /// The word the store keeps.
    pub fn word(self) -> &'static str {
        match self {
            CloseWhy::TaskDone => "task-done",
            CloseWhy::TaskDropped => "task-dropped",
            CloseWhy::User => "user",
        }
    }

    /// The reason a stored word names.
    pub fn of(word: &str) -> Option<CloseWhy> {
        [CloseWhy::TaskDone, CloseWhy::TaskDropped, CloseWhy::User]
            .into_iter()
            .find(|w| w.word() == word)
    }
}

/// A stream's life. A merged or closed stream takes no edit; it is kept for review and retention.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StreamState {
    /// A task's fork (its base is the parent's version when it was made), or a branch's trunk (an empty base).
    Open {
        base: Version,
    },
    Merged {
        into: StreamId,
        at: Version,
    },
    Closed {
        why: CloseWhy,
    },
}

/// A branch of one repository: what has one trunk. Two projects on a branch of the same name are two branches.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RepoBranch {
    /// The true path of the common git folder, so the worktrees of a repository share it; of a folder with no git, its
    /// own true path.
    pub repo: PathBuf,
    pub name: String,
}

/// One stream's row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stream {
    pub id: StreamId,
    pub task: Option<TaskId>,
    pub parent: Option<StreamId>,
    /// The git branch of a trunk.
    pub branch: Option<String>,
    /// The repository of that branch ([`RepoBranch::repo`]); none for a trunk of an earlier version.
    pub repo: Option<PathBuf>,
    pub state: StreamState,
}

/// What a command that has a request key (`(actor, req)`) did the first time: the stream it made or changed, and the state
/// that stream got. A repeat of the command answers this and changes nothing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Kept {
    pub stream: StreamId,
    pub state: StreamState,
}

/// Why a stream's worktree was dropped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DropWhy {
    /// The disk register took it for space (nothing was attached, and every edit on it is in the log).
    Evicted,
    /// The stream was merged or closed.
    StreamEnded,
}

impl DropWhy {
    /// The word the store keeps.
    pub fn word(self) -> &'static str {
        match self {
            DropWhy::Evicted => "evicted",
            DropWhy::StreamEnded => "stream-ended",
        }
    }

    /// The reason a stored word names.
    pub fn of(word: &str) -> Option<DropWhy> {
        [DropWhy::Evicted, DropWhy::StreamEnded]
            .into_iter()
            .find(|w| w.word() == word)
    }
}

/// A stream's worktree (the files of the stream's text on disk) as one state. The state is a row of `streams.db`; what the
/// disk holds is never asked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WorktreeState {
    /// No worktree was made, or none is on the disk now.
    Absent,
    /// The files are on disk as the stream's text was at `at`; `writers` are attached now (none: idle).
    Materialised {
        at: Version,
        writers: BTreeSet<WriterId>,
    },
    /// The disk has edits that the log does not: never evicted.
    Unlogged { paths: Vec<PathBuf>, since: Version },
    /// Gone from the disk, and terminal until a new `Materialised`.
    Dropped { why: DropWhy },
}

/// A change of a worktree's state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WtEvent {
    /// The files were written as the stream's text at `at`.
    Materialised { at: Version },
    /// A writer works in the worktree.
    Attach(WriterId),
    /// A writer left the worktree.
    Release(WriterId),
    /// The disk has edits (`paths`) that the log has not, seen when the stream was at `since`.
    SawUnlogged { paths: Vec<PathBuf>, since: Version },
    /// The unlogged edits were taken into the log (or the user chose to throw them away).
    Settled,
    /// The files were removed from the disk.
    Drop(DropWhy),
    /// The hub started: no writer is attached to anything.
    Restart,
}

/// What an undo takes back.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UndoScope {
    /// The writer's last change that is not undone.
    Last,
    /// These events (the writer's own), the newest first.
    Group(Vec<EventId>),
}

/// What a merge did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MergeReport {
    /// The target's version after the merge.
    pub version: Version,
    /// The `Conflict` events the merge wrote.
    pub conflicts: Vec<EventId>,
    pub took: Duration,
    /// How each document that both streams changed was merged.
    pub modes: Vec<(DocId, MergeMode)>,
}

/// A conflict that no `Resolve` event answers yet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConflictView {
    pub id: EventId,
    pub doc: DocId,
    /// The lines of the common text that both sides changed.
    pub lines: Range<u64>,
    pub writers: [WriterId; 2],
    /// The lines' text with each side's changes.
    pub texts: [String; 2],
}
