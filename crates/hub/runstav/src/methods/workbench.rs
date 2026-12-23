//! The workbench's methods (`change/*`, `tx/*`; docs/guide/workbench.md): the user's door, from a terminal, to the overlay of
//! an agent session. The agent's own door is the tools `change` and `tx`, which ask the hub the same question
//! (`verk::Hub::workbench`); both end in `laekr::overlay::serve`.

use super::method;
use crate::registry::Method;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// One call of a workbench op for the overlay of one session.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkbenchParams {
    /// The folder the session works in (its git top level is the worktree of the overlay).
    pub root: String,
    /// The session's key (an outside agent's `ext:KIND:PID-HASH`, or `session:SID`): one overlay for each key and worktree.
    pub session: String,
    /// The op's arguments, as the tool takes them: `change edit` the `changes`, `change patch` the `patch`, `tx commit` the
    /// `token` and the `message`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub args: Option<Value>,
}

/// What a workbench op answered: the text the agent reads.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkbenchAnswer {
    pub text: String,
    /// True when the op was refused or failed: TEXT says why.
    pub refused: bool,
}

pub(crate) fn methods() -> Vec<Method> {
    vec![
        method!(
            "change/edit", ChangeEdit(WorkbenchParams) -> WorkbenchAnswer,
            size: Small,
            classes: [User], writes: false,
            doc: "changes by handle, path and lines, or a new file, into a session's overlay (the disk is not written); one outcome for each change",
        ),
        method!(
            "change/patch", ChangePatch(WorkbenchParams) -> WorkbenchAnswer,
            size: Small,
            classes: [User], writes: false,
            doc: "a patch with context and no line numbers, as changes in a session's overlay (the disk is not written)",
        ),
        method!(
            "tx/check", TxCheck(WorkbenchParams) -> WorkbenchAnswer,
            size: Small,
            classes: [User], writes: false,
            doc: "the problems of the changed lines of a session's overlay and the token that binds a commit to exactly these texts",
        ),
        method!(
            "tx/commit", TxCommit(WorkbenchParams) -> WorkbenchAnswer,
            size: Small,
            classes: [User], writes: false,
            doc: "write a session's overlay to the disk when the token is the one check gave and the disk is as the overlay was made on it",
        ),
        method!(
            "tx/discard", TxDiscard(WorkbenchParams) -> WorkbenchAnswer,
            size: Small,
            classes: [User], writes: false,
            doc: "end a session's overlay and drop its texts",
        ),
        method!(
            "tx/rebase", TxRebase(WorkbenchParams) -> WorkbenchAnswer,
            size: Small,
            classes: [User], writes: false,
            doc: "apply a session's overlay again on the disk's text now; a file that meets a change of the disk keeps its overlay text",
        ),
        method!(
            "tx/status", TxStatus(WorkbenchParams) -> WorkbenchAnswer,
            size: Small,
            classes: [User], writes: false,
            doc: "the state of a session's overlay and the files it changed",
        ),
    ]
}
