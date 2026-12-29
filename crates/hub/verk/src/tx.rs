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
        "Your overlay (one for all agents of a session: name your files in paths); commit writes what check saw. op: check, commit, discard, rebase, status."
    }

    fn input_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "op": {"type": "string", "enum": super::change::with_help(&OPS)},
                "args": {
                    "type": "object",
                    "description": "check, discard: paths; commit: token (of check), message, paths; rebase, status: none. All take worktree"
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
        super::change::check_of(args, "tx", &OPS)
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
