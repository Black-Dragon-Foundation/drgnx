//! The seam from a record file's text to the graph's structure (`docs/develop/records.md`, "The seam: text to
//! structure"): no file I/O and no three-way merge.  [`apply_text`] makes the graph hold a file's text, as one
//! transaction of the caller; [`render`] is the graph's text of a file; [`pieces`] lists what the graph has of it.
//! The one-way read of an imported file ([`super::Mirrors::sync`]) and the importer call it for the graph side;
//! records in the stream log call it on each take of a document.

use super::{Piece, RecordKind, data_of, kind_in, parse_of};
use crate::coord::fail;
use norn::lifecycle::task;
use norn::recorded::{self, Record};
use norn::store::{CoordDb, CoordError, WTx};
use runstav::wire::{Error, ErrorCode};
use saga::import::{self, GraphOp};
use saga::user_only::same_user_only;
use saga::view::{self, ViewModel};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;
use urdr::graph::entity::Home;
use urdr::graph::entity::{self, Changes, Origin};
use urdr::graph::{Class, TxMeta};

/// One piece of a file as the graph holds it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PieceRef {
    pub id: String,
    /// What the piece is in its file (`head`, `task 5`, `row 12`, …).
    pub key: String,
    pub kind: String,
    pub role: String,
    pub seq: u32,
    pub version: u64,
}

/// What [`apply_text`] did.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Applied {
    /// The transaction, none when the graph already held the text.
    pub tx: Option<u64>,
    pub created: Vec<String>,
    pub updated: Vec<String>,
    pub retired: Vec<String>,
    /// Pieces not applied: (id, why).  A field only the user may set, changed by a caller that is not the user.
    pub refused: Refused,
}

/// Why a piece is refused to a caller that is not the user.
const USER_ONLY: &str = "it changes a field only the user may set";

/// A method's error as the seam's.
pub(super) fn villa_of(e: Error) -> villa::Error {
    match e.code {
        ErrorCode::NotAllowed => villa::Error::refused(e.message),
        ErrorCode::InvalidParams => villa::Error::invalid(e.message),
        _ => villa::Error::internal(e.message),
    }
}

/// The seam's error as a method's.
pub(crate) fn wire_of(e: villa::Error) -> Error {
    let code = match e.kind() {
        villa::Kind::Refused => ErrorCode::NotAllowed,
        villa::Kind::Invalid | villa::Kind::NotFound => ErrorCode::InvalidParams,
        _ => ErrorCode::Internal,
    };
    Error::new(code, e.message().to_owned())
}

fn coord(e: CoordError) -> villa::Error {
    villa_of(fail(e))
}

/// The live pieces of FILE, in seq order.
pub async fn pieces(db: &CoordDb, file: &Path) -> villa::Result<Vec<PieceRef>> {
    Ok(super::pieces(db, file)
        .await
        .map_err(villa_of)?
        .into_iter()
        .map(|p| {
            let key = p.data["records"]["key"].as_str().unwrap_or("").to_owned();
            let seq = p.seq().unwrap_or(0) as u32;
            PieceRef {
                id: p.id,
                key,
                kind: p.kind,
                role: p.role,
                seq,
                version: p.ver.max(0) as u64,
            }
        })
        .collect())
}

/// TEXT as the graph's pieces of FILE: `saga` parses it, the pieces the graph knows by an older id keep it (by their
/// text), then the acts (new, changed, retired, links, seq) go in one transaction as META's actor.  A field only the
/// user may set (`saga::user_only::USER_ONLY_FIELDS`), changed by an agent or an extension, is refused per piece and
/// never applied.  The file's kind is the graph's, else its path's.
pub async fn apply_text(
    db: &CoordDb,
    file: &Path,
    text: &str,
    meta: TxMeta,
) -> villa::Result<Applied> {
    let live = super::pieces(db, file).await.map_err(villa_of)?;
    let kind = kind_in(&live)
        .or_else(|| kind_by_path(file))
        .ok_or_else(|| villa::Error::invalid(format!("{} is not a record file", file.display())))?;
    apply_text_as(db, file, kind, text, meta).await
}

/// The graph's text of FILE: its pieces in seq order.
pub async fn render(db: &CoordDb, file: &Path) -> villa::Result<String> {
    let parts = super::pieces(db, file)
        .await
        .map_err(villa_of)?
        .into_iter()
        .map(|p| p.body)
        .collect();
    Ok(view::render(&ViewModel {
        parts,
        ..Default::default()
    }))
}

