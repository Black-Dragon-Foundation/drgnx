//! A stream's life as one state type and one writer: [`transition`] is the only code that changes `streams`, `seals`,
//! `causes`, `journal_pos`, `quarantine`, `doc_index`, `writer_top`, `seq_folded`, `stream_setting`, `stream_worktree` and `reverts`, in the transaction the caller
//! gives it. It bumps
//! the store's version and writes the effects to the outbox in that same transaction.

use serde_json::{Value, json};
use skra::{
    BadRecord, BadWhy, DocId, EventId, JournalPos, Seal, StreamId, TaskId, Version, WriterId,
};
use std::ffi::OsString;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::PathBuf;
use urdr::outbox::Delivery;
use urdr::{Connection, Transaction};

use crate::anchor_rows::OnDisk;
use crate::db;
use crate::revert::{RevertCmd, RevertEvent, RevertState, read_row, revert_next, state_to_json};
use crate::types::RepoBranch;
use crate::types::{Cause, CloseWhy, Stream, StreamState, WorktreeState, WtEvent};

/// The store's name in the outbox, the version counter and the request table.
pub(crate) const STORE: &str = straumr::STREAMS;

/// What a take wrote to the segment, for the transaction that makes it count.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TakeWrite {
    /// The versions of documents whose text is on disk, written with the batch.
    pub disk: Vec<(DocId, OnDisk)>,
    /// The seal of the batch (`count` events from `first`); none when the batch had no new event.
    pub seal: Option<Seal>,
    pub cause: Cause,
    /// The journal this batch was read from, and how far.
    pub journal: Option<(String, DocId, JournalPos)>,
    /// For each document the batch changed: the events added, and where its first one is in the segment.
    pub docs: Vec<(DocId, u32, u32, u64)>,
    /// For each writer of the batch, the number above its highest one: the writer's top for the whole store.
    pub tops: Vec<(WriterId, u64)>,
    /// The editor writers that this batch of a journal brought first: a row each, in this transaction.
    pub editors: Vec<WriterId>,
    /// The segment number and the length the stream's log has after the batch: what a restart keeps.
    pub committed: (u32, u64),
    /// Notices the batch causes: `(dedup key, text)`.
    pub notices: Vec<(String, String)>,
    /// The records of the journal (`journal`'s root and document) that the read skipped: a row each, in this transaction.
    pub quarantined: Vec<BadRecord>,
}

/// A skipped record's reason, as the `quarantine` table holds it: the word of `why`, and in the `event` column the whole
/// event of a reason that has one (as a journal record holds it), or the payload of a record that does not decode.
pub(crate) fn why_text(why: &BadWhy) -> (String, Option<Vec<u8>>) {
    let kept = |word: &str, event: &skra::Event| {
        let mut out = Vec::new();
        skra::encode(&skra::Record::Event(event.clone()), &mut out);
        (format!("{word}:{}", id_str(&event.id)), Some(out))
    };
    match why {
        BadWhy::Undecodable { why, bytes } => (
            format!("undecodable:{why}"),
            (!bytes.is_empty()).then(|| bytes.clone()),
        ),
        BadWhy::MissingParent { parent, event } => (
            format!("missing-parent:{}", id_str(parent)),
            event.as_ref().and_then(|e| kept("", e).1),
        ),
        BadWhy::Clash { event } => kept("clash", event),
        BadWhy::Unanchored { event } => kept("unanchored", event),
        BadWhy::Diverged => (DIVERGED.to_owned(), None),
        BadWhy::Private { why } => (format!("private:{why}"), None),
    }
}

/// The `why` of a quarantine row that says a document's text is not known ([`skra::BadWhy::Diverged`]).
pub(crate) const DIVERGED: &str = "diverged:";

