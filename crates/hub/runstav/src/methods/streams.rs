//! The streams' methods (`streams/*`; docs/develop/streams.md, "On the wire"; the editing-model design §5): the editor's
//! and the tools' door to the hub's stream store. A change of a stream is no event of its own: the store publishes one
//! `bus/change` of store `streams` for each commit, and a client reads `streams/events` after the version it knows.
//!
//! - Every method that changes a stream takes `req`: a repeat of the same `(caller, req)` answers the first outcome and
//!   changes nothing.
//! - Ids on the wire: a stream, a document and a task are numbers; a writer is 32 hex digits; an event is `<writer>:<seq>`;
//!   a version is a list of event ids; an event's body is the hex of its `skra` record.

use super::method;
use crate::registry::Method;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use straumr::Cursor;

/// A request key, as `settings/record`'s `req`.
pub type Req = crate::types::Bounded<String, 256>;

/// A stream as the hub's store has it.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StreamView {
    pub id: u64,
    /// `open`, `merged` or `closed`.
    pub state: String,
    /// The stream a merged one went into.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub into: Option<u64>,
    /// Why a closed one ended: `task-done`, `task-dropped` or `user`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<u64>,
    /// The git branch of a trunk.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OpenParams {
    /// The project's folder.
    pub root: String,
    /// The git branch whose trunk the editor follows.
    pub branch: String,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Opened {
    pub trunk: u64,
    /// The stream an edit with no task goes to now (the trunk).
    pub current: u64,
    /// Where to follow the `streams` store on the bus from.
    pub cursor: Cursor,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForkParams {
    pub from: u64,
    pub task: u64,
    pub req: Req,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MergeParams {
    pub into: u64,
    pub from: u64,
    pub req: Req,
}

/// What a merge did.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct Merged {
    /// The stream that took the other's events, as it is now.
    pub into: StreamView,
    /// The `Conflict` events the merge wrote (empty for a repeat of a request).
    pub conflicts: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListParams {
    pub root: String,
    /// How many streams at most: 1 to [`STREAMS_MAX_LIMIT`]; [`STREAMS_DEFAULT_LIMIT`] when not given.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    /// The `next` of the page before; the same `root` must come with it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<PageCursor>,
}

/// How many rows the paged `streams/*` methods answer in a page when `limit` is not given.
pub const STREAMS_DEFAULT_LIMIT: u32 = 100;

/// The most that `limit` of the paged `streams/*` methods may ask for.
pub const STREAMS_MAX_LIMIT: u32 = 1000;

/// A page cursor (the `next` of a paged answer), apart from [`Cursor`], the bus position.
pub type PageCursor = crate::types::Cursor;

/// How many paths `streams/journal` takes, and so how many documents it answers.
pub const JOURNAL_PATHS_MAX: usize = 256;

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct Listed {
    /// A page of the streams, in the order the store has them.
    #[schemars(length(max = 1000))]
    pub streams: Vec<StreamView>,
    /// The `cursor` of the next page; missing at the end.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<PageCursor>,
    /// How many streams follow this page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remaining: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StreamRef {
    pub stream: u64,
}

/// `streams/status`: the stream, with a page of each of its lists.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StatusParams {
    pub stream: u64,
    /// How many rows of each list at most: 1 to [`STREAMS_MAX_LIMIT`]; [`STREAMS_DEFAULT_LIMIT`] when not given.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    /// The `next` of the page before; the same `stream` must come with it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<PageCursor>,
}

/// A conflict no `Resolve` event answers yet.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct ConflictRow {
    pub id: String,
    pub doc: u64,
    pub first_line: u64,
    pub end_line: u64,
    pub writers: Vec<String>,
    pub texts: Vec<String>,
}

/// A document the next merge judges by lines, and why.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CoarseRow {
    pub doc: u64,
    /// `above-setting` (the file is larger than `merge.coarse-above`) or `above-budget` (the merge's memory cannot hold it).
    pub why: String,
    /// The bytes the setting allows (`above-setting`), or the largest file the budget holds (`above-budget`).
    pub limit: u64,
}

