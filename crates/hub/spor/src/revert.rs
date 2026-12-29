//! What "revert to here", the hunk reverts and the branches need of the store: a dry run of an undo, an undo with the
//! caller's cause, the hunks of one take, a fork at a place in the list, and the revert's own state (`reverts`, one writer).

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::PathBuf;

use serde_json::json;
use skra::{DocId, Event, EventId, Op, StreamId, TaskId, WriterId};
use urdr::Connection;

use crate::db;
use crate::egwalker::Loc;
use crate::store::{Store, is_text};
use crate::stream_state::{StreamEvent, parse_id};
use crate::types::{Cause, TakeFrom};
use crate::undo::undo_cause;

/// One file as an undo of a group of events would leave it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UndoFile {
    pub path: PathBuf,
    /// The text now.
    pub now: String,
    /// The text after the undo.
    pub after: String,
    /// Another writer's later change met the group's chars (some of them could not be taken back).
    pub overlap: bool,
}

/// One hunk of one take: the lines it wrote, or the text it deleted, and how they stand now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TakeHunk {
    /// The hunk's number in its take.
    pub index: usize,
    pub path: PathBuf,
    /// Lines of the text now, 1-based, both ends included.
    pub start_line: usize,
    pub end_line: usize,
    /// What the take inserted (what of it is in the text, or the whole of it when it was taken back).
    pub text: String,
    /// What the take deleted.
    pub deleted: String,
    /// Some of the hunk's text is in the file.
    pub live: bool,
    /// The takes (their first index) that took the hunk back.
    pub undone_by: Vec<usize>,
    /// The hunk's events: the group to take back to revert the hunk.
    pub events: Vec<EventId>,
}

/// A revert's life. One row of `reverts`, changed only by [`Store::revert_event`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RevertState {
    /// The card was made (the preview); nothing is written.
    Planned,
    /// The revert runs; `step` is the step the core is at (a restart enters it again).
    Running {
        step: String,
    },
    Done,
    Failed {
        reason: String,
    },
}

impl RevertState {
    pub fn terminal(&self) -> bool {
        matches!(self, RevertState::Done | RevertState::Failed { .. })
    }

    fn word(&self) -> &'static str {
        match self {
            RevertState::Planned => "planned",
            RevertState::Running { .. } => "running",
            RevertState::Done => "done",
            RevertState::Failed { .. } => "failed",
        }
    }
}

/// What happens to a revert.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RevertEvent {
    /// The user applied the card: the revert starts at `step`. `saved` is what the user chose (the plan and the answers),
    /// kept in place of the card's plan so a restart finishes the same revert; empty keeps the card's plan.
    Begin {
        step: String,
        saved: String,
    },
    /// The core entered `step`.
    At {
        step: String,
    },
    /// A runner's patch of job `job` came back during the run: kept on the row, never applied.
    Hold {
        job: String,
    },
    Finish,
    /// The revert ended without finishing (a stop, a refusal, a failure), with the reason.
    Fail {
        reason: String,
    },
}

/// The next state of a revert: `Planned` begins; `Running` goes to another step, holds a patch, finishes or fails; `Planned`
/// fails too (a stop); an ended revert takes nothing.
pub fn revert_next(state: &RevertState, ev: &RevertEvent) -> villa::Result<RevertState> {
    match (state, ev) {
        (RevertState::Planned, RevertEvent::Begin { step, .. }) if !step.is_empty() => {
            Ok(RevertState::Running { step: step.clone() })
        }
        (RevertState::Running { .. }, RevertEvent::At { step }) if !step.is_empty() => {
            Ok(RevertState::Running { step: step.clone() })
        }
        (RevertState::Running { step }, RevertEvent::Hold { .. }) => {
            Ok(RevertState::Running { step: step.clone() })
        }
        (RevertState::Running { .. }, RevertEvent::Finish) => Ok(RevertState::Done),
        (RevertState::Planned | RevertState::Running { .. }, RevertEvent::Fail { reason })
            if !reason.is_empty() =>
        {
            Ok(RevertState::Failed {
                reason: reason.clone(),
            })
        }
        _ => Err(villa::Error::conflict(format!(
            "a {} revert does not take {}",
            state.word(),
            match ev {
                RevertEvent::Begin { .. } => "a begin",
                RevertEvent::At { .. } => "a step",
                RevertEvent::Hold { .. } => "a held patch",
                RevertEvent::Finish => "a finish",
                RevertEvent::Fail { .. } => "a failure without a reason",
            }
        ))),
    }
}