/// The reason that [`why_text`] wrote.
pub(crate) fn parse_why(s: &str, event: Option<&[u8]>) -> Option<BadWhy> {
    let kept = || match skra::decode(event?).ok()? {
        skra::Record::Event(ev) => Some(ev),
        _ => None,
    };
    match s.split_once(':')? {
        ("undecodable", m) => Some(BadWhy::Undecodable {
            why: m.to_owned(),
            bytes: event.unwrap_or_default().to_vec(),
        }),
        ("missing-parent", id) => parse_id(id).map(|parent| BadWhy::MissingParent {
            parent,
            event: kept(),
        }),
        ("diverged", _) => Some(BadWhy::Diverged),
        ("private", why) => Some(BadWhy::Private {
            why: why.to_owned(),
        }),
        ("clash", _) => kept().map(|event| BadWhy::Clash { event }),
        ("unanchored", _) => kept().map(|event| BadWhy::Unanchored { event }),
        _ => None,
    }
}

/// Puts `event` in the place of the text of one row of the quarantine, in the order (root, document, segment, offset);
/// none leaves the row with its reason alone.
pub(crate) fn mask_quarantined(
    c: &Connection,
    row: (&str, DocId, u32, i64),
    event: Option<Vec<u8>>,
) -> villa::Result<()> {
    let (root, doc, segment, offset) = row;
    c.execute(
        "update quarantine set event = ?5 where root = ?1 and doc = ?2 and segment = ?3 and offset = ?4",
        (root, doc.0 as i64, segment, offset, event),
    )
    .map_err(db)?;
    Ok(())
}

/// What compaction or redaction rewrote: the stream's new seals, sequence floors and index.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RewriteWrite {
    pub seals: Vec<Seal>,
    /// The numbers folded away: `(writer, first, last)`, both ends included, with no number between them that was not.
    pub folded: Vec<(WriterId, u64, u64)>,
    pub docs: Vec<(DocId, u32, u32, u64)>,
    pub committed: (u32, u64),
}

/// A command to a stream.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StreamEvent {
    /// A new stream `s`, a task's fork of `parent` at `base`.
    Fork {
        parent: StreamId,
        task: TaskId,
        base: Version,
    },
    /// A new stream `s` for a git branch.
    Trunk {
        branch: RepoBranch,
    },
    /// A batch of events was written to the stream's log.
    Take(TakeWrite),
    /// The events `from` had that `s` had not were written to `s`'s log; `from` is merged at `at`.
    Merge {
        from: StreamId,
        at: Version,
        take: TakeWrite,
    },
    /// A conflict was answered (the batch holds the `Resolve` event and what it took back).
    Resolve {
        conflict: EventId,
        take: TakeWrite,
    },
    Close(CloseWhy),
    /// The store started: the effects that ended `lost` are noticed.
    Restart {
        lost: Vec<(String, String)>,
    },
    /// The log was rewritten (compaction, redaction).
    Rewrite(RewriteWrite),
    /// An annotation of the hub (a redaction's record) was written to the stream's log; a stream that is not open takes it.
    Annotate(TakeWrite),
    /// The hub tells the user `text`, once for each `key` while the notice is pending.
    Notice {
        key: String,
        text: String,
    },
    /// Setting `key` of the stream is `value_json` (a JSON text).
    SetSetting {
        key: String,
        value_json: String,
    },
    /// The stream's worktree on disk changed ([`crate::WorktreeState`]).
    Worktree(WtEvent),
    /// A revert of the stream was planned, or something happened to one ([`crate::RevertState`]).
    Revert(RevertCmd),
    /// A session's overlay was made, or something happened to one ([`crate::OverlayState`]).
    Overlay(crate::overlay::OverlayCmd),
}

/// What a transition asks the outside to do, after its commit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Effect {
    /// Write the stream's files (at least once).
    Materialise { stream: StreamId },
    /// Tell the user (at least once; one row for each key at a time).
    Notice { key: String, text: String },
    /// Push the stream's branch to its git mirror (at most once; an unacknowledged one is lost at a restart).
    PushMirror { stream: StreamId },
}

impl Effect {
    fn row(&self) -> (&'static str, String, Delivery) {
        match self {
            Effect::Materialise { stream } => (
                "materialise",
                json!({ "stream": stream.0 }).to_string(),
                Delivery::AtLeastOnce,
            ),
            Effect::Notice { key, text } => (
                "notice",
                json!({ "key": key, "text": text }).to_string(),
                Delivery::AtLeastOnce,
            ),
            Effect::PushMirror { stream } => (
                "push_mirror",
                json!({ "stream": stream.0 }).to_string(),
                Delivery::AtMostOnce,
            ),
        }
    }

