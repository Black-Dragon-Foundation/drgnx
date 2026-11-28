//! The hook's log, `<state>/hub/agents-hook.jsonl`: one JSON line per judged command (its rule, the agent's kind and
//! type, its session, the folder and the command's first 400 characters), and its counts for `agents hook stats`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// The log's file in the hub's state folder.
pub fn path(state: &Path) -> PathBuf {
    state.join("hub").join("agents-hook.jsonl")
}

/// One judged command.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct Entry {
    /// When, in milliseconds since the epoch.
    pub ts_ms: i64,
    pub rule: String,
    /// The agent CLI (`claude`, `opencode`).
    pub kind: String,
    /// The agent's type, for a subagent (`builder`); none for the main session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    #[serde(default)]
    pub cwd: String,
    #[serde(default)]
    pub cmd: String,
    /// What went wrong, for an allow because of an error (fail open).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Appends ENTRY to the log at PATH (its folder made when missing).
pub fn append(_path: &Path, _entry: &Entry) -> villa::Result<()> {
    Ok(())
}

/// The counts of a log.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Stats {
    /// Commands judged.
    pub judged: u64,
    /// Commands refused.
    pub refused: u64,
    /// Refusals by rule.
    pub by_rule: BTreeMap<String, u64>,
    /// Refusals by agent: the kind, and `KIND/TYPE` for a subagent.
    pub by_agent: BTreeMap<String, u64>,
    /// Refusals by session.
    pub by_session: BTreeMap<String, u64>,
    /// Allows because the hook failed.
    pub errors: u64,
}

/// The counts of the log TEXT from SINCE_MS on (all without it). A line that does not read is skipped.
pub fn stats(_text: &str, _since_ms: Option<i64>) -> Stats {
    Stats::default()
}

/// STATS as text, the biggest counts first.
pub fn render(_stats: &Stats) -> String {
    String::new()
}

/// `--since D`: a day (`2026-11-28`, from its midnight UTC) or a span back from NOW_MS (`24h`, `7d`), in milliseconds.
pub fn since(_text: &str, _now_ms: i64) -> villa::Result<i64> {
    Ok(0)
}
