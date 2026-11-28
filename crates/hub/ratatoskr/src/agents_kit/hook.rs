//! The search-and-edit rule for one shell command (docs/guide/agents.md, "The hook").
//!
//! Refuse a command only when a strictly better tool exists, and name the exact call:
//! - a definition found by grep (`fn X`, `struct X`, `a|b`): the `symbols` call that answers it;
//! - a body read through grep context (`-A`/`-B`/`-C`): `symbols` or `outline`, then Read;
//! - a regex search over files the hub serves: `search`;
//! - a markdown file's headings by grep: `outline`;
//! - a served file read through a pipe, sed/awk/perl on one, a heredoc written into one: Read, Edit, Write;
//! - exact strings and names stay allowed: that is grep's job.
//!
//! Only files under a root the hub serves count (its registered projects and their git worktrees); the exempt
//! patterns (`agents.hook-exempt`) and anything else are allowed. A path the hook cannot know (`$VAR`) is allowed.

use std::path::{Path, PathBuf};

/// A root the hub serves and the MCP server an agent asks for it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Served {
    pub root: PathBuf,
    /// The MCP server's name (`drgnx-search`, `drgnx-code`).
    pub server: String,
    /// ROOT is a git worktree of the server's repository: a call about it passes `worktree`.
    pub worktree: bool,
}

/// The paths a hook allows whatever the command does with them: globs over absolute paths (`agents.hook-exempt`).
#[derive(Clone, Debug, Default)]
pub struct Exempt {
    globs: Vec<String>,
}

impl Exempt {
    /// The shipped default: logs, `/tmp`, the agent's scratch and task output.
    pub fn defaults() -> Vec<String> {
        Vec::new()
    }

    /// GLOBS as the setting holds them: a glob with no `/` matches a file or folder name at any depth, one starting
    /// with `/` an absolute path, any other a path's tail; `*` is any run within a name, `**` any run of names.
    pub fn new(globs: &[String]) -> villa::Result<Exempt> {
        Ok(Exempt {
            globs: globs.to_vec(),
        })
    }

    pub fn matches(&self, _path: &Path) -> bool {
        false
    }

    pub fn globs(&self) -> &[String] {
        &self.globs
    }
}

/// What the hook knows when it judges a command.
#[derive(Clone, Debug, Default)]
pub struct Context {
    /// The home `~` stands for.
    pub home: PathBuf,
    /// The roots the hub serves and their git worktrees, each with its MCP server.
    pub served: Vec<Served>,
    pub exempt: Exempt,
    /// How the agent names an MCP tool: `claude` (`mcp__S__T`) or `opencode` (`S_T`).
    pub kind: String,
}

/// The hook's verdict on one command.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Verdict {
    /// `allow`, `allow-literal`, `allow-unknown`, `allow-unparsed`, or a refusal: `deny-def`, `deny-body`,
    /// `deny-regex`, `deny-headings`, `deny-pipe`, `deny-read`, `deny-edit`, `deny-heredoc`.
    pub rule: String,
    /// The names a definition lookup asked for.
    pub names: Vec<String>,
    /// The files it was about.
    pub paths: Vec<PathBuf>,
}

impl Verdict {
    pub fn denies(&self) -> bool {
        self.rule.starts_with("deny")
    }
}

/// The MCP servers of PROJECT and the ROOTS the hub serves: the project's own folder is `drgnx-search`; a root inside
/// it is `drgnx-code`, or `drgnx-code-NAME` (its folder's name) when there are several; a root outside it is none of
/// this project's.
pub fn served(_project: &Path, _roots: &[PathBuf]) -> Vec<Served> {
    Vec::new()
}

/// The git worktrees of ROOT (read from its common git folder; none for a folder that is no repository).
pub fn worktrees_of(_root: &Path) -> Vec<PathBuf> {
    Vec::new()
}

/// The verdict on CMD run in CWD.
pub fn judge(_cmd: &str, _cwd: &Path, _cx: &Context) -> Verdict {
    Verdict {
        rule: "allow".into(),
        ..Verdict::default()
    }
}

/// The refusal's text: what to call instead. Empty for an allow.
pub fn message(_v: &Verdict, _cx: &Context) -> String {
    String::new()
}

/// The hook's answer to INPUT (the agent's hook JSON: `tool_input.command`, `cwd`): the verdict and what to print
/// (Claude Code's `hookSpecificOutput` deny, none for an allow).
pub fn decide(_input: &serde_json::Value, _cx: &Context) -> (Verdict, Option<String>) {
    (
        Verdict {
            rule: "allow".into(),
            ..Verdict::default()
        },
        None,
    )
}
