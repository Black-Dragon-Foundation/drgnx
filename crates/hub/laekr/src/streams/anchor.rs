//! Where typed text lands (docs/develop/documents.md, "Where typed text lands").
//!
//! An editor's journal says what text its events stand on: a `Base` record holds the hash of the file as the editor had it,
//! and a typed event with no parent stands on the last `Base` before it. The intake finds the version of the document
//! that has that text and gives it to the event as its parent. It never guesses: with no such version the events stay out
//! of the stream (each in a quarantine row, whole), and the document's text is not known until a save of the journal has
//! a text that the hub finds. That text comes in as one change of the disk writer.
//!
//! A `Base` alone marks nothing for a text that the hub does not have: nothing is lost until typing stands on it. The
//! file's text, which the hub has, comes in as the disk's change at once.
//!
//! A journal with no `Base` (an installed version wrote it) is taken as it is.
//!
//! **A document has one journal folder** (`doc_id_of` the file's path, under the project's journal folder), so the order
//! of its records is the order in which the editor made them. The order of saves is that order and never a clock. Two
//! windows of one file will have to write one journal, or this rule needs a new design.

use spor::RepoBranch;
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use skra::{DocId, Event, EventId, Mark, MarkWhat, Op, StreamId, Version, content_hash};
use spor::{CHANGED_OUTSIDE, Cause, Crash, JournalBase, OnDisk, Store};

use super::door::tool_writer;
use super::edit::{By, Onto, take_at};
use super::sessions::{DISK_BASE, is_disk_base};
use super::{PrivateFn, RefusalsFn};
use runstav::methods::files::Privacy;

/// A file above this size is not read for an anchor.
pub(super) const ANCHOR_LIMIT: u64 = 64 << 20;

/// What the intake has of one file of a project: read on a thread that is not the store's, before the job that needs it.
#[derive(Clone, Debug)]
pub(super) enum Read {
    /// Its text. Its hash is checked where the text is used.
    Text(String),
    /// Why the hub does not have it.
    Not(String),
    /// Nobody knows what the deny list keeps out, for this reason, so no file is read.
    NoList(String),
}

/// How a `why` starts when it is the deny list's problem: such a row is not final, and the record is read again.
pub(super) use spor::NO_LIST;

/// The files of one intake. The store's job asks for a file, or for what a file is; what it has not got it notes, and
/// it leaves that journal where it is. The answers are then fetched ([`Files::fetch`], [`Files::ask`]), and the job
/// runs again. Nothing is kept for another intake.
#[derive(Debug, Default)]
pub(super) struct Files {
    read: BTreeMap<PathBuf, Read>,
    wanted: RefCell<BTreeSet<PathBuf>>,
    /// What each file is; none: there was nobody to ask.
    words: BTreeMap<PathBuf, Option<Privacy>>,
    unasked: RefCell<BTreeSet<PathBuf>>,
}

impl Files {
    fn get(&self, path: &Path) -> Option<&Read> {
        let read = self.read.get(path);
        if read.is_none() {
            self.wanted.borrow_mut().insert(path.to_path_buf());
        }
        read
    }

    /// What the file at `path` is; none: it is not asked yet. `Some(None)`: there is nobody to ask.
    pub(super) fn private(&self, path: &Path) -> Option<Option<Privacy>> {
        let word = self.words.get(path).copied();
        if word.is_none() {
            self.unasked.borrow_mut().insert(path.to_path_buf());
        }
        word
    }

    /// Whether a job asked for something that is not fetched yet.
    pub(super) fn asks(&self) -> bool {
        !self.wanted.borrow().is_empty() || !self.unasked.borrow().is_empty()
    }

    /// Asks `private` what each file is that a job asked about. A file with no answer in the list is not known.
    pub(super) fn ask(&mut self, private: &PrivateFn) {
        let paths: Vec<PathBuf> = std::mem::take(self.unasked.get_mut()).into_iter().collect();
        if paths.is_empty() {
            return;
        }
        match private(paths.clone()) {
            Ok(words) => {
                let mut words = words.into_iter();
                for path in paths {
                    let word = words.next().unwrap_or(Privacy::NotKnown);
                    self.words.insert(path, Some(word));
                }
            }
            Err(e) => {
                tracing::warn!("streams: the journals wait: {}", e.message());
                self.words.extend(paths.into_iter().map(|p| (p, None)));
            }
        }
    }

