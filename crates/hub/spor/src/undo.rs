//! Undo by one writer, conflicts and their resolutions: all three take events back by the identity of chars.
//!
//! To take an insert back, its chars that are still in the text are deleted. To take a delete back, the chars it removed
//! that are still gone are inserted again at the place they stood (the text is the event's own `text`: a redacted one gives
//! back the redaction marker, never the secret). What another writer deleted or inserted is never touched. The inverse
//! events are ordinary events: a normal take, with a cause that names what was taken back.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use skra::{DocId, Event, EventId, Op, StreamId, Version, WriterId};

use crate::coarse::cluster_text;
use crate::egwalker::{Loc, Lv};
use crate::store::{Store, doc_of, is_text};
use crate::stream_state::{id_str, parse_id};
use crate::types::{Cause, ConflictView, TakeFrom, UndoScope};

/// What takes one event back, at positions of the text now.
enum Fix {
    Del { pos: usize, text: String },
    Ins { pos: usize, text: String },
}

impl Fix {
    fn key(&self) -> (usize, u8) {
        match self {
            Fix::Del { pos, .. } => (*pos, 0),
            Fix::Ins { pos, .. } => (*pos, 1),
        }
    }
}

/// The cause of an undo batch: `who`'s session, turn and task, marked as an undo (`step`) of `targets` (`decision`), which
/// is what [`Store::undo_marks`] reads.
pub(crate) fn undo_cause(who: &Cause, step: &str, targets: &[EventId]) -> Cause {
    Cause {
        step: Some(step.to_string()),
        decision: Some(targets.iter().map(id_str).collect::<Vec<_>>().join(",")),
        ..who.clone()
    }
}

