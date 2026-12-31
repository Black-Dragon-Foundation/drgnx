//! The workbench's methods (`change/*`, `tx/*`; docs/guide/workbench.md): the user's door, from a terminal, to the overlay of
//! an agent session. The agent's own door is the tools `change` and `tx`, which ask the hub the same question
//! (`verk::Hub::workbench`); both end in `laekr::overlay::serve`.

use super::method;
use crate::registry::Method;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// One call of a workbench op for the overlay of one session.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkbenchParams {
    /// The folder the session works in (its git top level is the worktree of the overlay).
    pub root: String,
    /// The session's key (an outside agent's `ext:KIND:PID-HASH`, or `session:SID`): one overlay for each key and worktree.
    pub session: String,
    /// `change/edit`: the changes, in order.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub changes: Option<Vec<ChangeSpec>>,
    /// `change/patch`: the patch, in the form of git or with `*** Update File: PATH`; its context lines find the place.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub patch: Option<String>,
    /// `change/replace`: the places, each a handle, `PATH:LINE@HASH` or `PATH:all` (the editor also: `PATH:LINE`,
    /// `PATH:A-B`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handles: Option<Vec<String>>,
    /// `change/replace`: the literal text to find.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub old: Option<String>,
    /// `change/replace`: the text for `old`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub new: Option<String>,
    /// `change/replace`: only where `old` is not a part of a longer name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub word: Option<bool>,
    /// `change/replace`: the structural pattern, with `$A` holes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pattern: Option<String>,
    /// `change/replace`: what each match of `pattern` becomes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rewrite: Option<String>,
    /// `change/replace`: change the places that match when others do not.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub partial: Option<bool>,
    /// `change/replace`: answer each changed line before and after, in place of the count of each file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub show: Option<bool>,
    /// `change/rename`, `signature` and `move`: the place of the definition (`PATH:LINE@HASH` or its handle; the editor
    /// also: `PATH:LINE`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub def: Option<String>,
    /// `change/rename`: the new name; `change/move`: the file that takes the item.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<String>,
    /// `change/rename`: the places of the unproven uses that are uses.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub include: Option<Vec<String>>,
    /// `change/rename`: the places of the unproven uses that are not.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skip: Option<Vec<String>>,
    /// `change/signature`: the edits of the parameters, in order (`add`, `remove` or `move`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edits: Option<Vec<ParamChange>>,
    /// `change/imports`: the imports to add.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub add: Option<Vec<ImportSpec>>,
    /// `change/imports`: the imports to remove.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remove: Option<Vec<ImportSpec>>,
    /// `change/imports`: remove the unused imports of the changed files.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prune: Option<bool>,
    /// `tx/commit`: the token that `tx/check` gave. A `change` with `commit` takes the token of a refusal, to write its
    /// correction.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
    /// `tx/commit` and a `change` with `commit`: the message of the git commit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    /// `change/*`: check and write what this call changed, in one step.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<bool>,
    /// `tx/check`, `tx/discard`: the files of the overlay that the call is about (all of them without it). `tx/commit`
    /// writes the files of its token; when this is given there it names the same files.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paths: Option<Vec<String>>,
}

/// The arguments of one op of the tools `change` and `tx`: keys of [`WorkbenchParams`], and `worktree`.
#[derive(Clone, Copy, Debug)]
pub struct OpArgs {
    pub tool: &'static str,
    pub op: &'static str,
    pub required: &'static [&'static str],
    pub optional: &'static [&'static str],
}

const fn takes(
    tool: &'static str,
    op: &'static str,
    required: &'static [&'static str],
    optional: &'static [&'static str],
) -> OpArgs {
    OpArgs {
        tool,
        op,
        required,
        optional,
    }
}

/// What each op takes: the one list for `op=help` and for the refusal of a key that the op does not take.
pub const OP_ARGS: &[OpArgs] = &[
    // `changes`, or the keys of ONE change beside the others (a flat edit), which writes at once
    takes(
        "change",
        "edit",
        &[],
        &[
            "changes", "at", "path", "handle", "from", "to", "old", "after", "lines", "create",
            "new", "edits", "commit", "message", "token",
        ],
    ),
    takes("change", "patch", &["patch"], &WRITE),
    takes(
        "change",
        "replace",
        &["handles"],
        &[
            "old", "new", "word", "pattern", "rewrite", "partial", "show", "commit", "message",
            "token",
        ],
    ),
    takes(
        "change",
        "rename",
        &["def", "to"],
        &["include", "skip", "commit", "message", "token"],
    ),
    takes(
        "change",
        "imports",
        &[],
        &["add", "remove", "prune", "commit", "message", "token"],
    ),
    takes(
        "change",
        "signature",
        &["def", "edits"],
        &["include", "skip", "commit", "message", "token"],
    ),
    takes(
        "change",
        "move",
        &["def", "to"],
        &["include", "skip", "commit", "message", "token"],
    ),
    takes("tx", "check", &[], &["paths"]),
    takes("tx", "commit", &["token"], &["message", "paths"]),
    takes("tx", "discard", &[], &["paths"]),
    takes("tx", "rebase", &[], &[]),
    takes("tx", "status", &[], &[]),
];

