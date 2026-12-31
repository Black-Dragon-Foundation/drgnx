//! The history methods for the editor, read from the streams (`docs/develop/streams.md`, "What replaced the edit history"):
//! who wrote a range, what a branch changed, the hunks of a take, and what a revert or a fork of an agent's work restores
//! (`docs/develop/hub.md`, "Rewind and fork").  The editor's keystrokes reach the hub through its journal, not through a
//! method.  User only: no agent tool and no manager tool reaches them.

use super::method;
use crate::registry::Method;
use crate::types::Cursor;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// One change of a text: OLD_LEN characters at START (offsets in the document's LF text) replaced by INSERTED.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BatchChange {
    pub start: u64,
    pub old_len: u64,
    pub inserted: String,
    /// `user` (the default) or `agent:<session>#<step>` for a change merged in from an agent (its step's record).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Done {
    pub ok: bool,
}

pub(crate) fn methods() -> Vec<Method> {
    vec![
        method!(
            "history/revert/preview", HistoryRevertPreview(RevertPreviewParams) -> RevertCard,
            size: Paged { default: PREVIEW_DEFAULT_LIMIT, max: PREVIEW_MAX_LIMIT },
            classes: [User], writes: false, program: Free,
            doc: "what reverting an agent's work to a step would do: the files, the user's later edits it meets, what it cannot undo, and whether it is blocked; the card is kept whole under its `preview_id` (it ends with the revert that uses it, a newer preview of the session, or the session's end) and its lists are read a page at a time with `preview_id` and `cursor`",
        ),
        method!(
            "history/revert/apply", HistoryRevertApply(RevertApplyParams) -> Applied,
            size: Small,
            classes: [User], writes: true, program: Never,
            doc: "apply a revert preview: the files, the steps and conclusions after it, the conversation and one forward commit, as one record; the user's later edits are kept or merged",
        ),
        method!(
            "history/fork", HistoryFork(ForkParams) -> Forked,
            size: Small,
            classes: [User], writes: true, program: Free,
            doc: "fork from a step: a second agent in its own tree at the step's checkpoint, its conversation forked there (or told a labelled summary), started with the user's message; no task, no job, no approval",
        ),
        method!(
            "history/fork/drop", HistoryForkDrop(ForkDropParams) -> Done,
            size: Small,
            classes: [User], writes: true, program: Never,
            doc: "end a fork: its agent stopped, its tree removed, its history branch frozen (kept for compare until it expires)",
        ),
        method!(
            "history/compare", HistoryCompare(CompareParams) -> Compared,
            size: Paged { default: HUNKS_DEFAULT_LIMIT, max: HUNKS_MAX_LIMIT },
            classes: [User], writes: false, program: Free,
            doc: "the hunks branch B has that branch A does not, per file, each with who wrote it and in which record and step, a page of hunks at a time (limit, cursor; next and remaining in the answer)",
        ),
        method!(
            "history/blame", HistoryBlame(BlameParams) -> Blamed,
            size: Paged { default: SPANS_DEFAULT_LIMIT, max: SPANS_MAX_LIMIT },
            classes: [User], writes: false, program: Free,
            doc: "who wrote a range of a tracked file's text and in which record and step, from the edit history (not git's blame), a page of spans at a time (limit, cursor; next and remaining in the answer)",
        ),
        method!(
            "history/marks", HistoryMarks(MarksParams) -> Marks,
            size: Small,
            classes: [User], writes: false, program: Free,
            doc: "what the hub knows of a file's changes: the writes of agents, the commits that changed it and the test reports from its worktree, the oldest first, at most `limit` of each kind",
        ),
        method!(
            "history/forget-text", HistoryForgetText(ForgetTextParams) -> ForgottenText,
            size: Small,
            classes: [User], writes: true, program: Never at "the history of the file",
            doc: "a text, or what a writer typed from an event on, removed from the records of the files that the hub took (the streams with their forks and snapshots, and the refused records of the journals); without `delete` only looked for, with the commits and the agents' snapshots that have it, which cannot be cleaned; what a file still has stays",
        ),
        method!(
            "history/hunks", HistoryHunks(BranchHunksParams) -> BranchHunks,
            size: Paged { default: SPANS_DEFAULT_LIMIT, max: SPANS_MAX_LIMIT },
            classes: [User], writes: false, program: Free,
            doc: "what changed on a history branch since a record: per file, hunks numbered as git diff --unified=0 numbers them, a page of hunks at a time (limit, cursor; next and remaining in the answer); the edits ledger and the review view read this",
        ),
        method!(
            "git/blame", GitBlame(GitBlameParams) -> GitBlamed,
            size: Paged { default: GIT_BLAME_DEFAULT_LIMIT, max: GIT_BLAME_MAX_LIMIT },
            classes: [User], writes: false, program: Free,
            doc: "git's blame of a file, a page of lines at a time (limit, cursor; next and remaining in the answer; each page holds the commits its lines name): per line the commit that last changed it, for the text of the editor's tracked buffer (unsaved typing included) or else the file; lines an agent wrote ride along; cached by path, HEAD and text",
        ),
        method!(
            "history/line-positions", HistoryLinePositions(LinePositionsParams) -> LinePositions,
            size: Small,
            classes: [User], writes: false, program: Free,
            doc: "where the given lines of the editor's tracked buffer start in the text the hub holds (and just after them): the editor moves a mark to them without counting lines; none when the buffer is not tracked or the text is over the marks' limit",
        ),
        method!(
            "history/eol-fit", HistoryEolFit(EolFitParams) -> EolFits,
            size: Small,
            classes: [User], writes: false, program: Free,
            doc: "end-of-line diagnostics fitted: each text cut with an ellipsis to the room its window has after the end of its line in the text the hub holds of the editor's tracked buffer (tabs counted); the editor shows the fitted strings and fits nothing itself",
        ),
        method!(
            "git/blame/line", GitBlameLine(GitBlameLineParams) -> BlamedLine,
            size: Small,
            classes: [User], writes: false, program: Free,
            doc: "the inline blame text of one line of the editor's tracked buffer (git/blame's answer for the text the hub holds), fitted to the columns the editor has room for: author, age, commit subject; no text when the buffer is not tracked, the line has none or there is no room",
        ),
        method!(
            "history/hunks/head", HistoryHunksHead(HeadHunksParams) -> HeadHunks,
            size: Small,
            classes: [User], writes: false, program: Free,
            doc: "Emacs-era, re-decide at B1: what the editor's tracked buffer of a file changed against the last commit (HEAD), as hunks numbered as git diff --unified=0 numbers them; for the change marks in the margin",
        ),
        method!(
            "git/stage-hunk", GitStageHunk(StageHunkParams) -> Staged,
            size: Small,
            classes: [User], writes: true, program: Free,
            doc: "stage one hunk of the editor's tracked buffer against HEAD in git's index (git apply --cached); the work tree is untouched",
        ),
        method!(
            "history/take", HistoryTake(TakeParams) -> Taken,
            size: Small,
            classes: [User], writes: true, program: Never,
            doc: "whole hunks of a branch taken into a worktree's branch as the user's new text, with where it came from; the files are written",
        ),
        method!(
            "history/redo", HistoryRedo(RedoParams) -> Redone,
            size: Small,
            classes: [User], writes: true, program: Never,
            doc: "redo a revert: the files it changed go back to what they were before it (the user's later edits stay), one record and one forward commit; the agent is told by a message, its conversation is not restored",
        ),
        method!(
            "history/op/hunks", HistoryOpHunks(OpHunksParams) -> OpHunks,
            size: Paged { default: HUNKS_DEFAULT_LIMIT, max: HUNKS_MAX_LIMIT },
            classes: [User], writes: false, program: Free,
            doc: "the hunks of one record of a worktree's history, or of every record of a session's agent there (a paired chat's), each with what is still there and who undid it, a page of hunks at a time (limit, cursor; next and remaining in the answer)",
        ),
        method!(
            "history/provenance", HistoryProvenance(ProvenanceParams) -> Provenance,
            size: Small,
            classes: [User], writes: false, program: Free,
            doc: "why a hunk is there: the record that wrote the line under a position (or hunk INDEX of record OP), its agent's session, the task it worked on and the conclusion it recorded in the same turn at or before the write, in the agent's words; none recorded is said so, never an older turn's",
        ),
        method!(
            "history/revert/hunk", HistoryRevertHunk(RevertHunkParams) -> HunkReverted,
            size: Small,
            classes: [User], writes: true, program: Free,
            doc: "revert one hunk of an agent's record, keeping the user's later typing: applied and written by the hub, or handed to the editor buffer that holds the file; a hunk whose old text has no place to go back to is a conflict and changes nothing",
        ),
    ]
}

