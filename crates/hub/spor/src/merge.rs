//! A merge: the events of one stream that another has not are taken into it, in one commit. For a document both streams
//! changed, the texts at the common version and at each side's version are read by lines: a cluster of lines both sides
//! changed is a conflict, written as an `Op::Conflict` event by the hub (the text itself is the Eg-walker's, by chars, so no
//! side's change is lost). Which events a conflict names, and how the file's size picks the mode, are in the docs of
//! `docs/develop/streams.md`.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::ops::Range;
use std::sync::Arc;

use skra::{DocId, Event, EventId, Op, StreamId, Version};

use crate::coarse::{CoarseWhy, MergeMode, conflict_clusters, line_starts, merge_mode};
use crate::egwalker::XfOp;
use crate::engine::DocEngine;
use crate::store::{Store, doc_of, is_text, maximal, same_event, writer_hex};
use crate::stream_state::StreamEvent;
use crate::types::{Cause, MergeReport, StreamState, TakeFrom};

/// What the merge found for one document both streams changed.
struct DocMerge {
    doc: DocId,
    mode: MergeMode,
    base: Vec<EventId>,
    /// Each conflict: the lines of the common text, and the events of each side that touch them.
    clusters: Vec<(Range<usize>, [Vec<EventId>; 2])>,
}

fn text_events<'a>(
    list: &'a [Arc<Event>],
    doc: DocId,
) -> impl Iterator<Item = &'a Arc<Event>> + 'a {
    list.iter()
        .filter(move |e| is_text(&e.op) && doc_of(&e.op) == Some(doc))
}

fn string_of(chars: &[char]) -> String {
    chars.iter().collect()
}

/// The events of `ops` (the ops of one side since the common version) that touch the chars `rs..re` of the common text. The
/// region moves as the ops before it change the text; an op at its edge touches it.
fn touched(te: &DocEngine, ops: &[XfOp], rs: usize, re: usize) -> Vec<EventId> {
    let (mut rs, mut re) = (rs, re);
    let mut out: Vec<EventId> = Vec::new();
    let mut mark = |lv| {
        if let Some(id) = te.event_of(lv)
            && !out.contains(&id)
        {
            out.push(id);
        }
    };
    for op in ops {
        match *op {
            XfOp::Ins { pos, lv, len } => {
                if pos < rs {
                    rs += len;
                    re += len;
                } else if pos <= re {
                    mark(lv);
                    re += len;
                }
            }
            XfOp::Del { pos, len, lv } => {
                let end = pos + len;
                let (ov_s, ov_e) = (pos.max(rs), end.min(re));
                if ov_s < ov_e {
                    mark(lv);
                }
                let before = end.min(rs).saturating_sub(pos);
                let overlap = ov_e.saturating_sub(ov_s);
                rs -= before;
                re -= before + overlap;
            }
        }
    }
    out
}

