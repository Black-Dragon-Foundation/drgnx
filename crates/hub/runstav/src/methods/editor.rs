//! Agents in the editor's buffers (agent system part 3; `docs/develop/hub.md`, "The buffer view"): one view per
//! visible editor buffer, keyed by (connection, view) like the Work map's. `agents/buffer/watch` answers the view's
//! full frame; the event `agent-buffer` carries it again when it changed, at most once per view per 50 ms of the hub's
//! clock, to that connection only. Every frame is whole: `base` names the version it follows (0: a full frame after a
//! watch), so an editor that missed one asks again with `watch`.
//!
//! The follow feed (docs/develop/hub.md, "The follow feed"): `agents/follow {view, session}` and `agents/unfollow
//! {view}` (the user's), per (connection, view); the event `agent-follow` goes to that connection only.  At most one
//! move per 200 ms; a read's switch to another file waits for a 500 ms dwell; a search or glob never switches files
//! (its query goes in the line); an edit or a pending edit switches at once.  Nothing is generated: the line is the
//! agent's own step title or plan entry.

use super::work::{PresenceMode, PresenceSource, VIEW_MAX};
use super::{invalid, method};
use crate::registry::Method;
use crate::types::{Bounded, Id, null_as_empty};
use crate::wire::Error;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// `agents/buffer/watch`'s params: VIEW (the editor's id for a buffer shown in a window) shows FILE.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BufferWatch {
    pub view: String,
    /// The buffer's absolute path.
    pub file: String,
    /// The edit history's worktree id, when the buffer is tracked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree: Option<String>,
    /// The buffer's own change count: a watch of a view already watched with a newer one says the user changed it
    /// (the projection follows after 300 ms without another).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub doc_version: Option<u64>,
}

/// `agents/buffer/unwatch`'s params.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BufferUnwatch {
    pub view: String,
}

/// Where a projected item comes from: the agent's worktree.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Projected {
    /// The worktree's folder name ("editing in rp-df-hub").
    pub worktree_label: String,
}

/// One agent in the buffer.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BufferAgent {
    pub session: String,
    /// Its ordinal in the workspace (the display maps it to a colour and a mark).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ordinal: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handle: Option<String>,
    pub mode: PresenceMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line_end: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub col: Option<u32>,
    pub source: PresenceSource,
    /// From a tool call still running.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub live: bool,
    /// Present for an agent working in another worktree, mapped onto this buffer: no bar or ring is drawn for it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub projected: Option<Projected>,
    /// Its current step's title (the agent's own words).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step_title: Option<String>,
    /// The plan entry it works on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan_entry: Option<String>,
    /// The buffer position (the host's: 1-based, in characters) of `line_end` at `col`, clamped to the line: where an
    /// editing agent's bar sits.  Positions are of the text the hub holds (`doc_version`); none for a text over the
    /// marks' limit or an agent with no line.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pos: Option<i64>,
    /// The position `line` starts at: where a projected agent's tag goes and where a ring begins.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line_pos: Option<i64>,
    /// The position `line_end` (else `line`) starts at: where a ring's last row begins.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_pos: Option<i64>,
    /// The innermost symbol that defines the line (hrafn's outline of the text the hub holds); none when none does,
    /// for a projected agent, or for a text over 2 MB.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub symbol: Option<String>,
}

/// What a gutter range says.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, JsonSchema,
)]
#[serde(rename_all = "lowercase")]
pub enum GutterKind {
    /// Lines the agent's peer wrote.
    Changed,
    /// Lines an edit is about to change.
    Pending,
    /// Lines the agent changed that the user changed too (a projection only).
    Conflict,
}

/// One gutter range: lines START to END (1-based, inclusive) of one session, merged per session and kind.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GutterRange {
    pub session: String,
    pub kind: GutterKind,
    pub start: u32,
    pub end: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub projected: Option<Projected>,
    /// The hover text ("Opus · changed in step 14 · 2 min ago").
    pub help: String,
    /// The positions `start` and `end` begin at (the host's, in the text the hub holds): a range is the rows whose line
    /// starts lie from `start_pos` to `end_pos`.  None for a text over the marks' limit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_pos: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_pos: Option<i64>,
}

