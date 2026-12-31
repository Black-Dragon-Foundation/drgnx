//! The review of an agent's changes and the undo of them (`docs/develop/review.md`): the tab "Review" (`review/*`), the
//! undo card and the running undo (`undo/*`), the line of a turn, and what the agent is told of an undo.  All of it is
//! the user's alone.
//!
//! The hub calculates every part.  A caller names a part by its lines in the file now, and every write names the text
//! that the caller saw by its hash; a file that has another text is refused and nothing is written to it.

use super::method;
use crate::registry::Method;
use crate::types::Id;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Who wrote a part of a text.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, JsonSchema)]
#[serde(tag = "who", rename_all = "kebab-case")]
pub enum ReviewWriter {
    You,
    Agent {
        session: String,
        name: String,
    },
    /// A change that no operation of drgnx made.
    Outside,
}

/// How sure the hub is of who wrote a change.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, JsonSchema,
)]
#[serde(rename_all = "kebab-case")]
pub enum ReviewProof {
    /// drgnx made the write itself.
    Recorded,
    /// The agent's report gives exactly the text after.
    Reported,
    /// Only one step ran at that time and nobody recorded a write: "not certain".
    OnlyStep,
    /// Two steps ran at once, or a recorded write explains only a part: "not certain".
    During,
    /// There is no state before the step: it cannot be restored.
    NoState,
}

/// Lines `start..end` of the file as it is now (0 is the first line).  `start == end`: a place where lines were removed.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, JsonSchema,
)]
#[serde(deny_unknown_fields)]
pub struct LineRange {
    pub start: u32,
    pub end: u32,
}

/// What became of a part.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(tag = "state", rename_all = "kebab-case")]
pub enum PartState {
    Open,
    Kept {
        /// The entry that `review/unkeep` takes.
        keep: u64,
    },
    Undone {
        /// The operation that `review/take-back` takes.
        operation: u64,
        /// The undo was made for another agent: "Undone together with Claude's change".
        #[serde(default, skip_serializing_if = "Option::is_none")]
        together: Option<String>,
    },
}

/// The permission bits of a file before and after the chosen changes (`0o644`, `0o755`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ModeChange {
    pub old: u32,
    pub new: u32,
}

/// One changed place of a file.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_1000)]
pub struct ReviewPart {
    pub now: LineRange,
    /// Set: the part is the file's permissions, and no line. Its `now` is `{start: u32::MAX, end: u32::MAX}`, which names
    /// it in an item of a Keep or an undo.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<ModeChange>,
    /// The lines there now, each with its line break.
    pub text: Vec<String>,
    /// The line directly over the part, if there is one: for the screen only.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub before: Vec<String>,
    /// The two lines directly after the part, or as many as there are: for the screen only.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub behind: Vec<String>,
    /// The lines before the first chosen change: what an undo writes there.
    pub old: Vec<String>,
    /// The lines after the last chosen change, when a later writer changed them (`mixed`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after: Option<Vec<String>>,
    /// The writers of the part, in order.
    pub writers: Vec<ReviewWriter>,
    pub proof: ReviewProof,
    pub state: PartState,
    /// A writer that was not chosen changed the part, or it can be another agent's: an undo of it asks first.
    pub mixed: bool,
    /// Who else may have written it, for the question.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub others: Vec<ReviewWriter>,
    /// The operations that a yes to the question names (`also`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub also: Vec<u64>,
    /// The lines there now have a password or a key.  An undo does not keep them, so it cannot be taken back: say so
    /// before the click.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub no_take_back: bool,
}

/// What happened to a file.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum FileKind {
    Edited,
    New,
    Deleted,
    Renamed,
    /// Binary, or over the size limit of the comparison: one part, the whole file.
    Binary,
    /// Permissions only.
    Mode,
    /// A link.
    Link,
    /// A private file: its name and no text.
    Private,
}

