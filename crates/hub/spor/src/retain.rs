//! Compaction: the events at the start of a stream's log are folded into a snapshot, one step at a time.
//!
//! A step folds whole segments from the start of the log, never the active one. The folded events are the ones in the causal
//! past of every version to keep (the accepted versions, and the base of every fork of the stream), and the fold must leave
//! the rest of the log valid: an event that is left must see all of the folded events of its document (or none), because its
//! parents that are folded stand for the snapshot's text. The snapshot is the text of every document at the folded events'
//! version. What is left of the stream (its seals, causes, folded numbers and index) is rewritten in the same transaction.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::Arc;

use skra::{DocId, Event, EventId, Op, Snapshot, StreamId, Version, WriterId};

use crate::db;
use crate::store::{Crash, PathIndex, Store, doc_of, is_text, maximal, past_of};
use crate::stream_state::{RewriteWrite, StreamEvent, parse_version};
use crate::types::{Stream, StreamState};

/// What a compaction keeps: the versions that must stay readable. The base of every fork of the stream is kept as well.
pub struct Keep {
    pub versions: Vec<Version>,
}

/// One step's result.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// `folded` events were folded; more can be.
    More { folded: u32 },
    /// Nothing more can be folded; `freed` bytes went in this step.
    Done { freed: u64 },
}

/// The bases of the forks of `s`.
fn fork_bases(st: &Store, s: StreamId) -> villa::Result<Vec<Version>> {
    let mut q = st
        .owned
        .conn()
        .prepare("select base_version from streams where parent = ?1")
        .map_err(db)?;
    let rows = q
        .query_map([s.0 as i64], |r| r.get::<_, String>(0))
        .map_err(db)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(db)?;
    rows.iter()
        .map(|t| {
            serde_json::from_str::<serde_json::Value>(t)
                .ok()
                .and_then(|v| parse_version(&v))
                .ok_or_else(|| villa::Error::invalid("a fork's base version does not read"))
        })
        .collect()
}

/// For each document, the maximal events of `evs` that are text events of it.
fn doc_maxima(evs: &[Arc<Event>]) -> HashMap<DocId, HashSet<EventId>> {
    let mut by_doc: HashMap<DocId, Vec<&Event>> = HashMap::new();
    for e in evs.iter().filter(|e| is_text(&e.op)) {
        if let Some(d) = doc_of(&e.op) {
            by_doc.entry(d).or_default().push(e);
        }
    }
    by_doc
        .into_iter()
        .map(|(d, es)| (d, maximal(es.iter().copied()).0.into_iter().collect()))
        .collect()
}

/// The numbers of `evs`, for each writer in runs with no gap: `(writer, first, last)`.
fn ranges(evs: &[Arc<Event>]) -> Vec<(WriterId, u64, u64)> {
    let ids: BTreeSet<(WriterId, u64)> = evs.iter().map(|e| (e.id.writer, e.id.seq)).collect();
    let mut out: Vec<(WriterId, u64, u64)> = Vec::new();
    for (w, seq) in ids {
        match out.last_mut() {
            Some((lw, _, last)) if *lw == w && *last + 1 == seq => *last = seq,
            _ => out.push((w, seq, seq)),
        }
    }
    out
}

/// Whether the first `upto` events of `list` may be folded: no conflict in them is open, and what is left (and every version
/// to keep) sees the folded events of a document all or none.
fn fold_ok(list: &[Arc<Event>], upto: usize, versions: &[Version]) -> bool {
    let resolved: HashSet<EventId> = list
        .iter()
        .filter_map(|e| match &e.op {
            Op::Resolve { conflict, .. } => Some(*conflict),
            _ => None,
        })
        .collect();
    let (folded, rest) = list.split_at(upto);
    if folded
        .iter()
        .any(|e| matches!(e.op, Op::Conflict { .. }) && !resolved.contains(&e.id))
    {
        return false;
    }
    let in_f: HashSet<EventId> = folded.iter().map(|e| e.id).collect();
    let maxima = doc_maxima(folded);
    let sees_all_or_none = |doc: DocId, seen: HashSet<EventId>| {
        seen.is_empty() || maxima.get(&doc).is_some_and(|m| *m == seen)
    };
    for e in rest.iter().filter(|e| is_text(&e.op)) {
        let Some(doc) = doc_of(&e.op) else { continue };
        let seen: HashSet<EventId> = e
            .parents
            .0
            .iter()
            .filter(|p| in_f.contains(p))
            .copied()
            .collect();
        if !sees_all_or_none(doc, seen) {
            return false;
        }
    }
    for v in versions {
        let past = past_of(list, v);
        let in_past: Vec<Arc<Event>> = list
            .iter()
            .zip(&past)
            .filter(|(_, p)| **p)
            .map(|(e, _)| e.clone())
            .collect();
        for (doc, frontier) in doc_maxima(&in_past) {
            let seen: HashSet<EventId> =
                frontier.into_iter().filter(|i| in_f.contains(i)).collect();
            if !sees_all_or_none(doc, seen) {
                return false;
            }
        }
    }
    true
}

