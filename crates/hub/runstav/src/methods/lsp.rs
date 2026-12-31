//! The language servers' methods (docs/develop/hub.md, "Language servers"): questions to the server of a file, and
//! which servers run. All of them are the user's. No method applies an edit, and none takes typed text: a question is
//! about the text that the hub already has. A line counts from 0 and a column is bytes of UTF-8. A change of a server's
//! state is a `bus/change` of the store `servers`, and what a server says about a file by itself one of the store
//! `diagnostics` (docs/develop/bus.md).

use super::{Empty, method};
use crate::registry::Method;
use crate::types::AbsPath;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// The file a question is about, in its worktree.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FileParams {
    pub root: AbsPath,
    pub path: AbsPath,
}

/// A place in a file.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PlaceParams {
    pub root: AbsPath,
    pub path: AbsPath,
    pub line: u32,
    pub column: u32,
}

/// `lsp/references`' params.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReferencesParams {
    pub root: AbsPath,
    pub path: AbsPath,
    pub line: u32,
    pub column: u32,
    /// The definition itself is one of the places.
    #[serde(default)]
    pub declaration: bool,
}

/// `lsp/resolve`'s params: the `resolve` of an item of `lsp/completion`.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ResolveParams {
    pub root: AbsPath,
    pub path: AbsPath,
    /// The server's item as it came: the hub passes it back and does not read it.
    #[schemars(schema_with = "an_object")]
    pub item: serde_json::Map<String, serde_json::Value>,
}

fn an_object(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
    schemars::json_schema!({"type": "object"})
}

/// `lsp/format`'s params.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FormatParams {
    pub root: AbsPath,
    pub path: AbsPath,
    pub tab_size: u32,
    pub spaces: bool,
}

/// `lsp/actions`' params: the actions for a range.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ActionsParams {
    pub root: AbsPath,
    pub path: AbsPath,
    pub line: u32,
    pub column: u32,
    pub end_line: u32,
    pub end_column: u32,
}

/// `lsp/rename`'s params. Without a `name`: whether the thing at the place can be renamed.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RenameParams {
    pub root: AbsPath,
    pub path: AbsPath,
    pub line: u32,
    pub column: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

/// A file that edits are for, and the mark of the text that the server read of it (`eitri::text_mark`).
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
pub struct FileVersion {
    pub path: String,
    pub mark: String,
}

/// `lsp/hold`'s params: an open file keeps its server from ending for no use.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HoldParams {
    pub root: AbsPath,
    pub path: AbsPath,
    pub on: bool,
}

/// `servers/start`'s and `servers/stop`'s params.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ServerParams {
    pub root: AbsPath,
    pub server: String,
}