/// One row of `reverts`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RevertRow {
    pub id: i64,
    pub session: String,
    pub stream: StreamId,
    /// The step the revert goes back to.
    pub seq: i64,
    /// The plan as JSON (what the card showed and apply writes).
    pub plan: String,
    pub state: RevertState,
    /// The jobs whose returned patches the revert kept.
    pub held: Vec<String>,
}

/// What [`StreamEvent::Revert`] carries: a revert planned, or an event of one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RevertCmd {
    Plan {
        session: String,
        seq: i64,
        plan: String,
    },
    Event {
        id: i64,
        ev: RevertEvent,
    },
}

pub(crate) fn state_to_json(s: &RevertState) -> String {
    match s {
        RevertState::Planned => json!({"state": "planned"}),
        RevertState::Running { step } => json!({"state": "running", "step": step}),
        RevertState::Done => json!({"state": "done"}),
        RevertState::Failed { reason } => json!({"state": "failed", "reason": reason}),
    }
    .to_string()
}

fn state_of_json(text: &str) -> villa::Result<RevertState> {
    let bad = || villa::Error::invalid("a revert's state in streams.db does not read");
    let v: serde_json::Value = serde_json::from_str(text).map_err(|_| bad())?;
    let field = |k: &str| v.get(k).and_then(|x| x.as_str()).map(str::to_owned);
    match v.get("state").and_then(|x| x.as_str()) {
        Some("planned") => Ok(RevertState::Planned),
        Some("running") => Ok(RevertState::Running {
            step: field("step").ok_or_else(bad)?,
        }),
        Some("done") => Ok(RevertState::Done),
        Some("failed") => Ok(RevertState::Failed {
            reason: field("reason").ok_or_else(bad)?,
        }),
        _ => Err(bad()),
    }
}

fn row_of(
    r: &urdr::sql::Row<'_>,
) -> urdr::sql::Result<(i64, String, i64, i64, String, String, String)> {
    Ok((
        r.get(0)?,
        r.get(1)?,
        r.get(2)?,
        r.get(3)?,
        r.get(4)?,
        r.get(5)?,
        r.get(6)?,
    ))
}

fn make_row(t: (i64, String, i64, i64, String, String, String)) -> villa::Result<RevertRow> {
    let held: Vec<String> = serde_json::from_str(&t.6)
        .map_err(|e| villa::Error::invalid("a revert's held list does not read").with_source(e))?;
    Ok(RevertRow {
        id: t.0,
        session: t.1,
        stream: StreamId(t.2 as u64),
        seq: t.3,
        plan: t.4,
        state: state_of_json(&t.5)?,
        held,
    })
}

fn rows_of(
    st: &mut urdr::sql::Statement<'_>,
    p: impl urdr::sql::Params,
) -> villa::Result<Vec<RevertRow>> {
    let rows = st
        .query_map(p, row_of)
        .map_err(db)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(db)?;
    rows.into_iter().map(make_row).collect()
}

/// The revert `id`.
pub(crate) fn read_row(c: &Connection, id: i64) -> villa::Result<Option<RevertRow>> {
    let mut st = c
        .prepare(
            "select id, session, stream, seq, plan, state_json, held_json from reverts where id = ?1",
        )
        .map_err(db)?;
    Ok(rows_of(&mut st, [id])?.pop())
}

/// The reverts that run now, of session `sid` when it is given, oldest first.
fn read_running(c: &Connection, sid: Option<&str>) -> villa::Result<Vec<RevertRow>> {
    let mut st = c
        .prepare(
            "select id, session, stream, seq, plan, state_json, held_json from reverts \
             where json_extract(state_json, '$.state') = 'running' and (?1 is null or session = ?1) order by id",
        )
        .map_err(db)?;
    rows_of(&mut st, [sid])
}

/// The reverts of session `sid` that are planned and not begun, oldest first.
fn read_planned(c: &Connection, sid: &str) -> villa::Result<Vec<RevertRow>> {
    let mut st = c
        .prepare(
            "select id, session, stream, seq, plan, state_json, held_json from reverts \
             where json_extract(state_json, '$.state') = 'planned' and session = ?1 order by id",
        )
        .map_err(db)?;
    rows_of(&mut st, [sid])
}