    /// The part of the payload that makes two effects the same while one is pending.
    fn needle(&self) -> String {
        match self {
            Effect::Notice { key, .. } => format!("\"key\":{},", json!(key)),
            other => other.row().1,
        }
    }
}

fn now_ms() -> u64 {
    stund::wall()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

/// An event's id on the wire: its writer's 32 hex digits, a colon, and its number.
pub fn id_str(id: &EventId) -> String {
    let mut s = String::with_capacity(40);
    for b in id.writer.0 {
        s.push_str(&format!("{b:02x}"));
    }
    s.push(':');
    s.push_str(&id.seq.to_string());
    s
}

/// The event that [`id_str`] names.
pub fn parse_id(s: &str) -> Option<EventId> {
    let (w, seq) = s.split_once(':')?;
    if w.len() != 32 {
        return None;
    }
    let mut writer = [0u8; 16];
    for (i, b) in writer.iter_mut().enumerate() {
        *b = u8::from_str_radix(w.get(2 * i..2 * i + 2)?, 16).ok()?;
    }
    Some(EventId {
        writer: WriterId(writer),
        seq: seq.parse().ok()?,
    })
}

pub(crate) fn version_json(v: &Version) -> Value {
    Value::Array(v.0.iter().map(|i| Value::String(id_str(i))).collect())
}

pub(crate) fn parse_version(v: &Value) -> Option<Version> {
    let ids: Option<Vec<EventId>> = v
        .as_array()?
        .iter()
        .map(|x| parse_id(x.as_str()?))
        .collect();
    Some(Version::of(ids?))
}

pub(crate) fn state_json(st: &StreamState) -> String {
    match st {
        StreamState::Open { base } => json!({ "s": "open", "base": version_json(base) }),
        StreamState::Merged { into, at } => {
            json!({ "s": "merged", "into": into.0, "at": version_json(at) })
        }
        StreamState::Closed { why } => json!({ "s": "closed", "why": why.word() }),
    }
    .to_string()
}

pub(crate) fn parse_state(s: &str) -> villa::Result<StreamState> {
    let bad =
        || villa::Error::invalid("a stream's state in streams.db is not one this reader knows");
    let v: Value = serde_json::from_str(s).map_err(|_| bad())?;
    match v.get("s").and_then(Value::as_str) {
        Some("open") => Ok(StreamState::Open {
            base: v.get("base").and_then(parse_version).ok_or_else(bad)?,
        }),
        Some("merged") => Ok(StreamState::Merged {
            into: StreamId(v.get("into").and_then(Value::as_u64).ok_or_else(bad)?),
            at: v.get("at").and_then(parse_version).ok_or_else(bad)?,
        }),
        Some("closed") => Ok(StreamState::Closed {
            why: v
                .get("why")
                .and_then(Value::as_str)
                .and_then(CloseWhy::of)
                .ok_or_else(bad)?,
        }),
        _ => Err(bad()),
    }
}

/// A stream's row.
pub(crate) fn read_stream(c: &Connection, id: StreamId) -> villa::Result<Option<Stream>> {
    let mut st = c
        .prepare("select task, parent, branch, state_json, repo from streams where id = ?1")
        .map_err(db)?;
    let mut rows = st.query([id.0 as i64]).map_err(db)?;
    let Some(r) = rows.next().map_err(db)? else {
        return Ok(None);
    };
    let task: Option<i64> = r.get(0).map_err(db)?;
    let parent: Option<i64> = r.get(1).map_err(db)?;
    let state: String = r.get(3).map_err(db)?;
    Ok(Some(Stream {
        id,
        task: task.map(|t| TaskId(t as u64)),
        parent: parent.map(|p| StreamId(p as u64)),
        branch: r.get(2).map_err(db)?,
        repo: r
            .get::<_, Option<Vec<u8>>>(4)
            .map_err(db)?
            .map(|p| PathBuf::from(OsString::from_vec(p))),
        state: parse_state(&state)?,
    }))
}

/// The parent's version a fork was made at (empty for a trunk).
pub(crate) fn read_base(c: &Connection, id: StreamId) -> villa::Result<Version> {
    let text: String = c
        .query_row(
            "select base_version from streams where id = ?1",
            [id.0 as i64],
            |r| r.get(0),
        )
        .map_err(db)?;
    serde_json::from_str::<Value>(&text)
        .ok()
        .and_then(|v| parse_version(&v))
        .ok_or_else(|| villa::Error::invalid("a stream's base version in streams.db does not read"))
}

pub(crate) fn state_of(c: &Connection, id: StreamId) -> villa::Result<StreamState> {
    read_stream(c, id)?
        .map(|s| s.state)
        .ok_or_else(|| villa::Error::not_found(format!("there is no stream {}", id.0)))
}

fn require_open(c: &Connection, id: StreamId) -> villa::Result<StreamState> {
    let st = state_of(c, id)?;
    if matches!(st, StreamState::Open { .. }) {
        Ok(st)
    } else {
        Err(villa::Error::conflict(format!(
            "stream {} is merged or closed: it takes no edit",
            id.0
        )))
    }
}

fn write_take(tx: &Transaction<'_>, s: StreamId, tw: &TakeWrite) -> villa::Result<()> {
    let sid = s.0 as i64;
    for (doc, row) in &tw.disk {
        tx.execute(
            "insert into on_disk(stream, doc, n, hash, version) values (?1, ?2, \
             (select coalesce(max(n), 0) + 1 from on_disk where stream = ?1 and doc = ?2), ?3, ?4)",
            (
                sid,
                doc.0 as i64,
                row.hash,
                version_json(&row.version).to_string(),
            ),
        )
        .map_err(db)?;
    }
    for w in &tw.editors {
        crate::writers::register_editor(tx, *w)?;
    }
    for (w, next) in &tw.tops {
        tx.execute(
            "insert into writer_top(writer, next) values (?1, ?2) \
             on conflict(writer) do update set next = max(next, excluded.next)",
            (&w.0[..], *next as i64),
        )
        .map_err(db)?;
    }
    if let Some(seal) = &tw.seal {
        tx.execute(
            "insert into seals(stream, first_writer, first_seq, count, hash, sig) values (?1, ?2, ?3, ?4, ?5, ?6)",
            (
                sid,
                &seal.first.writer.0[..],
                seal.first.seq as i64,
                seal.count,
                &seal.hash[..],
                &seal.sig[..],
            ),
        )
        .map_err(db)?;
        tx.execute(
            "insert into causes(stream, first_writer, first_seq, count, cause_json) values (?1, ?2, ?3, ?4, ?5)",
            (
                sid,
                &seal.first.writer.0[..],
                seal.first.seq as i64,
                seal.count,
                serde_json::to_string(&tw.cause).map_err(|e| {
                    villa::Error::internal("a cause does not serialise").with_source(e)
                })?,
            ),
        )
        .map_err(db)?;
    }
    if let Some((root, doc, pos)) = &tw.journal {
        tx.execute(
            "insert or replace into journal_pos(root, doc, segment, offset) values (?1, ?2, ?3, ?4)",
            (root, doc.0 as i64, pos.segment, pos.offset as i64),
        )
        .map_err(db)?;
        // a record the read skipped: kept with the position that moves past it (a repeat of the take writes the same row)
        if tw.quarantined.iter().any(|b| b.why == BadWhy::Diverged) {
            tx.execute(
                "insert or replace into unknown(root, doc, why) values (?1, ?2, ?3)",
                (root, doc.0 as i64, crate::read::CHANGED_OUTSIDE),
            )
            .map_err(db)?;
        }
        for bad in &tw.quarantined {
            let (why, event) = why_text(&bad.why);
            tx.execute(
                "insert or ignore into quarantine(root, doc, segment, offset, why, at, event) \
                 values (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                (
                    root,
                    doc.0 as i64,
                    bad.segment,
                    bad.offset as i64,
                    why,
                    now_ms() as i64,
                    event,
                ),
            )
            .map_err(db)?;
        }
    }
    for (doc, n, seg, off) in &tw.docs {
        tx.execute(
            "insert into doc_index(stream, doc, count, segment, offset) values (?1, ?2, ?3, ?4, ?5) \
             on conflict(stream, doc) do update set count = count + excluded.count",
            (sid, doc.0 as i64, n, seg, *off as i64),
        )
        .map_err(db)?;
    }
    set_committed(tx, s, tw.committed)
}