/// Why something cannot be undone, or why an undo left a file.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(tag = "why", rename_all = "kebab-case")]
pub enum NoUndo {
    /// On the deny list now: not shown and not undone.
    Private,
    /// A secret file, a name that the ignore rules give, another repository, or outside the folder: no copy was kept.
    NoCopy {
        reason: NoCopyReason,
    },
    /// The text of which the undo needs a copy has a password or a key in it.
    SecretText,
    /// The undo replaced lines with a password or a key, which are not kept: it cannot be taken back.
    NotKept,
    /// No state before the change.
    NoState,
    /// The checkout is on another branch.
    OtherBranch {
        branch: String,
    },
    /// A file that the plan does not move or remove is at the old path.
    PlaceTaken,
    NoPermission,
    /// Another program has the file open for writing.
    OpenForWriting,
    /// The file changed since the caller saw it.
    Changed,
    /// The file has newer text that the list has not recorded yet, because a step of an agent still runs.
    StepRuns,
    /// A part has a writer that the question did not name.
    NewWriter,
    /// Another writer deleted the file after the agent's change.  History brings it back, not the undo.
    DeletedLater {
        /// `outside`: there is no record of who did it.
        by: ReviewWriter,
    },
    /// Another error of one file, in the words of the system.
    Io {
        text: String,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum NoCopyReason {
    SecretFile,
    IgnoreRule,
    OtherRepository,
    OutsideFolder,
}

/// The marks of a file's row.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Marks {
    pub not_certain: bool,
    pub mixed: bool,
    pub no_old_text: bool,
}

/// A change after the chosen ones, away from every chosen part: an undo leaves it.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LaterChange {
    /// Its first line in the file now, as a user counts.
    pub line: u32,
    /// `outside`: there is no record of who did it.
    pub by: ReviewWriter,
}

/// The name change of a file, one change of its own.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NameChange {
    /// Where it was before the first chosen change.
    pub from: String,
    /// Where it is now.
    pub to: String,
}

/// One row of `review/files`.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct ReviewRow {
    /// Relative to the checkout.
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    pub kind: FileKind,
    pub marks: Marks,
    pub plus: u32,
    pub minus: u32,
    /// Parts not reviewed.
    pub open: u32,
    pub kept: u32,
    pub undone: u32,
    pub writers: Vec<ReviewWriter>,
    /// Set: no undo is possible.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub no_undo: Option<NoUndo>,
    /// The id of the text now; none when there is no file or it is private.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hash: Option<String>,
    /// An undo of a part not reviewed cannot be taken back (`ReviewPart.no_take_back`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub no_take_back: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReviewFilesParams {
    pub session: Id,
    /// Also the files of which every part is kept or undone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub all: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_1000)]
pub struct ReviewFiles {
    /// The version of the operation list that the rows were calculated at.
    pub version: u64,
    pub files: Vec<ReviewRow>,
    /// The files that have a part not reviewed (a private file is not counted).
    pub unreviewed: u32,
    /// The files that "Keep all" keeps: it leaves out what is not certain, mixed or without its old text.
    pub keepable: u32,
    /// Another program's agent, or a session with no record: there is nothing to review.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub empty_why: Option<String>,
    /// The files, not in `files`, that changed in the time of the session with no step that names them: drgnx does not
    /// know who changed them.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub unnamed: u32,
}

fn is_zero(n: &u32) -> bool {
    *n == 0
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReviewFileParams {
    pub session: Id,
    pub path: String,
}

/// One file of the review.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_1000)]
pub struct ReviewText {
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<NameChange>,
    pub kind: FileKind,
    /// The id of the text now; none when there is no file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hash: Option<String>,
    pub version: u64,
    pub parts: Vec<ReviewPart>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub later: Option<LaterChange>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub no_undo: Option<NoUndo>,
}

/// The parts of one file that a call acts on, and the text that the caller saw.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReviewItem {
    pub path: String,
    /// None: the caller saw no file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hash: Option<String>,
    #[schemars(length(max = 1000))]
    pub parts: Vec<LineRange>,
    /// The name change is one of the things acted on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct KeepParams {
    pub session: Id,
    #[schemars(length(max = 1000))]
    pub items: Vec<ReviewItem>,
}

/// A file that a call refused.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FileRefusal {
    pub path: String,
    pub refused: NoUndo,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_1000)]
pub struct Kept {
    /// The entry of the list; none when every file was refused.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keep: Option<u64>,
    pub refused: Vec<FileRefusal>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UnkeepParams {
    pub keep: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReviewUndoParams {
    pub session: Id,
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hash: Option<String>,
    #[schemars(length(max = 1000))]
    pub parts: Vec<LineRange>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<bool>,
    /// The operations that the question showed.  A part with another one is refused with `new-writer`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schemars(length(max = 1000))]
    pub also: Vec<u64>,
    /// More files of the same act (the two files of a taken place).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schemars(length(max = 1000))]
    pub with: Vec<ReviewItem>,
}

/// The answer of a call that starts an undo.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_1000)]
pub struct UndoAnswer {
    /// The undo (`undo/state`); none when nothing was started.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operation: Option<u64>,
    /// The files that were not written, each with its reason.
    pub refused: Vec<FileRefusal>,
    /// A take-back that asks first: the operations that changed its lines since.  Call again with them in `also`.
    pub ask: Vec<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TakeBackParams {
    /// An undo.
    pub operation: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schemars(length(max = 1000))]
    pub also: Vec<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct KeptTextsParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
}

/// A text that an undo displaced: the whole file as it was before the undo.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct UndoneText {
    pub id: u64,
    /// The checkout and the path in it.
    pub root: String,
    pub path: String,
    /// The undo: `Undone { operation, writers }`.
    pub operation: u64,
    pub writers: Vec<ReviewWriter>,
    /// Seconds since the epoch.
    pub at: f64,
    /// The lines of this text that the undo took away.
    pub lines: Vec<LineRange>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_1000)]
