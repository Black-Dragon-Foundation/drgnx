//! The `change` tool (agent workbench spec §5.3, plan Task 10): changes to files, by handle, kept in the caller's overlay until
//! `tx commit`. One tool with an `op` (`edit`, `patch`, `replace`, `rename`, `imports`, `signature`, `move`) and its `args`;
//! the hub applies them to the overlay of the caller's session. The request has no field for the old text: the hash of a handle proves that the agent saw the lines.

use mimir::Fail;
use mimir::{ArgsError, BoxFuture, Tool, ToolResult};
use runstav::methods::workbench::OpArgs;
use serde_json::{Value, json};

use super::Ctx;
use super::code::{root_of, session_of};
use super::help;
use super::surface::HELP;

/// The ops of `change`, in the order the schema lists them.
pub const OPS: [&str; 7] = [
    "edit",
    "patch",
    "replace",
    "rename",
    "imports",
    "signature",
    "move",
];

/// The places of `change op=edit`, the one to use first.
const PLACES: &str = "A small change of a text that you know needs no read: {path, old, new}, where old stands once in \
the whole file and has at most 40 lines. For all else read first. A change of edit: {at, from, to, new}, where at is PATH@A-B PROOF (the file and the last line of a \
code op=read) and from and to are the first and last line of the place, whole; also {at, old, new} (a text that stands \
once in the range), {at, after, new} (a line, or its number), {at, lines: \"A-B\", new}, {at, new} (all of it), and \
{at, edits: [...]} for several places. {path, after: 0, new} and {path, create: true, new} need no read; a handle (H:…) \
of a search, symbols, outline or usages answer stands for at. path:line and {path, lines} have no hash and are refused. \
One change needs no list: give its keys as the args, {at, old, new}; it is checked and written at once (commit: false \
keeps it in the overlay). Several go in `changes`: [{...}, {...}].";

/// The forms of the string arguments, and what a tool's ops do where the name does not say it: (tool, ops, one line).
const FORMS: &[(&str, &[&str], &str)] = &[
    ("change", &["edit"], PLACES),
    (
        "change",
        &OPS,
        "commit: true checks and writes what this call changed, in this one call (message: a git commit too). It writes \
         nothing where the check finds a new problem or your overlay already held a change of one of the files; to \
         correct a refused one, send the correction with commit: true and the token of the refusal.",
    ),
    (
        "change",
        &["replace"],
        "handles: a handle of a code answer (H:src/a.rs:3-9@…), path:line@hash (src/a.rs:12@1a2b3c) or path:all (every \
         match in the file). The answer counts the matches of each file; show: true lists the changed lines.",
    ),
    (
        "change",
        &["rename", "signature", "move"],
        "def: the handle that code op=symbols or op=outline gave for the definition (H:src/a.rs#name:12-30@…), or \
         path:line@hash of the line with its name (src/a.rs:12@1a2b3c); a handle of op=search is taken when its lines \
         hold one definition and its #name, if it has one, is that definition. include, skip: path:line@hash, as a \
         refusal lists them.",
    ),
    (
        "change",
        &["rename"],
        "to of rename: the new name (`assist`).",
    ),
    (
        "change",
        &["move"],
        "to of move: the file that takes the item (src/b.rs).",
    ),
    (
        "change",
        &["imports"],
        "add, remove: [{path: the file, item: what follows `use`}], as {\"path\":\"src/a.rs\",\"item\":\"crate::b::C\"}.",
    ),
    (
        "tx",
        &["check"],
        "check looks at the overlay only (the parse, the names, and the commands of workbench.format-command and \
         workbench.file-rules-command) and runs no build and no test.",
    ),
];

/// The ops of a workbench tool's schema: its own, and `help`.
pub(super) fn with_help<'a>(ops: &[&'a str]) -> Vec<&'a str> {
    ops.iter().copied().chain([HELP]).collect()
}

/// The `change` tool.
struct Change;

impl Tool<Ctx> for Change {
    fn name(&self) -> &str {
        "change"
    }

    fn description(&self) -> &str {
        "Change files in your overlay: edit, patch, replace, rename, imports, signature, move."
    }

    fn input_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "op": {"type": "string", "enum": with_help(&OPS)},
                "args": {
                    "type": "object",
                    "description": "changes|patch|handles|def|add; commit writes"
                }
            },
            "required": ["op"],
            "additionalProperties": false
        })
    }

    fn always_load(&self) -> bool {
        true
    }

    fn check(&self, args: &Value) -> Result<(), ArgsError> {
        check_of(args, "change", &OPS)
    }

    fn call<'a>(&'a self, ctx: &'a Ctx, args: Value) -> BoxFuture<'a, ToolResult> {
        call_of(ctx, args, "change", &OPS)
    }
}