/// The kind of record a file is by its path alone (a file the graph has no pieces of yet).
pub(super) fn kind_by_path(file: &Path) -> Option<RecordKind> {
    let name = file.file_name()?.to_str()?;
    match name {
        "DEFERRED.md" => return Some(RecordKind::Deferred),
        "BUILD-BOARD.md" => return Some(RecordKind::BuildBoard),
        "board.org" => return Some(RecordKind::Board),
        n if n.ends_with(".ledger.md") => return Some(RecordKind::Ledgers),
        n if !n.ends_with(".md") => return None,
        _ => {}
    }
    let dirs: Vec<&str> = file
        .parent()?
        .components()
        .filter_map(|c| c.as_os_str().to_str())
        .collect();
    let has = |d: &str| dirs.contains(&d);
    if has("plans") {
        Some(RecordKind::Plans)
    } else if has("specs") {
        Some(RecordKind::Specs)
    } else if has("decisions") || has("adr") {
        Some(RecordKind::Decisions)
    } else {
        None
    }
}

/// What adopting one file does to the records, read before it is done: the real run and the dry run both decide by it.
#[derive(Debug, Default)]
pub(super) struct Foreseen {
    /// The ids of the file's records.
    pub ids: Vec<String>,
    pub created: Vec<String>,
    pub updated: Vec<String>,
    pub retired: Vec<String>,
    /// Pieces of the file that the graph holds as deleted: a deleted record is not made again, and the first mirror
    /// render would drop their text.
    pub deleted: Vec<String>,
    /// Records that the file would change or retire, and that changed after it: its text is the older one.
    pub newer: Vec<String>,
    /// Records whose state the file would change, or of whose title or text it would lose a line: what a file that has
    /// no mirror may not do, because only its time says which of the two is newer.
    pub takes: Vec<String>,
}

/// Why the records of FORESEEN keep a file that has no mirror, nor had one, from being adopted; none when nothing does.
pub(super) fn would_take(f: &Foreseen) -> Option<String> {
    (!f.takes.is_empty()).then(|| {
        format!(
            "left out: the records {} would change their state or lose text, and the file was never their mirror, so \
             only its time says that it is newer",
            f.takes.join(", ")
        )
    })
}

/// Whether TEXT lacks a line of WAS; blank lines and spaces at the end of a line are no text.
pub(super) fn loses_lines(was: &str, text: &str) -> bool {
    let mut have: HashMap<&str, usize> = HashMap::new();
    for line in text.lines() {
        *have.entry(line.trim_end()).or_default() += 1;
    }
    was.lines()
        .map(str::trim_end)
        .filter(|l| !l.is_empty())
        .any(|line| match have.get_mut(line) {
            Some(n) if *n > 0 => {
                *n -= 1;
                false
            }
            _ => true,
        })
}

/// Whether making the record E what OP says changes its state, or loses its title or a line of its text.
fn takes_from(e: &entity::Ent, op: &GraphOp) -> bool {
    let state = match op.kind {
        "task" => {
            let word = word_of(op).0;
            let kept = e
                .data
                .pointer("/records/status_word")
                .and_then(Value::as_str);
            let is = norn::lifecycle::task::of_ent(e)
                .map(|s| s.word() != word && kept != Some(word.as_str()));
            is.unwrap_or(true)
        }
        "plan" => op.status.is_some() && e.status != op.status,
        _ => e.status != op.status,
    };
    state
        || (e.title.is_some() && e.title != op.title)
        || loses_lines(e.body.as_deref().unwrap_or(""), &op.body)
}

/// Why the records of FORESEEN keep its file from being adopted; none when nothing does.
pub(super) fn kept_out(f: &Foreseen) -> Option<String> {
    let mut why = Vec::new();
    if !f.deleted.is_empty() {
        why.push(format!(
            "its records {} are deleted, and a deleted record is not made again",
            f.deleted.join(", ")
        ));
    }
    if !f.newer.is_empty() {
        why.push(format!(
            "the records {} are newer than the file or changed since its last mirror, and are not overwritten",
            f.newer.join(", ")
        ));
    }
    (!why.is_empty()).then(|| format!("left out: {}", why.join("; ")))
}

/// Whether the record N changed after SINCE (seconds since the epoch).
pub(super) fn changed_after(
    c: &urdr::Connection,
    n: i64,
    since: f64,
) -> Result<bool, urdr::SqliteError> {
    c.query_row(
        "select t.at > ?2 from entity e join tx t on t.id = e.updated_tx where e.n = ?1",
        (n, since),
        |r| r.get(0),
    )
}

