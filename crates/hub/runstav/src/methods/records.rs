//! Records: a project's specs, plans, ledgers, decision records, DEFERRED, the build board and `board.org` adopted
//! into the graph, and the files kept in step with it (`docs/develop/records.md`).  An edit on either side reaches
//! the other through a three-way merge per piece; both sides changing one piece keeps the file's text and flags the
//! record, which the user (or a manager, under `graph.change`) resolves.  The hub never commits the files.

use super::graph::ParsedId;
use super::{Empty, invalid, method};
use crate::registry::Method;
use crate::types::{AbsPath, Bounded, Cursor, Id, Status, Text, null_as_empty};
use crate::wire::Error;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// A kind of record file.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum RecordKind {
    Specs,
    Plans,
    Ledgers,
    Deferred,
    BuildBoard,
    Board,
    Decisions,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
pub struct ImportParams {
    /// The org folder.
    pub root: AbsPath,
    /// Only one kind of file (`board` is never imported unless named).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub only: Option<RecordKind>,
    /// Read and count, write nothing (no backup, no graph, no view).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dry_run: Option<bool>,
    /// Only this record file, which must lie under `root` and be one the importer would find (not ignored).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<AbsPath>,
    /// Adopt a root that `records/forget-root` turned off ("not for this project") again: its `records.adopt` goes
    /// back on first.  Without it, an import of such a root is refused.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adopt: Option<bool>,
}

/// One file the importer read.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ImportedFile {
    pub path: String,
    pub kind: RecordKind,
    /// The entity the file became (its plan, ledger or register).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entity: Option<String>,
    /// Entities created or changed, and graph operations applied (or that would be, on a dry run).
    pub entities: u64,
    pub ops: u64,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct ImportReport {
    pub dry_run: bool,
    /// Where every file was copied before the import (none on a dry run).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backup: Option<String>,
    #[serde(default, deserialize_with = "null_as_empty")]
    pub files: Vec<ImportedFile>,
    /// What the import kept but could not read: a plan task's status line with a word that is no status (the file,
    /// the task and the word); its ticks decide.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
pub struct ByPath {
    /// One view's file; none: every view.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<AbsPath>,
    /// How many views at most (and, apart, how many skipped files): 1 to [`STATUS_MAX_LIMIT`]; [`STATUS_DEFAULT_LIMIT`]
    /// when not given.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    /// The `next` of the page before; the same `path` must come with it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<Cursor>,
}

/// How many views `records/status` answers in a page when `limit` is not given.
pub const STATUS_DEFAULT_LIMIT: u32 = 100;

/// The most views that `limit` of `records/status` may ask for.
pub const STATUS_MAX_LIMIT: u32 = 500;

/// How many sections (and, apart, how many links) `records/read` answers in a page when `limit` is not given.
pub const READ_DEFAULT_LIMIT: u32 = 50;

/// The most sections or links that `limit` of `records/read` may ask for.
pub const READ_MAX_LIMIT: u32 = 200;

/// One view file and where it stands.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct ViewStatus {
    pub path: String,
    pub kind: RecordKind,
    /// The entity the view shows.
    pub entity: String,
    /// When the hub last wrote it, and the hash it wrote.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub written: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hash: Option<String>,
    /// The file differs from what the hub last wrote.
    pub changed: bool,
    /// The records of the view both sides changed: the file's text is kept, the graph's version stays the record's
    /// until one is chosen (`records/resolve`).
    #[serde(default, deserialize_with = "null_as_empty")]
    pub conflicts: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct Views {
    #[serde(default, deserialize_with = "null_as_empty")]
    #[schemars(length(max = 500))]
    pub views: Vec<ViewStatus>,
    /// The files the last full import of each root left out: over 2 MiB, or git-ignored.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schemars(length(max = 500))]
    pub skipped: Vec<Skipped>,
    /// The `cursor` of the next page: the views and the skipped files each go on where they ended; missing at the end.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<Cursor>,
    /// How many rows (views and skipped files) follow this page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remaining: Option<u64>,
}

/// Why the importer left a record file out.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum SkipWhy {
    /// Over 2 MiB (by its size; the file is never read).
    TooBig,
    /// The root's git ignore rules (`.gitignore` files, `.git/info/exclude`) exclude it.
    GitIgnored,
}

/// A record file the importer left out, and why.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Skipped {
    pub path: String,
    pub why: SkipWhy,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
pub struct ForgetRootParams {
    /// The project root whose records go ("not for this project").
    pub root: AbsPath,
}

