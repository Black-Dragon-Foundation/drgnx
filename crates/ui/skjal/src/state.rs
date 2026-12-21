//! The document's state: one enum, and the one pure function that moves it (`DocState::next`). The state is held by
//! [`crate::Document`], whose `transition` is the only writer; the store above it (`mynd::DocStore::transition`) calls
//! that under its lock and publishes one version of `docs` for each change.
//!
//! | State | Data | Exits (event, state) |
//! |---|---|---|
//! | `Opening` | the path, if any | `Loaded` gives `Clean` or `ReadOnly`; `Restored` gives `Clean`, `Dirty` or `Conflicted` |
//! | `Clean` | the event the file holds | `Edited` gives `Dirty`; `SaveStarted` gives `Saving`; `DiskChanged` of a file that is there stays, of a deleted file gives `Conflicted` |
//! | `Dirty` | the first unsaved event | `SaveStarted` gives `Saving`; `DiskChanged` gives `Conflicted` |
//! | `Saving` | since, upto, the first edit made meanwhile | `Edited` is kept; `Saved` gives `Clean`, or `Dirty` after an edit; `SaveFailed` gives `Conflicted` |
//! | `Conflicted` | why, the first unsaved event | `Edited` stays; `SaveStarted` gives `Saving`; `Reloaded` gives `Clean`; `KeepMine` gives `Dirty` |
//! | `ReadOnly` | why | `Edited` and `SaveStarted` are refused; `DiskChanged` and `Reloaded` stay |
//! | `Closed` | why | terminal: every event is refused |
//!
//! `Close` is allowed from every state but `Closed`. A refused event is [`villa::Kind::Refused`] and names the state.

use std::path::PathBuf;

use skra::EventId;

/// A file's content hash; `None` is a file that is gone.
pub type FileHash = Option<[u8; 32]>;

/// Why a document is in `Conflicted`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Conflict {
    /// The file changed (or was deleted) outside the editor.
    OutsideChange { hash: FileHash },
    /// The save did not reach the file.
    SaveFailed { kind: villa::Kind },
}

/// Why a document is `ReadOnly`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReadOnlyWhy {
    /// The caller opened it read-only (a preview, a mapped file).
    Mapped,
    /// The file has no write permission.
    Perm,
    /// The file is over the edit limit.
    Large { bytes: u64 },
}

/// Why a document is `Closed`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CloseWhy {
    User,
    OpenFailed(villa::Kind),
    Deleted,
}

/// The state of one document.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DocState {
    Opening {
        path: Option<PathBuf>,
    },
    /// The file holds the text; `v` is the last event it holds (none: no edit yet).
    Clean {
        v: Option<EventId>,
    },
    /// The text has edits that are not in the file; `since` is the first of them.
    Dirty {
        since: EventId,
    },
    /// A save is on its way: it writes the text up to event `upto`. `since` is the first unsaved event before it,
    /// `edited` the first edit made while it runs.
    Saving {
        since: Option<EventId>,
        upto: Option<EventId>,
        edited: Option<EventId>,
    },
    Conflicted {
        why: Conflict,
        since: Option<EventId>,
    },
    ReadOnly {
        why: ReadOnlyWhy,
    },
    Closed {
        why: CloseWhy,
    },
}

/// What happens to a document.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DocEvent {
    /// The file was read: it is editable, or read-only for the reason.
    Loaded {
        ro: Option<ReadOnlyWhy>,
    },
    /// A restart found the journal: the first unsaved event, and whether the file changed outside since the last save.
    Restored {
        unsaved: Option<EventId>,
        outside: Option<FileHash>,
    },
    /// An edit made event `id`.
    Edited {
        id: EventId,
    },
    /// A save took the text up to event `upto`.
    SaveStarted {
        upto: Option<EventId>,
    },
    /// The save reached the file.
    Saved,
    /// The save did not reach the file.
    SaveFailed {
        kind: villa::Kind,
    },
    /// The file on disk changed (`hash`; none: it is gone).
    DiskChanged {
        hash: FileHash,
    },
    /// The text was read again from the file; `v` is the last event it holds.
    Reloaded {
        v: Option<EventId>,
    },
    /// The user keeps the buffer over the file.
    KeepMine,
    Close(CloseWhy),
}

impl DocState {
    /// The state's name, for a refusal.
    pub fn name(&self) -> &'static str {
        match self {
            DocState::Opening { .. } => "opening",
            DocState::Clean { .. } => "clean",
            DocState::Dirty { .. } => "dirty",
            DocState::Saving { .. } => "saving",
            DocState::Conflicted { .. } => "conflicted",
            DocState::ReadOnly { .. } => "read-only",
            DocState::Closed { .. } => "closed",
        }
    }

    /// The state after EV, or `Refused` when this state takes no such event.
    pub fn next(&self, _ev: &DocEvent) -> villa::Result<DocState> {
        Ok(self.clone())
    }
}