impl Store {
    /// The merge of the document `doc`: its texts, the mode its size gives, and its conflicts. `new` are the events of the
    /// other stream that this one has not.
    fn merge_doc(
        &mut self,
        b: &saman::Blocking,
        into: StreamId,
        list_into: &[Arc<Event>],
        list_from: &[Arc<Event>],
        new: &[Arc<Event>],
        doc: DocId,
    ) -> villa::Result<DocMerge> {
        self.ensure_view(b, into)?;
        let snap = self.snapshot_of(into)?;
        let base_text = snap
            .as_ref()
            .and_then(|s| s.docs.iter().find(|d| d.0 == doc))
            .map(|d| d.3.clone());
        let mut te = DocEngine::new(base_text.as_deref(), snap.is_some())?;
        for e in text_events(list_into, doc) {
            te.add(e)?;
        }
        for e in text_events(new, doc) {
            te.add(e)?;
        }
        let ids_from: HashSet<EventId> = text_events(list_from, doc).map(|e| e.id).collect();
        let a_events: Vec<&Event> = text_events(list_into, doc).map(|e| &**e).collect();
        let b_events: Vec<&Event> = text_events(list_from, doc).map(|e| &**e).collect();
        let common: Vec<&Event> = a_events
            .iter()
            .filter(|e| ids_from.contains(&e.id))
            .copied()
            .collect();
        let (base_ids, a_ids, b_ids) = (
            maximal(common.iter().copied()),
            maximal(a_events.iter().copied()),
            maximal(b_events.iter().copied()),
        );
        let (base_f, a_f, b_f) = (
            te.frontier_of(&base_ids.0)?,
            te.frontier_of(&a_ids.0)?,
            te.frontier_of(&b_ids.0)?,
        );
        let base_chars = te.text_at(&base_f)?;
        let (base_s, a_s, b_s) = (
            string_of(&base_chars),
            string_of(&te.text_at(&a_f)?),
            string_of(&te.text_at(&b_f)?),
        );
        let mode = merge_mode(
            a_s.len().max(b_s.len()) as u64,
            self.coarse_above(into),
            &self.budget,
        );
        let ids_a: HashSet<EventId> = a_events.iter().map(|e| e.id).collect();
        let only_a: Vec<EventId> = a_events
            .iter()
            .filter(|e| !ids_from.contains(&e.id))
            .map(|e| e.id)
            .collect();
        let only_b: Vec<EventId> = b_events
            .iter()
            .filter(|e| !ids_a.contains(&e.id))
            .map(|e| e.id)
            .collect();
        let starts = line_starts(&base_s);
        let mut clusters = Vec::new();
        let ranges = conflict_clusters(&base_s, &a_s, &b_s);
        let (ops_a, ops_b) = if ranges.is_empty() || matches!(mode, MergeMode::Lines(_)) {
            (Vec::new(), Vec::new())
        } else {
            (
                te.ops_between(&base_f, &a_f, base_chars.len())?,
                te.ops_between(&base_f, &b_f, base_chars.len())?,
            )
        };
        for r in ranges {
            let sides = match mode {
                MergeMode::Chars => {
                    let (rs, re) = (starts[r.start], starts[r.end.min(starts.len() - 1)]);
                    [touched(&te, &ops_a, rs, re), touched(&te, &ops_b, rs, re)]
                }
                MergeMode::Lines(_) => [only_a.clone(), only_b.clone()],
            };
            clusters.push((r, sides));
        }
        Ok(DocMerge {
            doc,
            mode,
            base: base_ids.0,
            clusters,
        })
    }

    /// The events of `from` that `into` does not have, and never a silent skip of another one. An id is one event in the
    /// whole store; streams that an older drgnx wrote can have two under one id, and then nothing is merged.
    fn news_of(
        &self,
        into: StreamId,
        from: StreamId,
        list_into: &[Arc<Event>],
        list_from: &[Arc<Event>],
    ) -> villa::Result<Vec<Arc<Event>>> {
        let refuse = |id: &EventId, why: &str| {
            villa::Error::conflict(format!(
                "streams {} and {}: {why} (writer {}, number {}): nothing is merged, and the text of both streams \
                 stays readable in each",
                into.0,
                from.0,
                writer_hex(id.writer),
                id.seq
            ))
        };
        let held: HashMap<EventId, &Event> = list_into.iter().map(|e| (e.id, &**e)).collect();
        let folded = self.folded(into, None)?;
        // what a compaction folded out of `from`, or out of a stream above it, is no event of its list: `into` must have
        // it, else the merge would leave it behind
        if let Some(id) = self
            .folded(from, None)?
            .ids()
            .find(|id| !folded.holds(id) && !held.contains_key(id))
        {
            return Err(refuse(
                &id,
                "a compaction has folded an event of the second, which the first has not",
            ));
        }
        let own = &self.parts(from)?.1.known;
        let mut new = Vec::new();
        for ev in list_from {
            match held.get(&ev.id) {
                // one of the two may hold the text that the other has redacted
                Some(h) if same_event(h, ev) || same_event(ev, h) => {}
                Some(_) => return Err(refuse(&ev.id, "each has another event under one id")),
                None if folded.unsure(&ev.id) && own.contains(&ev.id) => {
                    return Err(refuse(
                        &ev.id,
                        "an older compaction cannot say whether the first has an event of the second",
                    ));
                }
                None if folded.holds(&ev.id) => {}
                None => new.push(ev.clone()),
            }
        }
        Ok(new)
    }

