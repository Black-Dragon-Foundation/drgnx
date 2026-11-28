//! A mirror's lifecycle (`docs/develop/records.md`, "Records and their mirrors"): a record file the hub writes from the
//! records is a mirror, one row in `mirror`, one state type ([`State`]), one writer ([`transition`]).  The user's bytes
//! are stored (`mirror_edit`) before anything is applied, a render is committed as [`State::Rendering`] before the file
//! is written, and a held mirror's file is never written.  Who wrote a change is a claim row (`mirror_claim`), opened
//! before an agent's command and ended by its release, the agent's session end or a hub restart: never a time window.

use norn::store::CoordDb;
use saga::record::ParseProblem;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// A text's digest (`saga::view::digest`).
pub type Digest = String;

/// Who wrote a change of a mirror's file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "who", rename_all = "kebab-case")]
pub enum Author {
    /// The user: their own command (`records resolve … mine`) or their editor's save (`records/saved`).
    User,
    /// Nobody claimed it (a shell, an editor the hub does not hear, a change made while the hub was down).
    Unattributed,
    /// An agent's command that had claimed the file.
    Agent { agent: String, claim: i64 },
}

/// One piece whose record and file both changed since the render.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Conflicted {
    pub piece: String,
    /// The digest of the record's body now.
    pub record: Digest,
}

/// Why a mirror is held: its file keeps the bytes, which wait for the user.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "why", rename_all = "kebab-case")]
pub enum HoldReason {
    /// An agent's command changed the file.
    AgentWrote { agent: String, claim: i64 },
    /// The text does not parse (every problem named).
    Parse { problems: Vec<Problem> },
    /// Pieces the user and a record both changed since the render.
    PieceConflict { pieces: Vec<Conflicted> },
    /// The bytes are an earlier render (a checkout, or an untick that brought one back).
    LooksLikeCheckout { render: Digest },
    /// Fields only the user may set, changed with no claim and no word from the user: the card asks.
    NeedsConfirm {
        fields: Vec<String>,
        card: Option<i64>,
    },
    /// A mirror written from its records only (a decision): the bytes are kept, not applied.
    ReadOnly,
    /// A `**Status:** blocked — REASON` the task's lifecycle refused (`norn::lifecycle::task::blocked_on`).
    Blocked { task: String, refused: String },
}

/// A parse problem, as stored.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Problem {
    pub task: Option<String>,
    pub line: u64,
    pub message: String,
}

impl From<&ParseProblem> for Problem {
    fn from(p: &ParseProblem) -> Self {
        Problem {
            task: p.task.clone(),
            line: u64::from(p.line),
            message: p.message.clone(),
        }
    }
}

/// Why a render was started.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Cause {
    Adopted,
    RecordsChanged,
    Applied,
    Resolved,
    Deleted,
    Restart,
}

/// Why a mirror ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DetachWhy {
    /// The user forgot the file or its folder.
    Forgot,
    /// The file became git-ignored.
    Ignored,
    /// The file grew past [`super::MAX_RECORD_BYTES`].
    TooBig,
}

/// A mirror's state: the `mirror` row's word and fields.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "kebab-case")]
pub enum State {
    /// The render is committed; the file is written next.  EXPECT is what the hub believes the file holds.
    Rendering {
        target: Digest,
        stamps: BTreeMap<String, Digest>,
        expect: Option<Digest>,
        cause: Cause,
    },
    /// The file is the last render.
    Clean {
        rendered: Digest,
        stamps: BTreeMap<String, Digest>,
        renders: Vec<Digest>,
    },
    /// The bytes of edit EDIT are stored; their apply is next.
    Applying { edit: i64, author: Author },
    /// The bytes of edit EDIT wait for the user; the file is not written.
    Held { why: HoldReason, edit: i64 },
    /// No longer a mirror.
    Detached { why: DetachWhy },
}

impl State {
    /// The state's word (the `mirror.state` column).
    pub fn word(&self) -> &'static str {
        match self {
            State::Rendering { .. } => "rendering",
            State::Clean { .. } => "clean",
            State::Applying { .. } => "applying",
            State::Held { .. } => "held",
            State::Detached { .. } => "detached",
        }
    }

    /// The hold reason's word, for a held mirror.
    pub fn reason(&self) -> Option<&'static str> {
        match self {
            State::Held { why, .. } => Some(match why {
                HoldReason::AgentWrote { .. } => "agent-wrote",
                HoldReason::Parse { .. } => "parse",
                HoldReason::PieceConflict { .. } => "piece-conflict",
                HoldReason::LooksLikeCheckout { .. } => "looks-like-checkout",
                HoldReason::NeedsConfirm { .. } => "needs-confirm",
                HoldReason::ReadOnly => "read-only",
                HoldReason::Blocked { .. } => "blocked",
            }),
            _ => None,
        }
    }
}

/// What the user says to a held mirror.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Resolution {
    /// Apply the held bytes as the user's.
    Mine,
    /// Keep the records: the file is rendered again, the bytes kept as a discarded edit.
    Record,
    /// The same as `Record`, said of an edit the user no longer wants.
    Discard,
}

/// What moves a mirror.
#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    Adopt,
    FileSeen { author: Author },
    RecordsChanged,
    Written { digest: Digest },
    Resolve(Resolution),
    Forget(DetachWhy),
    Restart,
}