fn lines_before(text: &[char], pos: usize) -> usize {
    1 + text[..pos.min(text.len())]
        .iter()
        .filter(|c| **c == '\n')
        .count()
}

impl Store {
    /// The files that taking back the events `ids` of stream `s` (by writer `w`) would change, as the text each would have.
    /// Nothing is written.
    pub fn undo_preview(
        &mut self,
        b: &saman::Blocking,
        s: StreamId,
        w: WriterId,
        ids: &[EventId],
    ) -> villa::Result<Vec<UndoFile>> {
        let (undone, _) = self.undo_marks(b, s)?;
        let targets: Vec<EventId> = ids
            .iter()
            .filter(|i| !undone.contains(i))
            .copied()
            .collect();
        let mut seq = self.next_seq(w)?;
        let back = self.inverse(b, s, &targets, w, &mut seq)?;
        let list = self.list(b, s)?;
        // per document: the chars the group wrote and deleted, the chars the inverse takes back and writes again
        let mut docs: BTreeMap<DocId, [usize; 4]> = BTreeMap::new();
        for e in &list {
            if !targets.contains(&e.id) || !is_text(&e.op) {
                continue;
            }
            match &e.op {
                Op::Insert { doc, text, .. } => {
                    docs.entry(*doc).or_default()[0] += text.chars().count()
                }
                Op::Delete { doc, len, .. } => docs.entry(*doc).or_default()[1] += len,
                _ => {}
            }
        }
        for e in &back {
            match &e.op {
                Op::Delete { doc, len, .. } => docs.entry(*doc).or_default()[2] += len,
                Op::Insert { doc, text, .. } => {
                    docs.entry(*doc).or_default()[3] += text.chars().count()
                }
                _ => {}
            }
        }
        let by_doc: BTreeMap<DocId, PathBuf> =
            self.paths(b, s)?.into_iter().map(|(p, d)| (d, p)).collect();
        let mut out = Vec::new();
        for (doc, [wrote, deleted, fixed_del, fixed_ins]) in docs {
            let Some(path) = by_doc.get(&doc) else {
                continue;
            };
            let now: Vec<char> = self.engine(b, s, doc)?.text().to_vec();
            let mut after = now.clone();
            for e in &back {
                match &e.op {
                    Op::Delete {
                        doc: d, pos, len, ..
                    } if *d == doc => {
                        let end = (*pos + *len).min(after.len());
                        after.drain((*pos).min(end)..end);
                    }
                    Op::Insert { doc: d, pos, text } if *d == doc => {
                        let at = (*pos).min(after.len());
                        after.splice(at..at, text.chars());
                    }
                    _ => {}
                }
            }
            out.push(UndoFile {
                path: path.clone(),
                now: now.iter().collect(),
                after: after.iter().collect(),
                overlap: fixed_del < wrote || fixed_ins < deleted,
            });
        }
        Ok(out)
    }

    /// The events of stream `s` that an undo took back.
    pub fn undone(&mut self, b: &saman::Blocking, s: StreamId) -> villa::Result<HashSet<EventId>> {
        Ok(self.undo_marks(b, s)?.0)
    }

    /// Takes back the events `ids`, as new events by writer `w`, with `who` (session, turn, task) in the batch's cause; the
    /// batch is marked as an undo of `ids` (so a take of the inverse events is the redo). The inverse events it wrote.
    pub fn undo_group(
        &mut self,
        b: &saman::Blocking,
        s: StreamId,
        w: WriterId,
        ids: &[EventId],
        who: &Cause,
    ) -> villa::Result<Vec<Event>> {
        let (undone, _) = self.undo_marks(b, s)?;
        let targets: Vec<EventId> = ids
            .iter()
            .filter(|i| !undone.contains(i))
            .copied()
            .collect();
        let mut seq = self.next_seq(w)?;
        let evs = self.inverse(b, s, &targets, w, &mut seq)?;
        if evs.is_empty() {
            return Ok(evs);
        }
        self.take(
            b,
            s,
            &evs,
            &undo_cause(who, "undo", &targets),
            TakeFrom::Tool,
        )?;
        Ok(evs)
    }