    /// Takes the events of stream `from` that stream `into` has not, in one commit, and merges `from` into `into`. A
    /// document both streams changed is read for conflicts; each conflict is an event in `into`'s log.
    pub fn merge(
        &mut self,
        b: &saman::Blocking,
        into: StreamId,
        from: StreamId,
    ) -> villa::Result<MergeReport> {
        let started = stund::Instant::now();
        if into == from {
            return Err(villa::Error::conflict(
                "a stream is never merged into itself",
            ));
        }
        for s in [into, from] {
            if !matches!(self.stream(s)?.state, StreamState::Open { .. }) {
                return Err(villa::Error::conflict(format!(
                    "stream {} is merged or closed: it is not merged again",
                    s.0
                )));
            }
        }
        let list_into = self.list(b, into)?;
        let list_from = self.list(b, from)?;
        let ids_from: HashSet<EventId> = list_from.iter().map(|e| e.id).collect();
        let new = self.news_of(into, from, &list_into, &list_from)?;
        let new_docs: BTreeSet<DocId> = new
            .iter()
            .filter(|e| is_text(&e.op))
            .filter_map(|e| doc_of(&e.op))
            .collect();
        let a_docs: HashSet<DocId> = list_into
            .iter()
            .filter(|e| is_text(&e.op) && !ids_from.contains(&e.id))
            .filter_map(|e| doc_of(&e.op))
            .collect();
        let mut merges: Vec<DocMerge> = Vec::new();
        for doc in new_docs.iter().filter(|d| a_docs.contains(d)) {
            merges.push(self.merge_doc(b, into, &list_into, &list_from, &new, *doc)?);
        }
        let hub = self.hub;
        let mut seq = self.next_seq(hub)?;
        let now = self.now_ms();
        let mut batch: Vec<Event> = new.iter().map(|e| (**e).clone()).collect();
        let mut conflicts = Vec::new();
        for m in &merges {
            for (range, sides) in &m.clusters {
                let id = EventId { writer: hub, seq };
                seq += 1;
                conflicts.push(id);
                batch.push(Event {
                    id,
                    parents: Version::default(),
                    task: None,
                    time_ms: now,
                    op: Op::Conflict {
                        doc: m.doc,
                        base: Version::of(m.base.clone()),
                        sides: sides.clone(),
                        lines: range.start as u64..range.end as u64,
                    },
                });
            }
        }
        let at = maximal(list_into.iter().map(|e| &**e).chain(batch.iter()));
        let mut staged = self.stage(b, into, &batch, &Cause::default(), TakeFrom::Merge)?;
        for m in &merges {
            if let MergeMode::Lines(CoarseWhy::AboveBudget { allowed }) = m.mode {
                staged.tw.notices.push((
                    format!("coarse-budget:{}", m.doc.0),
                    format!(
                        "A file is too large for the merge's memory ({allowed} bytes at most): it was judged by lines."
                    ),
                ));
            }
        }
        let docs: BTreeSet<DocId> = staged.tw.docs.iter().map(|d| d.0).collect();
        let ev = StreamEvent::Merge {
            from,
            at: at.clone(),
            take: staged.tw.clone(),
        };
        self.run(into, &ev, &[into, from], docs)?;
        if let (Some(w), Some(log)) = (&staged.written, self.logs.get_mut(&into)) {
            log.commit(w, &staged.evs);
        }
        let modes: BTreeMap<DocId, MergeMode> = merges.iter().map(|m| (m.doc, m.mode)).collect();
        Ok(MergeReport {
            version: at,
            conflicts,
            took: started.elapsed(),
            modes: modes.into_iter().collect(),
        })
    }
}