    /// Reads each file that was asked for, but none that `refusals` keeps out and none above `limit` bytes.
    pub(super) fn fetch(&mut self, b: &saman::Blocking, limit: u64, refusals: &RefusalsFn) {
        let paths: Vec<PathBuf> = std::mem::take(self.wanted.get_mut()).into_iter().collect();
        if paths.is_empty() {
            return;
        }
        match refusals(paths.clone()) {
            Ok(whys) => {
                for (path, why) in paths.into_iter().zip(whys) {
                    let read = match why {
                        Some(why) => Read::Not(why),
                        None => read_file(b, &path, limit),
                    };
                    self.read.insert(path, read);
                }
            }
            Err(e) => {
                let why = e.message().to_owned();
                self.read
                    .extend(paths.into_iter().map(|p| (p, Read::NoList(why.clone()))));
            }
        }
    }
}

fn read_file(b: &saman::Blocking, path: &Path, limit: u64) -> Read {
    let cannot = |e: std::io::Error| Read::Not(format!("its file cannot be read: {e}"));
    match eitri::fs::metadata(b, path) {
        Err(e) => cannot(e),
        // a pipe or a device can give no end
        Ok(meta) if !meta.is_file() => Read::Not("it is not a file".to_owned()),
        Ok(meta) if meta.len() > limit => Read::Not(format!(
            "its file is larger than the limit of {limit} bytes"
        )),
        Ok(_) => match eitri::fs::read_to_string(b, path) {
            Ok(text) => Read::Text(text),
            Err(e) => cannot(e),
        },
    }
}