fn set_committed(tx: &Transaction<'_>, s: StreamId, committed: (u32, u64)) -> villa::Result<()> {
    tx.execute(
        "update streams set seg_num = ?2, seg_len = ?3 where id = ?1",
        (s.0 as i64, committed.0, committed.1 as i64),
    )
    .map_err(db)?;
    Ok(())
}

pub(crate) fn set_state(tx: &Transaction<'_>, s: StreamId, st: &StreamState) -> villa::Result<()> {
    tx.execute(
        "update streams set state_json = ?2 where id = ?1",
        (s.0 as i64, state_json(st)),
    )
    .map_err(db)?;
    Ok(())
}

fn is_trunk(c: &Connection, s: StreamId) -> villa::Result<bool> {
    Ok(read_stream(c, s)?.is_some_and(|x| x.branch.is_some()))
}

/// Applies `ev` to stream `s` in the transaction `tx`: the new state and the effects, written to the outbox in the same
/// transaction. A command that was made before (the same non-empty `(actor, req)`) gives its first outcome and changes
/// nothing.
pub fn transition(
    tx: &Transaction<'_>,
    s: StreamId,
    ev: &StreamEvent,
    actor: &str,
    req: &str,
) -> villa::Result<(StreamState, Vec<Effect>)> {
    if !req.is_empty()
        && let Some(body) = urdr::req::seen(tx, STORE, actor, req).map_err(db)?
    {
        return Ok((parse_state(&body)?, Vec::new()));
    }
    let mut effects: Vec<Effect> = Vec::new();
    let state = match ev {
        StreamEvent::Fork { parent, task, base } => {
            require_open(tx, *parent)?;
            let st = StreamState::Open { base: base.clone() };
            tx.execute(
                "insert into streams(id, task, parent, base_version, state_json) values (?1, ?2, ?3, ?4, ?5)",
                (
                    s.0 as i64,
                    task.0 as i64,
                    parent.0 as i64,
                    version_json(base).to_string(),
                    state_json(&st),
                ),
            )
            .map_err(db)?;
            // a fork starts with its parent's settings, in the same transaction
            tx.execute(
                "insert into stream_setting(stream, key, value_json) \
                 select ?1, key, value_json from stream_setting where stream = ?2",
                (s.0 as i64, parent.0 as i64),
            )
            .map_err(db)?;
            effects.push(Effect::Materialise { stream: s });
            st
        }
        StreamEvent::Trunk { branch } => {
            let st = StreamState::Open {
                base: Version::default(),
            };
            tx.execute(
                "insert into streams(id, branch, repo, state_json) values (?1, ?2, ?3, ?4)",
                (
                    s.0 as i64,
                    &branch.name,
                    branch.repo.as_os_str().as_bytes(),
                    state_json(&st),
                ),
            )
            .map_err(db)?;
            effects.push(Effect::Materialise { stream: s });
            st
        }
        StreamEvent::Take(tw) => {
            let st = require_open(tx, s)?;
            write_take(tx, s, tw)?;
            if tw.seal.is_some() {
                effects.push(Effect::Materialise { stream: s });
            }
            effects.extend(tw.notices.iter().map(|(k, t)| Effect::Notice {
                key: k.clone(),
                text: t.clone(),
            }));
            st
        }
        StreamEvent::Merge { from, at, take } => {
            if *from == s {
                return Err(villa::Error::conflict(
                    "a stream is never merged into itself",
                ));
            }
            let st = require_open(tx, s)?;
            require_open(tx, *from)?;
            write_take(tx, s, take)?;
            set_state(
                tx,
                *from,
                &StreamState::Merged {
                    into: s,
                    at: at.clone(),
                },
            )?;
            if take.seal.is_some() {
                effects.push(Effect::Materialise { stream: s });
                if is_trunk(tx, s)? {
                    effects.push(Effect::PushMirror { stream: s });
                }
            }
            effects.extend(take.notices.iter().map(|(k, t)| Effect::Notice {
                key: k.clone(),
                text: t.clone(),
            }));
            st
        }
        StreamEvent::Resolve { take, .. } => {
            let st = require_open(tx, s)?;
            write_take(tx, s, take)?;
            effects.push(Effect::Materialise { stream: s });
            st
        }
        StreamEvent::Close(why) => {
            require_open(tx, s)?;
            let st = StreamState::Closed { why: *why };
            set_state(tx, s, &st)?;
            st
        }
        StreamEvent::Restart { lost } => {
            effects.extend(lost.iter().map(|(k, t)| Effect::Notice {
                key: k.clone(),
                text: t.clone(),
            }));
            state_of(tx, s)?
        }
        StreamEvent::Rewrite(rw) => {
            let st = state_of(tx, s)?;
            rewrite(tx, s, rw)?;
            st
        }
        StreamEvent::Annotate(tw) => {
            let st = state_of(tx, s)?;
            write_take(tx, s, tw)?;
            st
        }
        StreamEvent::Notice { key, text } => {
            let st = state_of(tx, s)?;
            effects.push(Effect::Notice {
                key: key.clone(),
                text: text.clone(),
            });
            st
        }
        StreamEvent::SetSetting { key, value_json } => {
            let st = state_of(tx, s)?;
            tx.execute(
                "insert into stream_setting(stream, key, value_json) values (?1, ?2, ?3) \
                 on conflict(stream, key) do update set value_json = excluded.value_json",
                (s.0 as i64, key, value_json),
            )
            .map_err(db)?;
            st
        }
        StreamEvent::Worktree(wt) => {
            let st = state_of(tx, s)?;
            let now = crate::worktree::read_state(tx, s)?;
            let next = crate::worktree::step(&now, wt).ok_or_else(|| {
                villa::Error::conflict(format!(
                    "stream {}'s worktree is {} and does not take {}",
                    s.0,
                    now.word(),
                    wt.word()
                ))
            })?;
            write_worktree(tx, s, &next)?;
            st
        }
        StreamEvent::Revert(cmd) => {
            let st = state_of(tx, s)?;
            write_revert(tx, s, cmd)?;
            st
        }
        StreamEvent::Overlay(cmd) => write_overlay(tx, s, cmd)?,
    };
    urdr::version::bump(tx, STORE).map_err(db)?;
    let now = now_ms();
    let mut written = Vec::with_capacity(effects.len());
    for e in effects {
        let (kind, payload, delivery) = e.row();
        let dup: bool = tx
            .query_row(
                "select exists(select 1 from outbox where store = ?1 and kind = ?2 and state = 'pending' \
                 and instr(payload, ?3) > 0)",
                (STORE, kind, e.needle()),
                |r| r.get(0),
            )
            .map_err(db)?;
        if dup {
            continue;
        }
        urdr::outbox::put(tx, STORE, kind, &payload, delivery, now).map_err(db)?;
        written.push(e);
    }
    if !req.is_empty() {
        urdr::req::keep(tx, STORE, actor, req, &kept_json(s, &state), now).map_err(db)?;
    }
    Ok((state, written))
}

