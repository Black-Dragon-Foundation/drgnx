//! The document's state: one enum, and the one pure function that moves it (`DocState::next`). The state is held by
//! [`crate::Document`], whose `transition` is the only writer; the store above it (`mynd::DocStore::transition`) calls
//! that under its lock and publishes one version of `docs` for each change.
//!
//! | State | Data | Exits (event, state) |
//! |---|---|---|
//! | `Opening` | the path, if any | `Loaded` gives `Clean` or `ReadOnly`; `Restored` gives `Clean`, `Dirty` or `Conflicted` |
//! | `Clean` | the event the file holds | `Edited` gives `Dirty`; `SaveStarted` gives `Saving`; `Outside` of a file that is there stays (its text is taken, `Reloaded`), of a file that is gone gives `Conflicted` |
//! | `Dirty` | the first unsaved event | `BackToSaved` and `Reloaded` give `Clean`; `TookIn` stays; `SaveStarted` gives `Saving`; `Outside` gives `Conflicted` |
//! | `Saving` | since, upto, the first edit made meanwhile, what the file was seen with | `Edited` and `Outside` are kept; `Saved` gives `Clean`, or `Dirty` after an edit, or `Conflicted` when the file was seen with another content than the save wrote; `SaveFailed` gives `Conflicted` |
//! | `Conflicted` | why, the first unsaved event | `Edited` stays; `SaveStarted` gives `Saving` after a failed save, and is refused after a change from outside: `KeepMine` (gives `Dirty`) or `Reloaded` (gives `Clean`) comes first; `DiskSame` and `TookIn` end a change from outside |
//! | `ReadOnly` | why | `Edited` and `SaveStarted` are refused; `Outside`, `DiskSame` and `Reloaded` stay |
//! | `Closed` | why | terminal: every event is refused |
//!
//! `Close` is allowed from every state but `Closed`. A refused event is [`villa::Kind::Refused`] and names the state.

use std::path::PathBuf;

use skra::{EventId, Head};

/// A file's content hash; `None` is a file that is gone.
pub type FileHash = Option<[u8; 32]>;

/// Why a file has no text that can be compared.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Unreadable {
    /// It is not UTF-8 text now.
    NotText,
    /// It is too large to edit now.
    TooLarge,
    NoPermission,
    /// The read failed, in the system's words.
    Failed(String),
}

/// Why a document is in `Conflicted`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Conflict {
    /// The file has another text, on the same lines as the unsaved one, or nobody knows on which.
    DiskChanged {
        hash: [u8; 32],
    },
    /// The file is not there any more.
    Gone,
    /// git has another branch now, `head`, where the file has another text, or is not there (`hash`).
    BranchChanged {
        hash: FileHash,
        head: Option<Head>,
    },
    Unreadable {
        why: Unreadable,
    },
    /// The save did not reach the file, `why` in words.
    SaveFailed {
        kind: villa::Kind,
        why: String,
    },
}

impl Conflict {
    /// Whether another program or git did it, and not a save of this editor.
    pub fn is_outside(&self) -> bool {
        !matches!(self, Conflict::SaveFailed { .. })
    }

    /// Whether the file is not there.
    pub fn is_gone(&self) -> bool {
        matches!(
            self,
            Conflict::Gone | Conflict::BranchChanged { hash: None, .. }
        )
    }

    /// Why a save is refused.
    pub(crate) fn words(&self) -> &'static str {
        match self {
            Conflict::DiskChanged { .. } => "The file changed on disk. Your text is kept.",
            Conflict::Gone => "The file is not on disk any more. Your text is kept.",
            Conflict::BranchChanged { .. } => "The branch changed. Your text is kept.",
            Conflict::Unreadable { .. } => {
                "The file changed on disk and cannot be compared. Your text is kept."
            }
            Conflict::SaveFailed { .. } => "The last save failed. Your text is kept.",
        }
    }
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
    /// The file is not UTF-8 text: an edit would change bytes that nobody typed.
    NotText,
    /// Another run of the editor has unsaved text of it.
    Elsewhere,
    /// It is a page of the guide that the editor has in it.
    Guide,
}