/// The check of a call of the workbench tool TOOL: the op is one of OPS or `help`, and the op takes each key.
pub(super) fn check_of(call: &Value, tool: &str, ops: &[&str]) -> Result<(), ArgsError> {
    let (op, args) = parts_of(call, ops)?;
    if op == HELP {
        return help::asked(&args, ops).map(drop);
    }
    let own = OpArgs::of(tool, op);
    let keys: Vec<&str> = own.map(|a| a.keys().collect()).unwrap_or_default();
    let object = args.as_object();
    match object.and_then(|a| a.keys().find(|k| !keys.contains(&k.as_str()))) {
        None => Ok(()),
        Some(key) => Err(ArgsError {
            path: format!("args.{key}"),
            message: if keys.is_empty() {
                format!("unknown key: op={op} takes no args")
            } else {
                format!("unknown key: op={op} takes {}", keys.join(", "))
            },
        }),
    }
}

/// `op=help` of a workbench tool: each op with its arguments; ONLY names the one op that was asked about.
fn help_of(tool: &str, ops: &[&str], only: Option<&str>) -> ToolResult {
    let mut lines = vec![format!(
        "{tool}: {{op, args}}; `*` marks a required argument."
    )];
    // the forms of the strings, which the types of the schema cannot say: each once, for the ops that take it
    lines.extend(
        FORMS
            .iter()
            .filter(|(t, of, _)| {
                *t == tool
                    && ops
                        .iter()
                        .any(|op| only.is_none_or(|n| n == *op) && of.contains(op))
            })
            .map(|(.., words)| (*words).to_owned()),
    );
    lines.extend(
        ops.iter()
            .filter(|op| only.is_none_or(|n| n == **op))
            .filter_map(|op| {
                let writes =
                    super::table::op_row(tool, op).map_or(super::table::Writes::None, |r| r.writes);
                OpArgs::of(tool, op).map(|a| help::line(op, writes, &a.schema()))
            }),
    );
    ToolResult::Ok {
        text: lines.join("\n"),
        structured: None,
    }
}

/// The call of a workbench tool TOOL with the ops OPS: the hub answers for the caller's overlay.
pub(super) fn call_of<'a>(
    ctx: &'a Ctx,
    args: Value,
    tool: &'static str,
    ops: &'static [&'static str],
) -> BoxFuture<'a, ToolResult> {
    Box::pin(async move {
        if let Err(e) = check_of(&args, tool, ops) {
            return ToolResult::Err(e.into());
        }
        let (op, args) = match parts_of(&args, ops) {
            Ok((op, args)) => (op.to_owned(), args),
            Err(e) => return ToolResult::Err(e.into()),
        };
        if op == HELP {
            // `check_of` has judged the name
            return help_of(tool, ops, args["op"].as_str());
        }
        // the role rule of the op that is called (a chat changes no file), before anything else
        let writes =
            super::table::op_row(tool, &op).map_or(super::table::Writes::None, |r| r.writes);
        if let Err(why) = super::guard::role_with(&ctx.0, &ctx.1, tool, writes).await {
            return ToolResult::Err(why);
        }
        let Some(root) = root_of(&ctx.1) else {
            return ToolResult::Err(Fail::refused(format!(
                "{tool} is about the folder you work in, and this call has none"
            )));
        };
        ctx.0
            .hub()
            .workbench(root, session_of(&ctx.1), tool.to_owned(), op, args)
            .await
    })
}

/// The op and the arguments of a call of a tool whose ops are OPS: the op is one of them, `args` is an object (none: an empty
/// one), and no other key is there.
pub(super) fn parts_of<'a>(call: &'a Value, ops: &[&str]) -> Result<(&'a str, Value), ArgsError> {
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
        return Err(err("op", format!("one of {}", ops.join(", "))));
    };
    if op != HELP && !ops.contains(&op) {
        return Err(err("op", format!("one of {}, {HELP}", ops.join(", "))));
    }
    match obj.get("args") {
        None | Some(Value::Null) => Ok((op, json!({}))),
        Some(a) if a.is_object() => Ok((op, a.clone())),
        Some(_) => Err(err("args", "an object".into())),
    }
}

/// The `change` tool, for the list of every caller.
pub fn tools() -> Vec<Box<dyn Tool<Ctx>>> {
    vec![Box::new(Change)]
}

#[cfg(test)]
mod tests;