impl Event {
    pub fn word(&self) -> &'static str {
        match self {
            Event::Adopt => "adopt",
            Event::FileSeen { .. } => "file-seen",
            Event::RecordsChanged => "records-changed",
            Event::Written { .. } => "written",
            Event::Resolve(_) => "resolve",
            Event::Forget(_) => "forget",
            Event::Restart => "restart",
        }
    }
}

/// One row of the exit table: from FROM, EVENT may lead to one of TO.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Exit {
    pub from: &'static str,
    pub event: &'static str,
    pub to: &'static [&'static str],
}

/// Every exit of every state.
pub const EXITS: &[Exit] = &[];

/// An edit's bytes as stored.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Edit {
    pub id: i64,
    pub author: String,
    pub text: String,
    /// `pending`, `held` or `discarded`.
    pub kind: String,
}

/// The mirror at PATH (none: not a mirror).
pub async fn state(db: &CoordDb, path: &Path) -> villa::Result<Option<State>> {
    let _unbuilt = (db, path);
    Ok(None)
}

/// Every mirror row, by path.
pub async fn all(db: &CoordDb) -> villa::Result<Vec<(PathBuf, State)>> {
    let _unbuilt = db;
    Ok(Vec::new())
}

/// The stored edits of the mirror at PATH, oldest first.
pub async fn edits(db: &CoordDb, path: &Path) -> villa::Result<Vec<Edit>> {
    let _unbuilt = (db, path);
    Ok(Vec::new())
}

fn unbuilt() -> State {
    State::Detached {
        why: DetachWhy::Forgot,
    }
}

/// The file at PATH changed (or may have), written by AUTHOR: its bytes stored, then applied, held or rendered.
pub async fn file_seen(db: &CoordDb, path: &Path, author: Author) -> villa::Result<State> {
    let _unbuilt = (db, path, author);
    Ok(unbuilt())
}

/// The records of the mirror at PATH changed: rendered when the mirror is clean.
pub async fn records_changed(db: &CoordDb, path: &Path) -> villa::Result<State> {
    let _unbuilt = (db, path);
    Ok(unbuilt())
}

/// The user's answer to the held mirror at PATH.
pub async fn resolve(db: &CoordDb, path: &Path, r: Resolution) -> villa::Result<State> {
    let _unbuilt = (db, path, r);
    Ok(unbuilt())
}

/// The mirror at PATH ended.
pub async fn forget(db: &CoordDb, path: &Path, why: DetachWhy) -> villa::Result<State> {
    let _unbuilt = (db, path, why);
    Ok(State::Clean {
        rendered: String::new(),
        stamps: BTreeMap::new(),
        renders: Vec::new(),
    })
}

/// The hub's start: every open claim ended, every mirror brought on from its row.
pub async fn restart(db: &CoordDb) -> villa::Result<Vec<(PathBuf, State)>> {
    let _unbuilt = db;
    Ok(Vec::new())
}

/// AGENT's claim on PATHS (the mirrors among them), before its command runs: how many it opened.
pub async fn claim_open(db: &CoordDb, agent: &str, paths: &[PathBuf]) -> villa::Result<u64> {
    let _unbuilt = (db, agent, paths);
    Ok(0)
}

/// AGENT's command on PATHS ended: its claims end, and a change it made is seen as its.
pub async fn claim_release(db: &CoordDb, agent: &str, paths: &[PathBuf]) -> villa::Result<u64> {
    let _unbuilt = (db, agent, paths);
    Ok(0)
}

/// Who a change of PATH seen now is from: the agent of an open claim, else nobody.
pub async fn author_of(db: &CoordDb, path: &Path) -> villa::Result<Author> {
    let _unbuilt = (db, path);
    Ok(Author::User)
}

/// The steps of a render and an apply a test can stop at.
#[cfg(any(test, feature = "test-support"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Step {
    /// `Rendering` committed, before the new bytes are written.
    RenderingCommitted,
    /// The new bytes written to the temp file, before the swap.
    BeforeSwap,
    /// The swap done, before `Written` commits.
    Swapped,
    /// The edit's bytes stored, before the apply.
    EditStored,
}

/// What a test's hook says: go on, or stop here as a crash would.
#[cfg(any(test, feature = "test-support"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hook {
    Go,
    Crash,
}

#[cfg(any(test, feature = "test-support"))]
type HookFn = std::sync::Arc<
    dyn Fn() -> std::pin::Pin<Box<dyn std::future::Future<Output = Hook> + Send>> + Send + Sync,
>;

#[cfg(any(test, feature = "test-support"))]
static HOOKS: std::sync::Mutex<Vec<(PathBuf, Step, HookFn)>> = std::sync::Mutex::new(Vec::new());

/// A test's hook at STEP of the work on PATH (once: it is taken when it runs).
#[cfg(any(test, feature = "test-support"))]
pub fn on_step<F, Fut>(path: &Path, step: Step, f: F)
where
    F: Fn() -> Fut + Send + Sync + 'static,
    Fut: std::future::Future<Output = Hook> + Send + 'static,
{
    let f: HookFn = std::sync::Arc::new(move || Box::pin(f()));
    saman::lock(&HOOKS).push((path.to_path_buf(), step, f));
}

#[cfg(test)]
mod props;
#[cfg(test)]
mod tests;
