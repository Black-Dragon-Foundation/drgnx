//! Journal intake: the editors' journals into the store. The hub reads (`skra::Journal::read_checked`) and never writes.
//!
//! Each document's journal is read from the position in the store's own `journal_pos` row. The events are grouped by task, each
//! group goes to its stream, and the new position is committed with the last group. A hub that ended between two groups reads
//! the earlier group again: the store drops an event it has, so nothing is taken twice.
//!
//! **What intake does not take, and where it goes** (spec 4.7.1):
//! - A record that is whole but is no record is skipped: a `quarantine` row, written with the take that moves the position
//!   past it, one notice for the document, and the document in the take's change on the bus.
//! - An event whose parent the stream lacks waits (the parent can come later, from another writer) while the others are
//!   taken. The wait keeps no state of its own that matters: the position stays before the journal's unread part, so the next
//!   pass reads the event again; only the first time an event was seen is kept, in memory, for the time limit. When the
//!   document has more waiting events than the bound, or one waited past the limit, it is quarantined as a missing parent.

use super::sessions::{head_branch, repo_branch};
use bru::Top;
use spor::RepoBranch;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use skra::{
    BadRecord, BadWhy, DocId, Event, EventId, Intake, Journal, MarkWhat, Op, StreamId, TaskId,
    content_hash,
};
use spor::{Cause, Crash, JournalBase, Store, TakeFrom, Taken};

use super::anchor::{self, ANCHOR_LIMIT, Files, NO_LIST, Saved, is_text};
use super::{Quarantined, Service};

/// Events one document may have waiting for a parent, by default.
const HOLD_MAX: usize = 1024;
/// How long an event waits for its parent, by default.
const HOLD_LIMIT: Duration = Duration::from_secs(30);

/// The wait of events for their parents: its bounds, and when each waiting event was first seen (by journal folder, document
/// and event). The times are derived, not truth: a hub that restarts reads the journal again and starts the clock again.
pub(super) struct Waits {
    bounds: Mutex<(usize, Duration)>,
    seen: Mutex<BTreeMap<(PathBuf, DocId, EventId), u64>>,
    /// A file above this size is not read.
    limit: Mutex<u64>,
}

impl Default for Waits {
    fn default() -> Waits {
        Waits {
            bounds: Mutex::new((HOLD_MAX, HOLD_LIMIT)),
            seen: Mutex::new(BTreeMap::new()),
            limit: Mutex::new(ANCHOR_LIMIT),
        }
    }
}

impl Waits {
    pub(super) fn limit(&self) -> u64 {
        *saman::lock(&self.limit)
    }

    pub(super) fn set_limit(&self, limit: u64) {
        *saman::lock(&self.limit) = limit;
    }

    pub(super) fn set(&self, max: usize, limit: Duration) {
        *saman::lock(&self.bounds) = (max, limit);
    }
}

fn now_ms() -> u64 {
    stund::wall()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

/// The documents that have a journal under `root`: one folder for each, named by the document's id in 16 hex digits.
pub(super) fn docs_in(b: &saman::Blocking, root: &Path) -> villa::Result<Vec<DocId>> {
    let rd = match eitri::fs::read_dir(b, root) {
        Ok(rd) => rd,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e.into()),
    };
    let mut docs = Vec::new();
    for entry in rd {
        let name = entry?.file_name();
        if let Some(n) = name
            .to_str()
            .filter(|s| s.len() == 16)
            .and_then(|s| u64::from_str_radix(s, 16).ok())
        {
            docs.push(DocId(n));
        }
    }
    docs.sort();
    Ok(docs)
}

/// A journal's events and where each one is.
type Placed = (Vec<Event>, Vec<(u32, u64)>);

/// The first event number that is not exact in JSON.
const SEQ_LIMIT: u64 = 1 << 53;

/// The events of a journal that are set aside, so that a later one that stands on one of them goes the same way.
#[derive(Default)]
struct Aside {
    /// Ids that the stream has for another event: only their own writer means the set-aside one.
    reused: BTreeSet<EventId>,
    /// Set aside for what they stand on: the stream does not have them.
    stood: BTreeSet<EventId>,
    /// With no version for the text they were typed on.
    unanchored: BTreeSet<EventId>,
}