/// What `records/forget-root` retired: the pieces, and the files they came from (the files themselves are untouched).
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Forgotten {
    pub pieces: u64,
    pub files: u64,
}

/// Which version of a conflicted record stays.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Keep {
    /// The file's text becomes the record's.
    File,
    /// The graph's version is written back into the file.
    Graph,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
pub struct ResolveParams {
    /// The conflicted record.
    pub id: Id,
    pub keep: Keep,
}

/// A conflicted record, both versions.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Conflict {
    pub id: String,
    pub path: String,
    /// The file's text of the record, and the graph's.
    pub file: String,
    pub graph: String,
    pub at: f64,
}

/// What resolving did.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Resolved {
    pub id: String,
    pub keep: Keep,
    pub path: String,
}

/// The `mirror-state` event: a mirror moved (one per move).
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MirrorState {
    pub path: String,
    /// `rendering`, `clean`, `applying`, `held` or `detached`.
    pub state: String,
    /// Why a held mirror waits (`agent-wrote`, `parse`, `piece-conflict`, `looks-like-checkout`, `needs-confirm`,
    /// `read-only`, `blocked`); none otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// The `records-notice` event: a project's record files were adopted, once per root; the hub rewrites none of them
/// before it is sent.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RecordsNotice {
    pub root: String,
    #[serde(default, deserialize_with = "null_as_empty")]
    pub files: Vec<String>,
    /// Where the files and the graph store were copied first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backup: Option<String>,
}

/// What a written record is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum DocKind {
    Spec,
    Decision,
}

/// One section written: with a `key` (from `records/read`) it replaces that section, without one it is new (after
/// `after`, else last).
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
pub struct SectionWrite {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<Bounded<String, 128>>,
    /// The heading text: no `#`, no line break.
    pub heading: Bounded<String, 256>,
    /// The text under the heading; it may hold no level-2 heading outside a code fence.
    pub body: Text,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after: Option<Bounded<String, 128>>,
}

/// A spec or decision record written, in one transaction.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
pub struct RecordWrite {
    /// The record (its head's id); none creates one (then `project`, `path` and `title` are needed).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub record: Option<ParsedId>,
    pub kind: DocKind,
    /// The project of a new record (an agent's is its own).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<ParsedId>,
    /// A new record's view file, relative to the project root: `docs/specs/<repo>/<name>.md` (or `docs/decisions/…`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<Bounded<String, 512>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<Bounded<String, 512>>,
    /// `proposed` or `approved` (`accepted` for a decision), `superseded`; an agent may not approve.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<Status>,
    #[serde(default)]
    pub sections: Bounded<Vec<SectionWrite>, 64>,
    /// Section keys to drop.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remove: Option<Bounded<Vec<Bounded<String, 128>>, 64>>,
    /// The version the writer read (`records/read`); 0 for a new record.
    pub base_version: u64,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SectionId {
    pub key: String,
    pub id: String,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct RecordWritten {
    pub record: String,
    pub path: String,
    pub tx: u64,
    pub version: u64,
    #[serde(default, deserialize_with = "null_as_empty")]
    pub sections: Vec<SectionId>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
pub struct RecordRead {
    pub record: ParsedId,
    /// How many sections (and, apart, how many links) at most: 1 to [`READ_MAX_LIMIT`]; [`READ_DEFAULT_LIMIT`] when not
    /// given.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    /// The `next` of the page before; the same `record` must come with it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<Cursor>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SectionView {
    pub key: String,
    pub id: String,
    pub heading: String,
    pub body: String,
    pub conflict: bool,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RecordLink {
    pub kind: String,
    pub to: String,
    pub outgoing: bool,
}

/// A spec or decision with its sections, as `records/write` takes them back.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct RecordView {
    pub record: String,
    pub kind: DocKind,
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    pub version: u64,
    pub head: String,
    /// A page of the sections, in the record's order.
    #[serde(default, deserialize_with = "null_as_empty")]
    #[schemars(length(max = 200))]
    pub sections: Vec<SectionView>,
    /// A page of the links.
    #[serde(default, deserialize_with = "null_as_empty")]
    #[schemars(length(max = 200))]
    pub links: Vec<RecordLink>,
    /// For an agent: how many linked records the user's deny list left out of `links`, in words that name none; missing
    /// when none was.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kept_out: Option<String>,
    /// The `cursor` of the next page: the sections and the links each go on where they ended; missing at the end.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<Cursor>,
    /// How many sections and links follow this page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remaining: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
pub struct AdoptParams {
    /// The org folder the files lie under.
    pub root: AbsPath,
    /// The plans, specs and decision records to adopt as views.
    pub paths: Vec<AbsPath>,
    /// Read and report, write nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dry_run: Option<bool>,
    /// Adopt `*.ledger.md` files too (refused by name otherwise, until the user turns ledgers on).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ledgers: Option<bool>,
}

/// One file adopted: its head entity and how many pieces it holds (none and 0 on a dry run).
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct AdoptedFile {
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entity: Option<String>,
    pub pieces: u64,
    /// The keys of a memory file's header that the record does not keep.
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "null_as_empty"
    )]
    pub not_kept: Vec<String>,
    /// The ids of the records that the file makes, changes and retires (also on a dry run).
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "null_as_empty"
    )]
    pub created: Vec<String>,
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "null_as_empty"
    )]
    pub updated: Vec<String>,
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "null_as_empty"
    )]
    pub retired: Vec<String>,
    /// What else the adoption does, also on a dry run: each change of a state, each new card, a file written again.
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "null_as_empty"
    )]
    pub effects: Vec<String>,
}