    /// The hunks of the take that starts at list index `take`, in order.
    pub fn take_hunks(
        &mut self,
        b2: &saman::Blocking,
        s: StreamId,
        take: usize,
    ) -> villa::Result<Vec<TakeHunk>> {
        let takes = self.takes(b2, s)?;
        let Some(row) = takes.iter().find(|t| t.index == take) else {
            return Err(villa::Error::not_found(format!(
                "the stream has no take at {take}"
            )));
        };
        let list = self.list(b2, s)?;
        let end = (row.index + row.count).min(list.len());
        let evs: Vec<_> = list[row.index.min(end)..end].to_vec();
        // the takes that took events back: their first index and the events
        let undo_takes: Vec<(usize, HashSet<EventId>)> = takes
            .iter()
            .filter(|t| t.cause.step.as_deref() == Some("undo"))
            .map(|t| {
                let ids = t
                    .cause
                    .decision
                    .iter()
                    .flat_map(|d| d.split(','))
                    .filter_map(parse_id)
                    .collect();
                (t.index, ids)
            })
            .collect();
        let by_doc: BTreeMap<DocId, PathBuf> = self
            .paths(b2, s)?
            .into_iter()
            .map(|(p, d)| (d, p))
            .collect();
        // a delete and the insert that follows it at its place are one hunk (a replacement)
        let mut groups: Vec<Vec<Event>> = Vec::new();
        for e in evs.iter().filter(|e| is_text(&e.op)) {
            if let Some(last) = groups.last_mut()
                && last.len() == 1
                && let (
                    Op::Delete {
                        doc: d1, pos: p1, ..
                    },
                    Op::Insert {
                        doc: d2, pos: p2, ..
                    },
                ) = (&last[0].op, &e.op)
                && d1 == d2
                && p1 == p2
            {
                last.push((**e).clone());
                continue;
            }
            groups.push(vec![(**e).clone()]);
        }
        let mut out = Vec::new();
        for g in groups {
            let doc = match &g[0].op {
                Op::Insert { doc, .. } | Op::Delete { doc, .. } => *doc,
                _ => continue,
            };
            let Some(path) = by_doc.get(&doc) else {
                continue;
            };
            let (mut inserted, mut deleted) = (String::new(), String::new());
            let (mut live_chars, mut live_del): (Vec<(usize, char)>, bool) = (Vec::new(), false);
            let mut stood: Option<usize> = None;
            let eng = self.engine(b2, s, doc)?;
            let tip = eng.tip().clone();
            let now: Vec<char> = eng.text().to_vec();
            for e in &g {
                match &e.op {
                    Op::Insert { text, .. } => {
                        inserted.push_str(text);
                        let Some((first, n)) = eng.span_of(&e.id) else {
                            continue;
                        };
                        let lvs: Vec<_> = (0..n)
                            .map(|k| crate::egwalker::Lv(first.0 + k as u32))
                            .collect();
                        let cids: Vec<_> = lvs.iter().filter_map(|lv| eng.char_id(*lv)).collect();
                        let locs = eng.locate(&cids, &tip)?;
                        for (lv, loc) in lvs.iter().zip(locs) {
                            match loc {
                                Loc::At(p) => live_chars.push((p, eng.char_of(*lv))),
                                Loc::Deleted(p) => {
                                    stood.get_or_insert(p);
                                }
                                _ => {}
                            }
                        }
                    }
                    Op::Delete { pos, len, text, .. } => {
                        deleted.push_str(text);
                        let f = eng.frontier_of(&e.parents.0)?;
                        let before = eng.ids_at(&f)?;
                        let Some(lvs) = before.get(*pos..*pos + *len) else {
                            continue;
                        };
                        let cids: Vec<_> = lvs.iter().filter_map(|lv| eng.char_id(*lv)).collect();
                        let locs = eng.locate(&cids, &tip)?;
                        for loc in locs {
                            match loc {
                                Loc::Deleted(p) => {
                                    live_del = true;
                                    stood.get_or_insert(p);
                                }
                                Loc::At(p) => {
                                    stood.get_or_insert(p);
                                }
                                _ => {}
                            }
                        }
                    }
                    _ => {}
                }
            }
            live_chars.sort_by_key(|(p, _)| *p);
            let live = if inserted.is_empty() {
                live_del
            } else {
                !live_chars.is_empty()
            };
            let (first, last) = match (live_chars.first(), live_chars.last()) {
                (Some(a), Some(b)) => (a.0, b.0),
                _ => {
                    let p = stood.unwrap_or(0);
                    (p, p)
                }
            };
            let ids: Vec<EventId> = g.iter().map(|e| e.id).collect();
            let mut undone_by: Vec<usize> = undo_takes
                .iter()
                .filter(|(_, hit)| ids.iter().any(|i| hit.contains(i)))
                .map(|(i, _)| *i)
                .collect();
            undone_by.sort_unstable();
            undone_by.dedup();
            out.push(TakeHunk {
                index: out.len(),
                path: path.clone(),
                start_line: lines_before(&now, first),
                end_line: lines_before(&now, last),
                text: if live_chars.is_empty() {
                    inserted
                } else {
                    live_chars.iter().map(|(_, c)| *c).collect()
                },
                deleted,
                live,
                undone_by,
                events: ids,
            });
        }
        Ok(out)
    }

