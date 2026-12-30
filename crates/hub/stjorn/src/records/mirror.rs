//! A mirror's lifecycle (`docs/develop/records.md`, "Records and their mirrors"): a record file the hub writes from the
//! records is a mirror, one row in `mirror`, one state type ([`State`]), one writer ([`put`], checked against
//! [`EXITS`]).  The user's bytes are stored (`mirror_edit`) before anything is applied, a render is committed as
//! [`State::Rendering`] before the file is written, and a held mirror's file is never written.  Who wrote a change is a
//! claim row (`mirror_claim`), opened before an agent's command and ended by its release, the agent's session end or a
//! hub restart: never a time window.
//!
//! - **Conflicts are by text.** Every render keeps each piece's stamp (the digest of its text in the file).  A piece
//!   of an edit is edited when its text's digest is not its stamp, and in conflict when the record's text moved off
//!   the stamp too; a version bump with the same text (a ledger mark, a lease) is no change.
//! - **One transaction per apply.** The parse, the comparison, the graph's acts, the task notices, the edit row and
//!   the next state are one write: no record change lands between what the apply read and what it wrote.
//! - **No lost save.** A render writes a temporary file and swaps it in ([`eitri::exchange`]); bytes it displaced that
//!   the hub did not write are an edit, stored and applied, and the render comes after it.
//! - **Restart from the row.** [`restart`] finishes every mirror from its row alone (the file only compared with the
//!   digests the row names); twice is once.
//! - **The confirm card is the hold's view.** [`put`] makes the `mirror-confirm` card as a mirror enters a
//!   `needs-confirm` hold and withdraws it as the mirror leaves it; [`resolve`] (the card's answer too) settles it first.
//! - **The user's deny list comes first.** Every move asks it before it touches the file ([`Lane::refusal`]).  A mirror
//!   whose file the user keeps out ends in [`apply_privacy`] and nowhere else; while the list has a problem, it waits.
//! - **A git-ignored file is no mirror.** Every render but the adoption's asks git's rules first: a file that became
//!   ignored is detached in that move, never rewritten.
//!
//! Every public move takes the mirrors' queue first, so the moves run one after the other in the order they came
//! ([`super::worker::Worker`] is the hub's one sender).

use super::adopt::user_meta;
use super::structure::{self, villa_of};
use super::{Piece, RecordKind, data_of, kind_of, pieces_in};
use crate::coord::fail;
use norn::deny::{DenyList, FileDoor, SharedDeny};
use norn::lifecycle::card::WithdrawWhy;
use norn::lifecycle::task as life;
use norn::privacy::PrivacyReport;
use norn::recorded;
use norn::store::{CoordDb, CoordError, WTx};
use norn::write::cards;
use saga::record::ParseProblem;
use saga::view;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use urdr::graph::entity;
use urdr::graph::entity::Home;
use urdr::graph::{Class, TxMeta, WriterHandle};

mod hidden;
use hidden::Hidden;

/// A text's digest (`saga::view::digest`).
pub type Digest = String;

/// How many render digests a mirror keeps (bytes equal to one of them are a checkout, held).
pub const RENDERS_KEEP: usize = 32;

/// The row kind of a decision's mirror (written from the decision entity, read-only).
pub const DECISION: &str = "decision";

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
    /// The digest of the record's text now.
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
    /// The record kind has no file (a memory is a record only); an older hub's mirror of it ended.
    RecordOnly,
}

/// What the hub believes the file holds: its digest (none: no file), each piece's stamp in it, and the digests of the
/// last renders, newest first.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Base {
    pub on_disk: Option<Digest>,
    pub stamps: BTreeMap<String, Digest>,
    pub renders: Vec<Digest>,
}

/// A mirror's state: the `mirror` row's word and fields.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "kebab-case")]
pub enum State {
    /// The render TARGET (with its pieces' STAMPS) is committed; the file is written next.  BASE is what the hub
    /// believes the file holds until then.
    Rendering {
        target: Digest,
        stamps: BTreeMap<String, Digest>,
        cause: Cause,
        base: Base,
    },
    /// The file is the last render.
    Clean {
        rendered: Digest,
        stamps: BTreeMap<String, Digest>,
        renders: Vec<Digest>,
    },
    /// The bytes of edit EDIT are stored; their apply is next, judged against BASE.  DISK is what the file holds when
    /// it is not the edit (a save a render displaced); FORCE is the user's `mine`.
    Applying {
        edit: i64,
        author: Author,
        base: Base,
        disk: Option<Base>,
        force: bool,
    },
    /// The bytes of edit EDIT wait for the user; the file is not written.
    Held {
        why: HoldReason,
        edit: i64,
        base: Base,
    },
    /// No longer a mirror.  RENDERS are the texts that the hub wrote into the file while it was one: a file that holds
    /// one of them says nothing that the records do not know.
    Detached {
        why: DetachWhy,
        #[serde(default)]
        renders: Vec<Digest>,
    },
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

    /// The texts that the hub knows in this state: its renders, and what it believed the file to hold.
    fn known(&self) -> Vec<Digest> {
        let of = |b: &Base| [b.on_disk.as_slice(), &b.renders].concat();
        match self {
            State::Rendering { target, base, .. } => [of(base), vec![target.clone()]].concat(),
            State::Clean {
                rendered, renders, ..
            } => [renders.as_slice(), std::slice::from_ref(rendered)].concat(),
            State::Applying { base, disk, .. } => {
                [of(base), disk.as_ref().map(of).unwrap_or_default()].concat()
            }
            State::Held { base, .. } => of(base),
            State::Detached { .. } => Vec::new(),
        }
    }

    /// A mirror ended for WHY; [`put`] gives it the renders of the state before.
    fn ended(why: DetachWhy) -> State {
        State::Detached {
            why,
            renders: Vec::new(),
        }
    }

    /// The texts that the hub wrote into the file, as far as the state says.
    fn renders(&self) -> Vec<Digest> {
        match self {
            State::Rendering { target, base, .. } => {
                [base.renders.as_slice(), std::slice::from_ref(target)].concat()
            }
            State::Clean {
                rendered, renders, ..
            } => [renders.as_slice(), std::slice::from_ref(rendered)].concat(),
            State::Applying { base, .. } | State::Held { base, .. } => base.renders.clone(),
            State::Detached { renders, .. } => renders.clone(),
        }
    }

    /// The render that took a save of the user out of the file, or that may have (a crash in it), and what the hub believed
    /// the file to hold before it.  None when no render did: the edit of the state, if it has one, was in the file itself.
    fn displacing(&self) -> Option<(&Digest, Option<&Digest>)> {
        let (render, base) = match self {
            State::Rendering { target, base, .. } => (target, base),
            State::Applying { base, .. } | State::Held { base, .. } => {
                (base.renders.first()?, base)
            }
            State::Clean { .. } | State::Detached { .. } => return None,
        };
        let before = base.on_disk.as_ref();
        (Some(render) != before).then_some((render, before))
    }

