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

    /// The state of a document that was read: editable, or read-only for the reason.
    pub fn loaded(ro: Option<ReadOnlyWhy>) -> DocState {
        match ro {
            Some(why) => DocState::ReadOnly { why },
            None => DocState::Clean { v: None },
        }
    }

    /// Whether an edit may be made now: `Refused` (and why) when not.
    pub fn editable(&self) -> villa::Result<()> {
        match self {
            DocState::ReadOnly { .. } => Err(villa::Error::refused("This document is read-only.")),
            DocState::Opening { .. } | DocState::Closed { .. } => Err(villa::Error::refused(
                format!("This document takes no edit: it is {}.", self.name()),
            )),
            DocState::Clean { .. }
            | DocState::Dirty { .. }
            | DocState::Saving { .. }
            | DocState::Conflicted { .. } => Ok(()),
        }
    }

    /// The state after EV, or `Refused` when this state takes no such event (the state stays what it was).
    pub fn next(&self, ev: &DocEvent) -> villa::Result<DocState> {
        use DocEvent as E;
        use DocState as S;
        let refused = || {
            villa::Error::refused(format!(
                "A {} document takes no {} event.",
                self.name(),
                ev.name()
            ))
        };
        Ok(match (self, ev) {
            (S::Closed { .. }, _) => return Err(refused()),
            (_, E::Close(why)) => S::Closed { why: why.clone() },
            (S::Opening { .. }, E::Loaded { ro }) => S::loaded(ro.clone()),
            (S::Opening { .. }, E::Restored { unsaved, outside }) => match (unsaved, outside) {
                (Some(s), Some(hash)) => S::Conflicted {
                    why: Conflict::OutsideChange { hash: *hash },
                    since: Some(*s),
                },
                (Some(s), None) => S::Dirty { since: *s },
                (None, _) => S::Clean { v: None },
            },
            (S::Clean { .. }, E::Edited { id }) => S::Dirty { since: *id },
            (S::Clean { .. }, E::SaveStarted { upto }) => S::Saving {
                since: None,
                upto: *upto,
                edited: None,
            },
            (S::Clean { v }, E::DiskChanged { hash: Some(_) }) => S::Clean { v: *v },
            (S::Clean { .. }, E::DiskChanged { hash: None }) => S::Conflicted {
                why: Conflict::OutsideChange { hash: None },
                since: None,
            },
            (S::Clean { .. }, E::Reloaded { v }) => S::Clean { v: *v },
            (S::Dirty { since }, E::Edited { .. }) => S::Dirty { since: *since },
            (S::Dirty { since }, E::SaveStarted { upto }) => S::Saving {
                since: Some(*since),
                upto: *upto,
                edited: None,
            },
            (S::Dirty { since }, E::DiskChanged { hash }) => S::Conflicted {
                why: Conflict::OutsideChange { hash: *hash },
                since: Some(*since),
            },
            (
                S::Saving {
                    since,
                    upto,
                    edited,
                },
                E::Edited { id },
            ) => S::Saving {
                since: *since,
                upto: *upto,
                edited: edited.or(Some(*id)),
            },
            (S::Saving { upto, edited, .. }, E::Saved) => match edited {
                Some(first) => S::Dirty { since: *first },
                None => S::Clean { v: *upto },
            },
            (S::Saving { since, edited, .. }, E::SaveFailed { kind }) => S::Conflicted {
                why: Conflict::SaveFailed { kind: *kind },
                since: since.or(*edited),
            },
            // the save's own write moves the file: it is not an outside change
            (S::Saving { .. }, E::DiskChanged { .. }) => self.clone(),
            (S::Conflicted { why, since }, E::Edited { id }) => S::Conflicted {
                why: why.clone(),
                since: since.or(Some(*id)),
            },
            (S::Conflicted { since, .. }, E::SaveStarted { upto }) => S::Saving {
                since: *since,
                upto: *upto,
                edited: None,
            },
            (S::Conflicted { .. }, E::Reloaded { v }) => S::Clean { v: *v },
            (S::Conflicted { since: Some(s), .. }, E::KeepMine) => S::Dirty { since: *s },
            (S::Conflicted { since, .. }, E::DiskChanged { hash }) => S::Conflicted {
                why: Conflict::OutsideChange { hash: *hash },
                since: *since,
            },
            (S::ReadOnly { .. }, E::DiskChanged { .. } | E::Reloaded { .. }) => self.clone(),
            _ => return Err(refused()),
        })
    }
}

impl DocEvent {
    /// The event's name, for a refusal.
    pub fn name(&self) -> &'static str {
        match self {
            DocEvent::Loaded { .. } => "loaded",
            DocEvent::Restored { .. } => "restored",
            DocEvent::Edited { .. } => "edited",
            DocEvent::SaveStarted { .. } => "save-started",
            DocEvent::Saved => "saved",
            DocEvent::SaveFailed { .. } => "save-failed",
            DocEvent::DiskChanged { .. } => "disk-changed",
            DocEvent::Reloaded { .. } => "reloaded",
            DocEvent::KeepMine => "keep-mine",
            DocEvent::Close(_) => "close",
        }
    }
}