impl Aside {
    /// From the journal's rows of the quarantine.
    fn of(
        b: &saman::Blocking,
        st: &mut Store,
        branch: &RepoBranch,
        known: &[BadRecord],
    ) -> villa::Result<Aside> {
        let mut aside = Aside::default();
        // the clashed events of each stream: the store is asked once for each, however many rows there are
        let mut clashed: BTreeMap<u64, Vec<Event>> = BTreeMap::new();
        let mut streams: BTreeMap<Option<TaskId>, StreamId> = BTreeMap::new();
        for k in known {
            match &k.why {
                BadWhy::Clash { event } => {
                    let s = match streams.get(&event.task) {
                        Some(s) => *s,
                        None => {
                            let s = st.stream_for(b, event.task, branch)?;
                            streams.insert(event.task, s);
                            s
                        }
                    };
                    clashed.entry(s.0).or_default().push(event.clone());
                }
                BadWhy::Unanchored { event } => {
                    aside.unanchored.insert(event.id);
                }
                _ => {}
            }
        }
        for (s, events) in clashed {
            let held: BTreeSet<usize> = st.clashes(b, StreamId(s), &events)?.into_iter().collect();
            for (i, event) in events.iter().enumerate() {
                if held.contains(&i) {
                    aside.reused.insert(event.id);
                } else {
                    aside.stood.insert(event.id);
                }
            }
        }
        Ok(aside)
    }

    fn clashes(&self) -> bool {
        !self.reused.is_empty() || !self.stood.is_empty()
    }
}

/// Takes the events that cannot be taken out of a journal's events and into `bad`: a number of [`SEQ_LIMIT`] or more, an id
/// that another event has, one with no version to stand on, and each later one that stands on such an event (its parent,
/// or, with no parent and no version from a `Base`, the new file that did not land). `as_typed`: the events as the journal
/// has them, which the quarantine keeps. `anchored`: the events whose parents a `Base` gave.
#[allow(clippy::too_many_arguments)]
fn set_aside(
    b: &saman::Blocking,
    st: &mut Store,
    branch: &RepoBranch,
    (events, at): Placed,
    as_typed: &HashMap<EventId, Event>,
    anchored: &BTreeSet<EventId>,
    aside: &mut Aside,
    bad: &mut Vec<BadRecord>,
) -> villa::Result<Placed> {
    let mut streams: BTreeMap<u64, Vec<usize>> = BTreeMap::new();
    for (i, ev) in events.iter().enumerate() {
        let s = st.stream_for(b, ev.task, branch)?;
        streams.entry(s.0).or_default().push(i);
    }
    let mut clashed = BTreeSet::new();
    for (s, of) in streams {
        let evs: Vec<Event> = of.iter().map(|i| events[*i].clone()).collect();
        for i in st.clashes(b, StreamId(s), &evs)? {
            clashed.extend(of.get(i).copied());
        }
    }
    let mut kept: Placed = (Vec::new(), Vec::new());
    for (i, (ev, (segment, offset))) in events.into_iter().zip(at).enumerate() {
        let typed = || as_typed.get(&ev.id).unwrap_or(&ev).clone();
        let parents = &ev.parents.0;
        let stands = parents.iter().any(|p| {
            aside.stood.contains(p) || (p.writer == ev.id.writer && aside.reused.contains(p))
        }) || (parents.is_empty() && !anchored.contains(&ev.id) && aside.clashes());
        // an event with no parent is of an empty document: one with no `Base` under it that is at another place, or takes
        // text away, fits no text, and would make the whole document unreadable
        let misfit = parents.is_empty()
            && !anchored.contains(&ev.id)
            && match &ev.op {
                Op::Insert { pos, .. } => *pos > 0,
                Op::Delete { .. } => true,
                _ => false,
            };
        let why = if ev.id.seq >= SEQ_LIMIT {
            BadWhy::Undecodable("an event number of 2^53 or more".to_owned())
        } else if misfit
            || aside.unanchored.contains(&ev.id)
            || parents.iter().any(|p| aside.unanchored.contains(p))
        {
            aside.unanchored.insert(ev.id);
            BadWhy::Unanchored { event: typed() }
        } else if clashed.contains(&i) {
            aside.reused.insert(ev.id);
            BadWhy::Clash { event: typed() }
        } else if stands {
            aside.stood.insert(ev.id);
            BadWhy::Clash { event: typed() }
        } else {
            kept.0.push(ev);
            kept.1.push((segment, offset));
            continue;
        };
        bad.push(BadRecord {
            segment,
            offset,
            why,
        });
    }
    Ok(kept)
}

