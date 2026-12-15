//! The `code` tool: the questions about the project's code, one tool with an `op` (`search`, `symbols`, `outline`, …) and
//! its `args`. The ops are the search tools of `kvedja::mcp`; the hub answers them ([`super::Hub::code`]) for the folder the
//! caller works in, so the caller names no root and cannot ask about another project. Every op is a read, in every tier.

use mimir::{ArgsError, BoxFuture, Tool, ToolResult};
use serde_json::{Value, json};

use super::{Ctx, Identity};

/// The ops of `code`, in the order the schema lists them. `kvedja::mcp::CODE_OPS` names the search tool of each (a test in
/// `ratatoskr` keeps the two lists equal).
pub const OPS: [&str; 15] = [
    "search", "files", "symbols", "outline", "read", "map", "usages", "commits", "commit", "index",
    "status", "why", "at", "bases", "searches",
];

/// What the tool says about itself (a deferred-tool search matches it, and an agent reads it first): each op with its main
/// arguments, then the rules of use.
const DESCRIPTION: &str = "Ask the search index about this project's code, docs, notes and plans: it answers what grep, find, sed and \
reading whole files answer, with line ranges, in one call. Call it as {op, args}. Ops:
- search: query (a question, a name or an exact string), mode (auto, text, regex, name, pattern, meaning), scope (code, tests, docs, all, history), path (a file, folder or glob), include/exclude globs, k. Exact hits come first, then ranked ones.
- files: query (words of a file name): files ranked by name.
- symbols: name or names, match (exact, prefix, contains, regex), kind, path, scope: where a definition is, with its signature.
- outline: path: a file's definitions (or a doc's headings, a TOML file's tables and keys) with line ranges.
- read: path with lines \"A-B\", or symbol, or handle (every hit ends with its handle): the text of a range.
- map: budget, focus: the most-used definitions of the project.
- usages: name: every use of a name, with its line.
- commits: the project's history, by symbol, path or text.
- commit: one commit, by sha.
- index: every project's index state.
- status: this project's index state (worktree).
- why: path: why a file is or is not indexed (git ignores it, a rule, a secret).
- at: file, line: the definition around a line.
- bases: the branches for git_scope.
- searches: the searches you ran or saved.
Rules: pass `worktree` (absolute path) when you work in a git worktree. Use `search` for an exact string and `usages` for a name before you grep. Get a range from `outline` or `symbols`, then Read that range with offset and limit; do not read a whole code file. Shell grep stays right for docs, git-ignored local files, counts and file lists.";

/// The `code` tool.
struct Code;

/// The folder a caller's questions are about: the folder it works in.
fn root_of(who: &Identity) -> Option<std::path::PathBuf> {
    match who {
        Identity::Session { home, .. } => Some(home.clone()),
        Identity::Outside { home, .. } => home.clone(),
        Identity::None => None,
    }
}

/// The key of a caller's seen ledger: an outside agent's bridge identity, a hub session's id as `session:SID`; none for no
/// identity.
fn session_of(who: &Identity) -> Option<String> {
    match who {
        Identity::Session { sid, .. } => Some(format!("session:{sid}")),
        Identity::Outside { id, .. } => Some(id.clone()),
        Identity::None => None,
    }
}

impl Tool<Ctx> for Code {
    fn name(&self) -> &str {
        "code"
    }

    fn description(&self) -> &str {
        DESCRIPTION
    }

    fn input_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "op": {"type": "string", "enum": OPS},
                "args": {"type": "object", "description": "the op's arguments, as the list in the description gives them; every op also takes `worktree` (the absolute path of the worktree you work in) and the ops that name a file take `path`; `tools op=help args={tool: \"code\", op: \"symbols\"}` shows one op's schema"}
            },
            "required": ["op"],
            "additionalProperties": false
        })
    }

    fn check(&self, args: &Value) -> Result<(), ArgsError> {
        parts(args).map(drop)
    }

    fn call<'a>(&'a self, ctx: &'a Ctx, args: Value) -> BoxFuture<'a, ToolResult> {
        Box::pin(async move {
            let (op, args) = match parts(&args) {
                Ok(p) => p,
                Err(e) => return ToolResult::Err(e.to_string()),
            };
            let Some(root) = root_of(&ctx.1) else {
                return ToolResult::Err(
                    "code is about the folder you work in, and this call has none".to_string(),
                );
            };
            ctx.0
                .hub()
                .code(root, session_of(&ctx.1), op.to_string(), args)
                .await
        })
    }
}

/// The op and the arguments of a call: the op is one of [`OPS`], `args` is an object (none: an empty one).
fn parts(call: &Value) -> Result<(&str, Value), ArgsError> {
    let err = |path: &str, message: String| ArgsError {
        path: path.to_string(),
        message,
    };
    let Some(obj) = call.as_object() else {
        return Err(err("arguments", "an object with an `op`".into()));
    };
    if let Some(k) = obj.keys().find(|k| *k != "op" && *k != "args") {
        return Err(err(k, "unknown key".into()));
    }
    let Some(op) = obj.get("op").and_then(Value::as_str) else {
        return Err(err("op", format!("one of {}", OPS.join(", "))));
    };
    if !OPS.contains(&op) {
        return Err(err("op", format!("one of {}", OPS.join(", "))));
    }
    match obj.get("args") {
        None | Some(Value::Null) => Ok((op, json!({}))),
        Some(a) if a.is_object() => Ok((op, a.clone())),
        Some(_) => Err(err("args", "an object".into())),
    }
}

/// The `code` tool, for the list of every caller.
pub fn tools() -> Vec<Box<dyn Tool<Ctx>>> {
    vec![Box::new(Code)]
}

#[cfg(test)]
mod tests;