/// The body kept for a command with a request key: the stream's state, and the stream the command made or changed.
fn kept_json(s: StreamId, st: &StreamState) -> String {
    let mut v: Value = serde_json::from_str(&state_json(st)).unwrap_or_else(|_| json!({}));
    v["stream"] = json!(s.0);
    v.to_string()
}

/// The stream and the state a kept body names.
pub(crate) fn parse_kept(body: &str) -> villa::Result<(StreamId, StreamState)> {
    let v: Value = serde_json::from_str(body).map_err(|e| {
        villa::Error::invalid("a kept outcome in streams.db does not read").with_source(e)
    })?;
    let s = v
        .get("stream")
        .and_then(Value::as_u64)
        .ok_or_else(|| villa::Error::invalid("a kept outcome in streams.db names no stream"))?;
    Ok((StreamId(s), parse_state(body)?))
}

/// A revert of stream `s` planned, or an event of one: its row, by [`crate::revert_next`]'s table.
fn write_revert(tx: &Transaction<'_>, s: StreamId, cmd: &RevertCmd) -> villa::Result<()> {
    match cmd {
        RevertCmd::Plan { session, seq, plan } => {
            tx.execute(
                "insert into reverts(session, stream, seq, plan, state_json) values (?1, ?2, ?3, ?4, ?5)",
                (
                    session,
                    s.0 as i64,
                    seq,
                    plan,
                    state_to_json(&RevertState::Planned),
                ),
            )
            .map_err(db)?;
        }
        RevertCmd::Event { id, ev } => {
            let row = read_row(tx, *id)?
                .ok_or_else(|| villa::Error::not_found(format!("no revert {id}")))?;
            if row.stream != s {
                return Err(villa::Error::conflict(format!(
                    "revert {id} is not of stream {}",
                    s.0
                )));
            }
            let next = revert_next(&row.state, ev)?;
            let mut held = row.held;
            if let RevertEvent::Hold { job } = ev
                && !held.contains(job)
            {
                held.push(job.clone());
            }
            tx.execute(
                "update reverts set state_json = ?2, held_json = ?3 where id = ?1",
                (
                    id,
                    state_to_json(&next),
                    serde_json::to_string(&held).map_err(|e| {
                        villa::Error::internal("a held list does not write").with_source(e)
                    })?,
                ),
            )
            .map_err(db)?;
            if let RevertEvent::Begin { saved, .. } = ev
                && !saved.is_empty()
            {
                tx.execute("update reverts set plan = ?2 where id = ?1", (id, saved))
                    .map_err(db)?;
            }
        }
    }
    Ok(())
}