/// The [`Foreseen`] of TEXT, the file of KIND at FILE, against the records as they are; SINCE is the time of the file.
pub(super) async fn foresee(
    db: &CoordDb,
    file: &Path,
    kind: RecordKind,
    text: &str,
    since: f64,
) -> villa::Result<Foreseen> {
    let live = super::pieces(db, file).await.map_err(villa_of)?;
    let ops = ops_of(kind, file, text, &live)?;
    let data = pieces_data(&ops, &live, file, kind);
    db.read(move |c| {
        let mut out = Foreseen {
            ids: ops.iter().map(|o| o.id.clone()).collect(),
            ..Default::default()
        };
        for op in &ops {
            if urdr::graph::entity::by_id(c, &op.id)?.is_some_and(|e| e.retired_tx.is_some()) {
                out.deleted.push(op.id.clone());
            }
        }
        for act in diff(c, &ops, &data)? {
            let (n, id) = match act {
                Act::Create(i) => {
                    out.created.push(ops[i].id.clone());
                    continue;
                }
                Act::Update(n, i) => {
                    out.updated.push(ops[i].id.clone());
                    (n, ops[i].id.clone())
                }
                Act::Retire(n, id) => {
                    out.retired.push(id.clone());
                    (n, id)
                }
            };
            if changed_after(c, n, since)? {
                out.newer.push(id.clone());
            }
            // a record that is retired loses its text
            let takes = match entity::by_id(c, &id)? {
                Some(e) => ops
                    .iter()
                    .find(|o| o.id == id)
                    .is_none_or(|op| takes_from(&e, op)),
                None => false,
            };
            if takes {
                out.takes.push(id);
            }
        }
        Ok(out)
    })
    .await
    .map_err(coord)
}

/// The data of each piece of OPS, as the write stores it.
fn pieces_data(ops: &[GraphOp], live: &[Piece], file: &Path, kind: RecordKind) -> Vec<Value> {
    // a mirror's pieces keep its mark (`records.mirror`), new ones get it
    let mirror = live
        .iter()
        .any(|p| p.data["records"]["mirror"] == json!(true));
    ops.iter()
        .map(|o| {
            let mut d = data_of(o, file, kind);
            if mirror {
                d["records"]["mirror"] = json!(true);
            }
            d
        })
        .collect()
}

/// [`apply_text`] for a file of KIND.
pub(super) async fn apply_text_as(
    db: &CoordDb,
    file: &Path,
    kind: RecordKind,
    text: &str,
    meta: TxMeta,
) -> villa::Result<Applied> {
    apply_or_rehearse(db, file, kind, text, meta, true).await
}

/// [`apply_text_as`]; without KEEP the acts are made and rolled back, and nothing else is written: a dry run is
/// refused what the real run is refused.
pub(super) async fn apply_or_rehearse(
    db: &CoordDb,
    file: &Path,
    kind: RecordKind,
    text: &str,
    meta: TxMeta,
    keep: bool,
) -> villa::Result<Applied> {
    let live = super::pieces(db, file).await.map_err(villa_of)?;
    let ops = ops_of(kind, file, text, &live)?;
    let data = pieces_data(&ops, &live, file, kind);
    let class = meta.class;
    let (ops, data) = (Arc::new(ops), Arc::new(data));
    // read first: a write with nothing to do would still add a `tx` row
    let (r_ops, r_data) = (ops.clone(), data.clone());
    let (todo, refused) = db
        .read(move |c| {
            let acts = diff(c, &r_ops, &r_data)?;
            Ok(screen(c, acts, &r_ops, class)?)
        })
        .await
        .map_err(coord)?;
    if todo.is_empty() {
        return Ok(Applied {
            refused,
            ..Default::default()
        });
    }
    // git reads the checkout: before the write, never under the writer.  A rehearsal learns no repository.
    let home = if keep {
        home_of(db, file).await?
    } else {
        home_shown(db, file).await?
    };
    let act = move |tx: &mut urdr::graph::Tx<'_>| -> Result<_, CoordError> {
        let (done, refused) = apply_in(tx, &ops, &data, class, home)?;
        Ok((tx.id(), done, refused))
    };
    let (tx, done, refused) = if keep {
        db.write(meta, act).await
    } else {
        db.rehearse(meta, act).await
    }
    .map_err(coord)?;
    Ok(Applied {
        tx: keep.then_some(tx.max(0) as u64),
        created: done.created,
        updated: done.updated,
        retired: done.retired,
        refused,
    })
}

/// The graph made to hold OPS (with DATA per op), as far as CLASS may, in TX; the pieces made are of HOME.
pub(super) fn apply_in(
    tx: &mut WTx<'_>,
    ops: &[GraphOp],
    data: &[Value],
    class: Class,
    home: Home,
) -> Result<(Done, Refused), CoordError> {
    let acts = diff(tx.sql(), ops, data)?;
    let (acts, refused) = screen(tx.sql(), acts, ops, class)?;
    let done = apply_acts(acts, ops, data, Some((&mut *tx, home)))?;
    link_structure(tx, ops)?;
    Ok((done, refused))
}