/// `history/op/hunks`: in the history of the worktree WORKTREE, record OP, or every record of SESSION's agent.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OpHunksParams {
    pub worktree: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub op: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    /// How many hunks at most: 1 to [`HUNKS_MAX_LIMIT`]; [`HUNKS_DEFAULT_LIMIT`] when not given.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    /// The `next` of the page before; the same `worktree`, `op` and `session` must come with it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<Cursor>,
}

/// How many hunks `history/op/hunks` and `history/compare` answer when `limit` is not given.
pub const HUNKS_DEFAULT_LIMIT: u32 = 100;

/// The most hunks that `limit` of `history/op/hunks` and `history/compare` may ask for.
pub const HUNKS_MAX_LIMIT: u32 = 500;

/// How many spans or line hunks `history/blame` and `history/hunks` answer when `limit` is not given.
pub const SPANS_DEFAULT_LIMIT: u32 = 200;

/// The most spans or line hunks that `limit` of `history/blame` and `history/hunks` may ask for.
pub const SPANS_MAX_LIMIT: u32 = 1000;

/// How much of a hunk is still there.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum HunkState {
    Live,
    PartlyUndone,
    Undone,
}

/// A record that undid (part of) a hunk, and who wrote it.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UndoneBy {
    pub op: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<serde_json::Value>,
}

