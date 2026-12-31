//! The methods of the text at a cursor from a model on this machine (docs/develop/hub.md, "AI text"). The user's
//! only: the hub builds the question from the saved file and the user's own unsaved text, never the caller.

use super::lsp::Taken;
use super::{Empty, method};
use crate::registry::Method;
use crate::types::AbsPath;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// The cursor that text is asked for: a line from 0 and a column in bytes of UTF-8.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TextParams {
    pub root: AbsPath,
    pub path: AbsPath,
    pub line: u32,
    pub column: u32,
    /// The caller's number of the question; the answer names it.
    pub seq: u64,
    /// The most tokens of a question.
    pub tokens: u32,
    /// The most tokens of the first question at a new place.
    pub first_tokens: u32,
    /// No engine of drgnx's own while the machine is on battery.
    #[serde(default)]
    pub stop_on_battery: bool,
}

/// The text for a cursor; none with `off`, which says why none is given.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
pub struct TextAnswer {
    pub seq: u64,
    #[schemars(length(max = 8192))]
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub off: Option<String>,
}

pub(crate) fn methods() -> Vec<Method> {
    vec![
        method!(
            "complete/text", CompleteText(TextParams) -> TextAnswer,
            size: Small,
            classes: [User], writes: false, program: Free,
            doc: "text at a cursor from a model on this machine; a newer question of the connection ends this one",
        ),
        method!(
            "complete/cancel", CompleteCancel(Empty) -> Taken,
            size: Small,
            classes: [User], writes: false, program: Free,
            doc: "the connection's question for text is of no use any more",
        ),
    ]
}
