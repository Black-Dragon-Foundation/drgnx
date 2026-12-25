//! The `change` tool (agent workbench spec §5.3, plan Task 10): changes to files, by handle, kept in the caller's overlay until
//! `tx commit`. One tool with an `op` (`edit`, `patch`, `replace`, `rename`, `imports`, `signature`, `move`) and its `args`;
//! the hub applies them to the overlay of the caller's session. The request has no field for the old text: the hash of a handle proves that the agent saw the lines.

use mimir::{ArgsError, BoxFuture, Tool, ToolResult};
use serde_json::{Value, json};

use super::Ctx;
use super::code::{root_of, session_of};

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
                "op": {"type": "string", "enum": OPS},
                "args": {
                    "type": "object",
                    "description": "every op: worktree (absolute), as in `code`. edit: changes (handle or path+lines/after/create, new). patch. replace: handles|glob:all, old,new,word|pattern,rewrite. rename/move: def (path:line), to (name/file), include, skip. imports: add,remove [{path,item}], prune. signature: def, edits [{add:{at,decl,value}}|{remove:{at}}|{move:{from,to}}]."
                }
            },
            "required": ["op"],
            "additionalProperties": false
        })
    }

    fn check(&self, args: &Value) -> Result<(), ArgsError> {
        parts_of(args, &OPS).map(drop)
    }

    fn call<'a>(&'a self, ctx: &'a Ctx, args: Value) -> BoxFuture<'a, ToolResult> {
        call_of(ctx, args, "change", &OPS)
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
        let (op, args) = match parts_of(&args, ops) {
            Ok((op, args)) => (op.to_owned(), args),
            Err(e) => return ToolResult::Err(e.to_string()),
        };
        // the role rule of the op that is called (a chat changes no file), before anything else
        let writes =
            super::table::op_row(tool, &op).map_or(super::table::Writes::None, |r| r.writes);
        if let Err(why) = super::guard::role_with(&ctx.0, &ctx.1, tool, writes).await {
            return ToolResult::Err(why);
        }
        let Some(root) = root_of(&ctx.1) else {
            return ToolResult::Err(format!(
                "{tool} is about the folder you work in, and this call has none"
            ));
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
        return Err(err(k, "unknown key".into()));
    }
    let Some(op) = obj.get("op").and_then(Value::as_str) else {
        return Err(err("op", format!("one of {}", ops.join(", "))));
    };
    if !ops.contains(&op) {
        return Err(err("op", format!("one of {}", ops.join(", "))));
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
