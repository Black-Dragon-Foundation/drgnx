//! The folders of other agent programs that only the user reads.

use super::resolve;
use std::path::{Path, PathBuf};

/// The folders where Claude Code, Codex and Gemini CLI keep every past session, the user's own words: Claude's
/// `projects/` (under `$CLAUDE_CONFIG_DIR`, else `HOME/.claude`), Codex's `sessions/` and `archived_sessions/` (under
/// `$CODEX_HOME`, else `HOME/.codex`) and Gemini's `tmp/` (under `$GEMINI_CLI_HOME/.gemini`, else `HOME/.gemini`).
/// Also Claude's `sessions/` (what runs) and drgnx's own `hub/agent-files` (the conversations that it keeps).
/// Only the user reads them, through the hub's past sessions; no indexer and no record reaches them.
pub fn cli_session_dirs(
    b: &saman::Blocking,
    home: &Path,
    var: impl Fn(&str) -> Option<String>,
) -> Vec<PathBuf> {
    let dir = |v: &str| var(v).filter(|s| !s.is_empty()).map(PathBuf::from);
    let claude = dir("CLAUDE_CONFIG_DIR").unwrap_or_else(|| home.join(".claude"));
    let codex = dir("CODEX_HOME").unwrap_or_else(|| home.join(".codex"));
    let gemini = dir("GEMINI_CLI_HOME")
        .map(|h| h.join(".gemini"))
        .unwrap_or_else(|| home.join(".gemini"));
    let kept = stig::Dirs::from_lookup(|k| match k {
        k if k == stig::HOME_VAR => Some(home.into()),
        k => var(k).map(Into::into),
    })
    .ok()
    .map(|d| d.state.join("hub").join("agent-files"));
    [
        claude.join("projects"),
        claude.join("sessions"),
        codex.join("sessions"),
        codex.join("archived_sessions"),
        gemini.join("tmp"),
    ]
    .into_iter()
    .chain(kept)
    .map(|p| resolve(b, &p).unwrap_or(p))
    .collect()
}