/// What every `change` op takes to write what it changed.
const WRITE: [&str; 3] = ["commit", "message", "token"];

/// The argument every op takes besides its own.
const WORKTREE: &str = "worktree";

impl OpArgs {
    /// The row of the op OP of the tool TOOL.
    pub fn of(tool: &str, op: &str) -> Option<&'static OpArgs> {
        OP_ARGS.iter().find(|a| a.tool == tool && a.op == op)
    }

    /// Every key the op takes, the required ones first.
    pub fn keys(&self) -> impl Iterator<Item = &'static str> {
        self.required
            .iter()
            .chain(self.optional)
            .copied()
            .chain([WORKTREE])
    }

    /// The schema of the op's arguments, its properties the ones of [`WorkbenchParams`].
    pub fn schema(&self) -> serde_json::Value {
        let all = schemars::schema_for!(WorkbenchParams).to_value();
        let properties: serde_json::Map<String, serde_json::Value> = self
            .keys()
            .map(|key| {
                let property = match all["properties"].get(key) {
                    Some(p) => p.clone(),
                    None => serde_json::json!({"type": "string"}),
                };
                (key.to_owned(), property)
            })
            .collect();
        serde_json::json!({
            "type": "object",
            "properties": properties,
            "required": self.required,
            "$defs": all["$defs"],
        })
    }
}

/// One change of `change/edit`: it names exactly one place (`handle`, alone or with `lines` or `after`; or `path` with
/// `lines`, `after` or `create`). An agent's place must carry a proof: `path` with `lines`, or with `after` above 0,
/// is the editor's only.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ChangeSpec {
    /// A handle that a `code` answer gave (it names its own path).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handle: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// `START-END`: the lines to replace, in the file's line numbers; with `handle`, a part of its range.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lines: Option<String>,
    /// Insert after this line (0: at the top).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after: Option<u32>,
    /// A new file at `path`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub create: Option<bool>,
    /// The new text.
    pub new: String,
}

/// One edit of a parameter list, for `change/signature`. Positions count from 0 and leave out `self`.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "lowercase")]
pub enum ParamChange {
    /// A new parameter `decl` (`name: Type`) at `at`; every call gets `value` there.
    Add {
        at: u32,
        decl: String,
        value: String,
    },
    Remove {
        at: u32,
    },
    Move {
        from: u32,
        to: u32,
    },
}

/// One import of one file, for `change/imports`.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ImportSpec {
    pub path: String,
    /// The path as written after `use`: `a::b::C`, `a::b::C as D`.
    pub item: String,
}

/// What a workbench op answered: the text the agent reads.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkbenchAnswer {
    pub text: String,
    /// True when the op was refused or failed: TEXT says why.
    pub refused: bool,
}

/// The question of an outside agent's edit hook: is this file in an overlay of this agent?
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HoldsParams {
    /// The file, absolute.
    pub path: String,
    /// The agent's kind (`claude`, `codex`).
    pub kind: String,
    /// The hook's parent processes: the agent's own process is one of them.
    pub pids: Vec<u32>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HoldsAnswer {
    pub held: bool,
}

/// The call that a hook's refusal names (`agents/can-answer`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum AnswerOp {
    Read,
    Symbols,
    Usages,
    Outline,
    Search,
    /// `change` and then `tx commit`.
    Edit,
}