/// What keeps a file from being adopted: the file, the task (when one), the line (1-based) and why.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AdoptProblem {
    pub file: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
    pub line: u32,
    pub message: String,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct AdoptReport {
    pub dry_run: bool,
    #[serde(default, deserialize_with = "null_as_empty")]
    pub adopted: Vec<AdoptedFile>,
    /// A file with a problem is not adopted.
    #[serde(default, deserialize_with = "null_as_empty")]
    pub problems: Vec<AdoptProblem>,
}

/// One mirror, from its row: its file, the entity it shows (none once detached), its state, why it waits when held,
/// and the digest of its last render when it is clean.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MirrorRow {
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entity: Option<String>,
    /// `rendering`, `clean`, `applying`, `held` or `detached`.
    pub state: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_render: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct Mirrors {
    #[serde(default, deserialize_with = "null_as_empty")]
    pub mirrors: Vec<MirrorRow>,
}

/// `records/write-refusal`: may an agent write the file PATH (`agents.record-folders`)?
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WriteRefusalParams {
    pub path: AbsPath,
    /// The ids of the agent that writes: its session, and `ext:KIND:PID` for each process above the caller.
    #[serde(default)]
    pub actors: Vec<String>,
}

/// Why the agent may not write the file; none: it may.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WriteRefusal {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
}

/// `records/saved`: mirror files the user saved by hand (the editor's save, the user's own command).
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SavedParams {
    pub paths: Vec<AbsPath>,
}

/// `records/claim` and `records/release`: the files a command is about to change, or has changed, and who runs it.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
pub struct ClaimParams {
    /// The mirror files a command is about to change (claim), or changed (release; none: the agent's session ended,
    /// and all its claims end).
    #[serde(default)]
    pub paths: Vec<AbsPath>,
    /// Who runs the command (an agent's id): a claim and its release name the same one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
}

/// A claim opened or released: it lasts until its release, the agent's session end or a hub restart, never by time.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Claimed {
    /// How many of the paths are mirrors whose claim was opened (claim) or ended (release); the others are no one's.
    pub mirrors: u64,
}

/// What made an edit (`report_edit`'s `tool`, `records/edited`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum EditTool {
    /// An editor tool changed part of a file.
    Edit,
    /// A file written whole.
    Write,
    /// A shell command.
    Shell,
    /// A script (`sed -i`, `perl -i`, a program that rewrites files).
    Script,
    /// A formatter (`cargo fmt`).
    Formatter,
    /// A registered generator (`methods.json`, the settings reference).
    Generator,
}