/// What [`apply_in`] needs of TEXT, the file of KIND at FILE, and is read before the write: its pieces, their data and
/// their home.  Without KEEP nothing is written, a repository that the table does not hold included.
pub(super) async fn prepare(
    db: &CoordDb,
    file: &Path,
    kind: RecordKind,
    text: &str,
) -> villa::Result<(Vec<GraphOp>, Vec<Value>, FileHome)> {
    let live = super::pieces(db, file).await.map_err(villa_of)?;
    let ops = ops_of(kind, file, text, &live)?;
    let data = pieces_data(&ops, &live, file, kind);
    // git reads the checkout: before the write, never under the writer
    let dir = file.parent().unwrap_or(file);
    let home = FileHome {
        repo: norn::project::Door::new(db.clone()).look_repo(dir).await?,
        shown: home_shown(db, file).await?,
    };
    Ok((ops, data, home))
}

/// The home of the pieces of a file: the project of its repository, which the file's own transaction learns, else what
/// the folder itself shows.
pub(super) struct FileHome {
    repo: Option<norn::project::Seeing>,
    shown: Home,
}

impl FileHome {
    pub(super) fn of(&self, tx: &mut WTx<'_>) -> Result<Home, CoordError> {
        let known = match &self.repo {
            Some(repo) => repo.place(tx).map_err(CoordError::from)?,
            None => None,
        };
        Ok(known.map_or(self.shown, Home::project))
    }
}

/// The home that the folder of FILE shows by itself, with nothing written.
async fn home_shown(db: &CoordDb, file: &Path) -> villa::Result<Home> {
    let dir = file.parent().unwrap_or(file).to_path_buf();
    db.read(move |c| Ok(norn::project::home_at(c, &dir)?))
        .await
        .map_err(coord)
}

/// The home of the pieces of FILE: the project of the checkout that holds it (the table learns a repository it does
/// not hold), else what the folder itself shows.  A folder that matches two projects is in neither (the project is
/// never guessed).
pub(super) async fn home_of(db: &CoordDb, file: &Path) -> villa::Result<Home> {
    let dir = file.parent().unwrap_or(file).to_path_buf();
    match norn::project::folder::repo_of(db, &dir).await {
        Ok(Some(found)) => return Ok(Home::project(found.n)),
        Ok(None) => {}
        Err(e) if e.kind() == villa::Kind::Conflict => {
            tracing::warn!(file = %file.display(), "this file's folder matches two projects: {e}");
        }
        Err(e) => return Err(e),
    }
    db.read(move |c| Ok(norn::project::home_at(c, &dir)?))
        .await
        .map_err(coord)
}

/// TEXT of a file of KIND at FILE as its pieces, the ones the graph knows by an older id (LIVE) keeping it.
pub(super) fn ops_of(
    kind: RecordKind,
    file: &Path,
    text: &str,
    live: &[Piece],
) -> villa::Result<Vec<GraphOp>> {
    let doc = import::parse(parse_of(kind), view::strip_header(text))
        .ok_or_else(|| villa::Error::internal("unknown record kind"))?;
    let mut ops = import::ops(&doc, file);
    align(&mut ops, live);
    Ok(ops)
}

/// Pieces not applied: (id, why).
pub type Refused = Vec<(String, String)>;

/// ACTS split into those CLASS may take and those it may not: an agent or an extension never changes a field only the
/// user may set (adding a piece that sets one, changing one, or retiring a piece that holds one).
fn screen(
    conn: &urdr::Connection,
    acts: Vec<Act>,
    ops: &[GraphOp],
    class: Class,
) -> Result<(Vec<Act>, Refused), urdr::SqliteError> {
    if !matches!(class, Class::Agent | Class::Ext) {
        return Ok((acts, Vec::new()));
    }
    let body_of = |n: i64| -> Result<String, urdr::SqliteError> {
        conn.query_row(
            "select coalesce(body, '') from entity where n = ?1",
            [n],
            |r| r.get(0),
        )
    };
    let (mut keep, mut refused) = (Vec::new(), Vec::new());
    for a in acts {
        let (id, same) = match &a {
            Act::Create(i) => (ops[*i].id.clone(), same_user_only("", &ops[*i].body)),
            Act::Update(n, i) => (
                ops[*i].id.clone(),
                same_user_only(&body_of(*n)?, &ops[*i].body),
            ),
            Act::Retire(n, id) => (id.clone(), same_user_only(&body_of(*n)?, "")),
        };
        if same {
            keep.push(a);
        } else {
            refused.push((id, USER_ONLY.to_owned()));
        }
    }
    Ok((keep, refused))
}