impl Store {
    /// The events of stream `s` that undo wrote, and the events they took back.
    pub(crate) fn undo_marks(
        &mut self,
        b: &saman::Blocking,
        s: StreamId,
    ) -> villa::Result<(HashSet<EventId>, HashSet<EventId>)> {
        self.ensure_view(b, s)?;
        let (_, log) = self.parts(s)?;
        let mut st = self
            .owned
            .conn()
            .prepare("select count, cause_json from causes where stream = ?1 order by rowid")
            .map_err(crate::db)?;
        let rows = st
            .query_map([s.0 as i64], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
            })
            .map_err(crate::db)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(crate::db)?;
        let (mut undone, mut written) = (HashSet::new(), HashSet::new());
        // each undo batch: what it took back and what it wrote (an undo of a batch's events is a redo of it)
        let mut batches: Vec<(Vec<EventId>, Vec<EventId>)> = Vec::new();
        let mut start = 0usize;
        for (count, json) in rows {
            let end = start + count as usize;
            if let Ok(c) = serde_json::from_str::<Cause>(&json)
                && c.step.as_deref() == Some("undo")
            {
                let wrote: Vec<EventId> = log
                    .events
                    .iter()
                    .skip(start)
                    .take(end - start)
                    .map(|e| e.id)
                    .collect();
                let took: Vec<EventId> = c
                    .decision
                    .iter()
                    .flat_map(|d| d.split(','))
                    .filter_map(parse_id)
                    .collect();
                for (old_took, old_wrote) in &batches {
                    if took.iter().any(|t| old_wrote.contains(t)) {
                        for t in old_took {
                            undone.remove(t);
                        }
                    }
                }
                written.extend(wrote.iter().copied());
                undone.extend(took.iter().copied());
                batches.push((took, wrote));
            }
            start = end;
        }
        Ok((undone, written))
    }

    /// The events that take `targets` back, by writer `by`, numbered from `seq`. They are chained: each has the one before
    /// as its parent, and positions are those of the text each one meets.
    pub(crate) fn inverse(
        &mut self,
        b2: &saman::Blocking,
        s: StreamId,
        targets: &[EventId],
        by: WriterId,
        seq: &mut u64,
    ) -> villa::Result<Vec<Event>> {
        let list = self.list(b2, s)?;
        let by_id: HashMap<EventId, &Arc<Event>> = list.iter().map(|e| (e.id, e)).collect();
        let mut per_doc: BTreeMap<DocId, Vec<&Arc<Event>>> = BTreeMap::new();
        for t in targets {
            if let Some(e) = by_id.get(t)
                && is_text(&e.op)
                && let Some(doc) = doc_of(&e.op)
            {
                per_doc.entry(doc).or_default().push(*e);
            }
        }
        let now = self.now_ms();
        let mut out: Vec<Event> = Vec::new();
        for (doc, evs) in per_doc {
            let eng = self.engine(b2, s, doc)?;
            let tip = eng.tip().clone();
            let mut fixes: Vec<Fix> = Vec::new();
            for e in evs {
                match &e.op {
                    Op::Insert { .. } => {
                        let Some((first, n)) = eng.span_of(&e.id) else {
                            continue;
                        };
                        let lvs: Vec<Lv> = (0..n).map(|k| Lv(first.0 + k as u32)).collect();
                        let cids: Vec<_> = lvs.iter().filter_map(|lv| eng.char_id(*lv)).collect();
                        let locs = eng.locate(&cids, &tip)?;
                        let mut present: Vec<(usize, char)> = lvs
                            .iter()
                            .zip(locs)
                            .filter_map(|(lv, loc)| match loc {
                                Loc::At(p) => Some((p, eng.char_of(*lv))),
                                _ => None,
                            })
                            .collect();
                        present.sort_by_key(|(p, _)| *p);
                        let mut i = 0;
                        while i < present.len() {
                            let mut j = i + 1;
                            while j < present.len() && present[j].0 == present[j - 1].0 + 1 {
                                j += 1;
                            }
                            fixes.push(Fix::Del {
                                pos: present[i].0,
                                text: present[i..j].iter().map(|(_, c)| *c).collect(),
                            });
                            i = j;
                        }
                    }
                    Op::Delete { pos, len, .. } => {
                        let f = eng.frontier_of(&e.parents.0)?;
                        let before = eng.ids_at(&f)?;
                        let Some(lvs) = before.get(*pos..*pos + *len) else {
                            continue;
                        };
                        let cids: Vec<_> = lvs.iter().filter_map(|lv| eng.char_id(*lv)).collect();
                        if cids.len() != lvs.len() {
                            continue;
                        }
                        let locs = eng.locate(&cids, &tip)?;
                        let mut gone: Vec<(usize, char)> = Vec::new();
                        for (lv, loc) in lvs.iter().zip(locs) {
                            if let Loc::Deleted(p) = loc {
                                gone.push((p, eng.char_of(*lv)));
                            }
                        }
                        let mut i = 0;
                        while i < gone.len() {
                            let mut j = i + 1;
                            while j < gone.len() && gone[j].0 == gone[i].0 {
                                j += 1;
                            }
                            fixes.push(Fix::Ins {
                                pos: gone[i].0,
                                text: gone[i..j].iter().map(|(_, c)| *c).collect(),
                            });
                            i = j;
                        }
                    }
                    _ => {}
                }
            }
            let mut front: Vec<EventId> = eng.ids_of(&tip);
            // from the end of the text to its start: an earlier fix never moves a later one
            fixes.sort_by(|a, b| {
                let (ka, kb) = (a.key(), b.key());
                kb.0.cmp(&ka.0).then(ka.1.cmp(&kb.1))
            });
            for fix in fixes {
                let id = EventId {
                    writer: by,
                    seq: *seq,
                };
                *seq += 1;
                let op = match fix {
                    Fix::Del { pos, text } => Op::Delete {
                        doc,
                        pos,
                        len: text.chars().count(),
                        text,
                    },
                    Fix::Ins { pos, text } => Op::Insert { doc, pos, text },
                };
                out.push(Event {
                    id,
                    parents: Version::of(std::mem::take(&mut front)),
                    task: None,
                    time_ms: now,
                    op,
                });
                front = vec![id];
            }
        }
        Ok(out)
    }

    /// Takes back writer `w`'s last change that is not taken back, or the events of a group (the writer's own, newest first).
    /// The inverse events it wrote; none when the writer has nothing to take back.
    pub fn undo_writer(
        &mut self,
        b: &saman::Blocking,
        s: StreamId,
        w: WriterId,
        scope: UndoScope,
    ) -> villa::Result<Vec<Event>> {
        self.undo_by(b, s, &[w], w, scope)
    }

    /// [`Store::undo_writer`] for one who wrote as several writers (the user: a writer for each editor run): takes back the
    /// last change of any of `of` in the stream's order, or the events of the group that are theirs, as new events of `by`.
    pub fn undo_by(
        &mut self,
        b: &saman::Blocking,
        s: StreamId,
        of: &[WriterId],
        by: WriterId,
        scope: UndoScope,
    ) -> villa::Result<Vec<Event>> {
        let list = self.list(b, s)?;
        let (undone, written) = self.undo_marks(b, s)?;
        let candidates: Vec<EventId> = match &scope {
            UndoScope::Last => list
                .iter()
                .rev()
                .filter(|e| {
                    of.contains(&e.id.writer)
                        && is_text(&e.op)
                        && !undone.contains(&e.id)
                        && !written.contains(&e.id)
                })
                .map(|e| e.id)
                .collect(),
            UndoScope::Group(ids) => ids
                .iter()
                .filter(|i| of.contains(&i.writer) && !undone.contains(i))
                .copied()
                .collect(),
        };
        let mut seq = self.next_seq(by)?;
        let (targets, evs) = match scope {
            UndoScope::Last => {
                let mut found = (Vec::new(), Vec::new());
                for c in candidates {
                    let mut at = seq;
                    let evs = self.inverse(b, s, &[c], by, &mut at)?;
                    if !evs.is_empty() {
                        found = (vec![c], evs);
                        break;
                    }
                }
                found
            }
            UndoScope::Group(_) => {
                let evs = self.inverse(b, s, &candidates, by, &mut seq)?;
                (candidates, evs)
            }
        };
        if evs.is_empty() {
            return Ok(evs);
        }
        self.take(
            b,
            s,
            &evs,
            &undo_cause(&Cause::default(), "undo", &targets),
            TakeFrom::Tool,
        )?;
        Ok(evs)
    }

    /// The conflicts of stream `s` that no `Resolve` event answers.
    pub fn conflicts(
        &mut self,
        b: &saman::Blocking,
        s: StreamId,
    ) -> villa::Result<Vec<ConflictView>> {
        let list = self.list(b, s)?;
        let resolved: HashSet<EventId> = list
            .iter()
            .filter_map(|e| match &e.op {
                Op::Resolve { conflict, .. } => Some(*conflict),
                _ => None,
            })
            .collect();
        let mut out = Vec::new();
        for e in list.iter() {
            let Op::Conflict {
                doc,
                base,
                sides,
                lines,
            } = &e.op
            else {
                continue;
            };
            if resolved.contains(&e.id) {
                continue;
            }
            let eng = self.engine(b, s, *doc)?;
            let base_f = eng.frontier_of(&base.0)?;
            let base_s: String = eng.text_at(&base_f)?.into_iter().collect();
            let mut texts = [String::new(), String::new()];
            for (i, side) in sides.iter().enumerate() {
                let mut ids = base.0.clone();
                ids.extend(side.iter().copied());
                let f = eng.frontier_of(&ids)?;
                let side_s: String = eng.text_at(&f)?.into_iter().collect();
                texts[i] = cluster_text(&base_s, &side_s, lines.start as usize, lines.end as usize);
            }
            out.push(ConflictView {
                id: e.id,
                doc: *doc,
                lines: lines.clone(),
                writers: [
                    sides[0].first().map_or(self.hub, |i| i.writer),
                    sides[1].first().map_or(self.hub, |i| i.writer),
                ],
                texts,
            });
        }
        Ok(out)
    }

    /// Answers a conflict: the events of its sides that are not in `keep` are taken back, and a `Resolve` event by `by`
    /// says what was kept. One commit.
    pub fn resolve(
        &mut self,
        b: &saman::Blocking,
        s: StreamId,
        conflict: EventId,
        keep: Vec<EventId>,
        by: WriterId,
    ) -> villa::Result<Event> {
        let list = self.list(b, s)?;
        let Some(sides) = list.iter().find_map(|e| match &e.op {
            Op::Conflict { sides, .. } if e.id == conflict => Some(sides.clone()),
            _ => None,
        }) else {
            return Err(villa::Error::not_found("the stream has no such conflict"));
        };
        if list
            .iter()
            .any(|e| matches!(&e.op, Op::Resolve { conflict: c, .. } if *c == conflict))
        {
            return Err(villa::Error::conflict("the conflict is answered already"));
        }
        let drop: Vec<EventId> = sides
            .iter()
            .flatten()
            .filter(|i| !keep.contains(i))
            .copied()
            .collect();
        let mut seq = self.next_seq(by)?;
        let mut evs = self.inverse(b, s, &drop, by, &mut seq)?;
        let resolve = Event {
            id: EventId { writer: by, seq },
            parents: Version::default(),
            task: None,
            time_ms: self.now_ms(),
            op: Op::Resolve { conflict, keep },
        };
        evs.push(resolve.clone());
        self.take(
            b,
            s,
            &evs,
            &undo_cause(&Cause::default(), "resolve", &drop),
            TakeFrom::Tool,
        )?;
        Ok(resolve)
    }
}