/// A fork that can still be merged, or that has one below it, is not compacted: a merge reads the events of its list, and
/// does not find what a compaction has folded out of them. A trunk is: each fork's base is kept.
fn refuse_forks(st: &Store, s: StreamId) -> villa::Result<()> {
    let row = st.stream(s)?;
    if row.parent.is_none() {
        return Ok(());
    }
    let all = st.streams()?;
    let parent: HashMap<StreamId, Option<StreamId>> =
        all.iter().map(|r| (r.id, r.parent)).collect();
    let under = |mut at: StreamId| loop {
        match parent.get(&at).copied().flatten() {
            Some(p) if p == s => return true,
            Some(p) => at = p,
            None => return false,
        }
    };
    let open = |r: &Stream| matches!(r.state, StreamState::Open { .. });
    if open(&row) || all.iter().any(|r| open(r) && under(r.id)) {
        return Err(villa::Error::conflict(format!(
            "stream {} is a fork that is open or has an open fork: it is not compacted",
            s.0
        )));
    }
    Ok(())
}

/// Folds some of the first segments of stream `s`'s log into its snapshot: at most `max_events` events, in whole segments (one
/// segment at least). `Done` when there is nothing more to fold.
pub fn compact_step(
    b: &saman::Blocking,
    st: &mut Store,
    s: StreamId,
    keep: &Keep,
    max_events: u32,
) -> villa::Result<Step> {
    refuse_forks(st, s)?;
    st.ensure_view(b, s)?;
    let list = st.list(b, s)?;
    let (pn, counts): (usize, Vec<usize>) = {
        let (p, l) = st.parts(s)?;
        (
            p.events.len(),
            l.segs.iter().map(|m| m.count as usize).collect(),
        )
    };
    if counts.len() < 2 {
        return Ok(Step::Done { freed: 0 });
    }
    let mut versions = keep.versions.clone();
    versions.extend(fork_bases(st, s)?);
    let mut core = vec![true; list.len()];
    for v in &versions {
        for (c, p) in core.iter_mut().zip(past_of(&list, v)) {
            *c &= p;
        }
    }
    // the segments (not the active one) whose events are all in every kept version's past
    let mut full_k = 0;
    let mut at = pn;
    for (i, n) in counts[..counts.len() - 1].iter().enumerate() {
        if !core[at..at + n].iter().all(|c| *c) {
            break;
        }
        at += n;
        full_k = i + 1;
    }
    let mut chosen: Option<(usize, usize)> = None;
    let first_with_events = (1..=full_k).find(|k| counts[..*k].iter().sum::<usize>() > 0);
    if let Some(first) = first_with_events {
        for k in (first..=full_k).rev() {
            let m: usize = counts[..k].iter().sum();
            if m == 0 || (m > max_events as usize && k > first) {
                continue;
            }
            if fold_ok(&list, pn + m, &versions) {
                chosen = Some((k, m));
                break;
            }
        }
    }
    let Some((k, m)) = chosen else {
        return Ok(Step::Done { freed: 0 });
    };
    let upto = pn + m;
    let folded = &list[..upto];
    let snapshot = snapshot_at(b, st, s, &list, upto)?;
    let gone = ranges(&list[pn..upto]);
    debug_assert!(!folded.is_empty());
    // new files under temporary names; nothing else changes until the transaction has committed (spec 4.7.1)
    let (prepared, freed) = st
        .logs
        .get(&s)
        .ok_or_else(|| villa::Error::internal("a stream is not loaded"))?
        .fold_prepare(b, k, snapshot)?;
    if st.crash_at(Crash::AfterNewFiles) {
        return Err(Store::crashed(Crash::AfterNewFiles));
    }
    let seals = st.seals_after(s, m)?;
    let docs = st
        .logs
        .get(&s)
        .ok_or_else(|| villa::Error::internal("a stream is not loaded"))?
        .index_after(b, &prepared)?;
    let committed = prepared.committed();
    let rewrite = StreamEvent::Rewrite(RewriteWrite {
        seals,
        folded: gone,
        docs,
        committed,
    });
    if let Err(e) = st.run(s, &rewrite, &[s], std::collections::BTreeSet::new()) {
        if let Some(log) = st.logs.get(&s) {
            log.discard(b, &prepared)?;
        }
        return Err(e);
    }
    if st.crash_at(Crash::AfterCommit) {
        return Err(Store::crashed(Crash::AfterCommit));
    }
    let stop_mid = st.crash_at(Crash::MidApply);
    st.logs
        .get_mut(&s)
        .ok_or_else(|| villa::Error::internal("a stream is not loaded"))?
        .apply(b, prepared, stop_mid)?;
    st.forget_reads();
    if k < full_k {
        Ok(Step::More {
            folded: u32::try_from(m).unwrap_or(u32::MAX),
        })
    } else {
        Ok(Step::Done { freed })
    }
}

