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

use runstav::methods::files::Privacy;
use skra::{
    BadRecord, BadWhy, DocId, Event, EventId, Intake, Journal, JournalPos, MarkWhat, Op, StreamId,
    TaskId, content_hash,
};
use spor::{Cause, Crash, JournalBase, Store, TakeFrom, Taken, UNASKED, WITHHELD};

use super::anchor::{self, ANCHOR_LIMIT, Files, NO_LIST, Saved, is_text};
use super::journals::{files_in, is_of};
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
            let mut bytes = Vec::new();
            skra::encode(&skra::Record::Event(typed()), &mut bytes);
            BadWhy::Undecodable {
                why: "an event number of 2^53 or more".to_owned(),
                bytes,
            }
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

/// One project of the intake: the journals' folder ROOT, the top DIR of its checkout and its BRANCH.
#[derive(Clone, Copy)]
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

/// What one pass read of the journal of the document `doc`, whose file is `file`.
struct News<'a> {
    doc: DocId,
    file: &'a Path,
    events: &'a [Event],
}

/// The row, at `place` of the journal, that says why the hub does not have what the editor holds of a file. The stream
/// of the row and its document are those that the typing would go to.
fn kept_out(
    b: &saman::Blocking,
    st: &mut Store,
    p: Project<'_>,
    news: &News<'_>,
    (segment, offset): (u32, u64),
    why: String,
    unsaved: bool,
) -> villa::Result<StreamId> {
    let s = st.stream_for(b, news.events.first().and_then(|e| e.task), p.branch)?;
    let rel = news.file.strip_prefix(p.dir).ok().map(Path::to_path_buf);
    let stream_doc = match &rel {
        Some(rel) => st.paths(b, s)?.get(rel).copied().unwrap_or(news.doc),
        None => news.doc,
    };
    let row = JournalBase {
        segment,
        offset,
        hash: [0; 32],
        stream: s,
        stream_doc,
        anchor: None,
        why: Some(why),
        unsaved,
        rel,
        replaces: None,
    };
    st.put_journal_base(p.root, news.doc, &row)?;
    Ok(s)
}

/// Nobody can tell now whether the file is private: no text is kept and the position stays, so the next event (typing,
/// a change of the deny list, a new connection) asks again. Its unsaved text is not known until then.
fn hold(b: &saman::Blocking, st: &mut Store, p: Project<'_>, news: &News<'_>) -> villa::Result<()> {
    if !news.events.iter().any(|e| is_text(&e.op)) {
        return Ok(());
    }
    let why = format!("{UNASKED}: the deny list or git gives no answer");
    // the last place there is: the row is the newest one, and it is no record's
    kept_out(b, st, p, news, (u32::MAX, 0), why, true)?;
    Ok(())
}

/// What a journal has since the position of the store, of a file that is secret or ignored: the position moves past it
/// and no text of it is kept. It is in the journal until the save, and then in the file. A row of `journal_base` says
/// that the text is not known while some of the typing is in no file; one row in the quarantine says why.
#[allow(clippy::too_many_arguments)]
fn withhold(
    b: &saman::Blocking,
    st: &mut Store,
    p: Project<'_>,
    news: &News<'_>,
    cause: &Cause,
    (from, pos): (JournalPos, JournalPos),
    word: Privacy,
    told: &(dyn Fn(&Quarantined) + Send + Sync),
) -> villa::Result<Taken> {
    let doc = news.doc;
    let reason = match word {
        Privacy::Ignored => "git ignores it",
        _ => "it is on the deny list or has the name of a secret file",
    };
    let why = format!("{WITHHELD}: {reason}");
    let unsaved = match Journal::read_unsaved(b, p.root, doc, &|_| Ok(false)) {
        Ok(read) => !read.events.is_empty() || !read.aside.is_empty() || read.over.is_some(),
        Err(_) => true,
    };
    let place = (from.segment, from.offset);
    // no row stands after the new one, or the reads would not see it
    st.drop_journal_bases_from(p.root, doc, from)?;
    let s = kept_out(b, st, p, news, place, why.clone(), unsaved)?;
    let mut bad = Vec::new();
    if news.events.iter().any(|e| is_text(&e.op)) {
        let known = st.quarantined(p.root, doc)?;
        if !known
            .iter()
            .any(|k| matches!(&k.why, BadWhy::Private { why: of } if *of == why))
        {
            bad.push(BadRecord {
                segment: from.segment,
                offset: from.offset,
                why: BadWhy::Private { why },
            });
        }
    }
    for record in &bad {
        told(&Quarantined {
            root: p.root.to_path_buf(),
            doc,
            record: record.clone(),
        });
    }
    let from_journal = TakeFrom::JournalChecked {
        root: p.root.to_path_buf(),
        doc,
        upto: pos,
        bad,
    };
    let taken = st.take(b, s, &[], cause, from_journal)?;
    st.prune_journal_bases(p.root, doc, pos)?;
    Ok(taken)
}