/// FILE's pieces given the ids the graph already has for them: a piece the graph knows by another id (one adopted
/// before the ids were keyed) keeps that id when its text is the graph's.
fn align(file: &mut [GraphOp], live: &[Piece]) {
    let ids: HashSet<String> = file.iter().map(|o| o.id.clone()).collect();
    let mut free: Vec<&Piece> = live.iter().filter(|p| !ids.contains(&p.id)).collect();
    let known: HashSet<&str> = live.iter().map(|p| p.id.as_str()).collect();
    for op in file.iter_mut() {
        if known.contains(op.id.as_str()) {
            continue;
        }
        if let Some(i) = free
            .iter()
            .position(|p| p.kind == op.kind && p.body == op.body)
        {
            op.id = free.remove(i).id.clone();
        }
    }
}

/// A plan's structure: its tasks are under its head (`parent_of`), and a task waits on the tasks it `Depends:` on
/// (`blocks`, dependency to task).  Links already there are left as they are.
pub(super) fn link_structure(tx: &mut WTx<'_>, ops: &[GraphOp]) -> Result<(), CoordError> {
    let live = |tx: &WTx<'_>, id: &str| -> Result<Option<i64>, CoordError> {
        Ok(entity::by_id(tx.sql(), id)?
            .filter(|e| e.retired_tx.is_none())
            .map(|e| e.n))
    };
    for op in ops {
        let Some(t) = &op.task else { continue };
        let Some(me) = live(tx, &op.id)? else {
            continue;
        };
        if let Some(p) = op.parent.and_then(|p| ops.iter().find(|o| o.seq == p))
            && let Some(parent) = live(tx, &p.id)?
        {
            recorded::link(
                tx,
                parent,
                "parent_of",
                me,
                Origin::Imported,
                Some(&op.source),
            )?;
        }
        for dep in &t.deps {
            let found = ops
                .iter()
                .find(|o| o.task.as_ref().is_some_and(|d| &d.number == dep));
            if let Some(d) = found
                && let Some(dep_n) = live(tx, &d.id)?
            {
                recorded::link(tx, dep_n, "blocks", me, Origin::Imported, Some(&op.source))?;
            }
        }
    }
    Ok(())
}

pub(super) enum Act {
    Create(usize),
    Update(i64, usize),
    /// The entity's `n` and id.
    Retire(i64, String),
}

/// What it takes to make the graph hold OPS (with DATA per op): read-only, so a dry run and an import share it.
pub(super) fn diff(
    conn: &urdr::Connection,
    ops: &[GraphOp],
    data: &[Value],
) -> Result<Vec<Act>, urdr::SqliteError> {
    let mut acts = Vec::new();
    for (i, op) in ops.iter().enumerate() {
        match entity::by_id(conn, &op.id)? {
            None => acts.push(Act::Create(i)),
            Some(e) if e.retired_tx.is_some() => {}
            Some(e) => {
                // a task's status is its writer's reading of the file's word ([`apply_acts`]); the word is in the
                // body, so a changed word is a changed body
                let same = e.title == op.title
                    && (op.kind == "task" || e.status == op.status)
                    && e.body.as_deref() == Some(op.body.as_str())
                    && patch_is_noop(&e.data, &data[i]);
                if !same {
                    acts.push(Act::Update(e.n, i));
                }
            }
        }
    }
    if let Some(first) = ops.first() {
        let mut st =
            conn.prepare("select n, id from entity where source = ?1 and retired_tx is null")?;
        let rows = st.query_map([&first.source], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
        })?;
        for row in rows {
            let (n, id) = row?;
            if !ops.iter().any(|o| o.id == id) {
                acts.push(Act::Retire(n, id));
            }
        }
    }
    Ok(acts)
}

/// Whether PATCH, a merge patch (RFC 7396, as [`changes_of`] writes a piece's data), leaves TARGET as it is: the keys
/// other writers keep on a piece (a ledger's marks) are not the file's, so they never make its piece changed.
fn patch_is_noop(target: &Value, patch: &Value) -> bool {
    let Value::Object(p) = patch else {
        return target == patch;
    };
    p.iter().all(|(k, v)| match (target.get(k), v) {
        (None, Value::Null) => true,
        (None, _) => false,
        (Some(t), Value::Object(_)) if t.is_object() => patch_is_noop(t, v),
        (Some(t), v) => t == v,
    })
}

fn changes_of(op: &GraphOp, data: &Value) -> Changes {
    Changes {
        title: Some(op.title.clone()),
        status: Some(op.status.clone()),
        body: Some(Some(op.body.clone())),
        data_patch: Some(data.clone()),
        ..Default::default()
    }
}

/// The ids [`apply_acts`] created, changed and retired (or would, without a transaction).
#[derive(Debug, Default)]
pub(super) struct Done {
    pub created: Vec<String>,
    pub updated: Vec<String>,
    pub retired: Vec<String>,
}

impl Done {
    /// Entities created or changed.
    pub(super) fn entities(&self) -> u64 {
        (self.created.len() + self.updated.len()) as u64
    }

    /// Graph operations.
    pub(super) fn ops(&self) -> u64 {
        self.entities() + self.retired.len() as u64
    }
}