/// A session's overlay made, or an event of one ([`crate::overlay::step`] is the table): the stream row and the state row. An
/// overlay that ended closes its stream.
fn write_overlay(
    tx: &Transaction<'_>,
    s: StreamId,
    cmd: &crate::overlay::OverlayCmd,
) -> villa::Result<StreamState> {
    use crate::overlay::{OverlayCmd, OverlayState, read_state, step, to_json};
    match cmd {
        OverlayCmd::Open {
            key,
            worktree,
            parent,
            base,
        } => {
            require_open(tx, *parent)?;
            let st = StreamState::Open { base: base.clone() };
            tx.execute(
                "insert into streams(id, parent, base_version, state_json) values (?1, ?2, ?3, ?4)",
                (
                    s.0 as i64,
                    parent.0 as i64,
                    version_json(base).to_string(),
                    state_json(&st),
                ),
            )
            .map_err(db)?;
            tx.execute(
                "insert into overlay(stream, key, worktree, state, data) values (?1, ?2, ?3, ?4, ?5)",
                (
                    s.0 as i64,
                    key,
                    worktree,
                    OverlayState::Empty.word(),
                    to_json(&OverlayState::Empty).to_string(),
                ),
            )
            .map_err(db)?;
            Ok(st)
        }
        OverlayCmd::Event(ev) => {
            let st = state_of(tx, s)?;
            let now = read_state(tx, s)?
                .ok_or_else(|| villa::Error::conflict(format!("stream {} is no overlay", s.0)))?;
            let next = step(&now, ev).map_err(|r| villa::Error::conflict(r.to_string()))?;
            tx.execute(
                "update overlay set state = ?2, data = ?3 where stream = ?1",
                (s.0 as i64, next.word(), to_json(&next).to_string()),
            )
            .map_err(db)?;
            if matches!(next, OverlayState::Ended { .. }) {
                let closed = StreamState::Closed {
                    why: CloseWhy::User,
                };
                set_state(tx, s, &closed)?;
                return Ok(closed);
            }
            Ok(st)
        }
    }
}