/// One document's journal (of project P) into the store.
#[allow(clippy::too_many_arguments)]
fn intake_doc(
    b2: &saman::Blocking,
    st: &mut Store,
    p: Project<'_>,
    (doc, file): (DocId, &Path),
    cause: &Cause,
    waits: &Waits,
    files: &Files,
    told: &(dyn Fn(&Quarantined) + Send + Sync),
) -> villa::Result<Taken> {
    let from = st.journal_pos(p.root, doc)?.unwrap_or_default();
    let Intake {
        events,
        at,
        pos,
        mut bad,
        marks,
    } = Journal::read_checked(b2, p.root, doc, from)?;
    let mut sum = Taken::default();
    let nothing_new = events.is_empty() && marks.is_empty() && pos == from;
    if nothing_new {
        // an older hub moves the position and leaves the row of an unanswered question behind
        st.drop_unasked(p.root, doc)?;
        return Ok(sum);
    }
    // asked at each intake, before anything of the news is written anywhere
    let word = match files.private(file) {
        None => return Ok(sum),
        // nobody to ask is not known, too
        Some(word) => word.unwrap_or(Privacy::NotKnown),
    };
    let news = News {
        doc,
        file,
        events: &events,
    };
    if word == Privacy::NotKnown {
        hold(b2, st, p, &news)?;
        return Ok(sum);
    }
    st.drop_unasked(p.root, doc)?;
    if word != Privacy::Normal {
        return withhold(b2, st, p, &news, cause, (from, pos), word, told);
    }
    let Project { root, dir, branch } = p;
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
        // typing on a withheld row: from now on the file is not the full truth of the text
        if let Some(row) = &mut base
            && !row.unsaved
            && row.why.as_deref().is_some_and(|w| w.starts_with(WITHHELD))
            && part.iter().any(|e| is_text(&e.op))
        {
            row.unsaved = true;
            st.put_journal_base(root, doc, row)?;
        }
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
                            why: BadWhy::MissingParent {
                                parent,
                                event: Some(as_typed.get(&ev.id).unwrap_or(&ev).clone()),
                            },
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
                // a text that the hub does not have marks nothing by itself: the typing that stands on this `Base` is set
                // aside above, and marks the document then. Every other reason says now why the file is not read
                if let Some(why) = &row.why
                    && why != spor::CHANGED_OUTSIDE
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

/// A document whose journal was not taken: its id and why.
pub(super) type NotTaken = (DocId, String);

/// One checkout of a round: its top, the project's name, and each journal in it with its file.
type Checkout<'a> = (Top, &'a str, Vec<(DocId, PathBuf)>);

/// What one round of an intake did.
pub(super) struct Round {
    pub taken: Taken,
    failed: Vec<NotTaken>,
    /// The folders whose noted cause a batch carried.
    caused: Vec<PathBuf>,
    pub files: Files,
}