/// One project of the intake: its journal folder ROOT and its BRANCH.
struct Project<'a> {
    root: &'a Path,
    dir: &'a Path,
    branch: &'a RepoBranch,
}

/// The document an event is of.
fn doc_of(op: &mut Op) -> Option<&mut DocId> {
    match op {
        Op::Create { doc, .. }
        | Op::Insert { doc, .. }
        | Op::Delete { doc, .. }
        | Op::Remove { doc }
        | Op::Conflict { doc, .. } => Some(doc),
        _ => None,
    }
}

/// One document's journal (of project P) into the store.
#[allow(clippy::too_many_arguments)]
fn intake_doc(
    b2: &saman::Blocking,
    st: &mut Store,
    p: Project<'_>,
    doc: DocId,
    cause: &Cause,
    waits: &Waits,
    files: &Files,
    told: &(dyn Fn(&Quarantined) + Send + Sync),
) -> villa::Result<Taken> {
    let Project { root, dir, branch } = p;
    let from = st.journal_pos(root, doc)?.unwrap_or_default();
    let Intake {
        events,
        at,
        pos,
        mut bad,
        marks,
    } = Journal::read_checked(b2, root, doc, from)?;
    let mut sum = Taken::default();
    if events.is_empty() && marks.is_empty() && pos == from {
        return Ok(sum);
    }
    // the records that are rows already (a pass that did not move the position reads them again) are not told again,
    // and an event that was quarantined is not taken when a later pass reads it again
    let known: Vec<BadRecord> = st.quarantined(root, doc)?;
    let rows = st.journal_bases(root, doc)?;
    // the `Base` that the first events of this read stand on
    let mut base: Option<JournalBase> = rows
        .iter()
        .rev()
        .find(|r| (r.segment, r.offset) < (from.segment, from.offset))
        .cloned();
    let journal = anchor::Journal {
        events: &events,
        marks: &marks,
    };
    let as_typed: HashMap<EventId, Event> = events.iter().map(|e| (e.id, e.clone())).collect();
    let mut aside = Aside::of(b2, st, branch, &known)?;
    let (max, limit) = *saman::lock(&waits.bounds);
    let now = now_ms();
    let mut waiting: BTreeSet<EventId> = BTreeSet::new();
    // a save whose file is not written yet: the position stays, so the next pass reads it again
    let mut held_save = false;
    // the last typed event that the pass gave the store
    let mut typed: Option<EventId> = None;
    let mut next = 0;
    // one part of the journal for each mark, and one for what comes after the last: the records are taken in the order
    // the editor wrote them, so a save and a `Base` find the store as it was for them
    for (i, mark) in marks.iter().map(Some).chain([None]).enumerate() {
        let end = mark.map_or(events.len(), |m| m.at);
        let (mut part, place): Placed = events[next..end]
            .iter()
            .cloned()
            .zip(at[next..end].iter().copied())
            .filter(|(_, (segment, offset))| {
                !known
                    .iter()
                    .any(|k| k.segment == *segment && k.offset == *offset)
            })
            .unzip();
        next = end;
        let last = i == marks.len();
        // the journal names its document by the editor's id: the events go to the stream's document of its `Base`
        if let Some(row) = &base {
            for ev in &mut part {
                if let Some(of) = doc_of(&mut ev.op)
                    && *of == doc
                {
                    *of = row.stream_doc;
                }
            }
        }
        // typing goes to the branch of the text that it stands on: the checkout can be on another one by now
        let typed_on = match &base {
            Some(row) => st.repo_branch_of(row.stream)?,
            None => None,
        };
        let here = typed_on.as_ref().unwrap_or(branch);
        if !part.is_empty() || last {
            let (anchored, out) = match &base {
                Some(row) => anchor::stand(row, &mut part),
                None => Default::default(),
            };
            aside.unanchored.extend(out);
            let anchored: BTreeSet<EventId> = anchored.into_iter().collect();
            let before = bad.len();
            let (part, place) = set_aside(
                b2,
                st,
                here,
                (part, place),
                &as_typed,
                &anchored,
                &mut aside,
                &mut bad,
            )?;
            // events kept out: the text is not known, also when it was until now
            if bad[before..]
                .iter()
                .any(|k| matches!(k.why, BadWhy::Clash { .. }))
            {
                st.mark_unknown(root, doc, "an event of the typing has the id of another")?;
            }
            if let Some(row) = &mut base
                && row
                    .why
                    .as_deref()
                    .is_none_or(|why| why == spor::CHANGED_OUTSIDE)
                && bad[before..]
                    .iter()
                    .any(|k| matches!(k.why, BadWhy::Unanchored { .. }))
            {
                row.why = Some(spor::CHANGED_OUTSIDE.to_owned());
                st.mark_unknown(root, doc, spor::CHANGED_OUTSIDE)?;
                st.put_journal_base(root, doc, row)?;
            }
            let place: HashMap<EventId, (u32, u64)> = part
                .iter()
                .map(|e| e.id)
                .zip(place.iter().copied())
                .collect();
            let mut groups: Vec<(Option<TaskId>, Vec<Event>)> = Vec::new();
            for ev in part {
                match groups.iter_mut().find(|g| g.0 == ev.task) {
                    Some(g) => g.1.push(ev),
                    None => groups.push((ev.task, vec![ev])),
                }
            }
            if groups.is_empty() && last {
                groups.push((None, Vec::new()));
            }
            // what each group's stream can take now, and what waits for a parent: the store's steps run before the
            // waiting table is taken
            let mut splits = Vec::new();
            for (task, evs) in groups {
                let s = st.stream_for(b2, task, here)?;
                let split = st.split_ready(b2, s, &evs)?;
                splits.push((s, split));
            }
            let mut ready: Vec<(StreamId, Vec<Event>)> = Vec::new();
            let mut seen = saman::lock(&waits.seen);
            for (s, split) in splits {
                for (ev, parent) in split.held {
                    let first = *seen.entry((root.to_path_buf(), doc, ev.id)).or_insert(now);
                    let over = waiting.len() >= max;
                    if over
                        || now.saturating_sub(first)
                            >= u64::try_from(limit.as_millis()).unwrap_or(u64::MAX)
                    {
                        let (segment, offset) = place.get(&ev.id).copied().unwrap_or_default();
                        st.mark_unknown(root, doc, "an event of the typing has no parent")?;
                        bad.push(BadRecord {
                            segment,
                            offset,
                            why: BadWhy::MissingParent(parent),
                        });
                    } else {
                        waiting.insert(ev.id);
                    }
                }
                ready.push((s, split.ready));
            }
            drop(seen);
            // with an event waiting, the position stays: the next pass reads from it, and the store drops what it has
            let upto = if last && waiting.is_empty() && !held_save {
                pos
            } else {
                from
            };
            let count = ready.len();
            for (n, (s, evs)) in ready.into_iter().enumerate() {
                let closing = last && n + 1 == count;
                if evs.is_empty() && !closing {
                    continue;
                }
                let records = if closing {
                    for record in bad.iter().filter(|k| !known.contains(k)) {
                        told(&Quarantined {
                            root: root.to_path_buf(),
                            doc,
                            record: record.clone(),
                        });
                    }
                    std::mem::take(&mut bad)
                } else {
                    Vec::new()
                };
                let t = st.take(
                    b2,
                    s,
                    &evs,
                    cause,
                    TakeFrom::JournalChecked {
                        root: root.to_path_buf(),
                        doc,
                        upto,
                        bad: records,
                    },
                )?;
                sum.added += t.added;
                sum.duplicates += t.duplicates;
                sum.version = sum.version.max(t.version);
                if let Some(ev) = evs.iter().rev().find(|e| is_text(&e.op)) {
                    typed = Some(ev.id);
                    if let Some(row) = &mut base
                        && !row.unsaved
                    {
                        row.unsaved = true;
                        st.put_journal_base(root, doc, row)?;
                    }
                    st.crash_point(Crash::AfterEditorTake)?;
                }
            }
        }
        let Some(mark) = mark else {
            continue;
        };
        match &mark.what {
            MarkWhat::Base { hash, path } => {
                if let Some(row) = rows
                    .iter()
                    .find(|r| (r.segment, r.offset) == (mark.segment, mark.offset))
                    .filter(|r| !r.why.as_deref().is_some_and(|w| w.starts_with(NO_LIST)))
                {
                    base = Some(row.clone());
                    continue;
                }
                // the stream of the typing that follows
                let task = events.get(mark.at).and_then(|e| e.task);
                let s = st.stream_for(b2, task, branch)?;
                // one document for one path: a file that the stream holds (a tool made it, or a rename brought it) is
                // that document, whatever the editor calls it
                let at = match path.as_deref().and_then(|p| p.strip_prefix(dir).ok()) {
                    Some(rel) => st.paths(b2, s)?.get(rel).copied().unwrap_or(doc),
                    None => doc,
                };
                let of = anchor::Doc {
                    project: dir,
                    journals: root,
                    id: at,
                    files,
                };
                // whether typing that no file holds is missing from the text of this `Base`
                let mut left_out = match &base {
                    Some(prev) => prev.unsaved && prev.hash != *hash,
                    None => Journal::unsaved_before(b2, root, doc, mark.segment, mark.offset)?,
                };
                if left_out && base.is_none() {
                    let v = st.stream_version(b2, s)?;
                    let text: String = st.doc_at_any(b2, s, at, &v)?.text.iter().collect();
                    left_out = content_hash(text.as_bytes()) != *hash;
                }
                let Some(mut row) = anchor::resolve(
                    b2,
                    st,
                    &of,
                    &journal,
                    mark,
                    *hash,
                    path.as_deref(),
                    s,
                    branch,
                )?
                else {
                    return Ok(sum);
                };
                // nothing is read and nothing after this record is placed; the next pass looks at it again
                if row.why.as_deref().is_some_and(|w| w.starts_with(NO_LIST)) {
                    st.put_journal_base(root, doc, &row)?;
                    return Ok(sum);
                }
                if let Some(prev) = &base
                    && prev.unsaved
                    && prev.hash == *hash
                {
                    row.unsaved = true;
                }
                // typing that the store holds is not in this text: no reader gets the sum of the two, until the user
                // chooses
                // one record for each mark: a save ends the mark, and typing that is left out after it is marked again
                if left_out
                    && !(st.marked(root, doc)? && known.iter().any(|k| k.why == BadWhy::Diverged))
                {
                    let record = BadRecord {
                        segment: mark.segment,
                        offset: mark.offset,
                        why: BadWhy::Diverged,
                    };
                    st.take(
                        b2,
                        s,
                        &[],
                        cause,
                        TakeFrom::JournalChecked {
                            root: root.to_path_buf(),
                            doc,
                            upto: from,
                            bad: vec![record.clone()],
                        },
                    )?;
                    told(&Quarantined {
                        root: root.to_path_buf(),
                        doc,
                        record,
                    });
                }
                // before the row: a pass that finds the row does not look at this record again
                // a `Base` of a text that the hub never saw loses nothing while no typing stands on it and the stream holds
                // the file: the typing that comes later is set aside above, and marks the document then
                // a later `Base` at the same place: nothing was typed on this one, and the later one tells the file
                let superseded = marks[i + 1..]
                    .iter()
                    .any(|m| m.at == mark.at && matches!(m.what, MarkWhat::Base { .. }));
                if let Some(why) = &row.why
                    && !(why == spor::CHANGED_OUTSIDE
                        && (superseded
                            || match &path {
                                Some(path) => anchor::holds_file(b2, st, s, &of, path)?,
                                None => false,
                            }))
                {
                    st.mark_unknown(root, doc, why)?;
                }
                st.put_journal_base(root, doc, &row)?;
                st.crash_point(Crash::AfterBase)?;
                base = Some(row);
            }
            MarkWhat::Saving { upto, hash, done } => {
                // a save that gave a text back has its own row: a pass that reads it again stands on that row
                if let Some(row) = rows
                    .iter()
                    .find(|r| (r.segment, r.offset) == (mark.segment, mark.offset))
                {
                    base = Some(row.clone());
                    continue;
                }
                if let Some(row) = &mut base
                    && !upto.is_some_and(|id| waiting.contains(&id))
                {
                    let save = anchor::Save {
                        mark,
                        upto: *upto,
                        hash: *hash,
                        done: *done,
                        typed,
                    };
                    let of = anchor::Doc {
                        project: dir,
                        journals: root,
                        id: row.stream_doc,
                        files,
                    };
                    match anchor::saved(b2, st, &of, row, &save)? {
                        Saved::Placed => st.put_journal_base(root, doc, row)?,
                        Saved::Differs => {
                            st.mark_unknown(root, doc, "a save is not the hub's text")?;
                            st.put_journal_base(root, doc, row)?;
                        }
                        Saved::Confirmed => {
                            // before the row, as the mark is set: a pass that finds the row does not end it again
                            st.known_again(root, doc)?;
                            st.put_journal_base(root, doc, row)?;
                        }
                        // only the last record of the journal can still be under way
                        Saved::NotYet => {
                            held_save = mark.at == events.len() && i + 1 == marks.len();
                        }
                        Saved::NotRead => return Ok(sum),
                    }
                }
            }
        }
    }
    // an event that is not waiting any more (it landed, or it was quarantined) needs no time kept
    saman::lock(&waits.seen).retain(|k, _| k.0 != root || k.1 != doc || waiting.contains(&k.2));
    if waiting.is_empty() && !held_save {
        st.prune_journal_bases(root, doc, pos)?;
    }
    Ok(sum)
}