    /// A clean mirror's base: its render.
    fn clean_base(&self) -> Option<Base> {
        match self {
            State::Clean {
                rendered,
                stamps,
                renders,
            } => Some(Base {
                on_disk: Some(rendered.clone()),
                stamps: stamps.clone(),
                renders: renders.clone(),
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

impl Resolution {
    /// The answer's word (`records resolve`'s, and the confirm card's choice).
    pub fn word(self) -> &'static str {
        match self {
            Resolution::Mine => "mine",
            Resolution::Record => "record",
            Resolution::Discard => "discard",
        }
    }

    /// The answer a word names (none: no answer).
    pub fn of_word(w: &str) -> Option<Resolution> {
        [Resolution::Mine, Resolution::Record, Resolution::Discard]
            .into_iter()
            .find(|r| r.word() == w)
    }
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

/// Where a restart of a cut render may go: back at rest, or detached when its file became git-ignored.
const AT_REST: &[&str] = &["rendering", "clean", "applying", "held", "detached"];

/// Every exit of every state (`none`: no row yet).  A move not in it is refused by [`put`].
pub const EXITS: &[Exit] = &[
    Exit {
        from: "none",
        event: "adopt",
        to: &["rendering", "clean"],
    },
    Exit {
        from: "detached",
        event: "adopt",
        to: &["rendering", "clean"],
    },
    Exit {
        from: "rendering",
        event: "written",
        to: &["clean", "applying"],
    },
    Exit {
        from: "rendering",
        event: "file-seen",
        to: &["applying"],
    },
    Exit {
        from: "rendering",
        event: "restart",
        to: AT_REST,
    },
    Exit {
        from: "rendering",
        event: "forget",
        to: &["detached"],
    },
    // a render's move: detached instead when the file became git-ignored
    Exit {
        from: "clean",
        event: "records-changed",
        to: &["rendering", "clean", "detached"],
    },
    Exit {
        from: "clean",
        event: "file-seen",
        to: &["applying", "rendering", "detached"],
    },
    Exit {
        from: "clean",
        event: "restart",
        to: &["rendering", "clean", "detached"],
    },
    Exit {
        from: "clean",
        event: "forget",
        to: &["detached"],
    },
    Exit {
        from: "applying",
        event: "file-seen",
        to: &["rendering", "clean", "held", "detached"],
    },
    Exit {
        from: "applying",
        event: "forget",
        to: &["detached"],
    },
    Exit {
        from: "held",
        event: "file-seen",
        to: &["applying"],
    },
    Exit {
        from: "held",
        event: "resolve",
        to: &["applying", "rendering", "clean", "detached"],
    },
    Exit {
        from: "held",
        event: "forget",
        to: &["detached"],
    },
];

/// The states EVENT may lead to from FROM (empty: no exit).
pub fn exits(from: &str, event: &str) -> &'static [&'static str] {
    EXITS
        .iter()
        .find(|e| e.from == from && e.event == event)
        .map_or(&[], |e| e.to)
}

/// An edit's bytes as stored.
#[derive(Clone, Debug, PartialEq)]
pub struct Edit {
    pub id: i64,
    pub author: String,
    pub text: String,
    /// `pending`, `held` or `discarded`: the user's answer was no, a newer text took its place, or the mirror ended while
    /// the text was in the file itself.  One that is not discarded waits, also after the mirror ended.
    pub kind: String,
    /// When the bytes were stored (seconds since the epoch).
    pub at: f64,
}

/// A mirror row.
#[derive(Clone, Debug)]
struct Row {
    path: PathBuf,
    head: String,
    kind: String,
    root: Option<String>,
    state: State,
}

impl Row {
    /// Whether the file's text is made of pieces.  A decision, a memory, a research and `MEMORY.md` have none.
    fn has_pieces(&self) -> bool {
        ![DECISION, super::memories::MEMORY, super::memories::RESEARCH]
            .contains(&self.kind.as_str())
    }

    fn record_kind(&self) -> Option<RecordKind> {
        kind_of(&self.kind)
    }
}

fn coord(e: CoordError) -> villa::Error {
    villa_of(fail(e))
}

/// F in a store writer's transaction, with the token of that thread: the writer's thread is no runtime's, so it takes
/// its own.
fn with_token<T>(
    f: impl FnOnce(&saman::Blocking) -> Result<T, CoordError>,
) -> Result<T, CoordError> {
    saman::entry(f).map_err(|e| CoordError::Sql(e.to_string()))?
}

fn hub_meta() -> TxMeta {
    TxMeta::new("hub", Class::System, "records:mirror")
}

fn shown(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn now() -> f64 {
    crate::clock::wall_secs()
}

/// The bytes at PATH now (none: no file, or not text).
fn disk(b: &saman::Blocking, path: &Path) -> Option<String> {
    eitri::fs::read_to_string(b, path).ok()
}

/// [`disk`] on a blocking class: for a task of the hub, whose worker never waits for the disk.
async fn disk_now(path: &Path) -> villa::Result<Option<String>> {
    let p = path.to_path_buf();
    crate::clock::blocking(move |b| disk(b, &p)).await
}

fn json_err(e: serde_json::Error) -> CoordError {
    CoordError::Sql(format!("a mirror row: {e}"))
}

/// The state as the row stores it, and back: the row's `data` is the whole state.
#[doc(hidden)]
pub fn to_row(s: &State) -> Result<String, serde_json::Error> {
    serde_json::to_string(s)
}

/// [`to_row`]'s inverse.
#[doc(hidden)]
pub fn of_row(data: &str) -> Result<State, serde_json::Error> {
    serde_json::from_str(data)
}

fn row_of(conn: &urdr::Connection, path: &Path) -> Result<Option<Row>, CoordError> {
    let p = shown(path);
    let got = conn.query_row(
        "select head, kind, root, data from mirror where path = ?1",
        [&p],
        |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<String>>(2)?,
                r.get::<_, String>(3)?,
            ))
        },
    );
    match got {
        Ok((head, kind, root, data)) => Ok(Some(Row {
            path: path.to_path_buf(),
            head,
            kind,
            root,
            state: of_row(&data).map_err(json_err)?,
        })),
        Err(urdr::SqliteError::QueryReturnedNoRows) => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// The confirm card a state waits on (none: no `needs-confirm` hold, or its card not made yet).
pub(crate) fn confirm_card(s: &State) -> Option<i64> {
    match s {
        State::Held {
            why: HoldReason::NeedsConfirm { card, .. },
            ..
        } => *card,
        _ => None,
    }
}

/// The card that asks the user to confirm edit EDIT of PATH, which sets FIELDS: a new open `mirror-confirm` card.
fn new_confirm_card(
    tx: &mut WTx<'_>,
    path: &Path,
    edit: i64,
    fields: &[String],
) -> Result<i64, CoordError> {
    cards::card_create(
        tx,
        cards::NewCard {
            kind: Some("mirror-confirm".into()),
            title: Some(format!(
                "Confirm the edit of {}: it sets {}",
                path.display(),
                fields.join(", ")
            )),
            data: Some(json!({"path": shown(path), "edit": edit, "fields": fields})),
            ..Default::default()
        },
        now(),
    )
}

/// The one writer of a mirror's state: PATH moved by EVENT to TO, refused when [`EXITS`] has no such move.  A move
/// to `detached` clears the pieces' `records.mirror` mark, and a move from none or `detached` sets it, in this tx.  The
/// confirm card is the hold's view: made as a `needs-confirm` hold is entered (its id kept in the hold), withdrawn as
/// the hold is left (a card the user answered, [`resolve`], is settled already and stays so).
fn put(tx: &mut WTx<'_>, path: &Path, event: &'static str, to: &State) -> Result<(), CoordError> {
    let (word, before) = match tx.sql().query_row(
        "select state, data from mirror where path = ?1",
        [shown(path)],
        |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
    ) {
        Ok((w, d)) => (w, of_row(&d).ok()),
        Err(urdr::SqliteError::QueryReturnedNoRows) => ("none".to_owned(), None),
        Err(e) => return Err(e.into()),
    };
    let from = word.as_str();
    if !exits(from, event).contains(&to.word()) {
        return Err(CoordError::Refused(format!(
            "the mirror {} is {from}: `{event}` does not lead to {}",
            path.display(),
            to.word()
        )));
    }
    let mut to = to.clone();
    if let State::Held {
        why: HoldReason::NeedsConfirm { fields, card },
        edit,
        ..
    } = &mut to
        && card.is_none()
    {
        *card = Some(new_confirm_card(tx, path, *edit, fields)?);
    }
    if let Some(old) = before.as_ref().and_then(confirm_card)
        && confirm_card(&to) != Some(old)
    {
        let why = norn::lifecycle::Reason::new("the mirror's hold ended")
            .map_err(|r| CoordError::Refused(r.to_string()))?;
        cards::card_withdraw_for(tx, old, WithdrawWhy::Moot(why), now())?;
    }
    // the edit of a mirror that ends does not wait when it was in the file itself: the user goes on in the file
    if let (State::Detached { .. }, Some(was)) = (&to, &before)
        && let State::Applying { edit, .. } | State::Held { edit, .. } = was
        && was.displacing().is_none()
    {
        set_edit_kind(tx, *edit, "discarded")?;
    }
    // a mirror that ends keeps what the hub wrote into its file
    if let State::Detached { renders, .. } = &mut to
        && renders.is_empty()
    {
        *renders = before.as_ref().map(State::renders).unwrap_or_default();
    }
    let to = &to;
    let data = to_row(to).map_err(json_err)?;
    tx.sql().execute(
        "update mirror set state = ?2, data = ?3, at = ?4 where path = ?1",
        (shown(path), to.word(), data, now()),
    )?;
    if matches!(to, State::Detached { .. }) || matches!(from, "none" | "detached") {
        let mark = if matches!(to, State::Detached { .. }) {
            Value::Null
        } else {
            json!(true)
        };
        for p in pieces_in(tx.sql(), path)? {
            if p.data["records"]["mirror"] != mark {
                recorded::mark(tx, p.n, json!({"records": {"mirror": mark}}))?;
            }
            // adopted: the hub owns the file's tasks now, so a wait or a question the file kept becomes a real state
            // (its bound, its card) in this tx, through the task's writer
            if mark == json!(true)
                && p.kind == "task"
                && let Some(e) = entity::by_n(tx.sql(), p.n)?
            {
                norn::lifecycle::task::adopted(tx, &e)
                    .map_err(|r| CoordError::from(urdr::graph::WriteError::from(r)))?;
            }
        }
    }
    Ok(())
}

// ---- reads ----

/// The mirror at PATH (none: not a mirror).
pub async fn state(db: &CoordDb, path: &Path) -> villa::Result<Option<State>> {
    let p = path.to_path_buf();
    Ok(db
        .read(move |c| row_of(c, &p))
        .await
        .map_err(coord)?
        .map(|r| r.state))
}

/// Every mirror row, by path.
pub async fn all(db: &CoordDb) -> villa::Result<Vec<(PathBuf, State)>> {
    let rows: Vec<(String, String)> = db
        .read(|c| {
            let mut st = c.prepare("select path, data from mirror order by path")?;
            Ok(st
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<Result<Vec<_>, _>>()?)
        })
        .await
        .map_err(coord)?;
    rows.into_iter()
        .map(|(p, d)| {
            of_row(&d)
                .map(|s| (PathBuf::from(p), s))
                .map_err(|e| villa::Error::internal(format!("a mirror row: {e}")))
        })
        .collect()
}

/// The paths of the mirrors that are not detached.
pub async fn live(db: &CoordDb) -> villa::Result<Vec<PathBuf>> {
    Ok(all(db)
        .await?
        .into_iter()
        .filter(|(_, s)| !matches!(s, State::Detached { .. }))
        .map(|(p, _)| p)
        .collect())
}

/// The head entity of the mirror at PATH (none: no mirror, or detached).
pub async fn head(db: &CoordDb, path: &Path) -> villa::Result<Option<String>> {
    let p = path.to_path_buf();
    Ok(db
        .read(move |c| row_of(c, &p))
        .await
        .map_err(coord)?
        .filter(|r| !matches!(r.state, State::Detached { .. }))
        .map(|r| r.head))
}

/// The stored edits of the mirror at PATH, oldest first.
pub async fn edits(db: &CoordDb, path: &Path) -> villa::Result<Vec<Edit>> {
    let p = shown(path);
    db.read(move |c| {
        let mut st = c.prepare(
            "select id, author, text, kind, at from mirror_edit where path = ?1 order by id",
        )?;
        Ok(st
            .query_map([&p], |r| {
                Ok(Edit {
                    id: r.get(0)?,
                    author: r.get(1)?,
                    text: r.get(2)?,
                    kind: r.get(3)?,
                    at: r.get(4)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?)
    })
    .await
    .map_err(coord)
}

// ---- the queue and the test seam ----

/// Told of a file that a mirror's move wrote.
pub type OnWrite = Box<dyn Fn(&Path) + Send + Sync>;

/// What the mirrors keep beside their rows: the queue, and a test's hooks. [`super::Mirrors`] owns the one the hub
/// holds (made once, where the hub starts the records side), and every move takes it as a parameter.
#[derive(Clone, Default)]
pub struct MirrorLane(Arc<Lane>);

impl std::ops::Deref for MirrorLane {
    type Target = Lane;

    fn deref(&self) -> &Lane {
        &self.0
    }
}

/// What a [`MirrorLane`] holds: the handle is cheap to clone, so a move's job owns its lane.
pub struct Lane {
    /// Every public move is one job of it, so moves run one at a time, in the order they came. A move that was queued
    /// runs to its end when its caller is dropped. It starts with the records side ([`MirrorLane::start`]); before that,
    /// a move is refused.
    queue: saman::ordered::Ordered,
    /// The hub's one deny list ([`Lane::refusal`]), bound as the queue starts: no move runs without it.
    deny: std::sync::OnceLock<SharedDeny>,
    /// The files that got a save beside them, of which the user has not heard yet ([`Lane::take_kept`]).
    kept: std::sync::Mutex<BTreeSet<PathBuf>>,
    /// Who is told of each file that a move wrote ([`Lane::on_write`]).
    wrote: std::sync::OnceLock<OnWrite>,
    #[cfg(any(test, feature = "test-support"))]
    hooks: std::sync::Mutex<Vec<(PathBuf, Step, HookFn)>>,
    #[cfg(any(test, feature = "test-support"))]
    files: std::sync::Mutex<Option<FileHold>>,
}

impl Default for Lane {
    fn default() -> Lane {
        Lane {
            queue: saman::ordered::Ordered::new("records-mirrors"),
            deny: std::sync::OnceLock::new(),
            kept: std::sync::Mutex::default(),
            wrote: std::sync::OnceLock::new(),
            #[cfg(any(test, feature = "test-support"))]
            hooks: std::sync::Mutex::default(),
            #[cfg(any(test, feature = "test-support"))]
            files: std::sync::Mutex::default(),
        }
    }
}

impl Drop for Lane {
    /// Only asks: the owner of the moves ends by itself, and nothing waits for it here.
    fn drop(&mut self) {
        self.queue.stop();
    }
}

impl Lane {
    /// The owner of the moves started in TREE, on the runtime the caller runs in, before the first move.  Every move asks
    /// DENY, the hub's one deny list.
    pub fn start(&self, tree: &saman::tree::Tree, deny: SharedDeny) {
        annall::done(self.deny.set(deny).map_err(|_| "set twice"), "records");
        self.queue.start(tree);
    }

    /// Tells TO of each file that a move writes (set once).
    pub fn on_write(&self, to: OnWrite) {
        annall::done(self.wrote.set(to).map_err(|_| "set twice"), "records");
    }

    /// How many files got a save beside them since the last call.  The mirrors' worker asks after each move, and tells the
    /// user.
    pub(super) fn take_kept(&self) -> usize {
        std::mem::take(&mut *saman::lock(&self.kept)).len()
    }

    /// The list that a move asks ([`norn::deny::Looked::door`]), of a look that this move makes.
    pub(super) async fn list(&self) -> villa::Result<Arc<DenyList>> {
        let Some(shared) = self.deny.get() else {
            return Err(villa::Error::internal(
                "the record mirrors have not started",
            ));
        };
        Ok(shared.look().await.door())
    }

    /// Why no move may read or write the file at PATH now, in words that do not name it; none when a move may.  The one
    /// question of every move, before it touches the file.  A move that is refused leaves the mirror's row as it is, for
    /// either reason:
    ///
    /// - The user keeps the file out.  Only [`apply_privacy`] ends the mirror, because it also puts a save back into the
    ///   file and tells the user.  It runs after each change of the list.
    /// - The file waits ([`FileDoor::Waits`]).  When another list is in force, the mirrors' task looks at every mirror
    ///   again (`ratatoskr::records::watch`).
    pub async fn refusal(&self, path: &Path) -> villa::Result<Option<String>> {
        let (list, path) = (self.list().await?, path.to_path_buf());
        crate::clock::blocking(move |b| list.refusal(b, &path)).await
    }

    /// F as one move: after every move queued before it, before the next. The owner's end is an error of the move.
    async fn turn<T: Send + 'static>(
        &self,
        f: impl std::future::Future<Output = villa::Result<T>> + Send + 'static,
    ) -> villa::Result<T> {
        self.queue.run(f).await.and_then(|r| r)
    }
}

/// What a test's wait at the file steps of a render is ([`hold_files`]).
#[cfg(any(test, feature = "test-support"))]
type FileHold = std::sync::Arc<dyn Fn() + Send + Sync>;

/// The file steps of a render: each one calls [`Files::hit`], where a test holds it ([`hold_files`]).  The steps run on
/// a blocking class, so a hold there never stops the runtime.
#[derive(Clone)]
pub(super) struct Files {
    #[cfg(any(test, feature = "test-support"))]
    hold: Option<FileHold>,
}

#[cfg(any(test, feature = "test-support"))]
impl Files {
    pub(super) fn of(lane: &MirrorLane) -> Files {
        Files {
            hold: saman::lock(&lane.files).clone(),
        }
    }

    pub(super) fn hit(&self) {
        if let Some(h) = &self.hold {
            h();
        }
    }
}

#[cfg(not(any(test, feature = "test-support")))]
impl Files {
    pub(super) fn of(_: &MirrorLane) -> Files {
        Files {}
    }

    pub(super) fn hit(&self) {}
}

/// A test's wait at every file step of a render in LANE (the hold runs on the thread that does the step).
#[cfg(any(test, feature = "test-support"))]
pub fn hold_files(lane: &MirrorLane, f: impl Fn() + Send + Sync + 'static) {
    *saman::lock(&lane.files) = Some(std::sync::Arc::new(f));
}

/// The steps of a render and an apply a test can stop at.
#[cfg(any(test, feature = "test-support"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Step {
    /// An adopted file read and its records foreseen, before the transaction that takes them.
    AdoptRead,
    /// `Rendering` committed, before the new bytes are written.
    RenderingCommitted,
    /// The new bytes written to the temp file, before the swap.
    BeforeSwap,
    /// The swap done, before the look at what it displaced.
    Swapped,
    /// What the swap displaced is read, before `Written` commits.
    Taken,
    /// The edit's bytes stored, before the apply.
    EditStored,
}

#[cfg(not(any(test, feature = "test-support")))]
#[derive(Clone, Copy, Debug)]
enum Step {
    AdoptRead,
    RenderingCommitted,
    BeforeSwap,
    Swapped,
    Taken,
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

/// A test's hook at STEP of the work on PATH in LANE (once: it is taken when it runs).
#[cfg(any(test, feature = "test-support"))]
pub fn on_step<F, Fut>(lane: &MirrorLane, path: &Path, step: Step, f: F)
where
    F: Fn() -> Fut + Send + Sync + 'static,
    Fut: std::future::Future<Output = Hook> + Send + 'static,
{
    let f: HookFn = std::sync::Arc::new(move || Box::pin(f()));
    saman::lock(&lane.hooks).push((path.to_path_buf(), step, f));
}

/// The hooks left on the work on PATH in LANE taken away.
#[cfg(any(test, feature = "test-support"))]
pub fn clear_steps(lane: &MirrorLane, path: &Path) {
    saman::lock(&lane.hooks).retain(|(q, ..)| q != path);
}

/// STEP of the work on PATH in LANE reached: a test's hook runs (a crash is an error here).
#[cfg(any(test, feature = "test-support"))]
async fn reached(lane: &MirrorLane, path: &Path, step: Step) -> villa::Result<()> {
    let hook = {
        let mut hooks = saman::lock(&lane.hooks);
        let at = hooks.iter().position(|(p, s, _)| p == path && *s == step);
        at.map(|i| hooks.remove(i).2)
    };
    match hook {
        Some(f) if f().await == Hook::Crash => Err(villa::Error::internal(format!(
            "a crash at {step:?} of {}",
            path.display()
        ))),
        _ => Ok(()),
    }
}

#[cfg(not(any(test, feature = "test-support")))]
async fn reached(_: &MirrorLane, _: &Path, _: Step) -> villa::Result<()> {
    Ok(())
}

// ---- render ----

/// The graph's statuses written into the text of the pieces of PATH (a status-only change reaches the file).
fn sync_bodies_in(tx: &mut WTx<'_>, path: &Path) -> Result<(), CoordError> {
    for p in pieces_in(tx.sql(), path)? {
        if let Some(b) = effective(&p)
            && b != p.body
        {
            recorded::set_body(tx, p.n, b)?;
        }
    }
    Ok(())
}

/// A piece's text as a render shows it now: its body with the graph's status written in.
fn effective(p: &Piece) -> Option<String> {
    p.status
        .as_deref()
        .and_then(|s| saga::status::with_status(&p.kind, &p.role, &p.body, s))
}

fn effective_text(p: &Piece) -> String {
    effective(p).unwrap_or_else(|| p.body.clone())
}

/// The text the records of ROW render to, and its pieces' stamps.
fn render_in(
    tx: &mut WTx<'_>,
    row: &Row,
) -> Result<(String, BTreeMap<String, Digest>), CoordError> {
    if !row.has_pieces() {
        return Ok((text_in(tx.sql(), row, &[])?, BTreeMap::new()));
    }
    sync_bodies_in(tx, &row.path)?;
    let ps = pieces_in(tx.sql(), &row.path)?;
    let stamps = ps
        .iter()
        .map(|p| (p.id.clone(), view::digest(&p.body)))
        .collect();
    Ok((text_in(tx.sql(), row, &ps)?, stamps))
}

/// The text that the records of ROW, with its PIECES, render to.  Nothing is written.
fn text_in(conn: &urdr::Connection, row: &Row, pieces: &[Piece]) -> Result<String, CoordError> {
    if row.kind == DECISION {
        let e = entity::by_id(conn, &row.head)?
            .ok_or_else(|| CoordError::Refused(format!("no decision {}", row.head)))?;
        let n = row.head.strip_prefix("decision:").unwrap_or(&row.head);
        let title = e.title.clone().unwrap_or_else(|| format!("Decision {n}"));
        return Ok(super::render::decision_text(&e, &title));
    }
    // a memory, a research and `MEMORY.md` are rendered from their records (`super::memories`), read-only like a decision
    if !row.has_pieces() {
        return super::memories::text_of(conn, &row.kind, &row.head);
    }
    let mut text = view::render(&view::ViewModel {
        parts: pieces.iter().map(effective_text).collect(),
        ..Default::default()
    });
    // a plan's view lists the rulings recorded for it at its end; the list is a view, never a piece
    if row.record_kind() == Some(RecordKind::Plans) {
        text.push_str(&saga::record::rulings_section(&rulings_in(
            conn, &row.head,
        )?));
    }
    Ok(text)
}

/// The live rulings recorded for the plan whose head is HEAD (`data.plan`), oldest first.
fn rulings_in(
    conn: &urdr::Connection,
    head: &str,
) -> Result<Vec<saga::record::RulingLine>, CoordError> {
    let mut q = conn.prepare(
        "select json_extract(data, '$.what'), json_extract(data, '$.why'), json_extract(data, '$.cost_if_wrong') \
         from entity where kind = 'ruling' and retired_tx is null and json_extract(data, '$.plan') = ?1 \
         and json_extract(data, '$.what') is not null order by n",
    )?;
    let rows = q
        .query_map([head], |r| {
            Ok(saga::record::RulingLine {
                what: r.get(0)?,
                why: r.get::<_, Option<String>>(1)?.unwrap_or_default(),
                cost_if_wrong: r.get::<_, Option<String>>(2)?.unwrap_or_default(),
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

/// RENDERS with D first (once), at most [`RENDERS_KEEP`].
fn pushed(renders: &[Digest], d: &Digest) -> Vec<Digest> {
    let mut out = vec![d.clone()];
    out.extend(renders.iter().filter(|r| *r != d).cloned());
    out.truncate(RENDERS_KEEP);
    out
}

/// The render of ROW committed (EVENT, for CAUSE, the file believed to hold BASE): the text to write, or none when
/// the file already holds it (then the mirror is clean).  A file that became git-ignored is detached instead, in this
/// move, and never written (RF5); an adoption is not asked (the import adopts no ignored file).
fn begin_render(
    b: &saman::Blocking,
    tx: &mut WTx<'_>,
    row: &Row,
    event: &'static str,
    cause: Cause,
    base: Base,
) -> Result<Option<String>, CoordError> {
    if event != "adopt"
        && super::ignore::git_ignored(b, row.root.as_deref().map(Path::new), &row.path)
    {
        put(
            tx,
            &row.path,
            event,
            &State::Detached {
                why: DetachWhy::Ignored,
                renders: Vec::new(),
            },
        )?;
        return Ok(None);
    }
    let (text, stamps) = render_in(tx, row)?;
    let target = view::digest(&text);
    // no record is left (a revert took them, or the deny-list): the text in the file is the user's only copy
    let had_text = base
        .on_disk
        .as_ref()
        .is_some_and(|d| *d != view::digest(""));
    if event != "adopt" && had_text && stamps.is_empty() && row.record_kind().is_some() {
        let why = DetachWhy::Forgot;
        put(tx, &row.path, event, &State::ended(why))?;
        return Ok(None);
    }
    if base.on_disk.as_ref() == Some(&target) {
        let to = State::Clean {
            rendered: target.clone(),
            renders: pushed(&base.renders, &target),
            stamps,
        };
        if to != row.state {
            put(tx, &row.path, event, &to)?;
        }
        return Ok(None);
    }
    put(
        tx,
        &row.path,
        event,
        &State::Rendering {
            target,
            stamps,
            cause,
            base,
        },
    )?;
    Ok(Some(text))
}

fn io(path: &Path, e: impl std::fmt::Display) -> villa::Error {
    villa::Error::internal(format!("{}: {e}", path.display()))
}

/// The texts that the hub knows of a mirror in STATE with the STORED edits: in its swap file, any other text is a save of
/// the user.  A mirror that ended knows none, so whatever is in its swap file is kept, but see [`drop_ended_render`].
fn known_texts(state: &State, stored: &[Edit]) -> Vec<Digest> {
    if matches!(state, State::Detached { .. }) {
        return Vec::new();
    }
    let mut known = state.known();
    known.extend(stored.iter().map(|e| view::digest(&e.text)));
    known
}

/// The swap file of the ended mirror at PATH removed when it holds, byte for byte, the text that the records render to now:
/// a render that never got into the file, and no save of the user.  The row of an ended mirror names no render any more, so
/// a render of records that changed since is not proved, and it stays.
async fn drop_ended_render(db: &CoordDb, path: &Path) -> villa::Result<bool> {
    let p = path.to_path_buf();
    let render = db
        .read(move |c| {
            let Some(row) = row_of(c, &p)? else {
                return Ok(None);
            };
            let pieces = pieces_in(c, &p)?;
            if row.has_pieces() && pieces.is_empty() {
                return Ok(None);
            }
            // a record that is gone or cannot be rendered proves nothing
            Ok(text_in(c, &row, &pieces).ok())
        })
        .await
        .map_err(coord)?;
    let Some(render) = render else {
        return Ok(false);
    };
    let p = path.to_path_buf();
    crate::clock::blocking(move |b| Hidden::of(&p).drop_render(b, &render)).await?
}

/// The swap file of PATH gone ([`Hidden::clear`]).  A save that the hub does not know ([`known_texts`]) goes to a save file,
/// and the user is told ([`Lane::take_kept`]).
async fn clear_swap(lane: &MirrorLane, db: &CoordDb, path: &Path) -> villa::Result<()> {
    let p = path.to_path_buf();
    if !crate::clock::blocking(move |b| Hidden::of(&p).has_swap(b)).await? {
        return Ok(());
    }
    let state = now_state(db, path).await?;
    if matches!(state, State::Detached { .. }) && drop_ended_render(db, path).await? {
        saman::lock(&lane.kept).insert(path.to_path_buf());
    }
    let known = known_texts(&state, &edits(db, path).await?);
    let p = path.to_path_buf();
    if crate::clock::blocking(move |b| Hidden::of(&p).clear(b, &known)).await?? {
        saman::lock(&lane.kept).insert(path.to_path_buf());
    }
    Ok(())
}

/// TEXT, committed as the render of PATH, written: a temp file swapped with the file, the bytes it displaced kept as
/// an edit when the hub did not write them, then `Written`.  The displaced bytes stay in the swap file until the store has
/// them.
async fn write_render(
    lane: &MirrorLane,
    db: &CoordDb,
    path: &Path,
    text: String,
) -> villa::Result<()> {
    reached(lane, path, Step::RenderingCommitted).await?;
    let mut expected = vec![view::digest(&text)];
    if let State::Rendering { base, .. } = now_state(db, path).await? {
        expected.extend(base.on_disk);
    }
    clear_swap(lane, db, path).await?;
    // each file step runs on a blocking class: the disk may take its time, and no worker waits for it
    let files = Files::of(lane);
    let (p, f) = (path.to_path_buf(), files.clone());
    let kept = crate::clock::blocking(move |b| -> villa::Result<bool> {
        f.hit();
        if let Some(dir) = p.parent() {
            eitri::fs::create_dir_all(b, dir).map_err(|e| io(dir, e))?;
        }
        Hidden::of(&p).write(b, &text, &[])
    })
    .await??;
    if kept {
        saman::lock(&lane.kept).insert(path.to_path_buf());
    }
    reached(lane, path, Step::BeforeSwap).await?;
    let (p, f) = (path.to_path_buf(), files.clone());
    let exchanged = crate::clock::blocking(move |b| -> villa::Result<bool> {
        f.hit();
        Hidden::of(&p).swap_in(b)
    })
    .await??;
    if let Some(told) = lane.wrote.get() {
        told(path);
    }
    reached(lane, path, Step::Swapped).await?;
    let (p, f) = (path.to_path_buf(), files);
    let (displaced, kept) =
        crate::clock::blocking(move |b| -> villa::Result<(Option<String>, bool)> {
            f.hit();
            if !exchanged {
                return Ok((None, false));
            }
            Hidden::of(&p).displaced(b, &expected)
        })
        .await??;
    if kept {
        saman::lock(&lane.kept).insert(path.to_path_buf());
    }
    reached(lane, path, Step::Taken).await?;
    written(lane, db, path, displaced).await
}

/// The render of PATH is on disk; DISPLACED is what the swap took out of the file.  It leaves the swap file when the store
/// has it, before it is applied: an apply that ends takes the edit out of the store.
async fn written(
    lane: &MirrorLane,
    db: &CoordDb,
    path: &Path,
    displaced: Option<String>,
) -> villa::Result<()> {
    let p = path.to_path_buf();
    let raced = db
        .write(hub_meta(), move |tx| {
            let Some(row) = row_of(tx.sql(), &p)? else {
                return Ok(false);
            };
            let State::Rendering {
                target,
                stamps,
                base,
                ..
            } = row.state.clone()
            else {
                return Ok(false);
            };
            let renders = pushed(&base.renders, &target);
            let theirs = displaced.filter(|t| {
                let d = view::digest(t);
                d != target && base.on_disk.as_ref() != Some(&d)
            });
            let Some(t) = theirs else {
                put(
                    tx,
                    &p,
                    "written",
                    &State::Clean {
                        rendered: target,
                        stamps,
                        renders,
                    },
                )?;
                return Ok(false);
            };
            // a save the render displaced: the user's bytes, judged against what they were saved over
            let author = author_in(tx.sql(), &p)?;
            let edit = store_edit(tx, &p, &author, &t, "pending")?;
            put(
                tx,
                &p,
                "written",
                &State::Applying {
                    edit,
                    author,
                    base: Base {
                        renders: renders.clone(),
                        ..base
                    },
                    disk: Some(Base {
                        on_disk: Some(target),
                        stamps,
                        renders,
                    }),
                    force: false,
                },
            )?;
            Ok(true)
        })
        .await
        .map_err(coord)?;
    clear_swap(lane, db, path).await?;
    if raced {
        Box::pin(apply(lane, db, path)).await?;
    }
    Ok(())
}

/// The render of PATH (EVENT, CAUSE, from BASE) committed, then written when the file needs it.
async fn render(
    lane: &MirrorLane,
    db: &CoordDb,
    path: &Path,
    event: &'static str,
    cause: Cause,
    base: Base,
    meta: TxMeta,
) -> villa::Result<()> {
    let p = path.to_path_buf();
    let text = db
        .write(meta, move |tx| match row_of(tx.sql(), &p)? {
            Some(row) => with_token(|b| begin_render(b, tx, &row, event, cause, base)),
            None => Ok(None),
        })
        .await
        .map_err(coord)?;
    match text {
        Some(t) => write_render(lane, db, path, t).await,
        None => Ok(()),
    }
}

// ---- edits and the apply ----

fn store_edit(
    tx: &mut WTx<'_>,
    path: &Path,
    author: &Author,
    text: &str,
    kind: &str,
) -> Result<i64, CoordError> {
    let who = serde_json::to_string(author).map_err(json_err)?;
    tx.sql().execute(
        "insert into mirror_edit (path, author, text, digest, kind, at) values (?1, ?2, ?3, ?4, ?5, ?6)",
        (shown(path), who, text, view::digest(text), kind, now()),
    )?;
    Ok(tx.sql().last_insert_rowid())
}

fn set_edit_kind(tx: &mut WTx<'_>, edit: i64, kind: &str) -> Result<(), CoordError> {
    tx.sql().execute(
        "update mirror_edit set kind = ?2 where id = ?1",
        (edit, kind),
    )?;
    Ok(())
}

fn edit_text(conn: &urdr::Connection, edit: i64) -> Result<Option<(String, Digest)>, CoordError> {
    match conn.query_row(
        "select text, digest from mirror_edit where id = ?1",
        [edit],
        |r| Ok((r.get(0)?, r.get(1)?)),
    ) {
        Ok(t) => Ok(Some(t)),
        Err(urdr::SqliteError::QueryReturnedNoRows) => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// The status line's reason of a task's text (`**Status:** blocked — REASON`).
fn status_reason(body: &str) -> String {
    body.lines()
        .find_map(|l| l.trim_start().strip_prefix("**Status:**"))
        .and_then(|rest| {
            rest.split_once('—')
                .or_else(|| rest.split_once(" - "))
                .map(|(_, r)| r.trim().to_owned())
        })
        .unwrap_or_default()
}

/// What an apply came to.
enum Outcome {
    Hold(HoldReason),
    /// Applied; the file is believed to hold BASE.
    Applied(Base),
}

/// What one apply decides, inside its transaction.
fn decide(
    tx: &mut WTx<'_>,
    row: &Row,
    text: &str,
    author: &Author,
    base: &Base,
    force: bool,
) -> Result<Outcome, CoordError> {
    let path = &row.path;
    let Some(kind) = row.record_kind().filter(|_| row.kind != DECISION) else {
        return Ok(Outcome::Hold(HoldReason::ReadOnly));
    };
    if let (Author::Agent { agent, claim }, false) = (author, force) {
        return Ok(Outcome::Hold(HoldReason::AgentWrote {
            agent: agent.clone(),
            claim: *claim,
        }));
    }
    let digest = view::digest(text);
    if !force && base.renders.contains(&digest) && base.on_disk.as_ref() != Some(&digest) {
        return Ok(Outcome::Hold(HoldReason::LooksLikeCheckout {
            render: digest,
        }));
    }
    // a plan's rulings list is a view of records: what a save holds of it is not read as the plan's text
    let text = if kind == RecordKind::Plans {
        saga::record::strip_rulings(text)
    } else {
        text
    };
    let live = pieces_in(tx.sql(), path)?;
    let mut problems = super::adopt::problems(kind, path, text);
    if kind == RecordKind::Plans
        && let Ok(p) = saga::record::parse_plan(text, &shown(path))
    {
        for t in live.iter().filter(|t| t.kind == "task") {
            let Some(n) = t.number() else {
                continue;
            };
            if !p.tasks.iter().any(|x| x.number == n) {
                problems.push(ParseProblem {
                    file: shown(path),
                    task: Some(n.to_owned()),
                    line: 1,
                    message: format!(
                        "the heading of task {n} is gone: a task is never deleted from its mirror; set its status to dropped"
                    ),
                });
            }
        }
    }
    if !problems.is_empty() {
        return Ok(Outcome::Hold(HoldReason::Parse {
            problems: problems.iter().map(Problem::from).collect(),
        }));
    }
    let villa_coord = |e: villa::Error| CoordError::Refused(e.message().to_owned());
    let ops = structure::ops_of(kind, path, text, &live).map_err(villa_coord)?;
    let by_id: HashMap<&str, &Piece> = live.iter().map(|p| (p.id.as_str(), p)).collect();
    // each piece: the user's text when they edited it, else the record's; a conflict when both moved
    let mut conflicts = Vec::new();
    let mut edited_ids = Vec::new();
    let mut applied = String::new();
    for op in &ops {
        let Some(rec) = by_id.get(op.id.as_str()) else {
            edited_ids.push(op.id.clone());
            applied.push_str(&op.body);
            continue;
        };
        let now_text = effective_text(rec);
        let edited = match base.stamps.get(&op.id) {
            Some(stamp) => view::digest(&op.body) != *stamp,
            None => op.body != now_text,
        };
        if !edited {
            applied.push_str(&now_text);
            continue;
        }
        if let Some(stamp) = base.stamps.get(&op.id)
            && view::digest(&now_text) != *stamp
            && op.body != now_text
        {
            conflicts.push(Conflicted {
                piece: op.id.clone(),
                record: view::digest(&now_text),
            });
        }
        edited_ids.push(op.id.clone());
        applied.push_str(&op.body);
    }
    // a piece the file left out that the records changed since is a conflict too
    for p in &live {
        if ops.iter().any(|o| o.id == p.id) {
            continue;
        }
        if let Some(stamp) = base.stamps.get(&p.id)
            && view::digest(&effective_text(p)) != *stamp
        {
            conflicts.push(Conflicted {
                piece: p.id.clone(),
                record: view::digest(&effective_text(p)),
            });
        }
    }
    if !force && !conflicts.is_empty() {
        return Ok(Outcome::Hold(HoldReason::PieceConflict {
            pieces: conflicts,
        }));
    }
    let ops = structure::ops_of(kind, path, &applied, &live).map_err(villa_coord)?;
    // what the edit changes of each task's status, and of the fields only the user may set
    let mut fields: Vec<String> = Vec::new();
    let mut blocked: Vec<(String, String, String)> = Vec::new();
    for op in &ops {
        if !edited_ids.contains(&op.id) {
            continue;
        }
        let rec = by_id.get(op.id.as_str());
        let old = rec.and_then(|r| r.status.clone()).unwrap_or_default();
        let new = op.status.clone().unwrap_or_default();
        if new != old
            && norn::tracker::CLOSED.contains(&new.as_str())
            && !fields.iter().any(|f| f == "status")
        {
            fields.push("status".into());
        }
        let was = rec.map(|r| effective_text(r)).unwrap_or_default();
        if !saga::user_only::same_user_only(&was, &op.body) {
            for f in saga::user_only::USER_ONLY_FIELDS {
                if !fields.iter().any(|x| x == f) {
                    fields.push(f.to_owned());
                }
            }
        }
        if life::WAIT_WORDS.contains(&new.as_str()) && new != old && op.task.is_some() {
            let number = op
                .task
                .as_ref()
                .map(|t| t.number.clone())
                .unwrap_or_default();
            blocked.push((op.id.clone(), number, status_reason(&op.body)));
        }
    }
    if !force && *author != Author::User && !fields.is_empty() {
        // the card is made by the move into the hold ([`put`])
        return Ok(Outcome::Hold(HoldReason::NeedsConfirm {
            fields,
            card: None,
        }));
    }
    // a wait the edit says is the lifecycle's: a wait on a task or a merge, a question to the user (the task's writer
    // makes it as it applies the file's word, `life::file_status`), or, when it names nothing, a hold: nothing applied
    for (id, number, reason) in &blocked {
        let n = by_id.get(id.as_str()).map_or(0, |p| p.n);
        if let Err(r) = life::blocked_on(tx.sql(), n, reason) {
            return Ok(Outcome::Hold(HoldReason::Blocked {
                task: number.clone(),
                refused: r.to_string(),
            }));
        }
    }
    let data: Vec<Value> = ops
        .iter()
        .map(|o| {
            let mut d = data_of(o, path, kind);
            d["records"]["mirror"] = json!(true);
            d
        })
        .collect();
    // each task's status moves through its writer (the file's event), with its event row and the notices it raises
    let acts = structure::diff(tx.sql(), &ops, &data)?;
    // a new piece is of the project its file's records are in already, else of the folder's
    let mut home = None;
    for p in &live {
        if home.is_none() {
            home = entity::by_n(tx.sql(), p.n)?
                .filter(|e| e.project.is_some())
                .map(|e| Home::like(&e));
        }
    }
    let home = match home {
        Some(home) => home,
        None => norn::project::home_at(
            tx.sql(),
            Path::new(path).parent().unwrap_or(Path::new(path)),
        )?,
    };
    structure::apply_acts(acts, &ops, &data, Some((&mut *tx, home)))?;
    structure::link_structure(tx, &ops)?;
    let stamps = structure::ops_of(kind, path, text, &pieces_in(tx.sql(), path)?)
        .map_err(villa_coord)?
        .into_iter()
        .map(|o| (o.id, view::digest(&o.body)))
        .collect();
    Ok(Outcome::Applied(Base {
        on_disk: Some(digest),
        stamps,
        renders: base.renders.clone(),
    }))
}

/// The applying mirror at PATH: its stored edit applied or held.
async fn apply(lane: &MirrorLane, db: &CoordDb, path: &Path) -> villa::Result<()> {
    let p = path.to_path_buf();
    let text = db
        .write(user_meta("records:mirror"), move |tx| {
            with_token(|b| apply_in(b, tx, &p))
        })
        .await
        .map_err(coord)?;
    match text {
        Some(t) => write_render(lane, db, path, t).await,
        None => Ok(()),
    }
}

/// [`apply`]'s transaction: the text to write next, when the apply ends in a render.
fn apply_in(
    b: &saman::Blocking,
    tx: &mut WTx<'_>,
    path: &Path,
) -> Result<Option<String>, CoordError> {
    let Some(row) = row_of(tx.sql(), path)? else {
        return Ok(None);
    };
    let State::Applying {
        edit,
        author,
        base,
        disk,
        force,
    } = row.state.clone()
    else {
        return Ok(None);
    };
    let Some((text, _)) = edit_text(tx.sql(), edit)? else {
        // the edit is gone (it cannot be, but nothing is lost): the file is rendered from the records
        return begin_render(
            b,
            tx,
            &row,
            "file-seen",
            Cause::Applied,
            disk.unwrap_or(base),
        );
    };
    match decide(tx, &row, &text, &author, &base, force)? {
        Outcome::Hold(why) => {
            set_edit_kind(tx, edit, "held")?;
            put(tx, path, "file-seen", &State::Held { why, edit, base })?;
            Ok(None)
        }
        Outcome::Applied(on_disk) => {
            // applied: the records hold the text now, and their history the edit
            tx.sql()
                .execute("delete from mirror_edit where id = ?1", [edit])?;
            let now_base = disk.unwrap_or(on_disk);
            let row = row_of(tx.sql(), path)?.unwrap_or(row);
            begin_render(b, tx, &row, "file-seen", Cause::Applied, now_base)
        }
    }
}

/// TEXT seen in the file at PATH by AUTHOR, judged against BASE: stored, then applied.
async fn take_edit(
    lane: &MirrorLane,
    db: &CoordDb,
    path: &Path,
    author: Author,
    text: String,
    base: Base,
) -> villa::Result<()> {
    let p = path.to_path_buf();
    db.write(hub_meta(), move |tx| {
        if let Some(State::Held { edit, .. }) = row_of(tx.sql(), &p)?.map(|r| r.state) {
            // the held bytes stay stored; the new ones take their place
            set_edit_kind(tx, edit, "discarded")?;
        }
        let edit = store_edit(tx, &p, &author, &text, "pending")?;
        put(
            tx,
            &p,
            "file-seen",
            &State::Applying {
                edit,
                author,
                base,
                disk: None,
                force: false,
            },
        )
    })
    .await
    .map_err(coord)?;
    reached(lane, path, Step::EditStored).await?;
    apply(lane, db, path).await
}

async fn row(db: &CoordDb, path: &Path) -> villa::Result<Option<Row>> {
    let p = path.to_path_buf();
    db.read(move |c| row_of(c, &p)).await.map_err(coord)
}

async fn now_state(db: &CoordDb, path: &Path) -> villa::Result<State> {
    row(db, path)
        .await?
        .map(|r| r.state)
        .ok_or_else(|| villa::Error::invalid(format!("{} is no mirror", path.display())))
}

// ---- the moves ----

/// The file at PATH changed (or may have), written by AUTHOR: its bytes stored, then applied, held or rendered.
pub async fn file_seen(
    lane: &MirrorLane,
    db: &CoordDb,
    path: &Path,
    author: Author,
) -> villa::Result<State> {
    let (l, db, path) = (lane.clone(), db.clone(), path.to_path_buf());
    lane.turn(async move {
        file_seen_in(&l, &db, &path, author).await?;
        now_state(&db, &path).await
    })
    .await
}

async fn file_seen_in(
    lane: &MirrorLane,
    db: &CoordDb,
    path: &Path,
    author: Author,
) -> villa::Result<()> {
    let Some(r) = row(db, path).await? else {
        return Err(villa::Error::invalid(format!(
            "{} is no mirror",
            path.display()
        )));
    };
    if lane.refusal(path).await?.is_some() {
        return Ok(());
    }
    if matches!(r.state, State::Rendering { .. } | State::Applying { .. }) {
        // what a crash left is finished first
        Box::pin(settle(lane, db, path)).await?;
        return Box::pin(file_seen_in(lane, db, path, author)).await;
    }
    let text = disk_now(path).await?;
    match (&r.state, text) {
        (State::Clean { .. }, None) => {
            let base = r.state.clean_base().unwrap_or_default();
            render(
                lane,
                db,
                path,
                "file-seen",
                Cause::Deleted,
                Base {
                    on_disk: None,
                    ..base
                },
                hub_meta(),
            )
            .await
        }
        (State::Clean { rendered, .. }, Some(t)) => {
            if view::digest(&t) == *rendered {
                return Ok(());
            }
            let base = r.state.clean_base().unwrap_or_default();
            take_edit(lane, db, path, author, t, base).await
        }
        (State::Held { edit, base, .. }, Some(t)) => {
            let held = {
                let e = *edit;
                db.read(move |c| edit_text(c, e))
                    .await
                    .map_err(coord)?
                    .map(|(_, d)| d)
            };
            // the held bytes seen again change nothing, unless the user saved them: the user's word is new (the watch
            // may see the editor's write before `records/saved` does)
            if held.as_deref() == Some(view::digest(&t).as_str()) && author != Author::User {
                return Ok(());
            }
            take_edit(lane, db, path, author, t, base.clone()).await
        }
        _ => Ok(()),
    }
}

/// The records of the mirror at PATH changed: rendered when the mirror is clean (a change of the file not seen yet is
/// taken first, so a render never writes over it).
pub async fn records_changed(lane: &MirrorLane, db: &CoordDb, path: &Path) -> villa::Result<State> {
    let (l, db, path) = (lane.clone(), db.clone(), path.to_path_buf());
    lane.turn(async move {
        records_changed_in(&l, &db, &path).await?;
        now_state(&db, &path).await
    })
    .await
}

async fn records_changed_in(lane: &MirrorLane, db: &CoordDb, path: &Path) -> villa::Result<()> {
    let Some(r) = row(db, path).await? else {
        return Ok(());
    };
    if lane.refusal(path).await?.is_some() {
        return Ok(());
    }
    match &r.state {
        State::Rendering { .. } | State::Applying { .. } => Box::pin(settle(lane, db, path)).await,
        State::Clean { rendered, .. } => {
            if disk_now(path).await?.map(|t| view::digest(&t)).as_ref() != Some(rendered) {
                let who = author_at(db, path).await?;
                return file_seen_in(lane, db, path, who).await;
            }
            let base = r.state.clean_base().unwrap_or_default();
            render(
                lane,
                db,
                path,
                "records-changed",
                Cause::RecordsChanged,
                base,
                hub_meta(),
            )
            .await
        }
        _ => Ok(()),
    }
}

/// The user's answer to the held mirror at PATH.
pub async fn resolve(
    lane: &MirrorLane,
    db: &CoordDb,
    path: &Path,
    r: Resolution,
) -> villa::Result<State> {
    let (l, db, path) = (lane.clone(), db.clone(), path.to_path_buf());
    lane.turn(async move { resolved(&l, &db, &path, r).await })
        .await
}

async fn resolved(
    lane: &MirrorLane,
    db: &CoordDb,
    path: &Path,
    r: Resolution,
) -> villa::Result<State> {
    let Some(row) = row(db, path).await? else {
        return Err(villa::Error::invalid(format!(
            "{} is no mirror",
            path.display()
        )));
    };
    let State::Held { edit, base, .. } = row.state.clone() else {
        return Ok(row.state);
    };
    // the hold and its card stay, so the user can answer again when the file is open
    if let Some(why) = lane.refusal(path).await? {
        return Err(villa::Error::refused(why));
    }
    // the user's answer is the confirm card's: settled with it, in the move that leaves the hold
    let card = confirm_card(&row.state);
    let answer = move |tx: &mut WTx<'_>| -> Result<(), CoordError> {
        if let Some(c) = card {
            cards::card_settle(tx, c, r.word(), now())?;
        }
        Ok(())
    };
    match r {
        Resolution::Mine => {
            if row.kind == DECISION {
                return Err(villa::Error::refused(format!(
                    "{} is a decision's mirror: a decision changes through its tools (work op=decide)",
                    path.display()
                )));
            }
            let p = path.to_path_buf();
            db.write(user_meta("records:mirror"), move |tx| {
                answer(tx)?;
                set_edit_kind(tx, edit, "pending")?;
                put(
                    tx,
                    &p,
                    "resolve",
                    &State::Applying {
                        edit,
                        author: Author::User,
                        base,
                        disk: None,
                        force: true,
                    },
                )
            })
            .await
            .map_err(coord)?;
            apply(lane, db, path).await?;
        }
        Resolution::Record | Resolution::Discard => {
            let p = path.to_path_buf();
            let text = db
                .write(user_meta("records:mirror"), move |tx| {
                    answer(tx)?;
                    set_edit_kind(tx, edit, "discarded")?;
                    let held = edit_text(tx.sql(), edit)?.map(|(_, d)| d);
                    let row = row_of(tx.sql(), &p)?.ok_or_else(|| {
                        CoordError::Refused(format!("{} is no mirror", p.display()))
                    })?;
                    with_token(|b| {
                        begin_render(
                            b,
                            tx,
                            &row,
                            "resolve",
                            Cause::Resolved,
                            Base {
                                on_disk: held,
                                ..base
                            },
                        )
                    })
                })
                .await
                .map_err(coord)?;
            if let Some(t) = text {
                write_render(lane, db, path, t).await?;
            }
        }
    }
    now_state(db, path).await
}

/// The mirror at PATH ended (from any state); its file and its stored edits stay as they are.  A save that a crash left in
/// the swap file goes beside the file first: the row does not say any more what the swap file has.
pub async fn forget(
    lane: &MirrorLane,
    db: &CoordDb,
    path: &Path,
    why: DetachWhy,
) -> villa::Result<State> {
    let (l, db, path) = (lane.clone(), db.clone(), path.to_path_buf());
    lane.turn(async move {
        // the mirror ends also when the disk refuses this: the swap file stays then, and no later render writes over it
        if l.refusal(&path).await?.is_none()
            && let Err(e) = clear_swap(&l, &db, &path).await
        {
            tracing::warn!("the swap file of {} stays: {e}", path.display());
        }
        let p = path.clone();
        db.write(hub_meta(), move |tx| {
            if row_of(tx.sql(), &p)?.is_some_and(|r| !matches!(r.state, State::Detached { .. })) {
                put(tx, &p, "forget", &State::ended(why))?;
            }
            Ok(())
        })
        .await
        .map_err(coord)?;
        now_state(&db, &path).await
    })
    .await
}

/// DENY, the list in force, applied to the graph ([`norn::privacy::apply`]), after each mirror whose file it keeps out
/// ended with the file as the user left it ([`give_back`]).  A list with a fault ends none, and a file whose opt-in names
/// it but that is not there now keeps its mirror.  The turn is over before the records go, so no other mirror waits for
/// that; a mirror made in between ends at its next render ([`begin_render`]).  The notice says how many mirrors ended, and
/// how many files have a save that waits.
pub async fn apply_privacy(
    lane: &MirrorLane,
    db: &CoordDb,
    writer: &WriterHandle,
    deny: Arc<DenyList>,
) -> villa::Result<PrivacyReport> {
    let mut end = Ended::default();
    if deny.waits().is_none() {
        let (db, deny) = (db.clone(), Arc::clone(&deny));
        end = lane
            .turn(async move { end_denied(&db, deny).await })
            .await?;
    }
    let mut report = norn::privacy::apply_in(writer, deny, db.hub_folder()).await?;
    let mut said: Vec<String> = report.notice.take().into_iter().collect();
    if end.mirrors > 0 {
        said.push(format!(
            "the hub no longer keeps {} of your adopted files up to date, because your deny list or your opt-ins keep \
             them out",
            end.mirrors
        ));
    }
    if end.saves_beside > 0 {
        said.push(saves_beside(end.saves_beside));
    }
    if end.saves_that_wait > 0 {
        said.push(format!(
            "a save of {} of your files waits, because the hub cannot put it back into the file (the log names the file); \
             the hub tries again when your deny list changes or when the hub starts",
            end.saves_that_wait
        ));
    }
    if !said.is_empty() {
        report.notice = Some(said.join("; "));
    }
    Ok(report)
}

/// What the user hears when N files got a save file beside them.  It names no file: the user may keep one of them out.  It
/// does not say that the text is surely the user's: the swap file of a mirror that ended can also hold an old render.
pub(super) fn saves_beside(n: usize) -> String {
    format!(
        "a text of {n} of your files is beside the file and not in it, and it can be a save of yours: compare your file \
         with the hidden file `.NAME.mirror-save-1` in the same folder (the log names it), and delete the hidden file when \
         you do not need it"
    )
}

/// What [`end_denied`] did.
#[derive(Clone, Copy, Debug, Default)]
struct Ended {
    /// The mirrors that ended.
    mirrors: usize,
    /// The files that got a save beside them.
    saves_beside: usize,
    /// The files with a save that could not go back into the file: it stays where it is, and so does the mirror's row.
    saves_that_wait: usize,
}

/// The mirrors whose files DENY keeps out, ended, and every stored edit of such a file gone: the hub keeps no text of a
/// file that the user keeps out.  That is so for a mirror that ended before too.  No save goes before it is back in the
/// file or beside it: when that fails, the mirror and its edits stay for the next time.
async fn end_denied(db: &CoordDb, deny: Arc<DenyList>) -> villa::Result<Ended> {
    let mut denied = all(db).await?;
    let denied = crate::clock::blocking(move |b| {
        denied.retain(|(p, _)| deny.file(b, p) == FileDoor::Denied);
        denied
    })
    .await?;
    let mut done = Ended::default();
    for (path, state) in denied {
        let is_live = !matches!(state, State::Detached { .. });
        let stored = edits(db, &path).await?;
        if !is_live {
            // a hub before this one may have left a text in the swap file of a mirror that it ended
            let p = path.clone();
            let has_swap = crate::clock::blocking(move |b| Hidden::of(&p).has_swap(b)).await?;
            if !has_swap && stored.is_empty() {
                continue;
            }
            if has_swap {
                match drop_ended_render(db, &path).await {
                    Ok(kept) => done.saves_beside += usize::from(kept),
                    Err(e) => {
                        tracing::warn!("the swap file of {} is not known: {e}", path.display())
                    }
                }
            }
        }
        let p = path.clone();
        match crate::clock::blocking(move |b| give_back(b, &p, &state, stored)).await? {
            Ok(is_beside) => done.saves_beside += usize::from(is_beside),
            Err(e) => {
                tracing::warn!("a save was not put back into {}: {e}", path.display());
                done.saves_that_wait += 1;
                continue;
            }
        }
        db.write(hub_meta(), move |tx| {
            tx.sql()
                .execute("delete from mirror_edit where path = ?1", [shown(&path)])?;
            if is_live {
                let why = DetachWhy::Forgot;
                put(tx, &path, "forget", &State::ended(why))?;
            }
            Ok(())
        })
        .await
        .map_err(coord)?;
        done.mirrors += usize::from(is_live);
    }
    Ok(done)
}

/// Every save of the user that only the hub has, back with the file at PATH, whose mirror (in STATE, with the STORED edits)
/// ends: whether a save file was made.
///
/// The save that the last render took out of the file goes back into it when the file is exactly that render, else beside
/// it.  It is the edit of the state, or the text in the swap file (a crash before the store had it).  Each other edit that
/// waits is from before the file was forgotten: it goes beside the file.
fn give_back(
    b: &saman::Blocking,
    path: &Path,
    state: &State,
    stored: Vec<Edit>,
) -> villa::Result<bool> {
    let hidden = Hidden::of(path);
    let known = known_texts(state, &stored);
    let own = match state {
        State::Applying { edit, .. } | State::Held { edit, .. } => Some(*edit),
        State::Rendering { .. } | State::Clean { .. } | State::Detached { .. } => None,
    };
    let (of_state, others): (Vec<Edit>, Vec<Edit>) =
        stored.into_iter().partition(|e| Some(e.id) == own);
    let mut kept = false;
    for e in others.iter().filter(|e| e.kind != "discarded") {
        kept |= hidden.keep(b, e.text.as_bytes())?;
    }
    if let Some((render, before)) = state.displacing() {
        let is_save = |t: &String| {
            let d = view::digest(t);
            d != *render && Some(&d) != before
        };
        let stored = of_state.into_iter().next().map(|e| e.text);
        if let Some(t) = stored.or_else(|| hidden.swapped(b).filter(is_save)) {
            kept |= hidden.put_back(b, &t, render, &known)?;
        }
    }
    kept |= hidden.clear(b, &known)?;
    Ok(kept)
}

/// The file at PATH (under ROOT, showing the records whose head is HEAD, of row kind KIND) becomes a mirror, or one
/// again: rendered from its records, the file believed to hold what it holds now.
pub async fn attach(
    lane: &MirrorLane,
    db: &CoordDb,
    path: &Path,
    head: &str,
    kind: &str,
    root: Option<&Path>,
) -> villa::Result<State> {
    let (l, db, path) = (lane.clone(), db.clone(), path.to_path_buf());
    let (head, kind, root) = (
        head.to_owned(),
        kind.to_owned(),
        root.map(Path::to_path_buf),
    );
    lane.turn(async move {
        attach_in(&l, &db, &path, &head, &kind, root.as_deref()).await?;
        now_state(&db, &path).await
    })
    .await
}

async fn attach_in(
    lane: &MirrorLane,
    db: &CoordDb,
    path: &Path,
    head: &str,
    kind: &str,
    root: Option<&Path>,
) -> villa::Result<()> {
    if let Some(why) = lane.refusal(path).await? {
        return Err(villa::Error::refused(why));
    }
    let now_disk = disk_now(path).await?.map(|t| view::digest(&t));
    let (p, head, kind, root) = (
        path.to_path_buf(),
        head.to_owned(),
        kind.to_owned(),
        root.map(|r| r.to_string_lossy().into_owned()),
    );
    let text = db
        .write(user_meta("records:mirror"), move |tx| {
            with_token(|b| attach_row(b, tx, &p, head, kind, root, now_disk))
        })
        .await
        .map_err(coord)?;
    match text {
        Some(t) => write_render(lane, db, path, t).await,
        None => clear_if_clean(lane, db, path).await,
    }
}

/// [`clear_swap`] of a mirror that began with no render to write: the file has its text already.  A mirror in any other
/// state is one that was there before, and its next move looks at the swap file.
async fn clear_if_clean(lane: &MirrorLane, db: &CoordDb, path: &Path) -> villa::Result<()> {
    match now_state(db, path).await? {
        State::Clean { .. } => clear_swap(lane, db, path).await,
        _ => Ok(()),
    }
}

/// [`attach_in`]'s transaction: the row of P (HEAD, KIND, ROOT; the file holding NOW_DISK) made or taken again, and its
/// first render committed: the text to write next.  A mirror that is one already is left as it is.
fn attach_row(
    b: &saman::Blocking,
    tx: &mut WTx<'_>,
    p: &Path,
    head: String,
    kind: String,
    root: Option<String>,
    now_disk: Option<Digest>,
) -> Result<Option<String>, CoordError> {
    let was = row_of(tx.sql(), p)?;
    if was
        .as_ref()
        .is_some_and(|r| !matches!(r.state, State::Detached { .. }))
    {
        return Ok(None);
    }
    tx.sql().execute(
        "insert into mirror (path, head, kind, root, state, data, at) values (?1, ?2, ?3, ?4, 'none', '{}', ?5) \
         on conflict (path) do update set head = ?2, kind = ?3, root = coalesce(?4, root)",
        (shown(p), &head, &kind, &root, now()),
    )?;
    // a fresh row is `none` until its first move; a detached one stays detached until it
    let renders = was.map(|r| r.state.renders()).unwrap_or_default();
    let row = Row {
        path: p.to_path_buf(),
        head,
        kind,
        root,
        state: State::ended(DetachWhy::Forgot),
    };
    begin_render(
        b,
        tx,
        &row,
        "adopt",
        Cause::Adopted,
        Base {
            on_disk: now_disk,
            stamps: BTreeMap::new(),
            renders,
        },
    )
}

/// A new record file at PATH (under ROOT, of row kind KIND) made a mirror in the caller's one transaction (META):
/// IMPORT puts the file's records in the graph and answers their head and T; the mirror's row and first render (the
/// pieces' mark) are written in that same tx, so a revert of it takes the records and the mark together.  The file is
/// written after, as every render is.
///
/// This move does not ask the deny list: its caller did, for the one who writes, and refused a file that the user keeps
/// out.  The text is the caller's own, so a problem of the list does not stop it.
pub async fn create<T: Send + 'static>(
    lane: &MirrorLane,
    db: &CoordDb,
    path: &Path,
    kind: &str,
    root: Option<&Path>,
    meta: TxMeta,
    import: impl FnOnce(&mut WTx<'_>) -> Result<(String, T), CoordError> + Send + 'static,
) -> villa::Result<(State, T)> {
    let (l, db, path) = (lane.clone(), db.clone(), path.to_path_buf());
    let (kind, root) = (kind.to_owned(), root.map(Path::to_path_buf));
    lane.turn(async move { created(&l, &db, &path, &kind, root.as_deref(), meta, import).await })
        .await
}

async fn created<T: Send + 'static>(
    lane: &MirrorLane,
    db: &CoordDb,
    path: &Path,
    kind: &str,
    root: Option<&Path>,
    meta: TxMeta,
    import: impl FnOnce(&mut WTx<'_>) -> Result<(String, T), CoordError> + Send + 'static,
) -> villa::Result<(State, T)> {
    let now_disk = disk_now(path).await?.map(|t| view::digest(&t));
    let (p, kind, root) = (
        path.to_path_buf(),
        kind.to_owned(),
        root.map(|r| r.to_string_lossy().into_owned()),
    );
    let (text, t) = db
        .write(meta, move |tx| {
            let (head, t) = import(tx)?;
            let row = with_token(|b| attach_row(b, tx, &p, head, kind, root, now_disk))?;
            Ok((row, t))
        })
        .await
        .map_err(coord)?;
    match text {
        Some(text) => write_render(lane, db, path, text).await?,
        None => clear_if_clean(lane, db, path).await?,
    }
    Ok((now_state(db, path).await?, t))
}

/// [`create`] for an adoption: what IMPORT writes and the mirror of PATH in one transaction (META), or, without KEEP,
/// that transaction rolled back, so a dry run does all that the real run does.  IMPORT answers the head of the file's
/// records (none: no mirror).  The text that the file gets (none: it holds it already), what IMPORT answered, and
/// whether the file was written: the records and the mirror stand also when it was not.
///
/// IMPORTED is the digest of the text that IMPORT takes: a file that holds another text is refused, and the render knows
/// this one as the text on disk, so the swap keeps any other that it displaces.
#[allow(clippy::too_many_arguments)]
pub(super) async fn adopt_in<T: Send + 'static>(
    lane: &MirrorLane,
    db: &CoordDb,
    path: &Path,
    kind: &str,
    root: Option<&Path>,
    meta: TxMeta,
    keep: bool,
    imported: Digest,
    import: impl FnOnce(&mut WTx<'_>) -> Result<(Option<String>, T), CoordError> + Send + 'static,
) -> villa::Result<(Option<String>, T, villa::Result<()>)> {
    let (l, db, path) = (lane.clone(), db.clone(), path.to_path_buf());
    let (kind, root) = (kind.to_owned(), root.map(Path::to_path_buf));
    lane.turn(async move {
        // asked again here: the list may have changed since the file was read
        if let Some(why) = l.refusal(&path).await? {
            return Err(villa::Error::refused(why));
        }
        reached(&l, &path, Step::AdoptRead).await?;
        let now_disk = disk_now(&path).await?.map(|t| view::digest(&t));
        if now_disk.as_ref() != Some(&imported) {
            return Err(villa::Error::refused("the file changed: run again"));
        }
        let p = path.clone();
        let root = root.map(|r| r.to_string_lossy().into_owned());
        let act = move |tx: &mut WTx<'_>| {
            if row_of(tx.sql(), &p)?.is_some_and(|r| !matches!(r.state, State::Detached { .. })) {
                return Err(CoordError::Refused(format!(
                    "{} became a mirror meanwhile",
                    p.display()
                )));
            }
            let (head, t) = import(tx)?;
            let mirrored = head.is_some();
            let text = match head {
                Some(head) => with_token(|b| attach_row(b, tx, &p, head, kind, root, now_disk))?,
                None => None,
            };
            Ok((text, mirrored, t))
        };
        let (text, mirrored, t) = if keep {
            db.write(meta, act).await
        } else {
            db.rehearse(meta, act).await
        }
        .map_err(coord)?;
        let written = match &text {
            Some(text) if keep => write_render(&l, &db, &path, text.clone()).await,
            None if keep && mirrored => clear_if_clean(&l, &db, &path).await,
            _ => Ok(()),
        };
        Ok((text, t, written))
    })
    .await
}

/// The root a mirror at PATH was adopted under (none: not known).
pub async fn root_of(db: &CoordDb, path: &Path) -> villa::Result<Option<PathBuf>> {
    Ok(row(db, path).await?.and_then(|r| r.root).map(PathBuf::from))
}

/// One mirror finished from its row, as at the hub's start: a render or an apply a crash cut short is completed, a
/// file changed while the hub was down is taken as an edit.
async fn settle(lane: &MirrorLane, db: &CoordDb, path: &Path) -> villa::Result<()> {
    let Some(r) = row(db, path).await? else {
        return Ok(());
    };
    if lane.refusal(path).await?.is_some() {
        return Ok(());
    }
    if matches!(r.state, State::Detached { .. }) {
        // the file is the user's alone; only a text that a hub before this one left in the swap file is moved.  When the
        // disk refuses that, the text stays where it is, and the other mirrors go on
        if let Err(e) = clear_swap(lane, db, path).await {
            tracing::warn!("the swap file of {} stays: {e}", path.display());
        }
        return Ok(());
    }
    let now = disk_now(path).await?;
    let d = now.as_deref().map(view::digest);
    if let State::Rendering { target, base, .. } = &r.state
        && d.as_ref() == Some(target)
    {
        // the swap file: the render's own bytes, or the ones it displaced
        let mut expected = vec![target.clone()];
        expected.extend(base.on_disk.clone());
        let p = path.to_path_buf();
        let (displaced, kept) =
            crate::clock::blocking(move |b| Hidden::of(&p).displaced(b, &expected)).await??;
        if kept {
            saman::lock(&lane.kept).insert(path.to_path_buf());
        }
        return written(lane, db, path, displaced).await;
    }
    // the file is not the render that a crash cut: what the render displaced is older than the file's text, or the user
    // took the file away since
    clear_swap(lane, db, path).await?;
    match r.state.clone() {
        State::Rendering { base, .. } => {
            if d == base.on_disk {
                return render(lane, db, path, "restart", Cause::Restart, base, hub_meta()).await;
            }
            match now {
                Some(t) => {
                    let p = path.to_path_buf();
                    let who = Author::Unattributed;
                    db.write(hub_meta(), move |tx| {
                        let edit = store_edit(tx, &p, &who, &t, "pending")?;
                        put(
                            tx,
                            &p,
                            "file-seen",
                            &State::Applying {
                                edit,
                                author: who,
                                base,
                                disk: None,
                                force: false,
                            },
                        )
                    })
                    .await
                    .map_err(coord)?;
                    apply(lane, db, path).await
                }
                None => {
                    render(
                        lane,
                        db,
                        path,
                        "restart",
                        Cause::Restart,
                        Base {
                            on_disk: None,
                            ..base
                        },
                        hub_meta(),
                    )
                    .await
                }
            }
        }
        State::Applying { .. } => apply(lane, db, path).await,
        State::Clean { rendered, .. } => {
            if d.as_ref() == Some(&rendered) {
                records_changed_in(lane, db, path).await
            } else {
                file_seen_in(lane, db, path, Author::Unattributed).await
            }
        }
        State::Held { edit, .. } => {
            let held = db
                .read(move |c| edit_text(c, edit))
                .await
                .map_err(coord)?
                .map(|(_, d)| d);
            match d {
                Some(d) if Some(&d) != held.as_ref() => {
                    file_seen_in(lane, db, path, Author::Unattributed).await
                }
                _ => Ok(()),
            }
        }
        State::Detached { .. } => Ok(()),
    }
}

/// The hub's start: every open claim ended, every mirror brought on from its row.
pub async fn restart(lane: &MirrorLane, db: &CoordDb) -> villa::Result<Vec<(PathBuf, State)>> {
    let (l, db) = (lane.clone(), db.clone());
    lane.turn(async move { restarted(&l, &db).await }).await
}

async fn restarted(lane: &MirrorLane, db: &CoordDb) -> villa::Result<Vec<(PathBuf, State)>> {
    // a start with no claim left writes nothing: an idle store's version does not move because a hub started
    let open: bool = db
        .read(|c| {
            Ok(
                c.query_row("select exists(select 1 from mirror_claim)", [], |r| {
                    r.get(0)
                })?,
            )
        })
        .await
        .map_err(coord)?;
    if open {
        db.write(hub_meta(), |tx| {
            tx.sql().execute("delete from mirror_claim", [])?;
            Ok(())
        })
        .await
        .map_err(coord)?;
    }
    for (p, _) in all(db).await? {
        // one mirror that cannot be brought on does not keep the others from theirs
        if let Err(e) = settle(lane, db, &p).await {
            tracing::warn!(file = %p.display(), "the mirror is not brought on: {e}");
        }
    }
    all(db).await
}

/// The mirrors that ended, each looked at as at the hub's start: another deny list is in force, and one may have waited for
/// it.
pub(super) async fn look_at_ended(lane: &MirrorLane, db: &CoordDb) -> villa::Result<()> {
    let (l, db) = (lane.clone(), db.clone());
    lane.turn(async move {
        for (p, s) in all(&db).await? {
            if matches!(s, State::Detached { .. }) {
                settle(&l, &db, &p).await?;
            }
        }
        Ok(())
    })
    .await
}

/// The mirror at PATH as at the hub's start (the worker's `Restart`).
pub async fn restart_one(lane: &MirrorLane, db: &CoordDb, path: &Path) -> villa::Result<State> {
    let (l, db, path) = (lane.clone(), db.clone(), path.to_path_buf());
    lane.turn(async move {
        settle(&l, &db, &path).await?;
        now_state(&db, &path).await
    })
    .await
}

// ---- claims ----

/// AGENT's claim on PATHS (the mirrors among them), before its command runs: how many it opened.
pub async fn claim_open(
    lane: &MirrorLane,
    db: &CoordDb,
    agent: &str,
    paths: &[PathBuf],
) -> villa::Result<u64> {
    let (l, db, agent, paths) = (lane.clone(), db.clone(), agent.to_owned(), paths.to_vec());
    lane.turn(async move { claimed(&l, &db, &agent, &paths).await })
        .await
}

async fn claimed(
    lane: &MirrorLane,
    db: &CoordDb,
    agent: &str,
    paths: &[PathBuf],
) -> villa::Result<u64> {
    let (list, ps) = (lane.list().await?, paths.to_vec());
    let got: Vec<(PathBuf, Option<Digest>)> = crate::clock::blocking(move |b| {
        ps.into_iter()
            // a claim compares the file before and after the command: no claim on a file that is not read
            .filter(|p| list.refusal(b, p).is_none())
            .map(|p| {
                let d = disk(b, &p).map(|t| view::digest(&t));
                (p, d)
            })
            .collect()
    })
    .await?;
    let agent = agent.to_owned();
    db.write(hub_meta(), move |tx| {
        let mut n = 0;
        for (p, d) in &got {
            if row_of(tx.sql(), p)?.is_some_and(|r| !matches!(r.state, State::Detached { .. })) {
                tx.sql().execute(
                    "insert into mirror_claim (agent, path, digest, at) values (?1, ?2, ?3, ?4)",
                    (&agent, shown(p), d, now()),
                )?;
                n += 1;
            }
        }
        Ok(n)
    })
    .await
    .map_err(coord)
}

/// AGENT's command on PATHS ended: its claims end, and a change it made that the hub has not seen yet is seen as its.
pub async fn claim_release(
    lane: &MirrorLane,
    db: &CoordDb,
    agent: &str,
    paths: &[PathBuf],
) -> villa::Result<u64> {
    let (l, db, agent, paths) = (lane.clone(), db.clone(), agent.to_owned(), paths.to_vec());
    lane.turn(async move { released(&l, &db, &agent, &paths).await })
        .await
}

async fn released(
    lane: &MirrorLane,
    db: &CoordDb,
    agent: &str,
    paths: &[PathBuf],
) -> villa::Result<u64> {
    let (a, ps) = (agent.to_owned(), paths.to_vec());
    let ended: Vec<(PathBuf, i64, Option<Digest>)> = db
        .write(hub_meta(), move |tx| {
            let mut out = Vec::new();
            for p in &ps {
                let rows: Vec<(i64, Option<String>)> = {
                    let mut st = tx.sql().prepare(
                        "select id, digest from mirror_claim where agent = ?1 and path = ?2 order by id",
                    )?;
                    st.query_map((&a, shown(p)), |r| Ok((r.get(0)?, r.get(1)?)))?
                        .collect::<Result<_, _>>()?
                };
                for (id, d) in rows {
                    tx.sql()
                        .execute("delete from mirror_claim where id = ?1", [id])?;
                    out.push((p.clone(), id, d));
                }
            }
            Ok(out)
        })
        .await
        .map_err(coord)?;
    let n = ended.len() as u64;
    for (p, claim, before) in ended {
        let author = Author::Agent {
            agent: agent.to_owned(),
            claim,
        };
        changed_under_claim(lane, db, &p, before, author).await?;
    }
    Ok(n)
}

/// The claim of AUTHOR on PATH ended, and the file held BEFORE as the claim began: a change since then is seen as
/// AUTHOR's.  While the file is kept out nothing reads it, and the claim is gone.  A change found later is then nobody's,
/// so it still asks the user for each field that only the user may set.
async fn changed_under_claim(
    lane: &MirrorLane,
    db: &CoordDb,
    path: &Path,
    before: Option<Digest>,
    author: Author,
) -> villa::Result<()> {
    if lane.refusal(path).await?.is_some() {
        return Ok(());
    }
    if disk_now(path).await?.map(|t| view::digest(&t)) != before {
        file_seen_in(lane, db, path, author).await?;
    }
    Ok(())
}

/// How a claim ended: the agent's command released it, the agent's session ended, or the agent's process ended with no
/// `session-end` (a killed agent, a crash).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClaimEnd {
    Released,
    SessionEnded,
    ProcessEnded,
}

/// Every claim of the agent KEY ended for WHY: the path of each, with WHY.  A change the agent made to a claimed file
/// that the hub has not seen yet is seen now, as the agent's (held), as at a release.
pub async fn claims_end_for_key(
    lane: &MirrorLane,
    db: &CoordDb,
    key: &str,
    why: ClaimEnd,
) -> villa::Result<Vec<(PathBuf, ClaimEnd)>> {
    let (l, db, key) = (lane.clone(), db.clone(), key.to_owned());
    lane.turn(async move { ended_for_key(&l, &db, &key, why).await })
        .await
}

async fn ended_for_key(
    lane: &MirrorLane,
    db: &CoordDb,
    key: &str,
    why: ClaimEnd,
) -> villa::Result<Vec<(PathBuf, ClaimEnd)>> {
    let k = key.to_owned();
    let ended: Vec<(i64, String, Option<Digest>)> = db
        .write(hub_meta(), move |tx| {
            let rows = {
                let mut st = tx.sql().prepare(
                    "select id, path, digest from mirror_claim where agent = ?1 order by id",
                )?;
                st.query_map([&k], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                    .collect::<Result<Vec<_>, _>>()?
            };
            tx.sql()
                .execute("delete from mirror_claim where agent = ?1", [&k])?;
            Ok(rows)
        })
        .await
        .map_err(coord)?;
    let mut out = Vec::new();
    for (claim, path, before) in ended {
        let p = PathBuf::from(path);
        let author = Author::Agent {
            agent: key.to_owned(),
            claim,
        };
        changed_under_claim(lane, db, &p, before, author).await?;
        out.push((p, why));
    }
    Ok(out)
}

/// Every claim of AGENT ended (its session ended): how many.
pub async fn claims_end(lane: &MirrorLane, db: &CoordDb, agent: &str) -> villa::Result<u64> {
    Ok(claims_end_for_key(lane, db, agent, ClaimEnd::SessionEnded)
        .await?
        .len() as u64)
}

fn author_in(conn: &urdr::Connection, path: &Path) -> Result<Author, CoordError> {
    match conn.query_row(
        "select id, agent from mirror_claim where path = ?1 order by id desc limit 1",
        [shown(path)],
        |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)),
    ) {
        Ok((claim, agent)) => Ok(Author::Agent { agent, claim }),
        Err(urdr::SqliteError::QueryReturnedNoRows) => Ok(Author::Unattributed),
        Err(e) => Err(e.into()),
    }
}

async fn author_at(db: &CoordDb, path: &Path) -> villa::Result<Author> {
    let p = path.to_path_buf();
    db.read(move |c| author_in(c, &p)).await.map_err(coord)
}

/// Who a change of PATH seen now is from: the agent of an open claim, else nobody.
pub async fn author_of(db: &CoordDb, path: &Path) -> villa::Result<Author> {
    author_at(db, path).await
}

#[cfg(test)]
mod props;
#[cfg(test)]
mod tests;