/// The journals in the folder ROOT of the files of `projects` (branch, folder) into the store, as far as `files` lets it. A
/// document whose journal the store refuses is told and left; the others go on. The batches of a journal carry the cause
/// a session noted for its checkout.
pub(super) fn intake_round(
    b: &saman::Blocking,
    st: &mut Store,
    (root, projects): (&Path, &[(String, PathBuf)]),
    causes: &BTreeMap<PathBuf, Cause>,
    waits: &Waits,
    files: Files,
    told: &(dyn Fn(&Quarantined) + Send + Sync),
) -> Round {
    let mut round = Round {
        taken: Taken::default(),
        failed: Vec::new(),
        caused: Vec::new(),
        files,
    };
    // a stream's paths are from the top of the checkout, so two folders of one checkout are one project here
    let mut tops: Vec<Checkout> = Vec::new();
    for (name, dir) in projects {
        let top = Top::of(b, dir);
        if !tops.iter().any(|(t, ..)| *t == top) {
            tops.push((top, name, Vec::new()));
        }
    }
    if tops.is_empty() {
        return round;
    }
    let named = match files_in(b, root) {
        Ok(named) => named,
        Err(e) => {
            tracing::warn!(root = %root.display(), "streams: the journals' folder is not read: {e}");
            return round;
        }
    };
    for (doc, file) in named {
        // of two folders with no git, one in the other, the file is of the nearer one
        let of = tops
            .iter_mut()
            .filter(|(top, ..)| is_of(b, &file, top.dir()))
            .max_by_key(|(top, ..)| top.dir().components().count());
        if let Some((_, _, docs)) = of {
            docs.push((doc, file));
        }
    }
    for (top, name, docs) in &tops {
        if docs.is_empty() {
            continue;
        }
        let dir = top.dir();
        // the branch that the checkout is on now; a detached head has none, and keeps the one the project was opened on
        let name = head_branch(b, dir).unwrap_or_else(|| (*name).to_owned());
        let branch = &repo_branch(b, dir, &name);
        let noted = causes.iter().find(|(at, _)| Top::of(b, at) == *top);
        let cause = noted.map(|(_, cause)| cause.clone()).unwrap_or_default();
        for (doc, file) in docs {
            let doc = *doc;
            match intake_doc(
                b,
                st,
                Project { root, dir, branch },
                (doc, file),
                &cause,
                waits,
                &round.files,
                told,
            ) {
                Ok(t) => {
                    if t.added > 0 {
                        round.caused.extend(noted.map(|(at, _)| at.clone()));
                    }
                    round.taken.added += t.added;
                    round.taken.duplicates += t.duplicates;
                    round.taken.version = round.taken.version.max(t.version);
                }
                Err(e) => {
                    tracing::warn!(
                        root = %root.display(),
                        doc = doc.0,
                        "streams: a journal is not taken: {e}"
                    );
                    round.failed.push((doc, e.to_string()));
                }
            }
        }
    }
    round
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
        projects: Vec<(String, PathBuf)>,
    ) -> villa::Result<(Taken, Vec<NotTaken>)> {
        let causes = saman::lock(&self.noted).clone();
        let mut done = Rounds::default();
        let mut files = Files::default();
        loop {
            let (at, projects, causes) = (self.journals(), projects.clone(), causes.clone());
            let (waits, told) = (self.waits.clone(), self.hooks().quarantined);
            let round = self.call_sync(b, move |b, st| {
                intake_round(b, st, (&at, &projects), &causes, &waits, files, &*told)
            })?;
            let Some(mut asked) = done.add(round) else {
                break;
            };
            asked.ask(&*self.hooks().private);
            asked.fetch(b, self.waits.limit(), &*self.hooks().refusals);
            files = asked;
        }
        self.used_up(&done.caused);
        Ok((done.taken, done.failed))
    }

    /// [`Service::intake_here`] for a caller on the runtime.
    async fn intake_of(
        &self,
        projects: Vec<(String, PathBuf)>,
    ) -> villa::Result<(Taken, Vec<NotTaken>)> {
        let causes = saman::lock(&self.noted).clone();
        let mut done = Rounds::default();
        let mut files = Files::default();
        loop {
            let (at, projects, causes) = (self.journals(), projects.clone(), causes.clone());
            let (waits, told) = (self.waits.clone(), self.hooks().quarantined);
            let round = self
                .call(move |b, st| {
                    intake_round(b, st, (&at, &projects), &causes, &waits, files, &*told)
                })
                .await?;
            let Some(mut asked) = done.add(round) else {
                break;
            };
            let limit = self.waits.limit();
            let hooks = self.hooks();
            files = crate::clock::blocking(move |b| {
                asked.ask(&*hooks.private);
                asked.fetch(b, limit, &*hooks.refusals);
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
        let (journals, checkout) = (self.journals(), root.to_path_buf());
        let (unsaved, mut failed) =
            crate::clock::blocking(move |b| unsaved_in(b, &journals, &checkout)).await??;
        if unsaved.is_empty() {
            return Ok(Default::default());
        }
        let name = self.branch_at(root).await.ok_or_else(|| {
            villa::Error::invalid(format!("{} is on no branch the hub knows", root.display()))
        })?;
        let taking = vec![(name.clone(), root.to_path_buf())];
        failed.extend(self.intake_of(taking).await?.1);
        let (journals, checkout) = (self.journals(), root.to_path_buf());
        let waits = self.waits.clone();
        self.call(move |b, st| -> villa::Result<_> {
            let trunk = st.trunk(&repo_branch(b, &checkout, &name))?;
            let known = st.paths(b, trunk)?;
            let mut out = BTreeMap::new();
            let mut unplaced = Vec::new();
            let mut unknown = BTreeMap::new();
            // where the typing is: from the top of the checkout
            let top = Top::of(b, &checkout);
            let below = |rel: &Path| {
                let file = top.join(rel);
                let below = file.strip_prefix(&checkout).ok()?;
                Some(below.to_string_lossy().into_owned())
            };
            for Held { doc, whole } in unsaved {
                // the document that the intake placed the journal's typing on
                let row = st.journal_bases(&journals, doc)?.pop();
                let of = row.as_ref().map(|r| r.stream_doc);
                let placed: Vec<_> = known
                    .iter()
                    .filter(|(rel, d)| {
                        **d == doc || Some(**d) == of || skra::doc_id_of(&top.join(rel)) == doc
                    })
                    .collect();
                let marked = match st.why_not_known(of.unwrap_or(doc))? {
                    None if whole => Some(WHOLE.to_owned()),
                    marked => marked,
                };
                if placed.is_empty() {
                    // a file that no document of the trunk has, with typing whose text the hub does not know
                    if let (Some(why), Some(rel)) = (&marked, row.and_then(|r| r.rel))
                        && let Some(below) = below(&rel)
                    {
                        unknown.insert(below, why.clone());
                        continue;
                    }
                    // not an error, whatever the intake said: an old journal of a file that is gone would refuse
                    // every commit of the checkout
                    unplaced.push(doc.0);
                    continue;
                }
                let records = st.quarantined(&journals, doc)?;
                // one file, not the whole answer: its text is one that no editor or file has
                if let Some(why) = marked {
                    for (rel, _) in &placed {
                        unknown.extend(below(rel).map(|at| (at, why.clone())));
                    }
                    continue;
                }
                let why = if let Some((_, why)) = failed.iter().find(|f| f.0 == doc) {
                    Some(why.clone())
                } else if records
                    .iter()
                    .any(|r| !matches!(r.why, BadWhy::Unanchored { .. } | BadWhy::Private { .. }))
                {
                    Some("a record of its journal is set aside".to_owned())
                } else if saman::lock(&waits.seen)
                    .keys()
                    .any(|k| k.0 == journals && k.1 == doc)
                {
                    Some("an edit of it waits for another".to_owned())
                } else {
                    None
                };
                for (rel, _) in placed {
                    if let Some(why) = &why {
                        return Err(villa::Error::invalid(format!(
                            "{}: the editor holds unsaved text that cannot be read ({why})",
                            top.join(rel).display()
                        )));
                    }
                    let Some(below) = below(rel) else {
                        continue;
                    };
                    match st.text(b, trunk, rel)? {
                        Some(text) => {
                            out.insert(below, Arc::from(text));
                        }
                        None => unplaced.push(doc.0),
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

/// Why the hub does not know a text that a journal started again with ([`skra::Whole`]).
const WHOLE: &str = "the editor's history of this text has a gap";

/// A document with text that its file does not have, as its journal says.
struct Held {
    doc: DocId,
    /// The journal started again with the whole text, which no event of the store makes.
    whole: bool,
}

/// The journals in the folder JOURNALS with unsaved text of the checkout at ROOT, and those that do not read: they fail
/// the caller, where the trunk can name their files.
fn unsaved_in(
    b: &saman::Blocking,
    journals: &Path,
    root: &Path,
) -> villa::Result<(Vec<Held>, Vec<NotTaken>)> {
    let (mut held, mut unread) = (Vec::new(), Vec::new());
    let top = Top::of(b, root);
    for doc in Journal::documents(b, journals)? {
        let file = Journal::file_of(b, journals, doc);
        if file.as_ref().is_some_and(|f| !is_of(b, f, top.dir())) {
            continue;
        }
        // whether the file holds a save that has no save point yet is judged by the caller, who compares texts
        let whole = match Journal::read_unsaved(b, journals, doc, &|_| Ok(false)) {
            // a journal that names no file is of no project
            Ok(_) if file.is_none() => continue,
            Ok(read) => {
                let whole = read.over.is_some();
                if read.events.is_empty() && read.aside.is_empty() && !whole {
                    continue;
                }
                whole
            }
            Err(e) => {
                unread.push((doc, e.to_string()));
                false
            }
        };
        held.push(Held { doc, whole });
    }
    Ok((held, unread))
}
