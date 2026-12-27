//! Where typed text lands (docs/develop/documents.md, "Where typed text lands").
//!
//! An editor's journal says what text its events stand on: a `Base` record holds the hash of the file as the editor had it,
//! and a typed event with no parent stands on the last `Base` before it. The intake finds the version of the document
//! that has that text and gives it to the event as its parent. It never guesses: with no such version the events stay out
//! of the stream (each in a quarantine row, whole), and the document's text is not known until a `Base` or a save of the
//! journal has a text that the hub finds. That text comes in as one change of the disk writer.
//!
//! A journal with no `Base` (an installed version wrote it) is taken as it is.
//!
//! **A document has one journal folder** (`doc_id_of` the file's path, under the project's journal folder), so the order
//! of its records is the order in which the editor made them. The order of saves is that order and never a clock. Two
//! windows of one file will have to write one journal, or this rule needs a new design.

use std::path::Path;

use skra::{DocId, Event, EventId, Mark, MarkWhat, Op, StreamId, Version, content_hash};
use spor::{CHANGED_OUTSIDE, Cause, Crash, JournalBase, OnDisk, Store, TakeFrom};

use super::door::tool_writer;
use super::edit::{By, Onto, whole_text_events};
use super::sessions::DISK_BASE;

/// A file above this size is not read for an anchor.
pub(super) const ANCHOR_LIMIT: u64 = 64 << 20;

/// What the intake may read of a project's files.
#[derive(Clone, Copy)]
pub(super) struct Files {
    /// A file above this size is not read.
    pub limit: u64,
    /// Why a file is on the deny list; none: it is not.
    pub denied: Option<fn(&Path) -> Option<String>>,
}

impl Files {
    /// The text of the file at `path`, or why the hub does not have it.
    fn read(&self, b: &saman::Blocking, path: &Path) -> Result<String, String> {
        if let Some(why) = self.denied.and_then(|f| f(path)) {
            return Err(why);
        }
        let meta =
            eitri::fs::metadata(b, path).map_err(|e| format!("its file cannot be read: {e}"))?;
        if meta.len() > self.limit {
            return Err(format!(
                "its file is larger than the limit of {} bytes",
                self.limit
            ));
        }
        eitri::fs::read_to_string(b, path).map_err(|e| format!("its file cannot be read: {e}"))
    }
}

/// The journal of one document that a pass reads.
pub(super) struct Doc<'a> {
    /// The project's folder.
    pub project: &'a Path,
    pub id: DocId,
    pub files: Files,
}

pub(super) fn is_text(op: &Op) -> bool {
    matches!(op, Op::Insert { .. } | Op::Delete { .. })
}

/// The newest text of the document in the stream, and the version that has it; none: the stream has no file for it.
fn newest(
    b: &saman::Blocking,
    st: &mut Store,
    s: StreamId,
    doc: DocId,
) -> villa::Result<Option<(Version, String)>> {
    if !st.paths(b, s)?.values().any(|d| *d == doc) {
        return Ok(None);
    }
    let v = st.stream_version(b, s)?;
    let at = st.doc_at_any(b, s, doc, &v)?;
    Ok(Some((
        Version::of(at.parents),
        at.text.iter().collect::<String>(),
    )))
}

/// The versions that had their text on disk, the oldest first: a fork with none of its own has the trunk's.
fn on_disk(st: &mut Store, s: StreamId, branch: &str, doc: DocId) -> villa::Result<Vec<OnDisk>> {
    let rows = st.on_disk(s, doc)?;
    if !rows.is_empty() {
        return Ok(rows);
    }
    let trunk = st.trunk(branch)?;
    st.on_disk(trunk, doc)
}

/// Takes `text`, the file's text, as a change of the disk writer on the version `at` (none: the newest); the version of
/// the document after it.
#[allow(clippy::too_many_arguments)]
fn disk_take(
    b: &saman::Blocking,
    st: &mut Store,
    s: StreamId,
    doc: DocId,
    rel: &Path,
    text: &str,
    at: Option<&Version>,
    project: &Path,
) -> villa::Result<Version> {
    // the writer names the project's folder, so the text is known as that of a file there
    let w = tool_writer(st, DISK_BASE, project)?;
    let onto = Some(Onto { at, doc });
    let evs = whole_text_events(b, st, s, By(w, None), rel, Some(text), onto)?;
    if !evs.is_empty() {
        st.take(b, s, &evs, &Cause::default(), TakeFrom::Tool)?;
    }
    let version = match evs.iter().rev().find(|e| is_text(&e.op)) {
        Some(last) => Version::of(vec![last.id]),
        None => {
            let v = match at {
                Some(v) => v.clone(),
                None => st.stream_version(b, s)?,
            };
            Version::of(st.doc_at_any(b, s, doc, &v)?.parents)
        }
    };
    st.put_on_disk(
        s,
        doc,
        &OnDisk {
            hash: content_hash(text.as_bytes()),
            version: version.clone(),
        },
    )?;
    st.crash_point(Crash::AfterDiskTake)?;
    Ok(version)
}