/// Why a record was made, as the history holds it: the agent's session and step, the task it worked on, the conclusion
/// (`decision:N`, a note's id) it recorded in the same turn at or before the write.
#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OpCause {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision: Option<String>,
}

/// `history/provenance`: in the worktree WORKTREE, the hunk under LINE (1-based) of PATH (relative to it), or hunk
/// INDEX of record OP.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProvenanceParams {
    pub worktree: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub op: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub index: Option<i64>,
}

/// Where a hunk came from.  No `session`: no agent wrote it (the user, the outside world).  No `decision`: the agent
/// recorded no conclusion in that turn before the write ("no reason recorded").
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Provenance {
    pub op: i64,
    pub path: String,
    pub index: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    /// The agent's name (the session's), else its session id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision: Option<String>,
    /// The conclusion's text: the agent's words.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step: Option<String>,
}

/// One hunk of a record: its lines in the text now (1-based), the record's text still there, the text it removed.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct OpHunk {
    pub op: i64,
    /// Why its record was made (hunk provenance).
    #[serde(default)]
    pub cause: OpCause,
    pub path: String,
    pub index: i64,
    pub start_line: i64,
    pub end_line: i64,
    pub text: String,
    pub deleted: String,
    pub state: HunkState,
    pub undone_by: Vec<UndoneBy>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct OpHunks {
    #[schemars(length(max = 500))]
    pub hunks: Vec<OpHunk>,
    /// The `cursor` of the next page; missing at the end.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<Cursor>,
    /// How many hunks follow this page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remaining: Option<u64>,
}

/// `history/revert/hunk`: hunk HUNK (an `OpHunk.index`) of record OP in PATH, in the worktree WORKTREE.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RevertHunkParams {
    pub worktree: String,
    pub op: i64,
    pub path: String,
    pub hunk: i64,
}

/// What a hunk's revert did.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum HunkRevertState {
    /// The hub applied it and wrote the file.
    Applied,
    /// An editor holds the file with unsaved text: the hub made the undo in the stream (the `revert` record is OP), the
    /// editor shows it and saves; the hub wrote no file. EDITS is empty (the editor reads the stream).
    InBuffer,
    /// The old text has no place to go back to: nothing changed.
    Conflict,
    /// Undone already: nothing to do.
    Undone,
}

/// A conflicting hunk: its lines now, the user's text where the old text would go back, and that old text.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HunkConflict {
    pub start_line: i64,
    pub end_line: i64,
    pub users: String,
    pub reverted: String,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct HunkReverted {
    pub state: HunkRevertState,
    /// The `revert` record (applied).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub op: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub buffer_id: Option<String>,
    /// SHA-256 in hex of the text EDITS apply to (`history/batch`'s hash).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// In order; offsets in the text as each earlier one left it.
    pub edits: Vec<BatchChange>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conflict: Option<HunkConflict>,
    pub undone_by: Vec<UndoneBy>,
}

/// `history/fork`: SESSION's step SEQ, the user's MESSAGE, and the profile of the second agent (none: the source's).
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForkParams {
    pub session: String,
    pub seq: i64,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
}

/// A fork: the new session, its history branch (what `history/compare` and `history/take` name), the source's, its
/// tree and the level its conversation landed at.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Forked {
    pub id: String,
    pub branch: String,
    pub source_branch: String,
    pub path: String,
    pub level: RestoreLevel,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForkDropParams {
    pub id: String,
}

/// Two history branches (`Forked.branch`, `Forked.source_branch`) of the repository that the checkout WORKTREE is in.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CompareParams {
    pub worktree: String,
    pub a: String,
    pub b: String,
    /// How many hunks at most, over all the files: 1 to [`HUNKS_MAX_LIMIT`]; [`HUNKS_DEFAULT_LIMIT`] when not given.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    /// The `next` of the page before; the same `a` and `b` must come with it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<Cursor>,
}

/// One place B differs from A: character offsets in each branch's text, the texts, and who wrote B's text in which
/// record (and the step that record names); none for a deletion.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ComparedHunk {
    pub ours_start: i64,
    pub ours_end: i64,
    pub theirs_start: i64,
    pub theirs_end: i64,
    pub ours_text: String,
    pub theirs_text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub record: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct ComparedFile {
    pub path: String,
    #[schemars(length(max = 500))]
    pub hunks: Vec<ComparedHunk>,
}

/// `history/compare`'s answer: one page of the hunks (at most `limit`), grouped by file; a file that goes over two
/// pages is in both.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct Compared {
    #[schemars(length(max = 500))]
    pub files: Vec<ComparedFile>,
    /// The `cursor` of the next page; missing at the end.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<Cursor>,
    /// How many hunks follow this page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remaining: Option<u64>,
    /// The files that are left out of this answer: the hub does not know the editor's text of them (they changed outside
    /// the editor).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unknown: Vec<String>,
}

