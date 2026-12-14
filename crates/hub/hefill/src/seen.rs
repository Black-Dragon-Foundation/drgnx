//! The seen ledger: what the hub sent to each agent session (spec §5.1, plan Task 7).
//!
//! One store: the rows of [`CREATE`]'s tables in `runtime.db` (the file's schema chain makes them). `seen_state` holds the
//! [`SeenState`] of a key, `seen` the ranges sent to it (one row per path and range), `seen_blob` the text of each range
//! by its hash, so that a changed range is answered with a diff. One state type, one writer, [`transition`]: nothing else
//! writes these tables. Nothing here expires by a timer: an entry is old by the number of calls since it was sent.
//!
//! A restart keeps the rows (the agent's session goes on). A power loss may lose the last rows; a lost row only means that
//! the full text is sent again.

use serde::{Deserialize, Serialize};

use crate::handle::Handle;
use crate::ledger::Sent;

/// The tables of the ledger: its state, its entries and the text of each entry by hash.
pub const CREATE: &str = "create table seen_state(key text primary key, state text not null);\n\
create table seen(key text not null, path text not null, line_start integer not null, line_end integer not null, hash text not null, call integer not null, primary key(key, path, line_start, line_end)) without rowid;\n\
create table seen_blob(hash text primary key, text text not null);";

/// Why a ledger was emptied.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResetWhy {
    /// `/clear`: a new hook session of the same agent process.
    Clear,
    /// The agent's context was compacted.
    Compact,
    /// The gateway cleared old tool results from the context of a hub-run agent.
    ToolResultsCleared,
    /// A `fresh=true` read proved that the client lost what it was sent.
    LostByClient,
    /// The agent session ended. No event changes a ledger after it.
    SessionGone,
}

/// A ledger's state. CALLS is the number of the last call that sent something to the key.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum SeenState {
    /// Entries may be held.
    Open { calls: u64 },
    /// The ledger was emptied for a reason; the next send opens it again (but never after `SessionGone`).
    Reset { why: ResetWhy, calls: u64 },
}

/// A range and its text, as the session got it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Put {
    pub handle: Handle,
    pub text: String,
}

/// What happens to a ledger.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SeenEvent {
    /// A call sent ENTRIES to the session. Entries sent KEEP or more calls ago go (the bound of
    /// `workbench.seen-max-calls`).
    Sent { entries: Vec<Put>, keep: u64 },
    /// The session's own edit made ENTRIES: they count as seen at the last call.
    Wrote { entries: Vec<Put>, keep: u64 },
    /// The ledger is emptied (a clear, a compaction, a clearing of tool results, the end of the session).
    Reset(ResetWhy),
    /// A fresh read proved that the client lost what it was sent up to CALL: those entries go.
    Lost { call: u64 },
    /// The hub started again: the rows stay.
    Restart,
}

/// The state after EV: the pure table. STATE is none for a key with no row. After `SessionGone` no event changes it.
pub fn step(_state: Option<&SeenState>, _ev: &SeenEvent) -> SeenState {
    SeenState::Open { calls: 0 }
}

/// KEY's state, none when it has no row.
pub fn state_of(_c: &urdr::Connection, _key: &str) -> urdr::Result<Option<SeenState>> {
    Ok(None)
}

/// The entries sent to KEY, with the text the store still has for each, newest call first.
pub fn ledger_of(_c: &urdr::Connection, _key: &str) -> urdr::Result<Vec<Sent>> {
    Ok(Vec::new())
}

/// EV happens to KEY's ledger, in the caller's transaction: the state after it, written with the rows it changes. The
/// one writer of the tables.
pub fn transition(_c: &urdr::Connection, _key: &str, ev: SeenEvent) -> urdr::Result<SeenState> {
    Ok(step(None, &ev))
}

#[cfg(test)]
mod tests;
