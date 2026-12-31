//! MCP hosting (docs/develop/hub.md, "Sessions and their sockets"): the coordination tools on a socket per session,
//! which the front mints, and on the main socket for an outside agent's bridge.  Every method here is the front's own.
//!
//! - `mcp/session`: a session's `mcp.sock` in its directory (`runstav::paths::session_dir`); the socket is the
//!   identity of whoever connects to it.  Its `profile` names it in grants; its `tools` (the profile's
//!   `:tracker-tools`) choose the tool list with the task's own setting (Urdr Task 15b, calls 12 and 16).
//! - `mcp/session-close`: that socket and its directory gone.
//! - `mcp/attach`: a bridge for an agent outside drgnx turns its connection to MCP; its identity is the hub's to
//!   compute from the peer process, never a claim.
//!
//! The questions about the project's code are the `code` tool of those tools (`verk::code`); no other server
//! answers them for an outside agent.

use super::method;
use crate::registry::Method;
use crate::types::{AbsPath, AgentKind, AgentName, Id, SessionId, TaskRef};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
pub struct SessionParams {
    /// The agent's id: what every tool on the socket acts as.
    pub agent: AgentName,
    /// The session's directory when it has one already (its agent `hub.sock`); else the hub mints the id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sid: Option<SessionId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job: Option<Id>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<TaskRef>,
    /// The folder the agent works in (the tools' `home`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<AbsPath>,
    /// The pid of the process the session belongs to: the session is closed when it is gone.
    pub owner: u64,
    /// The drgnx profile the agent runs as (grants by `profile:NAME` name it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<Id>,
    /// The profile's tool sets (absent: the profile says nothing; the task's setting, else on, decides).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tools: Option<ToolSetsParam>,
}

/// Which tool sets a session's socket serves (call 16).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
pub struct ToolSetsParam {
    /// The tracker and graph tools (`task_read`, `task_write`, `note_add`, `graph_read`, `access_request`).
    pub tracker: bool,
}

/// `mcp/session`'s answer: the session's id and the socket to connect to.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SessionAnswer {
    pub sid: String,
    pub socket: String,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
pub struct SessionCloseParams {
    pub sid: SessionId,
}

/// How many of the outside tools a bridge serves (`mcp-bridge --tier`): the tool list's size is the agent's context.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum ToolTier {
    /// The reads, the notes and the reports.
    Core,
    /// Core and the process tools: the plans, the records, the loop, the queue, the memory and the research.
    #[default]
    Process,
    /// Every tool the agent's role gets.
    Full,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
pub struct AttachParams {
    pub kind: AgentKind,
    /// The tier of the tool list; `process` when left out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tier: Option<ToolTier>,
}

/// `mcp/attach`'s answer: the identity the connection's tools act as; MCP lines follow it.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AttachAnswer {
    pub identity: String,
}

/// What kind of caller a surface is asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum SurfaceKind {
    /// A session the hub started.
    Hub,
    /// An outside agent the user bound to a project.
    Bound,
    /// An outside agent no one bound.
    Unbound,
}

/// `tools/surface`'s params: a caller as plain data (what changes its tools, and nothing else).
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SurfaceParams {
    pub kind: SurfaceKind,
    /// A bound caller's tier (`process` when left out).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tier: Option<ToolTier>,
    /// A hub session's role (`worker` when left out).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<super::matrix::Role>,
    /// A hub session: the tracker tools are on (on when left out).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tracker: Option<bool>,
    /// The caller's project has something to debug.
    #[serde(default)]
    pub debug: bool,
    /// The rare tools the caller loaded.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub loaded: Vec<String>,
}

/// One tool of a surface.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct SurfaceTool {
    pub name: String,
    /// In the tool list now (a rare tool is served from the start and listed once loaded).
    pub listed: bool,
    /// The ops it has now.
    pub ops: Vec<String>,
}

/// `tools/surface`'s answer: the tools the caller is served, in table order, and the tools it lists.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct SurfaceAnswer {
    pub tools: Vec<SurfaceTool>,
}

pub(crate) fn methods() -> Vec<Method> {
    vec![
        method!(
            "tools/surface", ToolsSurface(SurfaceParams) -> SurfaceAnswer,
            size: Small,
            classes: [User], writes: false, program: Free,
            doc: "what a caller is served, computed now from its kind, tier, role, sets and loaded tools: the one answer the tool list, the refusals, the hooks and the guide read",
        ),
        method!(
            "mcp/session", McpSession(SessionParams) -> SessionAnswer,
            size: Small,
            classes: [User], writes: false, program: Free,
            doc: "the coordination tools on a session's own mcp.sock (the socket is the identity), kept in runtime.db with its profile and tool sets, and closed with its owner; the tracker tools unless the session's task or its profile turns them off",
        ),
        method!(
            "mcp/session-close", McpSessionClose(SessionCloseParams) -> bool,
            size: Small,
            classes: [User], writes: false, program: Free,
            doc: "a session's mcp.sock and its directory gone (false: no such session)",
        ),
        method!(
            "mcp/attach", McpAttach(AttachParams) -> AttachAnswer,
            size: Small,
            classes: [Service], writes: false, program: Free,
            doc: "an outside agent's bridge: the connection carries MCP after the answer, as ext:KIND:PID-HASH from the peer process",
        ),
    ]
}