pub struct UndoneTexts {
    pub texts: Vec<UndoneText>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct KeptTextParams {
    pub id: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct KeptTextBody {
    /// None: the file is private now, or the text is not UTF-8.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}

/// Which changes an undo takes.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum UndoChoice {
    /// One step: the conversation entry of its first call entry (the id of its block).
    Step { entry: u64 },
    /// One turn, by its number.
    Turn { turn: u64 },
    /// All of the session's work.
    Session,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CardParams {
    pub session: Id,
    pub choice: UndoChoice,
}

/// One file of the undo card.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_1000)]
pub struct CardFile {
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<NameChange>,
    pub kind: FileKind,
    pub marks: Marks,
    /// The id of the text that the card shows: `undo/start` writes only over it.  None: there is no file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hash: Option<String>,
    /// The parts that the card undoes, with their texts.
    pub parts: Vec<ReviewPart>,
    /// Selected at first: no part is mixed and the file can be undone.
    pub selected: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub no_undo: Option<NoUndo>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub later: Option<LaterChange>,
    /// Kept parts that stay ("1 kept change stays").
    pub kept: u32,
    /// The editor has unsaved text in this file; it is not touched.
    pub unsaved: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_1000)]
pub struct Card {
    pub version: u64,
    pub files: Vec<CardFile>,
    /// The shell commands of the choice: they can have changed what drgnx cannot see.
    pub commands: u32,
}

/// A file that the card selected, as the user saw it.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StartParams {
    pub session: Id,
    pub choice: UndoChoice,
    #[schemars(length(max = 1000))]
    pub files: Vec<ReviewItem>,
    /// The operations that the card named for its mixed files.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schemars(length(max = 1000))]
    pub also: Vec<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OperationParams {
    pub operation: u64,
}

/// Why an undo stopped before its last file.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum StopWhy {
    You,
    Crash,
    /// The disk is full, read only or gone.
    Disk,
}

/// Where an undo is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(tag = "state", rename_all = "kebab-case")]
pub enum RunState {
    Running { done: u32, of: u32 },
    Stopped { done: u32, of: u32, why: StopWhy },
    Done { done: u32, of: u32 },
}

/// A file of a running undo.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UndoRunFile {
    pub path: String,
    /// The file is private now (asked at each read): show its name and "private file", and nothing else of it.
    pub private: bool,
}

