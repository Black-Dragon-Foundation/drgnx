//! The `code` tool: the questions about the project's code, one tool with an `op` (`search`, `symbols`, `outline`, …) and
//! its `args`. The ops are the search tools of `kvedja::mcp`; the hub answers them ([`super::Hub::code`]) for the folder the
//! caller works in, so the caller names no root and cannot ask about another project. Every op is a read, in every tier.

use mimir::Fail;
use std::path::PathBuf;

use mimir::{ArgsError, BoxFuture, Tool, ToolResult};
use serde_json::{Value, json};

use super::surface::HELP;
use super::table::Writes;
use super::{Ctx, Identity, help};

/// The ops of `code`, in the order the schema lists them. `kvedja::mcp::CODE_OPS` names the search tool of each (a test in
/// `ratatoskr` keeps the two lists equal).
pub const OPS: [&str; 15] = [
    "search", "files", "symbols", "outline", "read", "map", "usages", "commits", "commit", "index",
    "status", "why", "at", "bases", "searches",
];

/// What the tool says about itself (a deferred-tool search matches it, and an agent reads it first): each op with its main
/// arguments, then the rules of use.
const DESCRIPTION: &str = "Search this project's code, docs and plans from its index, instead of grep, find or reading whole files. {op, args}:
- search: query, mode (text, regex, name, pattern), scope, path, limit; exact matches first, then code and a few [docs]; several words: any, answer (files, count)
- files: query (a file name's words)
- symbols: name or names, match, kind, path: where it is defined
- outline: path: a file's definitions or headings, with lines; members, within
- read: path and lines \"A-B\", or symbol, or handle; large ranges are folded unless full
- map: the project's main definitions
- usages: name: every use
- commits: history by symbol, path or text
- commit: one commit
- index: every project's index state
- status: this project's
- why: path: why a file is or is not indexed
- at: file, line: the definition there
- bases: branches for git_scope
- searches: your saved searches
Pass `worktree` (absolute path) in args when you work in a worktree. Rows carry handles only with handles. Use search before grep (any + answer for grep -l and -c); Read only the range outline or symbols gives. Grep stays right for docs and git-ignored files.";

/// The `code` tool.
struct Code;

/// The folder a caller's questions are about: the folder it works in.
pub(super) fn root_of(who: &Identity) -> Option<std::path::PathBuf> {
    match who {
        Identity::Session { home, .. } => Some(home.clone()),
        Identity::Outside { home, .. } => home.clone(),
        Identity::None => None,
    }
}

/// The key of a caller's seen ledger: an outside agent's bridge identity, a hub session's id as `session:SID`; none for no
/// identity.
pub(super) fn session_of(who: &Identity) -> Option<String> {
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
                "op": {"type": "string", "enum": super::change::with_help(&OPS)},
                "args": {"type": "object", "description": "the op's arguments (the list gives the main ones); every op takes `worktree`, an absolute path; `path` names a file, folder or glob"}
            },
            "required": ["op"],
            "additionalProperties": false
        })
    }

    fn always_load(&self) -> bool {
        true
    }

    fn check(&self, args: &Value) -> Result<(), ArgsError> {
        let (op, args) = parts(args)?;
        if op == HELP {
            help::asked(&args, &OPS)?;
        }
        Ok(())
    }

    fn call<'a>(&'a self, ctx: &'a Ctx, args: Value) -> BoxFuture<'a, ToolResult> {
        Box::pin(async move {
            let (op, args) = match parts(&args) {
                Ok(p) => p,
                Err(e) => return ToolResult::Err(e.into()),
            };
            if op == HELP {
                let only = match help::asked(&args, &OPS) {
                    Ok(only) => only,
                    Err(e) => return ToolResult::Err(e.into()),
                };
                let mut lines = vec!["code: {op, args}; `*` marks a required argument.".to_owned()];
                let asked = OPS.iter().filter(|op| only.is_none_or(|n| n == **op));
                lines.extend(asked.filter_map(|op| {
                    let schema = ctx.0.hub().code_help(op)?;
                    Some(help::line(op, Writes::None, &schema))
                }));
                return ToolResult::Ok {
                    text: lines.join("\n"),
                    structured: None,
                };
            }
            let Some(root) = root_of(&ctx.1) else {
                return ToolResult::Err(Fail::refused(
                    "code is about the folder you work in, and this call has none",
                ));
            };
            let file = read_of(op, &args, &root);
            let session = session_of(&ctx.1);
            let answer = ctx
                .0
                .hub()
                .code(root, session.clone(), op.to_string(), args)
                .await;
            with_memories(ctx, answer, file, session).await
        })
    }
}

/// The file that OP with ARGS reads in the folder ROOT (the call's `worktree`, when it names one); None for an op that
/// reads no one file.
fn read_of(op: &str, args: &Value, root: &std::path::Path) -> Option<PathBuf> {
    if !matches!(op, "read" | "outline") {
        return None;
    }
    let path = args.get("path").and_then(Value::as_str)?;
    let base = args
        .get("worktree")
        .and_then(Value::as_str)
        .map_or(root, std::path::Path::new);
    Some(base.join(path))
}

/// ANSWER with a line for each memory that is about FILE and that SESSION was not sent yet: the hub tells which
/// ([`Hub::read_memories`]). An answer that failed stays as it is.
async fn with_memories(
    ctx: &Ctx,
    answer: ToolResult,
    file: Option<PathBuf>,
    session: Option<String>,
) -> ToolResult {
    let Some(file) = file else {
        return answer;
    };
    let ToolResult::Ok {
        mut text,
        structured,
    } = answer
    else {
        return answer;
    };
    for line in ctx.0.hub().read_memories(file, session).await {
        text.push('\n');
        text.push_str(&line);
    }
    ToolResult::Ok { text, structured }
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
        return Err(err(k, "unknown key: a call is {op, args}".into()));
    }
    let Some(op) = obj.get("op").and_then(Value::as_str) else {
        return Err(err("op", format!("one of {}", OPS.join(", "))));
    };
    if op != HELP && !OPS.contains(&op) {
        return Err(err("op", format!("one of {}, {HELP}", OPS.join(", "))));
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
