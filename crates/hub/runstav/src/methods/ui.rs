//! The agent API of the UI over the wire (docs/develop/ui.md, "The agent API"): an agent's `ui_call` tool reaches the
//! editor that owns the panes. The hub sends the `ui-call` event to the editor that shows the agent's session (the
//! connection that asked for its entries) and waits for that editor's `ui/answered`, as it does for `wheel-save`; with
//! no such editor, or no answer in time, the tool says so.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{Method, invalid, method};
use crate::types::JsonObject;
use crate::wire::Error;

/// The longest a command id or an error text may be.
const TEXT_MAX: usize = 512;
/// The most grants one call carries.
const GRANTS_MAX: usize = 256;

/// `ui-call` (event, hub to editor): agent AGENT calls the UI command COMMAND (`ui.panes`, `ui.read`, `ui.commands`,
/// `ui.run`, `ui.subscribe`, `ui.poll`, `ui.unsubscribe`) with ARGS, and may run the commands GRANTS names (ids, or
/// `family.*`). The editor answers with `ui/answered` and the same REQ.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UiCall {
    pub req: u64,
    pub agent: String,
    pub grants: Vec<String>,
    pub command: String,
    pub args: Value,
}

/// `ui/answered` (the editor): the answer to `ui-call` REQ. `ok` with a RESULT, or not with an ERROR.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Answered {
    pub req: u64,
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<JsonObject>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

fn check_answered(p: &Answered) -> Result<(), Error> {
    match (p.ok, &p.result, &p.error) {
        (true, Some(_), None) => Ok(()),
        (false, None, Some(e)) if !e.is_empty() && e.len() <= TEXT_MAX => Ok(()),
        (true, _, _) => Err(invalid(
            "result",
            "an answer that is ok has a result and no error",
        )),
        (false, _, _) => Err(invalid(
            "error",
            "an answer that is not ok has an error text and no result",
        )),
    }
}

/// Whether CALL is well formed: what the hub checks before it sends the event.
pub fn check_call(c: &UiCall) -> Result<(), Error> {
    if !c.command.starts_with("ui.") || c.command.len() > TEXT_MAX {
        return Err(invalid("command", "a UI command, such as `ui.panes`"));
    }
    if c.grants.len() > GRANTS_MAX || c.grants.iter().any(|g| g.len() > TEXT_MAX) {
        return Err(invalid(
            "grants",
            "at most 256 command ids of at most 512 bytes",
        ));
    }
    Ok(())
}

pub(crate) fn methods() -> Vec<Method> {
    vec![method!(
        "ui/answered", UiAnswered(Answered) -> bool,
        size: Small,
        classes: [User], writes: false, program: Never,
        doc: "the editor's answer to ui-call: the result of the agent's UI command, or its error (true when a tool was waiting for it)",
        check: check_answered,
    )]
}