/// A document whose journal was not taken: its journal folder, its id and why.
pub(super) type NotTaken = (PathBuf, DocId, String);

/// What one round of an intake did.
pub(super) struct Round {
    pub taken: Taken,
    failed: Vec<NotTaken>,
    /// The projects whose noted cause a batch carried.
    caused: Vec<PathBuf>,
    pub files: Files,
}

/// Every journal of every project in `projects` (journal folder, branch) into the store, as far as `files` lets it. A
/// document whose journal the store refuses is told and left; the others go on. The batches of a journal carry the cause
/// a session noted for it.
pub(super) fn intake_round(
    b: &saman::Blocking,
    st: &mut Store,
    projects: &[(PathBuf, String, PathBuf)],
    causes: &BTreeMap<PathBuf, Cause>,
    waits: &Waits,
    files: Files,
    told: &(dyn Fn(&Quarantined) + Send + Sync),
) -> Round {
    let mut sum = Taken::default();
    let mut failed = Vec::new();
    let mut caused = Vec::new();
    for (root, name, dir) in projects {
        // a stream's paths are from the top of the checkout, and its trunk is of the repository's branch
        let top = Top::of(b, dir);
        // the branch that the checkout is on now; a detached head has none, and keeps the one the project was opened on
        let name = head_branch(b, top.dir()).unwrap_or_else(|| name.clone());
        let (branch, dir) = (&repo_branch(b, dir, &name), top.dir());
        let cause = causes.get(root).cloned().unwrap_or_default();
        let docs = match docs_in(b, root) {
            Ok(d) => d,
            Err(e) => {
                tracing::warn!(root = %root.display(), "streams: a journal folder is not read: {e}");
                continue;
            }
        };
        for doc in docs {
            match intake_doc(
                b,
                st,
                Project { root, dir, branch },
                doc,
                &cause,
                waits,
                &files,
                told,
            ) {
                Ok(t) => {
                    if t.added > 0 {
                        caused.push(root.clone());
                    }
                    sum.added += t.added;
                    sum.duplicates += t.duplicates;
                    sum.version = sum.version.max(t.version);
                }
                Err(e) => {
                    tracing::warn!(
                        root = %root.display(),
                        doc = doc.0,
                        "streams: a journal is not taken: {e}"
                    );
                    failed.push((root.clone(), doc, e.to_string()));
                }
            }
        }
    }
    Round {
        taken: sum,
        failed,
        caused,
        files,
    }
}