/// `history/marks`: what the hub knows of the changes of PATH in the worktree at WORKTREE that the editor does not: the
/// writes of agents, the commits that changed the file and the test reports from that worktree.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MarksParams {
    pub worktree: String,
    /// Relative to the worktree.
    pub path: String,
    /// Only marks at this time or later, in milliseconds since 1970.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since_ms: Option<u64>,
    /// The most marks, the newest of them: 1 to [`MARKS_MAX_LIMIT`]; [`MARKS_DEFAULT_LIMIT`] when not given.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
}

pub const MARKS_DEFAULT_LIMIT: u32 = 100;
pub const MARKS_MAX_LIMIT: u32 = 500;

/// What a mark is of.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MarkKind {
    Agent,
    Commit,
    Tests,
}

/// One mark. The fields that are given are those of its kind.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Mark {
    pub kind: MarkKind,
    pub time_ms: u64,
    /// Agent: the session and the step that wrote.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step: Option<String>,
    /// Agent: the first event of the write (the writer in hex and its number). The editor's change with the same event
    /// is the same change, so it is one row.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub writer: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seq: Option<u64>,
    /// Commit: its name and its subject.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    /// Tests: the command and the counts. `claim`: no run of the hub is behind it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub passed: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failed: Option<u64>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub claim: bool,
}

/// The marks, the oldest first.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Marks {
    #[schemars(length(max = 500))]
    pub marks: Vec<Mark>,
}

/// `history/forget-text`: a text (TEXT), or what a writer typed (WRITER, from its event FROM_SEQ on), at every place of
/// the hub. Without DELETE it is only looked for.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgetTextParams {
    /// The text; empty with `writer`.
    #[serde(default = "no_text", with = "crate::secret_text")]
    #[schemars(with = "String")]
    pub text: hulda::Secret<String>,
    /// The writer in hex, as an event of the editor's journal names it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub writer: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_seq: Option<u64>,
    #[serde(default)]
    pub delete: bool,
    /// With `delete`: the `id` of each file to clean; empty for each file that has it, but for no file with `copies`.
    #[serde(default)]
    pub files: Vec<String>,
    /// With `delete`: the copies and the replaced lines that an undo of an agent's work keeps lose the text too.
    #[serde(default)]
    pub copies: bool,
    /// Without `delete`: absolute paths whose commits and snapshots are looked at too, beside those of the answer.
    #[serde(default)]
    pub paths: Vec<String>,
}

fn no_text() -> hulda::Secret<String> {
    hulda::Secret::new(String::new())
}

/// A file whose records in the hub have the text.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FileWithText {
    pub id: String,
    /// None when no record names the file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// The events, snapshots and refused records that have it and can be cleaned.
    pub records: u64,
    /// The file has the text now, in this branch or in an agent's work: that part stays.
    pub live: bool,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CommitWithText {
    pub path: String,
    pub sha: String,
    pub summary: String,
}

/// What has the text (without `delete`), or what had it until now (with `delete`). The commits and the snapshots can not
/// be cleaned: they are named without `delete`.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct ForgottenText {
    pub files: Vec<FileWithText>,
    pub commits: Vec<CommitWithText>,
    /// The sessions of agents whose snapshots of a step have it.
    pub snapshots: Vec<String>,
    /// The files whose copies or replaced lines of an undo have it.
    pub copies: Vec<String>,
    /// False: a reader held the old pages of the hub's database, so the call must be made again.
    pub clean: bool,
}

/// `history/blame`: who wrote the characters START..END (0-based offsets in the document's LF text) of PATH in the
/// worktree at WORKTREE_ROOT.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BlameParams {
    /// Relative to the worktree.
    pub path: String,
    pub worktree_root: String,
    pub start: i64,
    pub end: i64,
    /// How many spans at most: 1 to [`SPANS_MAX_LIMIT`]; [`SPANS_DEFAULT_LIMIT`] when not given.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    /// The `next` of the page before; the same `path`, `worktree_root`, `start` and `end` must come with it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<Cursor>,
}

/// A run of one author's text, in the record it was made in.  Typing no record holds yet, and text of the base, are
/// left out.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BlameSpan {
    pub start: i64,
    pub end: i64,
    /// The author as the history holds it (`{kind: user}`, `{kind: agent, session}`, `{kind: external, source}`, …).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<serde_json::Value>,
    /// The record the text was made in.
    pub record: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct Blamed {
    #[schemars(length(max = 1000))]
    pub spans: Vec<BlameSpan>,
    /// The `cursor` of the next page; missing at the end.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<Cursor>,
    /// How many spans follow this page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remaining: Option<u64>,
}

/// `history/hunks`: what changed on the history branch BRANCH, of the repository that the checkout WORKTREE is in, since
/// record SINCE.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BranchHunksParams {
    pub worktree: String,
    pub branch: String,
    pub since: i64,
    /// How many hunks at most, over all the files: 1 to [`SPANS_MAX_LIMIT`]; [`SPANS_DEFAULT_LIMIT`] when not given.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    /// The `next` of the page before; the same `branch` and `since` must come with it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<Cursor>,
}

