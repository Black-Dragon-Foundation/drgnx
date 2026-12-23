//! The `tx` tool (agent workbench spec §5.4, plan Tasks 11 and 12): what the caller's overlay is and how it becomes files.
//! One tool with an `op` (`check`, `commit`, `discard`, `rebase`, `status`) and its `args`; the hub answers for the overlay
//! of the caller's session.

use mimir::{ArgsError, BoxFuture, Tool, ToolResult};
use serde_json::{Value, json};

use super::Ctx;

/// The ops of `tx`, in the order the schema lists them.
pub const OPS: [&str; 5] = ["check", "commit", "discard", "rebase", "status"];

/// The `tx` tool.
struct Tx;

impl Tool<Ctx> for Tx {
    fn name(&self) -> &str {
        "tx"
    }

    fn description(&self) -> &str {
        "Your overlay: check it, commit what check saw, discard it, rebase it on the disk. op: check, commit, discard, rebase, status."
    }

    fn input_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "op": {"type": "string", "enum": OPS},
                "args": {
                    "type": "object",
                    "description": "commit: `token` (what check gave) and optional `message` (a git commit of the files)"
                }
            },
            "required": ["op"],
            "additionalProperties": false
        })
    }

    fn check(&self, args: &Value) -> Result<(), ArgsError> {
        super::change::parts_of(args, &OPS).map(drop)
    }

    fn call<'a>(&'a self, ctx: &'a Ctx, args: Value) -> BoxFuture<'a, ToolResult> {
        super::change::call_of(ctx, args, "tx", &OPS)
    }
}

/// The `tx` tool, for the list of every caller.
pub fn tools() -> Vec<Box<dyn Tool<Ctx>>> {
    vec![Box::new(Tx)]
}

#[cfg(test)]
mod tests;