/// The journal of one document that a pass reads.
pub(super) struct Doc<'a> {
    /// The project's folder.
    pub project: &'a Path,
    /// The folder of the editor's journals: its writers are the editor's runs.
    pub journals: &'a Path,
    /// The stream's document that the journal's events are of from the `Base` that is looked at.
    pub id: DocId,
    pub files: &'a Files,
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
fn on_disk(
    st: &mut Store,
    s: StreamId,
    branch: &RepoBranch,
    doc: DocId,
) -> villa::Result<Vec<OnDisk>> {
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
    let by = By(w, None);
    let (version, _) = take_at(b, st, s, rel, Some(text), by, onto, &Cause::default())?;
    let version = version.ok_or_else(|| villa::Error::internal("a taken file has no version"))?;
    st.disk_taken(s, rel)?;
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

/// Takes back what a save wrote over: the text of stream `s` that the save at `version` does not stand on, typed in an
/// editor or taken from the disk. So the newest text is the saved text, with what an agent or a tool put in the stream.
/// Text that stands on the save came after it and stays. Without `written` (the file does not have the save's text, so the
/// disk's text can be newer) nothing is taken back, and the answer says whether there is such text.
fn save_wins(
    b: &saman::Blocking,
    st: &mut Store,
    s: StreamId,
    doc: &Doc<'_>,
    version: &Version,
    written: bool,
) -> villa::Result<bool> {
    let after = st.events(b, s, Some(doc.id), version)?;
    let undone = st.undone(b, s)?;
    let mut on_top: BTreeSet<EventId> = version.0.iter().copied().collect();
    let mut over = Vec::new();
    for ev in after {
        if ev.parents.0.iter().any(|p| on_top.contains(p)) {
            on_top.insert(ev.id);
        } else if is_text(&ev.op) && !undone.contains(&ev.id) {
            over.push(ev.id);
        }
    }
    if over.is_empty() {
        return Ok(true);
    }
    // it reads every journal: only when there is something to ask about
    let mine = skra::Journal::next_seqs(b, doc.journals)?;
    over.retain(|id| {
        mine.contains_key(&id.writer) || st.writer_of(id.writer).is_some_and(|w| is_disk_base(&w))
    });
    if over.is_empty() {
        return Ok(true);
    }
    if written {
        // a writer of its own: a later save does not take these events back again
        let w = tool_writer(st, "save", doc.project)?;
        st.undo_group(b, s, w, &over, &Cause::default())?;
    }
    Ok(written)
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
    branch: &RepoBranch,
) -> villa::Result<Option<JournalBase>> {
    let rel = path
        .and_then(|p| p.strip_prefix(doc.project).ok())
        .map(Path::to_path_buf);
    let mut row = JournalBase {
        segment: mark.segment,
        offset: mark.offset,
        hash,
        stream: s,
        stream_doc: doc.id,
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
        return Ok(Some(row));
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
        return Ok(Some(row));
    };
    // the stream holds the path under a document that is not this journal's (another project's file): no version of it
    // is a parent for these events, and the file's text is no change of it
    if now.is_none() && st.paths(b, s)?.contains_key(&rel) {
        row.why = Some("the hub holds this file under another document".to_owned());
        return Ok(Some(row));
    }
    let last = rows.last().map(|r| &r.version);
    let Some(read) = doc.files.get(path) else {
        return Ok(None);
    };
    match read {
        Read::Text(file) if content_hash(file.as_bytes()) == hash => {
            row.anchor = Some(match rows.last() {
                // a file that the stream removed is made again by a take, also with the text that it had
                Some(r) if r.hash == hash && now.is_some() => r.version.clone(),
                // a change outside, also when an older version had this text
                _ => disk_take(b, st, s, doc.id, &rel, file, last, doc.project)?,
            });
        }
        Read::Text(file) => {
            row.anchor = older(&rows);
            if row.anchor.is_none() {
                // typed and saved before the hub had the text under the typing: the save without its events
                let before = journal
                    .saved_since(mark, file)
                    .and_then(|since| undone(file, since))
                    .filter(|t| content_hash(t.as_bytes()) == hash);
                match before {
                    Some(text) => {
                        row.anchor =
                            Some(disk_take(b, st, s, doc.id, &rel, &text, last, doc.project)?);
                    }
                    // typing on this `Base` has no place. The file's text is known all the same, so the stream does
                    // not stay behind the file
                    None => {
                        if now.as_ref().is_none_or(|(_, text)| text != file) {
                            disk_take(b, st, s, doc.id, &rel, file, last, doc.project)?;
                        }
                        row.why = Some(CHANGED_OUTSIDE.to_owned());
                    }
                }
            }
        }
        Read::Not(why) => {
            row.anchor = older(&rows);
            if row.anchor.is_none() {
                row.why = Some(why.clone());
            }
        }
        Read::NoList(why) => {
            row.anchor = older(&rows);
            if row.anchor.is_none() {
                row.why = Some(format!("{NO_LIST}: {why}"));
            }
        }
    }
    Ok(Some(row))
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

/// What [`saved`] did.
pub(super) enum Saved {
    /// The save is placed.
    Placed,
    /// The save is placed, and its text is not the text of the hub's version: the text is not known.
    Differs,
    /// The save is placed and the stream has its text, which the disk has or had: the text is known.
    Confirmed,
    /// It has no `Saved` record and the file does not have its text yet.
    NotYet,
    /// The file is not read yet ([`Files`]), or there is no deny list to read it under: the record is read again.
    NotRead,
}

/// A save after the `Base` of `row`. The row that the events after it stand on, with the save's place when the save gave a
/// text back that was not known.
pub(super) fn saved(
    b: &saman::Blocking,
    st: &mut Store,
    doc: &Doc<'_>,
    row: &mut JournalBase,
    save: &Save<'_>,
) -> villa::Result<Saved> {
    let s = row.stream;
    // the file's text, when it is the text of this save: what the save wrote over is taken back only then
    let mut file = None;
    if let Some(rel) = &row.rel {
        match doc.files.get(&doc.project.join(rel)) {
            None | Some(Read::NoList(_)) => return Ok(Saved::NotRead),
            Some(Read::Text(text)) if content_hash(text.as_bytes()) == save.hash => {
                file = Some(text);
            }
            Some(Read::Text(_) | Read::Not(_)) => {}
        }
    }
    if !save.done && file.is_none() {
        return Ok(Saved::NotYet);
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
            let is_the_files = save_wins(b, st, s, doc, &version, file.is_some())?;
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
            return Ok(match is_the_files {
                true => Saved::Confirmed,
                false => Saved::Differs,
            });
        } else {
            tracing::warn!(
                doc = doc.id.0,
                "streams: a save of an editor's journal is not the text of the hub's version"
            );
            return Ok(Saved::Differs);
        }
    }
    // the text is not known, and the file has what this save wrote: it comes in as the disk's change
    let (Some(rel), Some(text)) = (row.rel.clone(), file) else {
        return Ok(Saved::Placed);
    };
    let last = st.on_disk(s, doc.id)?.last().map(|r| r.version.clone());
    let version = disk_take(b, st, s, doc.id, &rel, text, last.as_ref(), doc.project)?;
    save_wins(b, st, s, doc, &version, true)?;
    *row = JournalBase {
        segment: save.mark.segment,
        offset: save.mark.offset,
        hash: save.hash,
        stream: s,
        stream_doc: doc.id,
        anchor: Some(version),
        why: None,
        unsaved: false,
        rel: Some(rel),
        replaces: save.upto,
    };
    Ok(Saved::Confirmed)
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