/// The question of an outside agent's hook before it refuses: does the call that the refusal names answer this agent now?
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CanAnswerParams {
    /// The agent's kind (`claude`).
    pub kind: String,
    /// The hook's parent processes: the agent's own process is one of them.
    pub pids: Vec<u32>,
    pub op: AnswerOp,
    /// The files and folders the refusal is about, absolute.
    pub paths: Vec<String>,
    /// The names a definition or use lookup asks for.
    #[serde(default)]
    pub names: Vec<String>,
    /// The hook's session, whose late mark the hub takes off when this answer is ready.
    #[serde(default)]
    pub session: String,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CanAnswer {
    pub answers: bool,
    /// Why not.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// The `worktree` the call passes; none for the checkout the agent's server works in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree: Option<String>,
    /// The paths, relative to that checkout.
    #[serde(default)]
    #[schemars(length(max = 256))]
    pub paths: Vec<String>,
}

pub(crate) fn methods() -> Vec<Method> {
    vec![
        method!(
            "agents/can-answer", AgentsCanAnswer(CanAnswerParams) -> CanAnswer,
            size: Small,
            classes: [User], writes: false, program: Free,
            doc: "whether the call that a hook's refusal names answers this outside agent for these files now",
        ),
        method!(
            "tx/holds", TxHolds(HoldsParams) -> HoldsAnswer,
            size: Small,
            classes: [User], writes: false, program: Free,
            doc: "whether a file is in an overlay of one of these processes of an outside agent's kind",
        ),
        method!(
            "change/edit", ChangeEdit(WorkbenchParams) -> WorkbenchAnswer,
            size: Small,
            classes: [User], writes: false, program: AsAgent,
            doc: "changes by handle (all of it or a part), by path for the editor, or as a new file, into a session's overlay (the disk is not written); one outcome for each change",
        ),
        method!(
            "change/patch", ChangePatch(WorkbenchParams) -> WorkbenchAnswer,
            size: Small,
            classes: [User], writes: false, program: AsAgent,
            doc: "a patch with context and no line numbers, as changes in a session's overlay (the disk is not written)",
        ),
        method!(
            "change/replace", ChangeReplace(WorkbenchParams) -> WorkbenchAnswer,
            size: Small,
            classes: [User], writes: false, program: AsAgent,
            doc: "one matcher over a list of handles or places, into the overlay; answers the changed lines",
        ),
        method!(
            "change/rename", ChangeRename(WorkbenchParams) -> WorkbenchAnswer,
            size: Small,
            classes: [User], writes: false, program: AsAgent,
            doc: "rename a Rust definition and every proven use into the overlay; an unproven use refuses the call until it is included or skipped",
        ),
        method!(
            "change/imports", ChangeImports(WorkbenchParams) -> WorkbenchAnswer,
            size: Small,
            classes: [User], writes: false, program: AsAgent,
            doc: "add, remove and prune the `use` declarations of Rust files into the overlay; an import that may be a trait is never pruned",
        ),
        method!(
            "change/signature", ChangeSignature(WorkbenchParams) -> WorkbenchAnswer,
            size: Small,
            classes: [User], writes: false, program: AsAgent,
            doc: "add, remove and move the parameters of a Rust function and the arguments of every proven call, into the overlay",
        ),
        method!(
            "change/move", ChangeMove(WorkbenchParams) -> WorkbenchAnswer,
            size: Small,
            classes: [User], writes: false, program: AsAgent,
            doc: "move a top-level Rust item to another file of its crate, with its imports and its proven uses, into the overlay",
        ),
        method!(
            "tx/check", TxCheck(WorkbenchParams) -> WorkbenchAnswer,
            size: Small,
            classes: [User], writes: false, program: AsAgent,
            doc: "the parse errors and other problems of a session's overlay (it runs no compiler) and the token that binds a commit to exactly these texts",
        ),
        method!(
            "tx/commit", TxCommit(WorkbenchParams) -> WorkbenchAnswer,
            size: Small,
            classes: [User], writes: false, program: AsAgent,
            doc: "write a session's overlay to the disk when the token is the one check gave and the disk is as the overlay was made on it",
        ),
        method!(
            "tx/discard", TxDiscard(WorkbenchParams) -> WorkbenchAnswer,
            size: Small,
            classes: [User], writes: false, program: AsAgent,
            doc: "end a session's overlay and drop its texts",
        ),
        method!(
            "tx/rebase", TxRebase(WorkbenchParams) -> WorkbenchAnswer,
            size: Small,
            classes: [User], writes: false, program: AsAgent,
            doc: "apply a session's overlay again on the disk's text now; a file that meets a change of the disk keeps its overlay text",
        ),
        method!(
            "tx/status", TxStatus(WorkbenchParams) -> WorkbenchAnswer,
            size: Small,
            classes: [User], writes: false, program: Free,
            doc: "the state of a session's overlay and the files it changed",
        ),
    ]
}