/// What the rounds of one intake did together.
#[derive(Default)]
struct Rounds {
    taken: Taken,
    failed: Vec<NotTaken>,
    caused: Vec<PathBuf>,
}

impl Rounds {
    /// Adds a round; the files to read before the next one, if it asked for any.
    fn add(&mut self, round: Round) -> Option<Files> {
        self.taken.added += round.taken.added;
        self.taken.duplicates += round.taken.duplicates;
        self.taken.version = self.taken.version.max(round.taken.version);
        self.caused.extend(round.caused);
        // the last round says it: an earlier one can have left a journal for a file that was not read
        self.failed = round.failed;
        round.files.asks().then_some(round.files)
    }
}

impl Service {
    /// A noted cause is used up by the intake that carried it, after its last round.
    fn used_up(&self, caused: &[PathBuf]) {
        let mut noted = saman::lock(&self.noted);
        for root in caused {
            noted.remove(root);
        }
    }

    /// The intake of `projects` on this thread: the store's thread does the store's part, and this one reads the files
    /// that it asks for, under the deny list. So a slow or large file never holds the store's thread.
    pub(super) fn intake_here(
        &self,
        b: &saman::Blocking,
        projects: Vec<(PathBuf, String, PathBuf)>,
    ) -> villa::Result<(Taken, Vec<NotTaken>)> {
        let causes = saman::lock(&self.noted).clone();
        let mut done = Rounds::default();
        let mut files = Files::default();
        loop {
            let (projects, causes) = (projects.clone(), causes.clone());
            let (waits, told) = (self.waits.clone(), self.hooks().quarantined);
            let round = self.call_sync(b, move |b, st| {
                intake_round(b, st, &projects, &causes, &waits, files, &*told)
            })?;
            let Some(mut asked) = done.add(round) else {
                break;
            };
            asked.fetch(b, self.waits.limit(), &*self.hooks().refusals);
            files = asked;
        }
        self.used_up(&done.caused);
        Ok((done.taken, done.failed))
    }