/// One hunk with git's numbers (`@@ -old_start,old_count +new_start,new_count @@` of `git diff --unified=0`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LineHunk {
    pub old_start: i64,
    pub old_count: i64,
    pub new_start: i64,
    pub new_count: i64,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct FileHunks {
    pub path: String,
    #[schemars(length(max = 1000))]
    pub hunks: Vec<LineHunk>,
}

/// `history/hunks`' answer: one page of the hunks (at most `limit`), grouped by the files that changed, in path order
/// of their documents; a file that goes over two pages is in both.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct BranchHunks {
    #[schemars(length(max = 1000))]
    pub files: Vec<FileHunks>,
    /// The `cursor` of the next page; missing at the end.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<Cursor>,
    /// How many hunks follow this page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remaining: Option<u64>,
    /// The files that are left out of this answer: the hub does not know the editor's text of them (they changed outside
    /// the editor).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unknown: Vec<String>,
}

/// `git/blame`: PATH of the worktree at WORKTREE_ROOT, as the editor's tracked buffer holds it (else the file).
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GitBlameParams {
    /// Relative to the worktree.
    pub path: String,
    pub worktree_root: String,
    /// How many lines a page holds at most: 1 to [`GIT_BLAME_MAX_LIMIT`]; [`GIT_BLAME_DEFAULT_LIMIT`] when not given.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    /// The `next` of the page before; the same `path` and `worktree_root` must come with it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<Cursor>,
}

/// One commit of a blame.  The lines not committed yet name the commit `0000000000000000000000000000000000000000`, no
/// time and the summary `Uncommitted changes`.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BlameCommit {
    pub sha: String,
    pub author: String,
    /// The author time, seconds since the epoch; none for uncommitted lines.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time: Option<i64>,
    pub summary: String,
}

/// Lines FROM..=TO (1-based) an agent wrote, from the edit history, not yet committed or committed unchanged by it.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AgentLines {
    pub from: i64,
    pub to: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step: Option<String>,
}

/// `git/blame`'s answer: a page of LINES, each the index of its commit in COMMITS.  The page starts at line
/// `lines_from` (1-based); COMMITS holds only the commits the page's lines name, so every page is whole by itself.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct GitBlamed {
    /// The commit HEAD named when the blame was made.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head: Option<String>,
    pub commits: Vec<BlameCommit>,
    /// The line (1-based) that `lines` starts at.
    #[serde(default = "first_line")]
    pub lines_from: u64,
    #[schemars(length(max = 50000))]
    pub lines: Vec<u32>,
    /// The lines of this page that agents wrote (line numbers are the file's).
    pub agents: Vec<AgentLines>,
    /// The cursor of the next page of lines; missing at the end.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<Cursor>,
    /// How many lines follow this page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remaining: Option<u64>,
}

fn first_line() -> u64 {
    1
}

/// How many lines `git/blame` answers when `limit` is not given, and the most that `limit` may ask for.
pub const GIT_BLAME_DEFAULT_LIMIT: u32 = 10_000;
pub const GIT_BLAME_MAX_LIMIT: u32 = 50_000;

impl GitBlamed {
    /// The page of this whole blame that holds LIMIT lines from line index FROM (0-based): its commits are only those the
    /// lines name (renumbered in their order), its agent ranges only those that touch the page.  The second value is the
    /// index the next page starts at; none at the end.
    pub fn window(self, from: usize, limit: usize) -> (Self, Option<usize>) {
        let Self {
            head,
            commits: all,
            lines: every,
            agents,
            ..
        } = self;
        let end = from.saturating_add(limit).min(every.len());
        let from = from.min(end);
        let named = &every[from..end];
        // the commits the page names, in the order of their numbers in the whole blame
        let mut used: Vec<u32> = named.to_vec();
        used.sort_unstable();
        used.dedup();
        let lines = named
            .iter()
            .map(|i| used.binary_search(i).map_or(0, |at| at as u32))
            .collect();
        let commits = used
            .iter()
            .filter_map(|&i| all.get(i as usize).cloned())
            .collect();
        let (first, last) = ((from + 1) as i64, end as i64);
        let agents = agents
            .into_iter()
            .filter(|a| a.to >= first && a.from <= last)
            .map(|a| AgentLines {
                from: a.from.max(first),
                to: a.to.min(last),
                ..a
            })
            .collect();
        let page = Self {
            head,
            commits,
            lines_from: (from + 1) as u64,
            lines,
            agents,
            next: None,
            remaining: None,
        };
        (page, (end < every.len()).then_some(end))
    }
}

/// `history/line-positions`: where LINES (1-based) of the editor's tracked buffer of PATH of the worktree at
/// WORKTREE_ROOT start, in the text the hub holds (the editor hands its changes over first: `drgnx-history-ask`).
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LinePositionsParams {
    /// Relative to the worktree.
    pub path: String,
    pub worktree_root: String,
    pub lines: Vec<u32>,
}

/// One line's place in the buffer: where it starts and just after it, its line break included.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LinePosition {
    pub line: u32,
    pub pos: i64,
    pub end: i64,
}

