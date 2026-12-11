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

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use skra::{BadRecord, BadWhy, DocId, Event, EventId, Intake, Journal, TaskId};
use spor::{Cause, Store, TakeFrom, Taken};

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
}

impl Default for Waits {
    fn default() -> Waits {
        Waits {
            bounds: Mutex::new((HOLD_MAX, HOLD_LIMIT)),
            seen: Mutex::new(BTreeMap::new()),
        }
    }
}

impl Waits {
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

/// One project of the intake: its journal folder ROOT and its BRANCH.
struct Project<'a> {
    root: &'a Path,
    branch: &'a str,
}

/// One document's journal (of project P) into the store.
fn intake_doc(
    b2: &saman::Blocking,
    st: &mut Store,
    p: Project<'_>,
    doc: DocId,
    cause: &Cause,
    waits: &Waits,
    told: &(dyn Fn(&Quarantined) + Send + Sync),
) -> villa::Result<Taken> {
    let Project { root, branch } = p;
    let from = st.journal_pos(root, doc)?.unwrap_or_default();
    let Intake {
        events,
        at,
        pos,
        mut bad,
    } = Journal::read_checked(b2, root, doc, from)?;
    let mut sum = Taken::default();
    if events.is_empty() && pos == from {
        return Ok(sum);
    }
    // the records that are rows already (a pass that did not move the position reads them again) are not told again,
    // and an event that was quarantined is not taken when a later pass reads it again
    let known: Vec<BadRecord> = st.quarantined(root, doc)?;
    let (events, at): (Vec<Event>, Vec<(u32, u64)>) = events
        .into_iter()
        .zip(at)
        .filter(|(_, (segment, offset))| {
            !known
                .iter()
                .any(|k| k.segment == *segment && k.offset == *offset)
        })
        .unzip();
    let place: HashMap<EventId, (u32, u64)> = events
        .iter()
        .map(|e| e.id)
        .zip(at.iter().copied())
        .collect();
    let mut groups: Vec<(Option<TaskId>, Vec<Event>)> = Vec::new();
    for ev in events {
        match groups.iter_mut().find(|g| g.0 == ev.task) {
            Some(g) => g.1.push(ev),
            None => groups.push((ev.task, vec![ev])),
        }
    }
    if groups.is_empty() {
        groups.push((None, Vec::new()));
    }
    // what each group's stream can take now, and what waits for a parent
    let (max, limit) = *saman::lock(&waits.bounds);
    let now = now_ms();
    let mut ready: Vec<(skra::StreamId, Vec<Event>)> = Vec::new();
    let mut waiting: BTreeSet<EventId> = BTreeSet::new();
    // the store's steps run before the waiting table is taken
    let mut splits = Vec::new();
    for (task, evs) in groups {
        let s = st.stream_for(b2, task, branch)?;
        let split = st.split_ready(b2, s, &evs)?;
        splits.push((s, split));
    }
    let mut seen = saman::lock(&waits.seen);
    for (s, split) in splits {
        for (ev, parent) in split.held {
            let first = *seen.entry((root.to_path_buf(), doc, ev.id)).or_insert(now);
            let over = waiting.len() >= max;
            if over
                || now.saturating_sub(first) >= u64::try_from(limit.as_millis()).unwrap_or(u64::MAX)
            {
                let (segment, offset) = place.get(&ev.id).copied().unwrap_or_default();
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
    // an event that is not waiting any more (it landed, or it was quarantined) needs no time kept
    seen.retain(|k, _| k.0 != root || k.1 != doc || waiting.contains(&k.2));
    drop(seen);
    let fresh: Vec<Quarantined> = bad
        .iter()
        .filter(|b| !known.contains(b))
        .map(|record| Quarantined {
            root: root.to_path_buf(),
            doc,
            record: record.clone(),
        })
        .collect();
    // with an event waiting, the position stays: the next pass reads from it, and the store drops what it has by id
    let upto = if waiting.is_empty() { pos } else { from };
    let last = ready.len() - 1;
    for (i, (s, evs)) in ready.into_iter().enumerate() {
        let t = st.take(
            b2,
            s,
            &evs,
            cause,
            TakeFrom::JournalChecked {
                root: root.to_path_buf(),
                doc,
                upto: if i == last { upto } else { from },
                bad: if i == last {
                    std::mem::take(&mut bad)
                } else {
                    Vec::new()
                },
            },
        )?;
        sum.added += t.added;
        sum.duplicates += t.duplicates;
        sum.version = sum.version.max(t.version);
    }
    for q in &fresh {
        told(q);
    }
    Ok(sum)
}

/// Every journal of every project in `projects` (journal folder, branch) into the store. A document whose journal the store
/// refuses is told and left; the others go on. The batches of a journal carry the cause a session noted for it, which the
/// first batch with events uses up.
pub(super) fn intake_all(
    b: &saman::Blocking,
    st: &mut Store,
    projects: &[(PathBuf, String)],
    noted: &Mutex<BTreeMap<PathBuf, Cause>>,
    waits: &Waits,
    told: &(dyn Fn(&Quarantined) + Send + Sync),
) -> Taken {
    let mut sum = Taken::default();
    for (root, branch) in projects {
        let cause = saman::lock(noted).get(root).cloned().unwrap_or_default();
        let docs = match docs_in(b, root) {
            Ok(d) => d,
            Err(e) => {
                tracing::warn!(root = %root.display(), "streams: a journal folder is not read: {e}");
                continue;
            }
        };
        for doc in docs {
            match intake_doc(b, st, Project { root, branch }, doc, &cause, waits, told) {
                Ok(t) => {
                    if t.added > 0 {
                        saman::lock(noted).remove(root);
                    }
                    sum.added += t.added;
                    sum.duplicates += t.duplicates;
                    sum.version = sum.version.max(t.version);
                }
                Err(e) => tracing::warn!(
                    root = %root.display(),
                    doc = doc.0,
                    "streams: a journal is not taken: {e}"
                ),
            }
        }
    }
    sum
}

impl Service {
    /// Reads every journal of every project an editor opened, each from its position in the store, and takes the new events;
    /// the take, its cause and the new position commit together, so a crash takes nothing twice. What it took.
    pub async fn intake_once(&self) -> villa::Result<Taken> {
        let (projects, noted) = (self.projects(), self.noted.clone());
        let (waits, told) = (self.waits.clone(), self.hooks().quarantined);
        self.call(move |b, st| intake_all(b, st, &projects, &noted, &waits, &*told))
            .await
    }
}