fn write_worktree(tx: &Transaction<'_>, s: StreamId, w: &WorktreeState) -> villa::Result<()> {
    if matches!(w, WorktreeState::Absent) {
        tx.execute(
            "delete from stream_worktree where stream = ?1",
            [s.0 as i64],
        )
        .map_err(db)?;
        return Ok(());
    }
    tx.execute(
        "insert into stream_worktree(stream, state_json) values (?1, ?2) \
         on conflict(stream) do update set state_json = excluded.state_json",
        (s.0 as i64, crate::worktree::to_json(w)),
    )
    .map_err(db)?;
    Ok(())
}

fn rewrite(tx: &Transaction<'_>, s: StreamId, rw: &RewriteWrite) -> villa::Result<()> {
    let sid = s.0 as i64;
    tx.execute("delete from seals where stream = ?1", [sid])
        .map_err(db)?;
    for seal in &rw.seals {
        tx.execute(
            "insert into seals(stream, first_writer, first_seq, count, hash, sig) values (?1, ?2, ?3, ?4, ?5, ?6)",
            (
                sid,
                &seal.first.writer.0[..],
                seal.first.seq as i64,
                seal.count,
                &seal.hash[..],
                &seal.sig[..],
            ),
        )
        .map_err(db)?;
    }
    // a batch that no seal names has no cause any more
    tx.execute(
        "delete from causes where stream = ?1 and not exists (select 1 from seals where seals.stream = causes.stream \
         and seals.first_writer = causes.first_writer and seals.first_seq = causes.first_seq)",
        [sid],
    )
    .map_err(db)?;
    for (w, first, last) in &rw.folded {
        add_folded(tx, sid, *w, *first, *last)?;
    }
    tx.execute("delete from doc_index where stream = ?1", [sid])
        .map_err(db)?;
    for (doc, n, seg, off) in &rw.docs {
        tx.execute(
            "insert into doc_index(stream, doc, count, segment, offset) values (?1, ?2, ?3, ?4, ?5)",
            (sid, doc.0 as i64, n, seg, *off as i64),
        )
        .map_err(db)?;
    }
    set_committed(tx, s, rw.committed)
}