/// A range of a file.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
pub struct Span {
    pub path: String,
    pub line: u64,
    pub column: u64,
    pub end_line: u64,
    pub end_column: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
pub struct Problem {
    #[serde(flatten)]
    pub place: Span,
    /// `error`, `warning`, `information` or `hint`.
    pub severity: String,
    pub message: String,
    pub source: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
pub struct TextEdit {
    #[serde(flatten)]
    pub place: Span,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
pub struct Item {
    pub label: String,
    pub detail: Option<String>,
    pub insert: String,
    /// What kind of thing it is, in words.
    #[serde(default)]
    pub kind: Option<String>,
    /// The text that the typed part is compared with, and the one that the rows are ordered by, when not the label.
    #[serde(default)]
    pub filter: Option<String>,
    #[serde(default)]
    pub sort: Option<String>,
    /// The server would mark this row.
    #[serde(default)]
    pub preselect: bool,
    #[serde(default)]
    pub deprecated: bool,
    /// What `insert` takes the place of; none: the word before the cursor.
    #[serde(default)]
    pub range: Option<Span>,
    /// What it changes besides (an import), all or none.
    #[serde(default)]
    #[schemars(length(max = 100_000))]
    pub edits: Vec<TextEdit>,
    #[serde(default)]
    pub doc: Option<String>,
    /// What `lsp/resolve` takes back.
    pub resolve: serde_json::Value,
    /// The places of a snippet in `insert`, in the order of Tab: stop 1, 2, ..., 0.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schemars(length(max = 257))]
    pub places: Vec<SnippetPlace>,
}

/// A place of a snippet: the characters `at..at + len` of the inserted text. Places of one stop get the same letters.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
pub struct SnippetPlace {
    pub stop: u32,
    pub at: u32,
    pub len: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[schemars(transform = crate::cap::lists_256)]
pub struct Action {
    pub title: String,
    pub kind: Option<String>,
    /// All the edits of the action, never a part of them.
    #[schemars(length(max = 100_000))]
    pub edits: Vec<TextEdit>,
    /// Why it has no edits: it is not to be applied.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refused: Option<String>,
}

/// The answer of a question. It has the field of what was asked; a list ends at 256 entries, and then `cut` is true.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[schemars(transform = crate::cap::lists_256)]
pub struct LspAnswer {
    pub server: String,
    /// The number of the view that the answer is over.
    pub view: u64,
    /// Files that are gone from the disk, which the server cannot be told.
    #[serde(default)]
    pub not_seen: Vec<String>,
    #[serde(default)]
    pub cut: bool,
    /// Of a completion: the client asks again when more is typed.
    #[serde(default)]
    pub incomplete: bool,
    #[serde(default)]
    pub places: Vec<Span>,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub items: Vec<Item>,
    #[serde(default)]
    pub signatures: Vec<String>,
    #[serde(default)]
    pub signature: Option<u64>,
    #[serde(default)]
    pub parameter: Option<u64>,
    /// The words of the active parameter of the active signature.
    #[serde(default)]
    pub argument: Option<String>,
    #[serde(default)]
    pub problems: Vec<Problem>,
    /// Of the problems: the server sends them by itself and has not yet said those of this text, so `problems` says
    /// nothing.
    #[serde(default)]
    pub pending: bool,
    #[serde(default)]
    #[schemars(length(max = 100_000))]
    pub edits: Vec<TextEdit>,
    #[serde(default)]
    pub actions: Vec<Action>,
    /// Of a rename: each file of `edits` as the server read it. One that changed since then takes no edit of any.
    #[serde(default)]
    #[schemars(length(max = 100_000))]
    pub versions: Vec<FileVersion>,
}

/// A server that was asked for.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
pub struct RunningServer {
    pub root: String,
    pub server: String,
    pub state: String,
    /// Why it is in this state, where there is a reason.
    pub why: Option<String>,
}

/// A server that a pack names.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[schemars(transform = crate::cap::lists_256)]
pub struct KnownServer {
    pub server: String,
    pub pack: String,
    pub languages: Vec<String>,
    pub on: bool,
    pub command: Vec<String>,
    /// MiB.
    pub need: u64,
    pub limit: u64,
    pub fits: bool,
    /// What it can run of the project, as its pack says it.
    pub project_code: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
pub struct MachineMemory {
    pub total: u64,
    pub free: u64,
}

/// `servers/list`'s answer.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[schemars(transform = crate::cap::lists_256)]
pub struct ServerList {
    /// `servers.here`: servers may run on this machine.
    pub here: bool,
    /// The kernel holds each server at its limit.
    pub hard_limit: bool,
    pub memory: MachineMemory,
    pub running: Vec<RunningServer>,
    pub servers: Vec<KnownServer>,
}

/// The answer of a call that has no more to say than that it was taken.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
pub struct Taken {
    pub taken: bool,
}

pub(crate) fn methods() -> Vec<Method> {
    vec![
        method!(
            "lsp/definition", LspDefinition(PlaceParams) -> LspAnswer,
            size: Small,
            classes: [User], writes: false, program: Free,
            doc: "where the thing at a place is defined, as the file's language server says it",
        ),
        method!(
            "lsp/references", LspReferences(ReferencesParams) -> LspAnswer,
            size: Small,
            classes: [User], writes: false, program: Free,
            doc: "the uses of the thing at a place",
        ),
        method!(
            "lsp/hover", LspHover(PlaceParams) -> LspAnswer,
            size: Small,
            classes: [User], writes: false, program: Free,
            doc: "the type and the documentation of the thing at a place",
        ),
        method!(
            "lsp/completion", LspCompletion(PlaceParams) -> LspAnswer,
            size: Small,
            classes: [User], writes: false, program: Free,
            doc: "what can be written at a place",
        ),
        method!(
            "lsp/resolve", LspResolve(ResolveParams) -> LspAnswer,
            size: Small,
            classes: [User], writes: false, program: Free,
            doc: "all of one item of lsp/completion",
        ),
        method!(
            "lsp/signature", LspSignature(PlaceParams) -> LspAnswer,
            size: Small,
            classes: [User], writes: false, program: Free,
            doc: "the signatures of the call at a place",
        ),
        method!(
            "lsp/diagnostics", LspDiagnostics(FileParams) -> LspAnswer,
            size: Small,
            classes: [User], writes: false, program: Free,
            doc: "the problems that the server sees in a file",
        ),
        method!(
            "lsp/format", LspFormat(FormatParams) -> LspAnswer,
            size: Small,
            classes: [User], writes: false, program: Free,
            doc: "the edits that would format a file; nothing is written",
        ),
        method!(
            "lsp/actions", LspActions(ActionsParams) -> LspAnswer,
            size: Small,
            classes: [User], writes: false, program: Free,
            doc: "the server's actions for a range, each with its edits; nothing is written",
        ),
        method!(
            "lsp/rename", LspRename(RenameParams) -> LspAnswer,
            size: Small,
            classes: [User], writes: false, program: Free,
            doc: "the edits that would rename the thing at a place in every file, or none of them; nothing is written",
        ),
        method!(
            "lsp/hold", LspHold(HoldParams) -> Taken,
            size: Small,
            classes: [User], writes: false, program: Free,
            doc: "an open file holds its server, or lets it go",
        ),
        method!(
            "servers/list", ServersList(Empty) -> ServerList,
            size: Small,
            classes: [User], writes: false, program: Free,
            doc: "the language servers: which run, and what each that a pack names needs",
        ),
        method!(
            "servers/start", ServersStart(ServerParams) -> Taken,
            size: Small,
            classes: [User], writes: false, program: Asks,
            doc: "start a language server of a worktree, also after a stop or its crashes",
        ),
        method!(
            "servers/stop", ServersStop(ServerParams) -> Taken,
            size: Small,
            classes: [User], writes: false, program: Never,
            doc: "stop a language server of a worktree; no question starts it again",
        ),
    ]
}