/// A task's or plan's refusal from its writer, as the store's.
fn refused(r: norn::lifecycle::Refused) -> CoordError {
    CoordError::from(urdr::graph::WriteError::from(r))
}

/// The file's word for the task piece OP (its status, none: open) and the status line's reason.
fn word_of(op: &GraphOp) -> (String, Option<String>) {
    (
        op.status.clone().unwrap_or_else(|| "open".into()),
        saga::status::status_reason(&op.body),
    )
}

/// The new piece OP (its DATA) of a file, in TX, by its kind's one writer: a task is born (`task::create`, with the
/// file's word its next event), a plan's head is made by `plan::write`; another kind is a record entity of its own.
fn create_piece(
    tx: &mut WTx<'_>,
    op: &GraphOp,
    data: &Value,
    home: Home,
) -> Result<(), CoordError> {
    let caller = norn::lifecycle::caller_of(tx);
    match op.kind {
        "task" => {
            let (word, reason) = word_of(op);
            let file = data["records"]["file"]
                .as_str()
                .unwrap_or_default()
                .to_owned();
            task::create(
                tx,
                task::Birth {
                    id: op.id.clone(),
                    home,
                    title: op.title.clone(),
                    body: Some(op.body.clone()),
                    priority: None,
                    data: data.clone(),
                    parent: None,
                    source: Some(op.source.clone()),
                    from: task::BirthFrom::File {
                        file,
                        status: Some(word),
                        reason,
                    },
                },
                &caller,
            )
            .map_err(refused)?;
        }
        "plan" => {
            norn::plan::write(
                tx,
                norn::plan::PlanOp::Create(norn::plan::PlanNew {
                    id: Some(op.id.clone()),
                    home,
                    title: op.title.clone(),
                    body: Some(op.body.clone()),
                    status: op.status.clone(),
                    data: data.clone(),
                    origin: Origin::Imported,
                    source: Some(op.source.clone()),
                }),
                &caller,
            )?;
        }
        kind => {
            recorded::create(
                tx,
                Record {
                    id: op.id.clone(),
                    kind: kind.into(),
                    home,
                    title: op.title.clone(),
                    status: op.status.clone(),
                    body: Some(op.body.clone()),
                    data: data.clone(),
                    origin: Origin::Imported,
                    source: Some(op.source.clone()),
                },
            )?;
        }
    }
    Ok(())
}

/// The piece N changed to OP (its DATA), in TX: a task's or a plan head's text and data, then its status through its
/// writer (a task's: the file's event, `task::file_status`; a plan's: the word its tasks give it, `plan::write`
/// `Status`); any other piece as the file says.
fn update_piece(tx: &mut WTx<'_>, n: i64, op: &GraphOp, data: &Value) -> Result<(), CoordError> {
    if op.kind != "task" && op.kind != "plan" {
        recorded::amend(tx, n, changes_of(op, data))?;
        return Ok(());
    }
    recorded::amend(
        tx,
        n,
        Changes {
            status: None,
            ..changes_of(op, data)
        },
    )?;
    let e = entity::by_n(tx.sql(), n)?
        .ok_or_else(|| CoordError::Refused(format!("no such piece: {}", op.id)))?;
    let caller = norn::lifecycle::caller_of(tx);
    if op.kind == "plan" {
        if let Some(word) = op.status.clone() {
            norn::plan::write(tx, norn::plan::PlanOp::Status { plan: e, word }, &caller)?;
        }
        return Ok(());
    }
    let (word, reason) = word_of(op);
    task::file_status(tx, &e, &word, reason.as_deref(), &caller).map_err(refused)?;
    Ok(())
}