/// Adds the folded range `first..=last` of `w`, joined with the exact ranges that touch it.
fn add_folded(
    tx: &Transaction<'_>,
    sid: i64,
    w: WriterId,
    first: u64,
    last: u64,
) -> villa::Result<()> {
    let touching =
        "stream = ?1 and writer = ?2 and exact = 1 and first <= ?4 + 1 and last >= ?3 - 1";
    let at = (sid, &w.0[..], first as i64, last as i64);
    let (first, last): (i64, i64) = tx
        .query_row(
            &format!(
                "select min(?3, coalesce(min(first), ?3)), max(?4, coalesce(max(last), ?4)) from seq_folded \
                 where {touching}"
            ),
            at,
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .map_err(db)?;
    tx.execute(&format!("delete from seq_folded where {touching}"), at)
        .map_err(db)?;
    tx.execute(
        "insert or replace into seq_folded(stream, writer, first, last, exact) values (?1, ?2, ?3, ?4, 1)",
        (sid, &w.0[..], first, last),
    )
    .map_err(db)?;
    Ok(())
}

/// The ids a query of one integer column gives (ids of streams).
pub(crate) fn query_ids(
    conn: &Connection,
    sql: &str,
    p: impl urdr::sql::Params,
) -> villa::Result<Vec<u64>> {
    let mut st = conn.prepare(sql).map_err(db)?;
    let rows = st
        .query_map(p, |r| r.get::<_, i64>(0))
        .map_err(db)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(db)?;
    Ok(rows.into_iter().map(|i| i as u64).collect())
}

#[cfg(test)]
mod tests {
    use super::{BadWhy, parse_why};

    #[test]
    fn a_row_that_an_older_version_wrote_still_reads() {
        let parent = "07070707070707070707070707070707:3";
        let got = parse_why(&format!("missing-parent:{parent}"), None);
        assert!(
            matches!(got, Some(BadWhy::MissingParent { event: None, .. })),
            "{got:?}"
        );
        assert_eq!(
            parse_why("undecodable:x", None),
            Some(BadWhy::Undecodable {
                why: "x".to_owned(),
                bytes: Vec::new()
            })
        );
    }
}