/// `text` with the events of `since` undone, the last first; none when one of them does not fit it.
fn undone(text: &str, since: &[Event]) -> Option<String> {
    let mut chars: Vec<char> = text.chars().collect();
    for ev in since.iter().rev() {
        match &ev.op {
            Op::Insert { pos, text, .. } => {
                let end = pos.checked_add(text.chars().count())?;
                if !chars.get(*pos..end)?.iter().copied().eq(text.chars()) {
                    return None;
                }
                chars.drain(*pos..end);
            }
            Op::Delete { pos, text, .. } => {
                if *pos > chars.len() {
                    return None;
                }
                chars.splice(*pos..*pos, text.chars());
            }
            _ => {}
        }
    }
    Some(chars.into_iter().collect())
}

/// What a pass knows of one journal beyond the record it is at.
pub(super) struct Journal<'a> {
    /// Each event of the read, and each mark.
    pub events: &'a [Event],
    pub marks: &'a [Mark],
}

impl Journal<'_> {
    /// The events that a later save of this read has over the text of the `Base` at `mark`, when that save wrote `file`:
    /// those from the `Base` to the save's last event.
    fn saved_since(&self, mark: &Mark, file: &str) -> Option<&[Event]> {
        let file = content_hash(file.as_bytes());
        let next_base = self
            .marks
            .iter()
            .find(|m| {
                (m.segment, m.offset) > (mark.segment, mark.offset)
                    && matches!(m.what, MarkWhat::Base { .. })
            })
            .map_or(self.events.len(), |m| m.at);
        let since = self.events.get(mark.at..next_base)?;
        self.marks.iter().find_map(|m| match &m.what {
            MarkWhat::Saving {
                upto: Some(upto),
                hash,
                ..
            } if *hash == file => {
                let end = since.iter().position(|e| e.id == *upto)?;
                since.get(..=end)
            }
            _ => None,
        })
    }
}

/// The row of the `Base` at `mark`: the version of the document of stream `s` that has its text.
#[allow(clippy::too_many_arguments)]
pub(super) fn resolve(
    b: &saman::Blocking,
    st: &mut Store,
    doc: &Doc<'_>,
    journal: &Journal<'_>,
    mark: &Mark,
    hash: [u8; 32],
    path: Option<&Path>,
    s: StreamId,
    branch: &str,
) -> villa::Result<JournalBase> {
    let rel = path
        .and_then(|p| p.strip_prefix(doc.project).ok())
        .map(Path::to_path_buf);
    let mut row = JournalBase {
        segment: mark.segment,
        offset: mark.offset,
        hash,
        stream: s,
        anchor: None,
        why: None,
        unsaved: false,
        rel: rel.clone(),
        replaces: None,
    };
    let now = newest(b, st, s, doc.id)?;
    if let Some((version, text)) = &now
        && content_hash(text.as_bytes()) == hash
    {
        row.anchor = Some(version.clone());
        return Ok(row);
    }
    let rows = on_disk(st, s, branch, doc.id)?;
    let older = |rows: &[OnDisk]| {
        rows.iter()
            .rev()
            .find(|r| r.hash == hash)
            .map(|r| r.version.clone())
    };
    // a journal with no path: only a version that the hub knows
    let (Some(path), Some(rel)) = (path, rel) else {
        row.anchor = older(&rows);
        return Ok(row);
    };
    // the stream may hold the file under the id that a tool gave it: a version of that document is no parent for these
    // events
    if now.is_none() && st.paths(b, s)?.contains_key(&rel) {
        row.why = Some("the hub holds this file under another document".to_owned());
        return Ok(row);
    }
    let last = rows.last().map(|r| &r.version);
    match doc.files.read(b, path) {
        Ok(file) if content_hash(file.as_bytes()) == hash => {
            row.anchor = Some(match rows.last() {
                Some(r) if r.hash == hash => r.version.clone(),
                // a change outside, also when an older version had this text
                _ => disk_take(b, st, s, doc.id, &rel, &file, last, doc.project)?,
            });
        }
        Ok(file) => {
            row.anchor = older(&rows);
            if row.anchor.is_none() {
                // typed and saved before the hub had the text under the typing: the save without its events
                let before = journal
                    .saved_since(mark, &file)
                    .and_then(|since| undone(&file, since))
                    .filter(|t| content_hash(t.as_bytes()) == hash);
                match before {
                    Some(text) => {
                        row.anchor =
                            Some(disk_take(b, st, s, doc.id, &rel, &text, last, doc.project)?);
                    }
                    None => row.why = Some(CHANGED_OUTSIDE.to_owned()),
                }
            }
        }
        Err(why) => {
            row.anchor = older(&rows);
            if row.anchor.is_none() {
                row.why = Some(why);
            }
        }
    }
    Ok(row)
}