    /// A fork of `parent` for `task` whose base is the version after the parent's first `len` events.
    pub fn fork_at(
        &mut self,
        b: &saman::Blocking,
        parent: StreamId,
        task: TaskId,
        len: usize,
    ) -> villa::Result<StreamId> {
        let base = self.version_at(b, parent, len)?;
        let id = self.next_stream_id()?;
        self.run(
            id,
            &StreamEvent::Fork { parent, task, base },
            &[id, parent],
            BTreeSet::new(),
        )?;
        Ok(id)
    }

    /// A revert planned: its card kept under a new id.
    pub fn revert_plan(
        &mut self,
        session: &str,
        stream: StreamId,
        seq: i64,
        plan: &str,
    ) -> villa::Result<RevertRow> {
        self.run(
            stream,
            &StreamEvent::Revert(RevertCmd::Plan {
                session: session.to_owned(),
                seq,
                plan: plan.to_owned(),
            }),
            &[stream],
            BTreeSet::new(),
        )?;
        let id: i64 = self
            .owned
            .conn()
            .query_row(
                "select max(id) from reverts where stream = ?1",
                [stream.0 as i64],
                |r| r.get(0),
            )
            .map_err(db)?;
        self.revert_row(id)?
            .ok_or_else(|| villa::Error::internal("a planned revert is not in the store"))
    }

    /// The one writer of a revert's state and held patches.
    pub fn revert_event(&mut self, id: i64, ev: &RevertEvent) -> villa::Result<RevertRow> {
        let Some(row) = self.revert_row(id)? else {
            return Err(villa::Error::not_found(format!("no revert {id}")));
        };
        self.run(
            row.stream,
            &StreamEvent::Revert(RevertCmd::Event { id, ev: ev.clone() }),
            &[row.stream],
            BTreeSet::new(),
        )?;
        self.revert_row(id)?
            .ok_or_else(|| villa::Error::internal("a revert left the store"))
    }

    /// The revert `id`.
    pub fn revert_row(&mut self, id: i64) -> villa::Result<Option<RevertRow>> {
        read_row(self.owned.conn(), id)
    }

    /// The reverts that run now (a restart finds them here).
    pub fn reverts_running(&mut self) -> villa::Result<Vec<RevertRow>> {
        read_running(self.owned.conn(), None)
    }

    /// The cards of session `sid` that no revert has used: each ends as failed with REASON (a newer preview, or the
    /// session's end).  Their ids.
    pub fn reverts_end_planned(&mut self, sid: &str, reason: &str) -> villa::Result<Vec<i64>> {
        let mut ended = Vec::new();
        for row in read_planned(self.owned.conn(), sid)? {
            self.revert_event(
                row.id,
                &RevertEvent::Fail {
                    reason: reason.to_owned(),
                },
            )?;
            ended.push(row.id);
        }
        Ok(ended)
    }

    /// Whether a revert of session `sid` runs.
    pub fn revert_running_of(&mut self, sid: &str) -> villa::Result<Option<RevertRow>> {
        Ok(read_running(self.owned.conn(), Some(sid))?
            .into_iter()
            .next())
    }
}
