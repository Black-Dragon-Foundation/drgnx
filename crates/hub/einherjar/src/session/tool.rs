//! A tool call's state, typed: what its entry's `status` and the background list's item say, read in one place.  The
//! wire keeps ACP's words (`pending`, `in_progress`, `completed`, `failed`) and the hub's own: `paused`, `cancelled`,
//! and `orphaned`, a call whose process is gone while it ran (a restart, the agent's exit; the entry's `orphaned` names
//! which), so a transcript read back never shows it running forever.

use serde_json::{Map, Value};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolState {
    Pending,
    Running,
    Paused,
    Completed,
    Failed,
    Cancelled,
    Orphaned,
}

impl ToolState {
    /// The wire word of [`ToolState::Orphaned`].
    pub const ORPHANED: &'static str = "orphaned";

    /// The state a status word names; none: no word (the agent did not say).  A word this code does not know is a
    /// call still in progress, as the protocol says.
    pub fn parse(word: Option<&str>) -> Option<ToolState> {
        Some(match word? {
            "pending" => ToolState::Pending,
            "paused" => ToolState::Paused,
            "completed" => ToolState::Completed,
            "failed" => ToolState::Failed,
            "cancelled" => ToolState::Cancelled,
            ToolState::ORPHANED => ToolState::Orphaned,
            _ => ToolState::Running,
        })
    }

    /// The state of a tool call entry (REST, its fields): an entry with no status is pending.
    pub fn of(rest: &Map<String, Value>) -> ToolState {
        ToolState::parse(rest.get("status").and_then(Value::as_str)).unwrap_or(ToolState::Pending)
    }
}