/// One undo, owned by the hub's operation list.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_1000)]
pub struct UndoRun {
    pub operation: u64,
    pub session: String,
    /// What the user chose to undo.
    pub choice: UndoChoice,
    /// The files of the undo, in the order in which they are undone: `done` of `run` counts from the start of it.
    pub files: Vec<UndoRunFile>,
    pub run: RunState,
    pub refused: Vec<FileRefusal>,
    /// The user saw the result (`undo/seen`): no notice.
    pub seen: bool,
    /// The undo that this one takes back.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub takes_back: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct UndoRuns {
    /// The undos that run, and the stopped or partly refused ones that the user has not seen.
    pub runs: Vec<UndoRun>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SessionParams {
    pub session: Id,
}

/// The line of a turn.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(tag = "line", rename_all = "kebab-case")]
pub enum TurnUndo {
    /// The turn changed no file: the line has no button.
    None,
    /// `Undo…`
    Can,
    Running {
        operation: u64,
    },
    /// All of it is undone; `one`: by one undo, so the button is "Take back".
    Undone {
        operation: u64,
        one: bool,
    },
    InPart {
        operation: u64,
    },
    Refused {
        operation: u64,
    },
    Stopped {
        operation: u64,
    },
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TurnLine {
    pub turn: u64,
    /// The first entry of the turn in the conversation: the line stands before that block.
    pub entry: u64,
    /// Seconds since the epoch.
    pub at: f64,
    /// The turn runs: no `Undo…`.
    pub works: bool,
    pub undo: TurnUndo,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_1000)]
pub struct Turns {
    pub turns: Vec<TurnLine>,
}

/// The line "Tell Claude what you undid" of a session: what the next message tells it, unless the user takes it away.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_1000)]
pub struct Telling {
    /// The entries that the line shows (`undo/untell`); empty: no line.
    pub entries: Vec<u64>,
    /// The names; a private file is "a private file".
    pub names: Vec<String>,
    /// Every entry is a take-back of an undo that the agent heard of: "Tell Claude what you put back".
    pub put_back: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UntellParams {
    pub session: Id,
    #[schemars(length(max = 1000))]
    pub entries: Vec<u64>,
}

pub(crate) fn methods() -> Vec<Method> {
    vec![
        method!(
            "review/files", ReviewFilesOf(ReviewFilesParams) -> ReviewFiles,
            size: Small,
            classes: [User], writes: false, program: Free,
            doc: "the files that a session changed, each with its parts not reviewed, kept and undone, its marks and why it cannot be undone",
        ),
        method!(
            "review/file", ReviewFile(ReviewFileParams) -> ReviewText,
            size: Small,
            classes: [User], writes: false, program: Free,
            doc: "the changed places of one file of a session, with the texts before and now and their writers; refused text for a private file",
        ),
        method!(
            "review/keep", ReviewKeep(KeepParams) -> Kept,
            size: Small,
            classes: [User], writes: true, program: Never,
            doc: "mark the parts that the view showed as agreed; a file with another text is refused; nothing is written to a file",
        ),
        method!(
            "review/unkeep", ReviewUnkeep(UnkeepParams) -> bool,
            size: Small,
            classes: [User], writes: true, program: Never,
            doc: "take a Keep back: its parts are not reviewed again",
        ),
        method!(
            "review/undo", ReviewUndo(ReviewUndoParams) -> UndoAnswer,
            size: Small,
            classes: [User], writes: true, program: Never,
            doc: "undo the parts of one file that the view showed; over a file with another text nothing is written; the text that goes is kept first",
        ),
        method!(
            "review/take-back", ReviewTakeBack(TakeBackParams) -> UndoAnswer,
            size: Small,
            classes: [User], writes: true, program: Never,
            doc: "take an undo back; when its lines changed since, `ask` names the operations and nothing is written",
        ),
        method!(
            "review/kept-texts", ReviewKeptTexts(KeptTextsParams) -> UndoneTexts,
            size: Small,
            classes: [User], writes: false, program: Free,
            doc: "the texts that undos displaced, for the list \"Kept texts\"",
        ),
        method!(
            "review/kept-text", ReviewKeptText(KeptTextParams) -> KeptTextBody,
            size: Small,
            classes: [User], writes: false, program: Free,
            doc: "one text that an undo displaced; none for a file that is private now",
        ),
        method!(
            "undo/card", UndoCard(CardParams) -> Card,
            size: Small,
            classes: [User], writes: false, program: Never,
            doc: "what an undo of a step, a turn or a session would do: the files, their parts and texts, what is selected, and why a file cannot be undone",
        ),
        method!(
            "undo/start", UndoStart(StartParams) -> UndoAnswer,
            size: Small,
            classes: [User], writes: true, program: Never,
            doc: "undo the files that the card showed and the user selected; each is written only over the text that the card showed",
        ),
        method!(
            "undo/stop", UndoStop(OperationParams) -> UndoRun,
            size: Small,
            classes: [User], writes: true, program: Never,
            doc: "stop a running undo after the file that is written now",
        ),
        method!(
            "undo/continue", UndoContinue(OperationParams) -> UndoRun,
            size: Small,
            classes: [User], writes: true, program: Never,
            doc: "continue a stopped undo with the files that are left; a file that changed since is refused",
        ),
        method!(
            "undo/state", UndoState(OperationParams) -> UndoRun,
            size: Small,
            classes: [User], writes: false, program: Free,
            doc: "where an undo is and what it refused",
        ),
        method!(
            "undo/runs", UndoRunsOf(crate::methods::Empty) -> UndoRuns,
            size: Small,
            classes: [User], writes: false, program: Free,
            doc: "the undos that run and the results that the user has not seen",
        ),
        method!(
            "undo/seen", UndoSeen(OperationParams) -> bool,
            size: Small,
            classes: [User], writes: true, program: Never,
            doc: "the user saw the result of an undo: its notice goes in every window",
        ),
        method!(
            "undo/turns", UndoTurns(SessionParams) -> Turns,
            size: Small,
            classes: [User], writes: false, program: Free,
            doc: "the line of each turn of a session, with its time and whether it can be undone",
        ),
        method!(
            "undo/told", UndoTold(SessionParams) -> Telling,
            size: Small,
            classes: [User], writes: false, program: Never,
            doc: "what the next message to a session tells its agent of the user's undos",
        ),
        method!(
            "undo/untell", UndoUntell(UntellParams) -> bool,
            size: Small,
            classes: [User], writes: true, program: Never,
            doc: "do not tell the agent what these entries name (the cross of the line)",
        ),
    ]
}