/// The text of every document of stream `s` at the version of the first `upto` events of its list.
fn snapshot_at(
    b: &saman::Blocking,
    st: &mut Store,
    s: StreamId,
    list: &[Arc<Event>],
    upto: usize,
) -> villa::Result<Snapshot> {
    let old = st.snapshot_of(s)?;
    let mut idx = PathIndex::new(old.as_ref());
    for e in &list[..upto] {
        idx.apply(e);
    }
    let maxima = doc_maxima(&list[..upto]);
    let at = maximal(list[..upto].iter().map(|e| &**e));
    let mut docs = Vec::with_capacity(idx.paths.len());
    for (path, doc) in &idx.paths {
        let bytes = idx.bytes.get(doc).copied().unwrap_or(false);
        let text: String = match maxima.get(doc) {
            Some(ids) => {
                let ids: Vec<EventId> = ids.iter().copied().collect();
                let eng = st.engine(b, s, *doc)?;
                let f = eng.frontier_of(&ids)?;
                eng.text_at(&f)?.into_iter().collect()
            }
            None => old
                .as_ref()
                .and_then(|o| o.docs.iter().find(|d| d.0 == *doc))
                .map(|d| d.3.clone())
                .unwrap_or_default(),
        };
        docs.push((*doc, path.clone(), bytes, text));
    }
    Ok(Snapshot { at, docs })
}

impl Store {
    /// The seals of stream `s` that are left when its first `folded` events are gone.
    pub(crate) fn seals_after(&self, s: StreamId, folded: usize) -> villa::Result<Vec<skra::Seal>> {
        let all = self.seal_rows(s)?;
        let mut gone = 0usize;
        let mut i = 0;
        while gone < folded && i < all.len() {
            gone += all[i].count as usize;
            i += 1;
        }
        if gone != folded {
            return Err(villa::Error::internal(
                "the seals of a stream do not end where its fold does",
            ));
        }
        Ok(all[i..].to_vec())
    }

    /// The seal rows of stream `s`, in the log's order.
    pub(crate) fn seal_rows(&self, s: StreamId) -> villa::Result<Vec<skra::Seal>> {
        let mut st = self
            .owned
            .conn()
            .prepare("select first_writer, first_seq, count, hash, sig from seals where stream = ?1 order by rowid")
            .map_err(db)?;
        let rows = st
            .query_map([s.0 as i64], |r| {
                Ok((
                    r.get::<_, Vec<u8>>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, Vec<u8>>(3)?,
                    r.get::<_, Vec<u8>>(4)?,
                ))
            })
            .map_err(db)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(db)?;
        let bad = || villa::Error::invalid("a seal row in streams.db is not well formed");
        rows.into_iter()
            .map(|(w, seq, count, hash, sig)| {
                Ok(skra::Seal {
                    first: EventId {
                        writer: WriterId(w.try_into().map_err(|_| bad())?),
                        seq: seq as u64,
                    },
                    count: count as u32,
                    hash: hash.try_into().map_err(|_| bad())?,
                    sig: sig.try_into().map_err(|_| bad())?,
                })
            })
            .collect()
    }
}