/// `history/line-positions`' answer: none (`tracked` false, or `positions` empty) when no buffer of the file is
/// tracked or its text is over the marks' limit.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct LinePositions {
    pub tracked: bool,
    pub positions: Vec<LinePosition>,
}

/// `history/eol-fit`: the end-of-line diagnostics of the editor's tracked buffer of PATH of the worktree at
/// WORKTREE_ROOT, each to be cut to the room a window WIDTH columns wide has after the end of its line (TAB_WIDTH
/// columns to a tab).
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EolFitParams {
    /// Relative to the worktree.
    pub path: String,
    pub worktree_root: String,
    /// The window's body width in columns.
    pub width: u32,
    pub tab_width: u32,
    pub items: Vec<EolItem>,
}

/// One diagnostic: the client's KEY for it, the buffer POSITION (the host's) it starts at, and its TEXT.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EolItem {
    pub key: u64,
    pub pos: i64,
    pub text: String,
}

/// A diagnostic's TEXT fitted: whole when it fits, else cut with an ellipsis (at least 8 columns).
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EolFitted {
    pub key: u64,
    pub text: String,
}

/// `history/eol-fit`'s answer: `items` empty (and `tracked` false) when no buffer of the file is tracked or its text
/// is over the marks' limit.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct EolFits {
    pub tracked: bool,
    pub items: Vec<EolFitted>,
}

/// `git/blame/line`: the blame text of the line POS is on, in the text the hub holds of the editor's tracked buffer of
/// PATH of the worktree at WORKTREE_ROOT, fitted to WIDTH columns.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GitBlameLineParams {
    /// Relative to the worktree.
    pub path: String,
    pub worktree_root: String,
    /// The buffer position (the host's: 1-based, in characters) of the line.
    pub pos: i64,
    /// The columns the text may take; under 20 nothing is answered, over 80 it is cut to 80.
    pub width: i64,
}

/// `git/blame/line`'s answer: none of the fields when the buffer is not tracked, the line has no blame (the empty last
/// line) or WIDTH is too small for a line of it.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BlamedLine {
    /// "Ada, 3 days ago · Fix the parser", "You · Uncommitted changes" or "agent s1 · …", cut with an ellipsis to the
    /// width.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// The commit that last changed the line (the zero one when it is not committed): Show Commit of Line.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha: Option<String>,
    /// The commit's author time; none for a line not committed yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time: Option<i64>,
}

/// `history/hunks/head`: PATH of the worktree at WORKTREE_ROOT, the editor's tracked buffer against HEAD.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HeadHunksParams {
    /// Relative to the worktree.
    pub path: String,
    pub worktree_root: String,
}

/// A hunk against HEAD: git's numbers and the lines HEAD has there (the text a revert puts back and a stage applies).
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct HeadHunk {
    pub old_start: i64,
    pub old_count: i64,
    pub new_start: i64,
    pub new_count: i64,
    /// HEAD's lines OLD_START..OLD_START+OLD_COUNT, each with its line end.
    pub old_lines: Vec<String>,
}

/// `history/hunks/head`'s answer.  `tracked` is false when no buffer of the file is tracked (no hunks were computed);
/// a file HEAD does not hold is one hunk of all its lines.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct HeadHunks {
    pub tracked: bool,
    pub hunks: Vec<HeadHunk>,
    /// The gutter marks the hunks make, sorted by position, in the coordinates of the buffer text the hub holds (the
    /// text the edit history was last told): empty for a text over the marks' size limit.
    pub marks: Vec<HunkMark>,
}

/// What a gutter mark says.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, JsonSchema,
)]
#[serde(rename_all = "lowercase")]
pub enum HunkMarkKind {
    /// A line the buffer added.
    Added,
    /// A line the buffer changed.
    Changed,
    /// Where lines were deleted (the line after them carries it).
    Deleted,
}

/// One gutter mark: the line (1-based) and the position (the host's, 1-based, in characters) the line starts at.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HunkMark {
    pub line: i64,
    pub pos: i64,
    pub kind: HunkMarkKind,
}

/// `git/stage-hunk`: stage one hunk of the tracked buffer's change against HEAD (as `history/hunks/head` numbered it)
/// in the index, as `git apply --cached` does; the work tree is not touched.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StageHunkParams {
    /// Relative to the worktree.
    pub path: String,
    pub worktree_root: String,
    /// Which of the hunks: the line the hunk starts at in the buffer (`new_start`; for a pure deletion, the line it
    /// sits before).
    pub new_start: i64,
    /// The hunk as the user saw it: its lines in the index and its lines in the buffer. When one differs now, nothing
    /// is staged.
    pub old_text: String,
    pub new_text: String,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Staged {
    pub staged: bool,
}

/// A hunk to take: the file and its exact range in the source branch's text (a `ComparedHunk`'s `theirs_*`).
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TakeHunk {
    pub path: String,
    pub theirs_start: i64,
    pub theirs_end: i64,
}

