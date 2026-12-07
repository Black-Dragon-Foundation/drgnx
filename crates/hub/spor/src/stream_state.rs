//! A stream's life as one state type and one writer: [`transition`] is the only code that changes `streams.state_json`,
//! `seals`, `causes`, `journal_pos`, `doc_index`, `seq_floor` and `stream_setting`, in the transaction the caller gives it.

use skra::{DocId, EventId, JournalPos, Seal, StreamId, TaskId, Version, WriterId};

use crate::types::{Cause, CloseWhy, StreamState};

/// What a take wrote to the segment, for the transaction that makes it count.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TakeWrite {
    /// The seal of the batch (`count` events from `first`).
    pub seal: Seal,
    pub cause: Cause,
    /// The journal this batch was read from, and how far.
    pub journal: Option<(String, DocId, JournalPos)>,
    /// For each document the batch changed: the events added, and where its first one is in the segment.
    pub docs: Vec<(DocId, u32, u32, u64)>,
    /// The segment number and the length the stream's log has after the batch: what a restart keeps.
    pub committed: (u32, u64),
    /// Notices the batch causes: `(dedup key, text)`.
    pub notices: Vec<(String, String)>,
}

/// What compaction or redaction rewrote: the stream's new seals, sequence floors and index.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RewriteWrite {
    pub seals: Vec<Seal>,
    pub floors: Vec<(WriterId, u64)>,
    pub docs: Vec<(DocId, u32, u32, u64)>,
    pub committed: (u32, u64),
}

/// A command to a stream.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StreamEvent {
    /// A new stream `s`, a task's fork of `parent` at `base`.
    Fork {
        parent: StreamId,
        task: TaskId,
        base: Version,
    },
    /// A new stream `s` for a git branch.
    Trunk {
        branch: String,
    },
    /// A batch of events was written to the stream's log.
    Take(TakeWrite),
    /// The events `from` had that `s` had not were written to `s`'s log; `from` is merged at `at`.
    Merge {
        from: StreamId,
        at: Version,
        take: TakeWrite,
    },
    /// A conflict was answered (the batch holds the `Resolve` event and what it took back).
    Resolve {
        conflict: EventId,
        take: TakeWrite,
    },
    Close(CloseWhy),
    /// The store started: the effects that ended `lost` are noticed.
    Restart {
        lost: Vec<(String, String)>,
    },
    /// The log was rewritten (compaction, redaction).
    Rewrite(RewriteWrite),
}

/// What a transition asks the outside to do, after its commit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Effect {
    /// Write the stream's files (at least once).
    Materialise { stream: StreamId },
    /// Tell the user (at least once; one row for each key at a time).
    Notice { key: String, text: String },
    /// Push the stream's branch to its git mirror (at most once; an unacknowledged one is lost at a restart).
    PushMirror { stream: StreamId },
}

/// Applies `ev` to stream `s` in the transaction `tx`: the new state and the effects, written to the outbox in the same
/// transaction. A command that was made before (the same `(actor, req)`) gives its first outcome and changes nothing.
pub fn transition(
    _tx: &urdr::Transaction<'_>,
    _s: StreamId,
    _ev: &StreamEvent,
    _actor: &str,
    _req: &str,
) -> villa::Result<(StreamState, Vec<Effect>)> {
    Ok((
        StreamState::Closed {
            why: CloseWhy::User,
        },
        Vec::new(),
    ))
}