    /// [`Service::intake_here`] for a caller on the runtime.
    async fn intake_of(
        &self,
        projects: Vec<(PathBuf, String, PathBuf)>,
    ) -> villa::Result<(Taken, Vec<NotTaken>)> {
        let causes = saman::lock(&self.noted).clone();
        let mut done = Rounds::default();
        let mut files = Files::default();
        loop {
            let (projects, causes) = (projects.clone(), causes.clone());
            let (waits, told) = (self.waits.clone(), self.hooks().quarantined);
            let round = self
                .call(move |b, st| intake_round(b, st, &projects, &causes, &waits, files, &*told))
                .await?;
            let Some(mut asked) = done.add(round) else {
                break;
            };
            let (limit, refusals) = (self.waits.limit(), self.hooks().refusals);
            files = crate::clock::blocking(move |b| {
                asked.fetch(b, limit, &*refusals);
                asked
            })
            .await?;
        }
        self.used_up(&done.caused);
        Ok((done.taken, done.failed))
    }

    /// Reads every journal of every project an editor opened, each from its position in the store, and takes the new events;
    /// the take, its cause and the new position commit together, so a crash takes nothing twice. What it took.
    pub async fn intake_once(&self) -> villa::Result<Taken> {
        Ok(self.intake_of(self.projects()).await?.0)
    }
}