/// `history/take`: HUNKS of branch FROM into the branch of the worktree WORKTREE (whose files are written).
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TakeParams {
    pub from: String,
    pub worktree: String,
    pub hunks: Vec<TakeHunk>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct Taken {
    pub op: i64,
    /// The first paths written (at most 256); `written_total` counts them all.  The record `op` holds the rest.
    pub written: Vec<String>,
    pub written_total: u64,
    /// The first paths left as they were (at most 256); `skipped_total` counts them all.
    pub skipped: Vec<RevertSkipped>,
    pub skipped_total: u64,
}

/// `history/redo`: SESSION's revert record OP.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RedoParams {
    pub session: String,
    pub op: i64,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct Redone {
    pub op: i64,
    /// The first paths written (at most 256); `written_total` counts them all.  The record `op` holds the rest.
    pub written: Vec<String>,
    pub written_total: u64,
    /// The first paths left as they were (at most 256); `skipped_total` counts them all.
    pub skipped: Vec<RevertSkipped>,
    pub skipped_total: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
}

/// The step a revert goes back to: SESSION's step SEQ, or the step DECISION was recorded in.
#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RevertPreviewParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seq: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision: Option<i64>,
    /// A card made before: the answer is a page of that stored card (no `session`, `seq` or `decision` with it).  The
    /// card ends when a revert uses it, a newer preview of its session replaces it, or the session ends.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview_id: Option<i64>,
    /// Rows per list: 1 to 200, 50 when not given.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    /// The `next` of the page before; `preview_id` must come with it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<Cursor>,
}

/// How many rows of each list `history/revert/preview` answers when `limit` is not given.
pub const PREVIEW_DEFAULT_LIMIT: u32 = 50;

/// The most rows of each list that `limit` of `history/revert/preview` may ask for.
pub const PREVIEW_MAX_LIMIT: u32 = 200;

/// Whether the conversation goes back with the code.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(tag = "state", rename_all = "kebab-case")]
pub enum ConversationRestore {
    Restored,
    /// Why not, as the card says it (`conversation not restored: the agent has finished`).
    NotRestored {
        label: String,
    },
}

/// A file the user changed after the agent's last step in a way that cannot be merged: what the user has there now and
/// what the revert would write (none: a file that is not text, or not there).
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RevertOverlap {
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub users: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reverted: Option<String>,
}

/// A path a revert leaves as it is, and why (`protected`, `gitlink`, `edited-later`, or what the write said).
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RevertSkipped {
    pub path: String,
    pub reason: String,
}

/// `history/revert/preview`: the revert card.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct RevertCard {
    pub preview_id: i64,
    pub session: String,
    pub seq: i64,
    /// Every path the revert writes or removes.
    pub files: Vec<String>,
    /// The user's later edits the revert meets, one choice each on apply (in this order).
    pub overlaps: Vec<RevertOverlap>,
    /// Files the user edited later where the revert merges with the user's edit.
    pub non_overlapping_files: Vec<String>,
    pub effects: RevertEffects,
    pub level: RestoreLevel,
    /// The conversation is restored by a summary, which goes with a message of the user's.
    pub needs_message: bool,
    /// Non-empty: refused, offered as a fork.
    pub blocked: Vec<Blocked>,
    pub skipped: Vec<RevertSkipped>,
    pub conversation: ConversationRestore,
    /// A fork from the step is offered beside the revert (a finished worker, a blocked revert).
    pub fork: bool,
    /// The `cursor` of the next page of the lists (with `preview_id`); missing at the end.  The card is kept whole under
    /// `preview_id`, so each page is read from it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<Cursor>,
    /// How many rows of the lists follow this page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remaining: Option<u64>,
}

/// How the user's own later edits are treated.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum RevertMode {
    /// Only the agent's changes go; the user's later edits stay (merged where they meet).
    KeepMine,
    /// Every file goes back to the step; the user's later versions are kept under `undone`.
    RollBackMine,
}

/// The user's answer to one overlap.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(tag = "choice", rename_all = "kebab-case")]
pub enum RevertChoice {
    /// The user's file stays (the default).
    KeepUsers,
    /// The reverted file; the user's version is kept under `undone`.
    TakeReverted,
    /// This text in its place.
    Edited { text: String },
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RevertApplyParams {
    pub preview_id: i64,
    /// `keep-mine` (the default) or `roll-back-mine`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<RevertMode>,
    /// One per overlap, in the card's order; a missing one keeps the user's.
    #[serde(default)]
    pub choices: Vec<RevertChoice>,
    /// What the restored conversation is told first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

/// `history/revert/apply`.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct Applied {
    /// The revert's record in the edit history.
    pub op: i64,
    pub session: String,
    /// The level the conversation landed at (none: not restored).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub level: Option<RestoreLevel>,
    /// The forward commit, when the head had moved since the step.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    pub skipped: Vec<RevertSkipped>,
    pub conversation: ConversationRestore,
    /// Runners' patches that returned during the revert: kept on their jobs, never applied.
    pub kept_patches: Vec<String>,
    /// Where the files' versions before the revert are kept (a ref of the hub's shadow repository).
    pub undone: String,
}

/// How much of an agent's conversation a rewind or a fork restores: up to the step's message (Claude), up to the
/// last turn that completed at or before it (Codex), or a new conversation told a labelled summary (any other agent,
/// a fork across providers, a fork that failed).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum RestoreLevel {
    Message,
    Turn,
    Summary,
}