/// A save of the text up to `upto` with `hash`, its record at `mark`.
pub(super) struct Save<'a> {
    pub mark: &'a Mark,
    pub upto: Option<EventId>,
    pub hash: [u8; 32],
    /// Its `Saved` record was read too.
    pub done: bool,
    /// The last typed event that this pass gave the store.
    pub typed: Option<EventId>,
}

/// A save after the `Base` of `row`. The row that the events after it stand on, with the save's place when the save gave a
/// text back that was not known. `false`: the save has no `Saved` record and the file does not have its text yet.
pub(super) fn saved(
    b: &saman::Blocking,
    st: &mut Store,
    doc: &Doc<'_>,
    row: &mut JournalBase,
    save: &Save<'_>,
) -> villa::Result<bool> {
    let s = row.stream;
    let file = |row: &JournalBase| {
        let rel = row.rel.as_ref()?;
        let file = doc.files.read(b, &doc.project.join(rel)).ok()?;
        (content_hash(file.as_bytes()) == save.hash).then_some(file)
    };
    if !save.done && file(row).is_none() {
        return Ok(false);
    }
    if row.why.is_none()
        && let Some(anchor) = row.anchor.clone()
    {
        let version = save.upto.map_or(anchor, |id| Version::of(vec![id]));
        // an event that the stream does not have has no version
        let text: Option<String> = st
            .doc_at_any(b, s, doc.id, &version)
            .ok()
            .map(|at| at.text.iter().collect());
        if text.is_some_and(|t| content_hash(t.as_bytes()) == save.hash) {
            st.put_on_disk(
                s,
                doc.id,
                &OnDisk {
                    hash: save.hash,
                    version,
                },
            )?;
            row.hash = save.hash;
            row.unsaved = save.typed.is_some() && save.typed != save.upto;
        } else {
            tracing::warn!(
                doc = doc.id.0,
                "streams: a save of an editor's journal is not the text of the hub's version"
            );
        }
        return Ok(true);
    }
    // the text is not known, and the file has what this save wrote: it comes in as the disk's change
    let (Some(rel), Some(text)) = (row.rel.clone(), file(row)) else {
        return Ok(true);
    };
    let last = st.on_disk(s, doc.id)?.last().map(|r| r.version.clone());
    let version = disk_take(b, st, s, doc.id, &rel, &text, last.as_ref(), doc.project)?;
    *row = JournalBase {
        segment: save.mark.segment,
        offset: save.mark.offset,
        hash: save.hash,
        stream: s,
        anchor: Some(version),
        why: None,
        unsaved: false,
        rel: Some(rel),
        replaces: save.upto,
    };
    Ok(true)
}

/// Gives each typed event of `events` that stands on the `Base` of `row` the version the row found: the events that now
/// have it, and the ones that have no version to stand on and stay out of the stream.
pub(super) fn stand(row: &JournalBase, events: &mut [Event]) -> (Vec<EventId>, Vec<EventId>) {
    let (mut anchored, mut out) = (Vec::new(), Vec::new());
    for ev in events {
        if !is_text(&ev.op) {
            continue;
        }
        let on_replaced = row.replaces.is_some_and(|r| ev.parents.0.as_slice() == [r]);
        match &row.anchor {
            Some(anchor) if ev.parents.0.is_empty() || on_replaced => {
                ev.parents = anchor.clone();
                anchored.push(ev.id);
            }
            Some(_) => {}
            // with no version for the `Base`, also an event that names an earlier one: its place is in another text
            None => out.push(ev.id),
        }
    }
    (anchored, out)
}