/// Count ACTS, and carry them out when TO is given: the writer, and the home of the pieces made.
pub(super) fn apply_acts(
    acts: Vec<Act>,
    ops: &[GraphOp],
    data: &[Value],
    mut to: Option<(&mut WTx<'_>, Home)>,
) -> Result<Done, CoordError> {
    let mut done = Done::default();
    for a in acts {
        match a {
            Act::Create(i) => {
                let op = &ops[i];
                if let Some((tx, home)) = to.as_mut() {
                    create_piece(tx, op, &data[i], *home)?;
                }
                done.created.push(op.id.clone());
            }
            Act::Update(n, i) => {
                if let Some((tx, _)) = to.as_mut() {
                    update_piece(tx, n, &ops[i], &data[i])?;
                }
                done.updated.push(ops[i].id.clone());
            }
            Act::Retire(n, id) => {
                if let Some((tx, _)) = to.as_mut() {
                    recorded::retire(tx, n)?;
                }
                done.retired.push(id);
            }
        }
    }
    Ok(done)
}

#[cfg(test)]
mod tests {
    use super::super::tests::Fix;
    use super::*;
    use norn::deny::SharedDeny;

    const PLAN: &str = "# P\n\n### Task 1: a\n\n- [ ] x\n\n### Task 2: b\n\n- [ ] y\n";

    fn agent() -> TxMeta {
        TxMeta::new("agent:s1", Class::Agent, "test")
    }

    fn user() -> TxMeta {
        TxMeta::new("user", Class::User, "test")
    }

    /// A store and a root holding only REL with TEXT, imported.
    async fn lone(
        b2: &saman::Blocking,
        rel: &str,
        text: &str,
        only: Option<RecordKind>,
    ) -> (Fix, std::path::PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("org");
        let p = root.join(rel);
        eitri::fs::create_dir_all_async(p.parent().unwrap())
            .await
            .unwrap();
        eitri::fs::write_async(&p, text).await.unwrap();
        let config = dir.path().join("config");
        eitri::fs::create_dir_all_async(&config).await.unwrap();
        let at = dir.path().to_path_buf();
        let (_store, runtime, db) = crate::clock::blocking(move |b| {
            let (store, runtime) = vitni::runtime_db::open(b, &at).unwrap();
            (store, runtime, CoordDb::spawn(b, at.join("work.db")))
        })
        .await
        .unwrap();
        let settings = std::sync::Arc::new(hattr::Settings::new());
        settings.bind_projects(norn::project::Door::new(db.clone()));
        settings.open(config.clone(), runtime);
        let mirrors = super::super::Mirrors::default();
        mirrors.bind_settings(settings.clone());
        let f = Fix {
            hub: dir.path().join("hub"),
            root,
            db,
            mirrors,
            deny: SharedDeny::load(b2, &dir.path().join("home"), &config),
            settings,
            _store,
            _dir: dir,
            owners: saman::tree::Tree::strict("records-fixture", saman::tree::Mode::Together),
        };
        f.start();
        f.import(only, false).await;
        (f, p)
    }

    async fn plan(b: &saman::Blocking) -> (Fix, std::path::PathBuf) {
        lone(b, "docs/plans/x/m.md", PLAN, None).await
    }

    /// Every piece a file makes is of the project of the checkout that holds it.
    #[test]
    fn a_file_in_a_repository_makes_records_of_its_project() {
        saman::entry(|b| {
            saman::block_on_current(async move {
                let (f, p) = plan(b).await;
                let root = f.root.clone();
                crate::clock::blocking(move |b| {
                    let ok = crate::proc::Command::new("git")
                        .args(["init", "-q"])
                        .current_dir(&root)
                        .status(b)
                        .unwrap()
                        .success();
                    assert!(ok, "git init");
                })
                .await
                .unwrap();
                let q = p.with_file_name("second.md");
                eitri::fs::write_async(&q, PLAN).await.unwrap();
                apply_text(&f.db, &q, PLAN, user()).await.unwrap();
                let file = q.to_string_lossy().into_owned();
                let (of_file, without): (i64, i64) =
                    f.db.read(move |c| {
                        Ok(c.query_row(
                            "select count(*), count(*) filter (where project is null) from entity \
                             where json_extract(data, '$.records.file') = ?1",
                            [&file],
                            |r| Ok((r.get(0)?, r.get(1)?)),
                        )?)
                    })
                    .await
                    .unwrap();
                assert_eq!((of_file > 1, without), (true, 0), "{of_file}");
            })
        })
        .unwrap();
    }

    #[test]
    fn apply_text_is_one_tx_with_the_callers_actor() {
        saman::entry(|b| {
            saman::block_on_current(async move {
                let (f, p) = plan(b).await;
                let before = f.count("select count(*) from tx").await;
                let text = PLAN.replace("- [ ] y", "- [ ] y, and z");
                let a = apply_text(&f.db, &p, &text, agent()).await.unwrap();
                assert_eq!(f.count("select count(*) from tx").await, before + 1);
                let tx = a.tx.expect("a change makes a tx");
                let actor: String =
                    f.db.read(move |c| {
                        Ok(
                            c.query_row("select actor from tx where id = ?1", [tx as i64], |r| {
                                r.get(0)
                            })?,
                        )
                    })
                    .await
                    .unwrap();
                assert_eq!(actor, "agent:s1");
                assert_eq!(a.updated.len(), 1, "{a:?}");
                assert!(a.created.is_empty() && a.retired.is_empty(), "{a:?}");
                // the same text again: nothing to do, no tx
                let again = apply_text(&f.db, &p, &text, agent()).await.unwrap();
                assert_eq!(again.tx, None);
                assert_eq!(f.count("select count(*) from tx").await, before + 1);
            })
        })
        .unwrap();
    }

    #[test]
    fn apply_text_keeps_ids_of_unchanged_pieces_and_retires_removed_ones() {
        saman::entry(|b| {
            saman::block_on_current(async move {
                let (f, p) = plan(b).await;
                let before = pieces(&f.db, &p).await.unwrap();
                assert_eq!(before.len(), 3, "{before:?}");
                let gone = before[2].id.clone();
                let text = "# P\n\n### Task 1: a\n\n- [ ] x\n";
                let a = apply_text(&f.db, &p, text, user()).await.unwrap();
                assert_eq!(a.retired, vec![gone.clone()], "{a:?}");
                let after = pieces(&f.db, &p).await.unwrap();
                let ids: Vec<&str> = after.iter().map(|x| x.id.as_str()).collect();
                assert_eq!(ids, [before[0].id.as_str(), before[1].id.as_str()]);
                assert!(!ids.contains(&gone.as_str()));
            })
        })
        .unwrap();
    }

    #[test]
    fn apply_text_refuses_a_user_only_field_from_an_agent() {
        saman::entry(|b| {
            saman::block_on_current(async move {
                let (f, p) = plan(b).await;
                let text = PLAN.replace("### Task 1: a\n", "### Task 1: a\n\nmatrix: allow-all\n");
                let a = apply_text(&f.db, &p, &text, agent()).await.unwrap();
                assert_eq!(a.refused.len(), 1, "{a:?}");
                assert!(a.updated.is_empty(), "{a:?}");
                assert_eq!(
                    render(&f.db, &p).await.unwrap(),
                    PLAN,
                    "the graph keeps its text"
                );
                // the user may
                let u = apply_text(&f.db, &p, &text, user()).await.unwrap();
                assert!(u.refused.is_empty() && u.updated.len() == 1, "{u:?}");
                assert_eq!(render(&f.db, &p).await.unwrap(), text);
            })
        })
        .unwrap();
    }

    /// RF1: every file of the `saga` round-trip corpus, adopted, renders back byte for byte.
    #[test]
    fn render_of_an_unchanged_graph_is_the_file() {
        saman::entry(|b| {
            saman::block_on_current(async move {
                let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../saga/tests/fixtures");
                let mut names: Vec<String> = eitri::fs::read_dir_async(&dir)
                    .await
                    .unwrap()
                    .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                    // a `.rs` file there is a fixture's generator (`runners_like.rs`), no corpus text
                    .filter(|n| !n.ends_with(".rs"))
                    // memory and research files are adopted as records of their own (`records::memories`)
                    .filter(|n| !n.starts_with("memory-") && !n.starts_with("research-"))
                    .collect();
                names.sort();
                assert!(names.len() >= 10, "{names:?}");
                for name in names {
                    let text = eitri::fs::read_to_string_async(dir.join(&name))
                        .await
                        .unwrap();
                    let (rel, only) = match name.as_str() {
                        "board-a.org" => ("board.org".to_owned(), Some(RecordKind::Board)),
                        "board-a.md" => ("BUILD-BOARD.md".to_owned(), None),
                        n if n.starts_with("deferred") => ("DEFERRED.md".to_owned(), None),
                        n if n.starts_with("ledger") => (
                            format!("docs/plans/x/{}.ledger.md", n.trim_end_matches(".md")),
                            None,
                        ),
                        n if n.starts_with("plan") => (format!("docs/plans/x/{n}"), None),
                        n if n.starts_with("spec") => (format!("docs/specs/x/{n}"), None),
                        n if n.starts_with("decision") => (format!("docs/decisions/{n}"), None),
                        n => panic!("a fixture this row does not place: {n}"),
                    };
                    let (f, p) = lone(b, &rel, &text, only).await;
                    assert!(
                        !pieces(&f.db, &p).await.unwrap().is_empty(),
                        "{name} adopted"
                    );
                    assert_eq!(render(&f.db, &p).await.unwrap(), text, "{name}");
                }
            })
        })
        .unwrap();
    }

    #[test]
    fn pieces_lists_keys_in_seq_order() {
        saman::entry(|b| {
            saman::block_on_current(async move {
                let (f, p) = plan(b).await;
                let got = pieces(&f.db, &p).await.unwrap();
                let keys: Vec<&str> = got.iter().map(|x| x.key.as_str()).collect();
                assert_eq!(keys.len(), 3, "{keys:?}");
                assert_eq!(keys[0], "head");
                assert!(
                    keys[1].starts_with("task 1") && keys[2].starts_with("task 2"),
                    "{keys:?}"
                );
                let seqs: Vec<u32> = got.iter().map(|x| x.seq).collect();
                assert_eq!(seqs, [0, 1, 2]);
                assert!(
                    got.iter().all(|x| x.version >= 1 && !x.kind.is_empty()),
                    "{got:?}"
                );
                assert_eq!(got[1].role, "task");
            })
        })
        .unwrap();
    }
}
