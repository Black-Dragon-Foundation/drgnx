//! The agent kit (docs/guide/agents.md): what makes an agent CLI outside drgnx (Claude Code, opencode, Zed) use drgnx's
//! tools.
//!
//! - [`hook`]: the search-and-edit rule, judged for one shell command (`ratatoskr agents hook pre-bash`), with every
//!   other rule on the command ([`shell`]: waiting and local builds).
//! - [`events`]: what the other events decide (`pre-edit`, `post-edit`, `post-bash`, `stop`, `session-end`).
//! - [`late`]: the mark of a hook session that the hub still owes an answer.
//! - [`log`]: the hook's log in the hub's state folder, and its counts (`ratatoskr agents hook stats`).
//! - [`setup`]: the MCP servers, the hook, the skills and the managed instructions block an agent CLI gets
//!   (`ratatoskr agents setup`).
//! - [`texts`]: the kit's texts, shipped in the repository's `agents/kit/` and built in.

pub mod events;
pub mod hook;
pub mod late;
pub mod log;
pub mod process;
pub mod setup;
pub mod shell;
pub mod strays;
pub mod texts;
