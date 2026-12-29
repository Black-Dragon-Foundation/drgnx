//! The pieces of the user's text history: what was copied, cut, killed or came in from outside, and its log.
//!
//! [`PieceLog`] is the one writer of both: the list and the files of the folder `text-history/pieces`. It belongs to the
//! one thread that may wait for the disk. A piece has one [`PieceState`], and [`PieceState::transition`] is the only way
//! from one to another; `Gone` has no way out, so a piece that comes back is a new one with a new id.
//!
//! The log makes three promises (docs/develop/clipboard.md):
//! 1. An id has one `Added` record, ever.
//! 2. A piece that the user deletes is out of the bytes of the disk before the delete answers.
//! 3. A piece that went for its age or for the size does not come back: its `Gone` record stays as long as a part of the
//!    log has its text.

mod disk;
mod log;
mod record;

use std::path::PathBuf;
use std::sync::Arc;

pub use disk::{RewriteStep, stop_rewrites_under};
pub use log::{Answer, PieceLog, Taken};

use crate::event::EventId;
use crate::segment::Trouble;

/// A piece, for its whole life: 12 random bytes of the program's run and a number.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Debug)]
pub struct PieceId(pub [u8; 16]);

/// Makes the ids of one run. The random bytes are read once, so an id costs no wait and the UI thread can make it.
#[derive(Debug)]
pub struct PieceIds {
    run: [u8; 12],
    next: u32,
}

impl PieceIds {
    pub fn new_run(b: &saman::Blocking) -> villa::Result<PieceIds> {
        let mut run = [0u8; 12];
        std::io::Read::read_exact(&mut eitri::fs::open(b, "/dev/urandom")?, &mut run)?;
        Ok(PieceIds { run, next: 0 })
    }

    pub fn next_id(&mut self) -> PieceId {
        let mut id = [0u8; 16];
        id[..12].copy_from_slice(&self.run);
        id[12..].copy_from_slice(&self.next.to_be_bytes());
        self.next += 1;
        PieceId(id)
    }
}

/// What made a piece.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum How {
    Copied,
    Cut,
    /// Cut with a kill command: the clipboard of the system does not have it.
    Killed,
    /// It came in with a paste of another program's text.
    Pasted,
    /// The user edited another piece.
    Edited,
}

/// Where a piece is from.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub enum Origin {
    File {
        project: PathBuf,
        path: PathBuf,
        /// The line of its first character, from 0.
        line: u64,
        /// The step of the document that took the text away; none for a copy.
        step: Option<EventId>,
    },
    Terminal {
        project: PathBuf,
    },
    Outside {
        /// None: the system does not say which program.
        program: Option<String>,
    },
    Agent {
        name: String,
    },
    /// A text field of the editor.
    Field,
    Edited {
        from: PieceId,
    },
}

/// The last use of a piece. A later copy of the same text, or a paste of the piece, gives it a new one.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Use {
    pub time_ms: u64,
    pub how: How,
    pub origin: Origin,
    /// The bytes that each cursor gave, in the order of the text; empty for one cursor.
    pub parts: Vec<u64>,
}

/// Why a piece went.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Why {
    /// The user deleted it.
    You,
    Age,
    /// The limit of the count or of the bytes.
    Size,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum PieceState {
    /// The limits can take it.
    Kept,
    /// Only the user can take it.
    Pinned,
    Gone {
        by: Why,
    },
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum PieceEvent {
    Pin,
    Unpin,
    Go(Why),
}

impl PieceState {
    /// The state after `event`; none when the event changes nothing in this state.
    pub fn transition(self, event: PieceEvent) -> Option<PieceState> {
        use PieceState::{Gone, Kept, Pinned};
        match (self, event) {
            (Kept, PieceEvent::Pin) => Some(Pinned),
            (Pinned, PieceEvent::Unpin) => Some(Kept),
            (Kept, PieceEvent::Go(by)) | (Pinned, PieceEvent::Go(by @ Why::You)) => {
                Some(Gone { by })
            }
            _ => None,
        }
    }
}

/// Whether the disk may have a piece.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Keep {
    Disk,
    /// It ends with the program: its file is ignored by git, or nobody knows yet if the file is private.
    Memory,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Piece {
    pub id: PieceId,
    pub used: Use,
    pub text: Arc<str>,
    pub name: Option<String>,
    pub state: PieceState,
    pub keep: Keep,
}

/// A text that was copied, cut or pasted now.
#[derive(Clone, Debug)]
pub struct NewPiece {
    pub id: PieceId,
    pub how: How,
    pub origin: Origin,
    pub parts: Vec<u64>,
    pub text: Arc<str>,
}

/// How much is kept. The limits are looked at when a piece comes, when they change and at a start.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Limits {
    pub pieces: usize,
    /// The bytes of all texts together.
    pub bytes: u64,
    /// The bytes of the largest text that is taken.
    pub largest: u64,
    /// The time since the last use; none keeps a piece until the other limits take it.
    pub age_ms: Option<u64>,
    /// The bytes of one file of the log. A larger piece has a file of its own.
    pub part: u64,
}

impl Default for Limits {
    fn default() -> Limits {
        Limits {
            pieces: 1_000,
            bytes: 64 << 20,
            largest: 16 << 20,
            age_ms: Some(30 * 24 * 60 * 60 * 1000),
            part: 4 << 20,
        }
    }
}

/// Why the disk does not have the newest pieces.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum NoDisk {
    /// Another drgnx writes the log. Until this program starts again its pieces are in memory only.
    OtherProgram,
    /// A newer drgnx wrote the log. It is not read and not written.
    Newer { version: u64 },
    /// The last write failed. The next piece tries again, and writes what waits first.
    Trouble(Trouble),
    /// The log has no folder: it was made for the memory.
    NoFolder,
}