impl ReadOnlyWhy {
    /// The reason in words, for the refusal of an edit.
    pub fn words(&self) -> String {
        match self {
            ReadOnlyWhy::Mapped => "This file is open to read only.".into(),
            ReadOnlyWhy::Perm => "You do not have the permission to write this file.".into(),
            ReadOnlyWhy::Large { bytes } => format!(
                "The file has {} MB, and that is too large to edit.",
                bytes.div_ceil(1 << 20)
            ),
            ReadOnlyWhy::NotText => "This file is not UTF-8 text.".into(),
            ReadOnlyWhy::Elsewhere => {
                "Another drgnx has text of this file that is not saved.".into()
            }
            ReadOnlyWhy::Guide => "It is a page of drgnx's guide.".into(),
        }
    }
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
    /// `edited` the first edit made while it runs. `changed`: what the file was seen with meanwhile, which is the save's
    /// own write or a change from outside; the end of the save tells which.
    Saving {
        since: Option<EventId>,
        upto: Option<EventId>,
        edited: Option<EventId>,
        changed: Option<Conflict>,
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
    /// A restart found the journal: the first unsaved event, and what is wrong with the file since the last save.
    Restored {
        unsaved: Option<EventId>,
        outside: Option<Conflict>,
    },
    /// An edit made event `id`.
    Edited {
        id: EventId,
    },
    /// A save took the text up to event `upto`.
    SaveStarted {
        upto: Option<EventId>,
    },
    /// The save reached the file, which has the content `hash` now.
    Saved {
        hash: [u8; 32],
    },
    /// Undo or redo brought the text of the file back; `v` is the last event.
    BackToSaved {
        v: Option<EventId>,
    },
    /// The save did not reach the file, `why` in words.
    SaveFailed {
        kind: villa::Kind,
        why: String,
    },
    /// The file on disk is not as the document knows it, and the user must choose.
    Outside {
        why: Conflict,
    },
    /// The file was read, and it has the text that the document last read or wrote.
    DiskSame,
    /// The file has another text, and the document took the changes in beside its unsaved ones.
    TookIn,
    /// The document has the file's text now; `v` is the last event it holds.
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
            DocState::ReadOnly { why } => Err(villa::Error::refused(why.words())),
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
                (Some(s), Some(why)) => S::Conflicted {
                    why: why.clone(),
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
                changed: None,
            },
            (S::Clean { .. }, E::Outside { why }) if why.is_gone() => S::Conflicted {
                why: why.clone(),
                since: None,
            },
            (S::Clean { .. }, E::Outside { .. }) => self.clone(),
            (S::Clean { .. } | S::Dirty { .. }, E::Reloaded { v }) => S::Clean { v: *v },
            (S::Dirty { since }, E::Edited { .. } | E::TookIn) => S::Dirty { since: *since },
            (S::Dirty { since }, E::SaveStarted { upto }) => S::Saving {
                since: Some(*since),
                upto: *upto,
                edited: None,
                changed: None,
            },
            (S::Dirty { since }, E::Outside { why }) => S::Conflicted {
                why: why.clone(),
                since: Some(*since),
            },
            (
                S::Saving {
                    since,
                    upto,
                    edited,
                    changed,
                },
                E::Edited { id },
            ) => S::Saving {
                since: *since,
                upto: *upto,
                edited: edited.or(Some(*id)),
                changed: changed.clone(),
            },
            (
                S::Saving {
                    since,
                    upto,
                    edited,
                    changed,
                },
                E::Saved { hash },
            ) => match changed {
                // the file was seen with another content than the save wrote: what it has now is not known
                Some(seen) if *seen != (Conflict::DiskChanged { hash: *hash }) => S::Conflicted {
                    why: seen.clone(),
                    since: edited.or(*since).or(*upto),
                },
                _ => match edited {
                    Some(first) => S::Dirty { since: *first },
                    None => S::Clean { v: *upto },
                },
            },
            (
                S::Saving {
                    since,
                    edited,
                    changed,
                    ..
                },
                E::SaveFailed { kind, why },
            ) => S::Conflicted {
                why: changed.clone().unwrap_or_else(|| Conflict::SaveFailed {
                    kind: *kind,
                    why: why.clone(),
                }),
                since: since.or(*edited),
            },
            // the save's own write moves the file too: its end tells the two apart. The last look counts
            (
                S::Saving {
                    since,
                    upto,
                    edited,
                    ..
                },
                E::Outside { .. } | E::DiskSame,
            ) => S::Saving {
                since: *since,
                upto: *upto,
                edited: *edited,
                changed: match ev {
                    E::Outside { why } => Some(why.clone()),
                    _ => None,
                },
            },
            (S::Conflicted { why, since }, E::Edited { id }) => S::Conflicted {
                why: why.clone(),
                since: since.or(Some(*id)),
            },
            // over a change from outside no save goes without the user's choice
            (
                S::Conflicted {
                    why: Conflict::SaveFailed { .. },
                    since,
                },
                E::SaveStarted { upto },
            ) => S::Saving {
                since: *since,
                upto: *upto,
                edited: None,
                changed: None,
            },
            (S::Conflicted { .. }, E::Reloaded { v }) => S::Clean { v: *v },
            (S::Conflicted { since: Some(s), .. }, E::KeepMine | E::TookIn) => {
                S::Dirty { since: *s }
            }
            (S::Conflicted { since, .. }, E::Outside { why }) => S::Conflicted {
                why: why.clone(),
                since: *since,
            },
            (S::Conflicted { why, since }, E::DiskSame) => match (why, since) {
                (Conflict::SaveFailed { .. }, _) => self.clone(),
                (_, Some(s)) => S::Dirty { since: *s },
                (_, None) => S::Clean { v: None },
            },
            (S::Dirty { .. }, E::BackToSaved { v }) => S::Clean { v: *v },
            (S::Clean { .. } | S::Dirty { .. }, E::DiskSame) => self.clone(),
            (S::ReadOnly { .. }, E::Outside { .. } | E::DiskSame | E::Reloaded { .. }) => {
                self.clone()
            }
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
            DocEvent::BackToSaved { .. } => "back-to-saved",
            DocEvent::SaveStarted { .. } => "save-started",
            DocEvent::Saved { .. } => "saved",
            DocEvent::SaveFailed { .. } => "save-failed",
            DocEvent::Outside { .. } => "outside",
            DocEvent::TookIn => "took-in",
            DocEvent::DiskSame => "disk-same",
            DocEvent::Reloaded { .. } => "reloaded",
            DocEvent::KeepMine => "keep-mine",
            DocEvent::Close(_) => "close",
        }
    }
}