/// One take of a stream (the events one commit added) and its cause.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TakeView {
    /// The place of the take's first event in the stream's list: the take's number.
    pub index: u64,
    /// The events the take added.
    pub count: u64,
    pub session: Option<String>,
    pub turn: Option<String>,
    pub step: Option<String>,
    pub decision: Option<String>,
    pub task: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct Status {
    pub stream: StreamView,
    /// The store's version this was read at.
    pub version: u64,
    /// A page of the writers that have events in the stream (their ids).
    #[schemars(length(max = 1000))]
    pub writers: Vec<String>,
    /// A page of the open conflicts.
    #[schemars(length(max = 1000))]
    pub conflicts: Vec<ConflictRow>,
    /// A page of the documents judged by lines.
    #[schemars(length(max = 1000))]
    pub coarse: Vec<CoarseRow>,
    /// A page of the stream's takes in order, each with its cause.
    #[schemars(length(max = 1000))]
    pub takes: Vec<TakeView>,
    /// For an agent: how many conflicts and documents judged by lines are left out, because the user's deny list keeps the
    /// document out. Missing when it is none, and for the user.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kept_out: Option<u64>,
    /// The `cursor` of the next page: each list goes on where it ended; missing at the end.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<PageCursor>,
    /// How many rows of the four lists follow this page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remaining: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EventsParams {
    pub stream: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub doc: Option<u64>,
    /// The version the client has (a list of event ids); empty for everything.
    #[serde(default)]
    pub from: Vec<String>,
    /// How many events at most: 1 to [`STREAMS_MAX_LIMIT`]; [`STREAMS_DEFAULT_LIMIT`] when not given. A page also ends
    /// early at half the reply budget.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    /// The `next` of the page before; the same `stream`, `doc` and `from` must come with it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<PageCursor>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct Events {
    /// A page of the events after `from`, each the hex of its `skra` record.
    #[schemars(length(max = 1000))]
    pub events: Vec<String>,
    /// The stream's version now. While `next` is there, the client has not read every event up to it: it goes on with
    /// `cursor` first, and takes this version only from the last page.
    pub version: Vec<String>,
    /// For an agent: how many events are left out, because the user's deny list keeps their document out. Missing when it is
    /// none, and for the user.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kept_out: Option<u64>,
    /// The `cursor` of the next page; missing at the end.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<PageCursor>,
    /// How many events follow this page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remaining: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TextParams {
    pub stream: u64,
    /// The path in the stream, relative to its root.
    pub path: String,
    /// The byte to start at (a place a page's `next_byte` named); 0 when not given. A start inside a character moves on
    /// to the next character.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_byte: Option<u64>,
    /// How many bytes of the text at most: [`TEXT_DEFAULT_BYTES`] when not given, never more than the reply budget. The
    /// read ends at a character.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_bytes: Option<u32>,
}

/// How many bytes of a document `streams/text` answers when `max_bytes` is not given.
pub const TEXT_DEFAULT_BYTES: u32 = 65536;

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct Text {
    /// The text (from `from_byte`, at most `max_bytes`), or none when no document is at the path.
    pub text: Option<String>,
    /// The stream's version the text is at: what an edit names as `seen`.
    pub version: Vec<String>,
    /// The document's size in bytes (the whole of it, not the part in `text`); missing when there is no document.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bytes: Option<u64>,
    /// The byte the next read starts at (`from_byte`); missing when `text` reaches the end.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_byte: Option<u64>,
}