impl Service {
    /// The texts of the checkout at ROOT that an editor holds and has not saved, each with its path below ROOT, in path
    /// order: what the editors' journals say is not in the file, as the branch's trunk has it once the journals are taken.
    /// The journals are read as files first, so a checkout with nothing unsaved costs no work of the store. A journal or
    /// a trunk that cannot be read is an error, never an empty list; so is unsaved text of a document that the intake
    /// could not take in full (the error names it), since its file would else count as saved.
    pub async fn unsaved_texts(&self, root: &Path) -> villa::Result<muninn::host::EditorTexts> {
        // the project at ROOT, and each one that an editor opened on a folder of this checkout (not on another one below it)
        let mut roots = vec![root.to_path_buf()];
        let opened: Vec<PathBuf> = saman::lock(&self.opened).keys().cloned().collect();
        let checkout = root.to_path_buf();
        let inside = crate::clock::blocking(move |b| {
            opened
                .into_iter()
                .filter(|p| {
                    p != &checkout
                        && p.starts_with(&checkout)
                        && !p
                            .ancestors()
                            .take_while(|a| *a != checkout)
                            .any(|a| eitri::fs::symlink_metadata(b, a.join(".git")).is_ok())
                })
                .collect::<Vec<_>>()
        })
        .await?;
        roots.extend(inside);
        let folders: Vec<(PathBuf, PathBuf)> = roots
            .into_iter()
            .map(|p| (self.journal_dir(&p), p))
            .collect();
        let read = folders.clone();
        let (unsaved, unread) =
            crate::clock::blocking(move |b| -> villa::Result<(Vec<_>, Vec<NotTaken>)> {
                let mut out = Vec::new();
                // the journals that do not read: they fail the call below, where the trunk can name their files
                let mut unread = Vec::new();
                for (journals, project) in read {
                    let mut docs = BTreeSet::new();
                    for doc in docs_in(b, &journals)? {
                        // whether the file holds a save that has no save point yet is judged by the caller, who compares texts
                        match Journal::read_unsaved(b, &journals, doc, &|_| Ok(false)) {
                            Ok(read) if read.events.is_empty() && read.aside.is_empty() => continue,
                            Ok(_) => {}
                            Err(e) => unread.push((journals.clone(), doc, e.to_string())),
                        }
                        docs.insert(doc);
                    }
                    if !docs.is_empty() {
                        out.push((journals, project, docs));
                    }
                }
                Ok((out, unread))
            })
            .await??;
        if unsaved.is_empty() {
            return Ok(Default::default());
        }
        let name = self.branch_at(root).await.ok_or_else(|| {
            villa::Error::invalid(format!("{} is on no branch the hub knows", root.display()))
        })?;
        let taking: Vec<(PathBuf, String, PathBuf)> = unsaved
            .iter()
            .map(|(journals, project, _)| (journals.clone(), name.clone(), project.clone()))
            .collect();
        let (_, mut failed) = self.intake_of(taking).await?;
        let checkout = root.to_path_buf();
        let waits = self.waits.clone();
        self.call(move |b, st| -> villa::Result<_> {
            failed.splice(0..0, unread);
            let trunk = st.trunk(&repo_branch(b, &checkout, &name))?;
            let known = st.paths(b, trunk)?;
            let mut out = BTreeMap::new();
            let mut unplaced = Vec::new();
            let mut unknown = BTreeMap::new();
            for (journals, project, docs) in &unsaved {
                // where the typing of this journal's files is: from the top of the checkout
                let top = Top::of(b, project);
                let project = top.dir();
                for &doc in docs {
                    // a document's journal is named by the trunk's id of it, or by the id the editor gave the file
                    // the document that the intake placed the journal's typing on
                    let of = st.journal_bases(journals, doc)?.pop().map(|r| r.stream_doc);
                    let placed: Vec<_> = known
                        .iter()
                        .filter(|(rel, d)| {
                            **d == doc
                                || Some(**d) == of
                                || skra::doc_id_of(&project.join(rel)) == doc
                        })
                        .collect();
                    let marked = st.why_not_known(of.unwrap_or(doc))?;
                    if placed.is_empty() {
                        // a file that no document of the trunk has, with typing whose text the hub does not know
                        let rel = st.journal_bases(journals, doc)?.pop().and_then(|r| r.rel);
                        if let (Some(why), Some(rel)) = (&marked, rel)
                            && let Ok(below) = project.join(rel).strip_prefix(&checkout)
                        {
                            unknown.insert(below.to_string_lossy().into_owned(), why.clone());
                            continue;
                        }
                        // not an error, whatever the intake said: an old journal of a file that is gone would refuse
                        // every commit of the checkout
                        unplaced.push(doc.0);
                        continue;
                    }
                    let records = st.quarantined(journals, doc)?;
                    // one file, not the whole answer: its text is one that no editor or file has
                    if let Some(why) = marked {
                        for (rel, _) in &placed {
                            if let Ok(below) = project.join(rel).strip_prefix(&checkout) {
                                unknown.insert(below.to_string_lossy().into_owned(), why.clone());
                            }
                        }
                        continue;
                    }
                    let why = if let Some((_, _, why)) =
                        failed.iter().find(|f| &f.0 == journals && f.1 == doc)
                    {
                        Some(why.clone())
                    } else if records
                        .iter()
                        .any(|r| !matches!(r.why, BadWhy::Unanchored { .. }))
                    {
                        Some("a record of its journal is set aside".to_owned())
                    } else if saman::lock(&waits.seen)
                        .keys()
                        .any(|k| &k.0 == journals && k.1 == doc)
                    {
                        Some("an edit of it waits for another".to_owned())
                    } else {
                        None
                    };
                    for (rel, _) in placed {
                        let file = project.join(rel);
                        if let Some(why) = &why {
                            return Err(villa::Error::invalid(format!(
                                "{}: the editor holds unsaved text that cannot be read ({why})",
                                file.display()
                            )));
                        }
                        let Ok(below) = file.strip_prefix(&checkout) else {
                            continue;
                        };
                        match st.text(b, trunk, rel)? {
                            Some(text) => {
                                out.insert(below.to_string_lossy().into_owned(), Arc::from(text));
                            }
                            None => unplaced.push(doc.0),
                        }
                    }
                }
            }
            Ok(muninn::host::EditorTexts {
                texts: out.into_iter().collect(),
                unplaced,
                unknown: unknown.into_iter().collect(),
            })
        })
        .await?
    }
}