impl EditTool {
    pub fn word(self) -> &'static str {
        match self {
            EditTool::Edit => "edit",
            EditTool::Write => "write",
            EditTool::Shell => "shell",
            EditTool::Script => "script",
            EditTool::Formatter => "formatter",
            EditTool::Generator => "generator",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
pub struct EditedParams {
    /// The files a tool changed (each under a lane's worktree to be linked to it).
    pub paths: Vec<AbsPath>,
    pub tool: EditTool,
    /// Who made the edit (an agent's id), for the event.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    /// A rule note on the lane of the paths (a shell command changed a source file).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<Text>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Edited {
    /// How many of the paths were linked to a lane (`touched`).
    pub touched: u64,
    /// The lane the note went on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub noted: Option<String>,
}

fn check_write(p: &RecordWrite) -> Result<(), Error> {
    if p.path.is_some() && p.record.is_some() {
        return Err(invalid("path", "a record that exists has its path already"));
    }
    Ok(())
}

pub(crate) fn methods() -> Vec<Method> {
    vec![
        method!(
            "records/import", RecordsImport(ImportParams) -> ImportReport,
            size: Small,
            classes: [User], writes: true, program: Never,
            doc: "a project's record files adopted into the graph (the files and the store backed up first; idempotent; the notice sent once per root); the hub never commits",
        ),
        method!(
            "records/status", RecordsStatus(ByPath) -> Views,
            size: Paged { default: STATUS_DEFAULT_LIMIT, max: STATUS_MAX_LIMIT },
            classes: [User], writes: false, program: Free,
            doc: "the record files: when each was written, whether it changed since, its conflicted records, a page at a time (limit, cursor; next and remaining in the answer)",
        ),
        method!(
            "records/conflict", RecordsConflict(crate::methods::exec::ById) -> Conflict,
            size: Small,
            classes: [User], writes: false, program: Free,
            doc: "a conflicted record: the file's text and the graph's version",
        ),
        method!(
            "records/write", RecordsWrite(RecordWrite) -> RecordWritten,
            size: Small,
            classes: [User], writes: true, program: AsAgent,
            doc: "a spec or decision record created or changed by section, in one tx (refused when base_version is behind); a new one names its view file under the project's docs/specs|decisions/<repo>/",
            check: check_write,
        ),
        method!(
            "records/read", RecordsRead(RecordRead) -> RecordView,
            size: Paged { default: READ_DEFAULT_LIMIT, max: READ_MAX_LIMIT },
            classes: [User], writes: false, program: Free,
            doc: "a spec or decision record: its head, sections with keys, links and version; the sections and the links come a page at a time (limit, cursor; next and remaining in the answer)",
        ),
        method!(
            "records/resolve", RecordsResolve(ResolveParams) -> Resolved,
            size: Small,
            classes: [User], writes: true, program: AsAgent,
            doc: "a conflicted record resolved: the file's text becomes the record's, or the graph's version is written back to the file",
        ),
        method!(
            "records/forget-root", RecordsForgetRoot(ForgetRootParams) -> Forgotten,
            size: Small,
            classes: [User], writes: true, program: Never,
            doc: "not for this project: the root's records retired and its records.adopt turned off (an import refuses it until adopt: true); the files are never touched",
        ),
        method!(
            "records/adopt", RecordsAdopt(AdoptParams) -> AdoptReport,
            size: Small,
            classes: [User], writes: true, program: AsAgent,
            doc: "plans, specs and decision records adopted once: the records become the source and each file their view (a file with a status word that maps to none is refused, every problem named)",
        ),
        method!(
            "records/mirrors", RecordsMirrors(Empty) -> Mirrors,
            size: Small,
            classes: [User], writes: false, program: Free,
            doc: "every mirror from its row: the file, the entity it shows, its state (rendering, clean, applying, held, detached), why a held one waits, the digest of its last render",
        ),
        method!(
            "records/write-refusal", RecordsWriteRefusal(WriteRefusalParams) -> WriteRefusal,
            size: Small,
            classes: [User], writes: false, program: Free,
            doc: "why an agent may not write a file in a folder that holds only records (agents.record-folders), with the call to make instead; none when it may",
        ),
        method!(
            "records/saved", RecordsSaved(SavedParams) -> Mirrors,
            size: Small,
            classes: [User], writes: true, program: Free,
            doc: "mirror files the user saved by hand: each change is the user's (applied, or held only for a text that does not parse, a conflict or a checkout), answered with the mirrors' rows after it",
        ),
        method!(
            "records/claim", RecordsClaim(ClaimParams) -> Claimed,
            size: Small,
            classes: [User], writes: true, program: AsAgent,
            doc: "mirror files a shell command is about to change, claimed until its release (records/release), the agent's session end or a hub restart, never by time: a change seen while the claim is open is the agent's and held with its bytes",
        ),
        method!(
            "records/release", RecordsRelease(ClaimParams) -> Claimed,
            size: Small,
            classes: [User], writes: true, program: Free,
            doc: "a shell command on mirror files ended: its claims end, and a change it made that the hub has not seen yet is seen as the agent's; with no paths the agent's session ended and all its claims end",
        ),
        method!(
            "records/edited", RecordsEdited(EditedParams) -> Edited,
            size: Small,
            classes: [User], writes: true, program: Free,
            doc: "files an outside agent's tool changed (a hook's report): an edit event with the tool, touched links from the lane whose worktree holds each file, and an optional rule note on that lane",
        ),
    ]
}
