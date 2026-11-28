//! STUB for the red run: every function returns a wrong value. The real module is restored right after.

use std::path::{Path, PathBuf};

use serde_json::Value;

use super::hook::{Context, Verdict};

pub fn agent_id(_kind: &str, _input: &Value) -> Option<String> {
    None
}

pub fn edited_path(input: &Value) -> Option<String> {
    ["file_path", "notebook_path"]
        .iter()
        .find_map(|k| input["tool_input"][*k].as_str())
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

pub fn guard(_input: &Value, _cx: &Context, _mirrors: &[PathBuf]) -> (Verdict, Option<String>) {
    (Verdict::of("allow"), None)
}

pub fn named_mirrors(_cmd: &str, _project: &Path, _mirrors: &[PathBuf]) -> Vec<PathBuf> {
    Vec::new()
}

pub fn claim_end(_named: usize, _ended: u64) -> &'static str {
    "stub"
}

pub fn edit_tool(_tool_name: &str) -> Option<&'static str> {
    None
}

pub fn shell_tool(_cmd: &str, _generators: &[String]) -> &'static str {
    "shell"
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Changed {
    pub path: PathBuf,
    pub tracked: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Report {
    pub tool: &'static str,
    pub note: Option<&'static str>,
    pub paths: Vec<PathBuf>,
}

pub const NOTE: &str = "";

pub fn bash_report(
    _cmd: &str,
    _changed: &[Changed],
    _generators: &[String],
    _cx: &Context,
) -> Option<Report> {
    None
}

pub fn changed_since(_cwd: &Path, _stamp: &Path) -> Vec<Changed> {
    Vec::new()
}

pub fn stamp_path(_state: &Path, _kind: &str, _session: &str) -> PathBuf {
    PathBuf::new()
}

pub fn touch(_p: &Path) -> villa::Result<()> {
    Ok(())
}

pub const ASK: &str = "";

pub fn user_messages(_transcript: &str) -> u64 {
    0
}

pub fn stop_asked(_input: &Value, _listed: &[String]) -> bool {
    false
}

pub fn stop(_input: &Value, _transcript: &str, _was: u64) -> Option<(u64, String)> {
    None
}