/// One agent's change to the viewed file, offered as a proposal: the hunk's lines in the file, what it adds and, when
/// the agent recorded one in that turn, why.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Proposal {
    pub session: String,
    /// The edit history's operation that wrote it, when it names one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub op: Option<u64>,
    pub index: u32,
    pub start_line: u32,
    pub end_line: u32,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// A view's frame: `agents/buffer/watch`'s answer, and the data of `agent-buffer`.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct BufferFrame {
    pub view: String,
    pub version: u64,
    /// The version this frame follows; 0: a full frame (a watch's answer).
    pub base: u64,
    /// The buffer's change count the frame was computed against (the last the editor sent).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub doc_version: Option<u64>,
    /// The user's text was read from disk: unsaved changes are not in the projection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approximate: Option<bool>,
    #[serde(default, deserialize_with = "null_as_empty")]
    pub agents: Vec<BufferAgent>,
    #[serde(default, deserialize_with = "null_as_empty")]
    pub gutter: Vec<GutterRange>,
    /// What agents working in their own worktrees changed in this file, as hunks to accept or revert.
    #[serde(default, deserialize_with = "null_as_empty")]
    pub proposals: Vec<Proposal>,
}

fn check_view(view: &str) -> Result<(), Error> {
    if view.is_empty() || view.len() > VIEW_MAX {
        return Err(invalid("view", "a view id of 1 to 64 bytes"));
    }
    Ok(())
}

fn check_watch(p: &BufferWatch) -> Result<(), Error> {
    check_view(&p.view)?;
    if !p.file.starts_with('/') || p.file.len() > 4096 || p.file.contains('\0') {
        return Err(invalid("file", "an absolute path"));
    }
    Ok(())
}

fn check_unwatch(p: &BufferUnwatch) -> Result<(), Error> {
    check_view(&p.view)
}

/// `agents/follow`: the editor's VIEW (a follow window) follows SESSION from now on; a view follows one session.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
pub struct FollowParams {
    pub view: Bounded<String, 128>,
    pub session: Id,
}

/// `agents/unfollow`: VIEW follows nothing any more.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
pub struct UnfollowParams {
    pub view: Bounded<String, 128>,
}

/// What the agent is doing where the follow window shows it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum FollowMode {
    /// A search or a glob: the files it lists (it never moves the window to one).
    Listed,
    Read,
    /// An edit about to land (a permission request, or an edit call still pending).
    Pending,
    Write,
    Edit,
}

/// Which of the agent's own words the line shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum WhySource {
    /// The agent's `in_progress` plan entry.
    PlanEntry,
    /// The tool call's title.
    StepTitle,
}

/// `agent-follow`: where the session VIEW follows is now.  `file` in `worktree` (the session's folder), at `line` and
/// `col` (1-based; none: the file only); `changed`: the file changed on disk since the last move, so the window
/// refreshes it.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AgentFollow {
    pub view: String,
    pub session: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    pub worktree: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub col: Option<u32>,
    pub mode: FollowMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step_title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan_entry: Option<String>,
    pub why_source: WhySource,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub changed: Option<bool>,
}

pub(crate) fn methods() -> Vec<Method> {
    vec![
        method!(
            "agents/buffer/watch", AgentsBufferWatch(BufferWatch) -> BufferFrame,
            size: Small,
            classes: [User], writes: false, program: Never,
            doc: "one buffer view of this connection shows a file: the answer is its full frame (the agents in it, the gutter), and agent-buffer events follow, to this connection only; a watch again with a newer doc_version says the user changed the buffer",
            check: check_watch,
        ),
        method!(
            "agents/buffer/unwatch", AgentsBufferUnwatch(BufferUnwatch) -> bool,
            size: Small,
            classes: [User], writes: false, program: Never,
            doc: "end one buffer view of this connection (false: none was open; a connection's views end with it)",
            check: check_unwatch,
        ),
        method!(
            "agents/follow", AgentsFollow(FollowParams) -> bool,
            size: Small,
            classes: [User], writes: false, program: Free,
            doc: "this connection's view follows a session: agent-follow events to it alone (at most one move per 200 ms; a read's file switch after a 500 ms dwell; a search never switches; an edit at once), the session's latest place first",
        ),
        method!(
            "agents/unfollow", AgentsUnfollow(UnfollowParams) -> bool,
            size: Small,
            classes: [User], writes: false, program: Free,
            doc: "this connection's view follows nothing any more (true when it followed a session)",
        ),
    ]
}
