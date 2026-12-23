//! The `change` tool (agent workbench spec §5.3, plan Task 10): changes to files, by handle, kept in the caller's overlay until
//! `tx commit`. One tool with an `op` (`edit`, `patch`) and its `args`; the hub applies them to the overlay of the caller's
//! session. The request has no field for the old text: the hash of a handle proves that the agent saw the lines.

use mimir::{ArgsError, BoxFuture, Tool, ToolResult};
use serde_json::{Value, json};

use super::Ctx;

/// The ops of `change`, in the order the schema lists them.
pub const OPS: [&str; 2] = ["edit", "patch"];

/// The `change` tool.
struct Change;

impl Tool<Ctx> for Change {
    fn name(&self) -> &str {
        "change"
    }

    fn description(&self) -> &str {
        "Change files by handle; the changes wait in your overlay until tx commit. op: edit, patch."
    }

    fn input_schema(&self) -> Value {
        json!({})
    }

    fn check(&self, args: &Value) -> Result<(), ArgsError> {
        parts_of(args, &OPS).map(drop)
    }

    fn call<'a>(&'a self, _ctx: &'a Ctx, _args: Value) -> BoxFuture<'a, ToolResult> {
        Box::pin(async { ToolResult::Err("not made yet".into()) })
    }
}

/// The op and the arguments of a call of a tool whose ops are OPS: the op is one of them, `args` is an object (none: an empty
/// one), and no other key is there.
pub(super) fn parts_of<'a>(_call: &'a Value, _ops: &[&str]) -> Result<(&'a str, Value), ArgsError> {
    Err(ArgsError {
        path: String::new(),
        message: "not made yet".into(),
    })
}

/// The `change` tool, for the list of every caller.
pub fn tools() -> Vec<Box<dyn Tool<Ctx>>> {
    vec![Box::new(Change)]
}

#[cfg(test)]
mod tests;