/// What an undo takes back: the writer's last change, or these events.
#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UndoWhat {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<Vec<String>>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UndoParams {
    pub stream: u64,
    /// Whose events to undo is the caller's: the user's editor writer, or the agent session's own writer.
    #[serde(default)]
    pub scope: UndoWhat,
    pub req: Req,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Undone {
    /// The events the undo wrote.
    pub events: u32,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ResolveParams {
    pub stream: u64,
    pub conflict: String,
    /// The events whose text the resolution keeps.
    pub keep: Vec<String>,
    pub req: Req,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Resolved {
    pub event: String,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct JournalParams {
    pub root: String,
    /// Files (absolute, or relative to the root) whose document ids to answer: at most [`JOURNAL_PATHS_MAX`].
    #[serde(default)]
    #[schemars(length(max = 256))]
    pub paths: Vec<String>,
    /// How many `taken` rows at most: 1 to [`STREAMS_MAX_LIMIT`]; [`STREAMS_DEFAULT_LIMIT`] when not given.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    /// The `next` of the page before; the same `root` and `paths` must come with it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<PageCursor>,
}

/// The document id the editor gives one file (`skra::doc_id_of`).
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct JournalDoc {
    pub path: String,
    /// The document of the file: the stream's own when it has one (a tool made it), else the editor's id of the path.
    pub doc: u64,
    /// The ids of the document's text events now (the parents of the editor's next text event); none when the trunk has no
    /// document at the path, so the editor's first event is a create.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parents: Option<Vec<String>>,
}

/// How far the hub has read one document's journal.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Taken {
    pub doc: u64,
    pub segment: u32,
    pub offset: u64,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct Journal {
    /// The folder of the editor's journals for the project (the editor is its one writer).
    pub folder: String,
    /// A page of the documents whose journal the hub has read.
    #[schemars(length(max = 1000))]
    pub taken: Vec<Taken>,
    /// The `cursor` of the next page of `taken`; missing at the end.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<PageCursor>,
    /// How many `taken` rows follow this page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remaining: Option<u64>,
    /// The user's writer in the hub's registry (32 hex digits): the editor writes its events as this writer.
    pub writer: String,
    /// The next event number of that writer in the project's trunk (one more than the highest the stream holds, at least the
    /// stream's floor; 0 when no branch is open): the editor's one counter for the writer starts at or above it.
    pub next_seq: u64,
    /// The document id of each path asked for, in the order asked (at most [`JOURNAL_PATHS_MAX`]: the paths' own cap).
    #[schemars(length(max = 256))]
    pub docs: Vec<JournalDoc>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SettingSetParams {
    pub stream: u64,
    pub key: String,
    pub value: super::config::SettingValue,
    pub req: Req,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SettingSet {
    /// The store's version after the change.
    pub version: u64,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SettingRow {
    pub key: String,
    pub value: Value,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    pub version: u64,
    #[schemars(length(max = 1000))]
    pub values: Vec<SettingRow>,
}

/// One change of a text: `del` chars at `at` are replaced by `ins` (positions are chars of the text at `seen`).
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Edit {
    pub at: u64,
    #[serde(default)]
    pub del: u64,
    #[serde(default)]
    pub ins: String,
}

/// An outside agent's edit (`stream_edit`, `stream_write`): the events are the agent's own writer's, and the paths must be
/// the task's declared ones.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EditParams {
    pub stream: u64,
    pub path: String,
    /// Changes against the text at `seen`; empty with `text` set for a whole new text.
    #[serde(default)]
    pub edits: Vec<Edit>,
    /// The whole new text of the file (made when the path has no document).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// The version the agent read (`streams/text`'s `version`); empty for the stream's version now.
    #[serde(default)]
    pub seen: Vec<String>,
}

/// The arguments of the `stream_write` tool: a file's whole new text (the tool sends `streams/edit` with it).
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WriteParams {
    pub stream: u64,
    pub path: String,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Edited {
    pub added: u32,
    #[schemars(length(max = 256))]
    pub version: Vec<String>,
}

pub(crate) fn methods() -> Vec<Method> {
    vec![
        method!(
            "streams/open", StreamsOpen(OpenParams) -> Opened,
            size: Small,
            classes: [User], writes: true,
            doc: "the editor opens a project's streams: the trunk of its branch (made once), the stream edits with no task go to, and the bus cursor to follow the streams store from",
        ),
        method!(
            "streams/fork", StreamsFork(ForkParams) -> StreamView,
            size: Small,
            classes: [User, Agent], writes: true,
            doc: "a task's stream: a fork of a stream at its version, with no copy; refused unless the task exists; a repeat of the same req is the first fork",
        ),
        method!(
            "streams/merge", StreamsMerge(MergeParams) -> Merged,
            size: Small,
            classes: [User], writes: false,
            doc: "merge one stream into another (the user's act): the events the target lacks come in, and each overlap is a conflict event",
        ),
        method!(
            "streams/list", StreamsList(ListParams) -> Listed,
            size: Paged { default: STREAMS_DEFAULT_LIMIT, max: STREAMS_MAX_LIMIT },
            classes: [User, Agent], writes: false,
            doc: "the streams of a project's open branches, a page at a time (limit, cursor; next and remaining in the answer)",
        ),
        method!(
            "streams/status", StreamsStatus(StatusParams) -> Status,
            size: Paged { default: STREAMS_DEFAULT_LIMIT, max: STREAMS_MAX_LIMIT },
            classes: [User, Agent], writes: false,
            doc: "a stream's state, version, writers, open conflicts, and the documents a merge judges by lines (with why), takes: each list a page at a time under one cursor (limit, cursor; next and remaining in the answer)",
        ),
        method!(
            "streams/events", StreamsEvents(EventsParams) -> Events,
            size: Paged { default: STREAMS_DEFAULT_LIMIT, max: STREAMS_MAX_LIMIT },
            classes: [User, Agent], writes: false,
            doc: "the events of a stream (of one document) after a version: what a bus/change of the streams store names, a page at a time (limit, cursor; next and remaining in the answer)",
        ),
        method!(
            "streams/text", StreamsText(TextParams) -> Text,
            size: Ranged { default_bytes: TEXT_DEFAULT_BYTES },
            classes: [User, Agent], writes: false,
            doc: "the text of the document at a path in a stream now, with the version it is at: a byte range of it (from_byte, max_bytes), the document's size and where the next read starts",
        ),
        method!(
            "streams/undo", StreamsUndo(UndoParams) -> Undone,
            size: Small,
            classes: [User], writes: false,
            doc: "undo one writer's last change (or named events) in a stream, by character identity; the result comes back as events on the bus",
        ),
        method!(
            "streams/resolve", StreamsResolve(ResolveParams) -> Resolved,
            size: Small,
            classes: [User], writes: false,
            doc: "answer a conflict with the text of the kept events: one event, and the conflict is cleared",
        ),
        method!(
            "streams/journal", StreamsJournal(JournalParams) -> Journal,
            size: Paged { default: STREAMS_DEFAULT_LIMIT, max: STREAMS_MAX_LIMIT },
            classes: [User], writes: false,
            doc: "the folder of the editor's journals for a project, and how far the hub has read each document's journal (a page of those at a time: limit, cursor; at most 256 paths, one document answered for each)",
        ),
        method!(
            "streams/settings-set", StreamsSettingsSet(SettingSetParams) -> SettingSet,
            size: Small,
            classes: [User], writes: false,
            doc: "set one setting of a stream (it travels with the stream to every writer, and to its forks)",
        ),
        method!(
            "streams/settings", StreamsSettings(StreamRef) -> Settings,
            size: Small,
            classes: [User, Agent], writes: false,
            doc: "a stream's settings and the store version they are read at",
        ),
        method!(
            "streams/edit", StreamsEdit(EditParams) -> Edited,
            size: Small,
            classes: [User, Agent], writes: false,
            doc: "an agent's edit of a file in its task's stream (stream_edit, stream_write): its own writer, only the task's declared paths",
        ),
    ]
}