/// A commit made after the step that a remote already has: the remote-tracking refs that contain it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct Pushed {
    pub commit: String,
    pub refs: Vec<String>,
}

/// What the session spent after the step: cost by unit (`usd`, an agent's own estimate unit) and tokens.
#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Spent {
    pub cost_by_unit: std::collections::BTreeMap<String, f64>,
    pub tokens: i64,
}

/// What a revert to a step cannot undo, each from a hub record after the step began: listed first on the card.
#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct RevertEffects {
    pub pushed: Vec<Pushed>,
    /// Messages the session sent that their recipient has read.
    pub messages_read: Vec<i64>,
    /// The session's decisions after the step that another decision depends on (computed).
    pub decisions_relied_on: Vec<i64>,
    /// Tasks the session filed.
    pub tasks_filed: Vec<String>,
    /// The session's commits already merged into its integration branch (`<commit> into <branch>`).
    pub merges: Vec<String>,
    /// The settings the session changed.
    pub settings: Vec<String>,
    pub spent: Spent,
    /// The session's jobs that run or wait now, each with where (`<id> (here)`, `(queued)`, `(on <runner>)`).
    pub jobs_running: Vec<String>,
    /// `computed`: dependencies come from git, not from a recorded edge.
    pub label: String,
}

/// A commit of another session that depends on what a revert would undo and is already in the integration branch:
/// the revert is refused and offered as a fork.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Blocked {
    pub decision: i64,
    pub commit: String,
    pub session: String,
    pub branch: String,
}

#[cfg(test)]
mod tests {
    // pattern: D
    use super::*;

    fn blame_of_ten_lines() -> GitBlamed {
        let c = |sha: &str| BlameCommit {
            sha: sha.into(),
            author: "ann".into(),
            time: Some(1),
            summary: sha.into(),
        };
        GitBlamed {
            head: Some("h".into()),
            commits: vec![c("A"), c("B"), c("C")],
            lines_from: 1,
            lines: vec![0, 0, 1, 1, 2, 2, 2, 0, 1, 1],
            agents: vec![
                AgentLines {
                    from: 2,
                    to: 5,
                    session: Some("s1".into()),
                    step: None,
                },
                AgentLines {
                    from: 9,
                    to: 10,
                    session: Some("s2".into()),
                    step: None,
                },
            ],
            next: None,
            remaining: None,
        }
    }

    /// A page of a blame holds the commits its lines name (renumbered), the agent ranges that touch it (cut to it), and
    /// says where the next page starts; the pages together are the whole blame.
    #[test]
    fn a_blame_page_is_whole_by_itself_and_the_pages_make_the_blame() {
        let whole = blame_of_ten_lines();
        let (page, next) = whole.clone().window(3, 4);
        assert_eq!(next, Some(7));
        assert_eq!(page.lines_from, 4);
        assert_eq!(page.lines, vec![0, 1, 1, 1], "lines 4 to 7 name B, C, C, C");
        let shas: Vec<&str> = page.commits.iter().map(|c| c.sha.as_str()).collect();
        assert_eq!(shas, ["B", "C"], "only the commits the page names");
        assert_eq!(
            page.agents
                .iter()
                .map(|a| (a.from, a.to))
                .collect::<Vec<_>>(),
            [(4, 5)],
            "the range 2..5 touches the page and is cut to it; 9..10 does not"
        );
        // following `next` to the end gives every line once, each with its own commit
        let mut seen = Vec::new();
        let mut from = 0;
        loop {
            let (p, next) = whole.clone().window(from, 4);
            seen.extend(p.lines.iter().map(|&i| p.commits[i as usize].sha.clone()));
            match next {
                Some(n) => from = n,
                None => break,
            }
        }
        let expect: Vec<String> = whole
            .lines
            .iter()
            .map(|&i| whole.commits[i as usize].sha.clone())
            .collect();
        assert_eq!(seen, expect);
        let (last, none) = whole.window(8, 4);
        assert_eq!((last.lines.len(), none), (2, None));
    }

    #[test]
    fn the_editor_buffer_methods_are_gone_and_the_rest_stay() {
        for gone in [
            "history/register",
            "history/batch",
            "history/resync",
            "history/unregister",
        ] {
            assert!(
                crate::registry::find(gone).is_none(),
                "{gone} is still a method: the editor's journal replaced it"
            );
        }
        for kept in [
            "history/revert/preview",
            "history/revert/apply",
            "history/fork",
            "history/fork/drop",
            "history/compare",
            "history/take",
            "history/redo",
            "history/blame",
            "history/hunks",
            "history/op/hunks",
            "history/provenance",
            "history/revert/hunk",
            "git/blame",
            "git/stage-hunk",
        ] {
            assert!(crate::registry::find(kept).is_some(), "{kept} is gone");
        }
    }
}
