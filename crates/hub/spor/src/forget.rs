//! The deletion of a text at every place of the store: the events that put it in, also one key at a time, the copies in
//! later deletions, the snapshots, the logs of the forks, and the rows of the quarantine.
//!
//! Each stream is played again from its start, char by char, so a text is found by its place and not by the text of one
//! event: a text of three characters is no other text of three characters, and one that was typed key by key is found
//! whole. A deleted char becomes U+FFFD. Every length stays, so later events still apply.
//!
//! **A char that an open stream still has in a file is never touched.** The hub's text is the file's text there: with
//! other chars in it, the next write of an agent would put them into the file. The answer says that such a text is
//! still in the file ([`Found::live`]).

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::PathBuf;

use skra::{BadWhy, DocId, Event, EventId, Op, REDACTED, Record, StreamId, WriterId};

use crate::db;
use crate::egwalker::{Lv, XfOp};
use crate::engine::DocEngine;
use crate::log::Rw;
use crate::store::{Crash, Store, doc_of, is_text};
use crate::stream_state::{RewriteWrite, StreamEvent, mask_quarantined, why_text};
use crate::types::StreamState;

/// What goes.
#[derive(Clone, PartialEq, Eq)]
pub enum Lost {
    /// Each place that has this text, or had it.
    Text(String),
    /// What `writer` put in with its events from number `from` on: typing that the user let go.
    Typed { writer: WriterId, from: u64 },
}

/// One file that has, or had, what is looked for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Found {
    pub doc: DocId,
    /// The repository, and the file's path below the top of its checkout; none when no record names the file.
    pub repo: Option<PathBuf>,
    pub path: Option<PathBuf>,
    /// The events, snapshots and rows that have it.
    pub records: usize,
    /// The file has it now on some branch, so what the file has stays.
    pub live: bool,
}

/// The places of the chars that go.
#[derive(Default)]
struct Marks {
    /// By event: its document, and the offsets of the chars.
    events: HashMap<EventId, (DocId, BTreeSet<usize>)>,
    /// By the stream whose log has the snapshot, and the document.
    snapshots: BTreeMap<(StreamId, DocId), BTreeSet<usize>>,
    /// The documents whose file has the text now.
    live: BTreeSet<DocId>,
}

/// `text` with U+FFFD for the chars at `at`; none when it changes nothing.
fn masked(text: &str, at: &BTreeSet<usize>) -> Option<String> {
    let out: String = text
        .chars()
        .enumerate()
        .map(|(i, c)| if at.contains(&i) { REDACTED } else { c })
        .collect();
    (out != text).then_some(out)
}

fn text_mut(op: &mut Op) -> Option<&mut String> {
    match op {
        Op::Insert { text, .. } | Op::Delete { text, .. } => Some(text),
        _ => None,
    }
}

fn text_of(op: &Op) -> Option<&str> {
    match op {
        Op::Insert { text, .. } | Op::Delete { text, .. } => Some(text),
        _ => None,
    }
}

/// The offsets, in chars, where `needle` starts in `text`.
fn starts(text: &[char], needle: &[char]) -> Vec<usize> {
    if needle.is_empty() || needle.len() > text.len() {
        return Vec::new();
    }
    (0..=text.len() - needle.len())
        .filter(|i| text[*i..*i + needle.len()] == *needle)
        .collect()
}

/// The chars of one document that go: its events and its base text played again.
struct Trace<'a> {
    engine: &'a DocEngine,
    needle: Option<Vec<char>>,
    /// The text now, as local versions.
    text: Vec<Lv>,
    marked: HashSet<u32>,
}

impl Trace<'_> {
    /// Marks each place of the needle that has a char of `from..to`.
    fn look(&mut self, from: usize, to: usize) {
        let Some(needle) = &self.needle else {
            return;
        };
        let reach = needle.len().saturating_sub(1);
        let lo = from.saturating_sub(reach);
        let hi = to.saturating_add(reach).min(self.text.len());
        let near: Vec<char> = self.text[lo..hi]
            .iter()
            .map(|lv| self.engine.char_of(*lv))
            .collect();
        for at in starts(&near, needle) {
            let run = &self.text[lo + at..lo + at + needle.len()];
            self.marked.extend(run.iter().map(|lv| lv.0));
        }
    }

    /// Plays the document, and marks the copies in its deletions.
    fn run(&mut self, own: &HashSet<EventId>) -> villa::Result<()> {
        let mut cuts: Vec<(Lv, Vec<Lv>)> = Vec::new();
        for op in self.engine.ops_from_start()? {
            match op {
                XfOp::Ins { pos, lv, len } => {
                    let new = (lv.0..).take(len).map(Lv);
                    self.text.splice(pos..pos, new);
                    if self.engine.event_of(lv).is_some_and(|id| own.contains(&id)) {
                        self.marked.extend((lv.0..).take(len));
                    }
                    self.look(pos, pos + len);
                }
                XfOp::Del { pos, len, lv } => {
                    let gone: Vec<Lv> = self.text.drain(pos..pos + len).collect();
                    match cuts.last_mut() {
                        // one deletion, in pieces: another writer changed the text between them
                        Some((at, all)) if *at == lv => all.extend(gone),
                        _ => cuts.push((lv, gone)),
                    }
                    self.look(pos, pos);
                }
            }
        }
        for (first, gone) in cuts {
            let whole = self.engine.len_at(first);
            let any = gone.iter().any(|lv| self.marked.contains(&lv.0));
            if gone.len() == whole {
                for (i, lv) in (first.0..).zip(&gone) {
                    if self.marked.contains(&lv.0) {
                        self.marked.insert(i);
                    }
                }
            } else if any {
                // some of its chars were gone already, so nothing says which of its chars these are
                self.marked.extend((first.0..).take(whole));
            }
        }
        Ok(())
    }
}

impl Store {
    /// Where the store has `what`.
    pub fn find_lost(&mut self, b: &saman::Blocking, what: &Lost) -> villa::Result<Vec<Found>> {
        let marks = self.marks(b, what)?;
        self.found(b, &marks, what)
    }

    /// Removes `what` from the documents `of` (every document with none). What it found; a call that a crash stopped can
    /// be made again. A document whose file still has the text keeps what the file has.
    pub fn forget_lost(
        &mut self,
        b: &saman::Blocking,
        what: &Lost,
        of: Option<&[DocId]>,
    ) -> villa::Result<Vec<Found>> {
        let mut marks = self.marks(b, what)?;
        let wanted = |doc: &DocId| of.is_none_or(|of| of.contains(doc));
        marks.events.retain(|_, (doc, _)| wanted(doc));
        marks.snapshots.retain(|(_, doc), _| wanted(doc));
        marks.live.retain(wanted);
        let mut found = self.found(b, &marks, what)?;
        found.retain(|f| wanted(&f.doc));
        // a fork goes before its parent: a crash between two leaves the parent's text, which the next call finds it by
        let mut streams = self.all_streams()?;
        streams.sort_by_key(|s| std::cmp::Reverse(s.0));
        for s in streams {
            self.mask_log(b, s, &marks)?;
        }
        self.forget_reads();
        self.mask_quarantine(what, of)?;
        Ok(found)
    }

    fn marks(&mut self, b: &saman::Blocking, what: &Lost) -> villa::Result<Marks> {
        let mut marks = Marks::default();
        let streams = self.all_streams()?;
        for s in &streams {
            let list = self.list(b, *s)?;
            let snapshot = self.snapshot_of(*s)?;
            let mut docs: BTreeSet<DocId> = BTreeSet::new();
            let mut own: HashSet<EventId> = HashSet::new();
            for e in list.iter().filter(|e| is_text(&e.op)) {
                docs.extend(doc_of(&e.op));
                if let Lost::Typed { writer, from } = what
                    && e.id.writer == *writer
                    && e.id.seq >= *from
                    && matches!(e.op, Op::Insert { .. })
                {
                    own.insert(e.id);
                }
            }
            docs.extend(snapshot.iter().flat_map(|sn| sn.docs.iter().map(|d| d.0)));
            if matches!(what, Lost::Typed { .. }) && own.is_empty() {
                continue;
            }
            for doc in docs {
                self.mark_doc(b, (*s, doc), what, &own, &mut marks)?;
            }
            if let Lost::Text(text) = what {
                // a copy in an event that the text of the document does not show, as of two deletions of one place
                let needle: Vec<char> = text.chars().collect();
                for e in &list {
                    mark_copies(e, &needle, &mut marks);
                }
            }
        }
        self.spare(b, &streams, &mut marks)?;
        Ok(marks)
    }

    /// The marks of one document of one stream.
    fn mark_doc(
        &mut self,
        b: &saman::Blocking,
        (s, doc): (StreamId, DocId),
        what: &Lost,
        own: &HashSet<EventId>,
        marks: &mut Marks,
    ) -> villa::Result<()> {
        let open = matches!(self.stream(s)?.state, StreamState::Open { .. });
        let shown = open && self.paths(b, s)?.values().any(|d| *d == doc);
        let owner = self.owner_of_snapshot(s)?;
        let engine = self.engine(b, s, doc)?;
        let needle = match what {
            Lost::Text(text) => {
                let needle: Vec<char> = text.chars().collect();
                if !engine.has_chars(&needle) {
                    return Ok(());
                }
                Some(needle)
            }
            Lost::Typed { .. } => None,
        };
        let mut trace = Trace {
            engine,
            needle,
            text: Vec::new(),
            marked: HashSet::new(),
        };
        trace.run(own)?;
        if let Some(needle) = &trace.needle
            && shown
        {
            let now: Vec<char> = trace.text.iter().map(|lv| engine.char_of(*lv)).collect();
            if !starts(&now, needle).is_empty() {
                marks.live.insert(doc);
            }
        }
        for lv in trace.marked {
            match engine.event_of(Lv(lv)).zip(engine.char_id(Lv(lv))) {
                Some((id, at)) => {
                    let of = marks.events.entry(id).or_insert((doc, BTreeSet::new()));
                    of.1.insert(at.off as usize);
                }
                None => {
                    let of = marks.snapshots.entry((owner, doc)).or_default();
                    of.insert(lv as usize);
                }
            }
        }
        Ok(())
    }

    /// The stream whose log has the snapshot that `s` sits on.
    fn owner_of_snapshot(&self, s: StreamId) -> villa::Result<StreamId> {
        let mut at = s;
        while !self.logs.get(&at).is_some_and(|l| l.snapshot.is_some()) {
            match self.stream(at)?.parent {
                Some(parent) => at = parent,
                None => return Ok(s),
            }
        }
        Ok(at)
    }

    /// Takes the marks off each char that a file of an open stream has now.
    fn spare(
        &mut self,
        b: &saman::Blocking,
        streams: &[StreamId],
        marks: &mut Marks,
    ) -> villa::Result<()> {
        let mut docs: BTreeSet<DocId> = marks.events.values().map(|(doc, _)| *doc).collect();
        docs.extend(marks.snapshots.keys().map(|(_, doc)| *doc));
        for s in streams {
            if !matches!(self.stream(*s)?.state, StreamState::Open { .. }) {
                continue;
            }
            let owner = self.owner_of_snapshot(*s)?;
            let shown: Vec<DocId> = self.paths(b, *s)?.into_values().collect();
            for doc in shown.into_iter().filter(|d| docs.contains(d)) {
                let engine = self.engine(b, *s, doc)?;
                for lv in engine.ids_at(engine.tip())? {
                    match engine.event_of(lv).zip(engine.char_id(lv)) {
                        Some((id, at)) => {
                            if let Some((_, of)) = marks.events.get_mut(&id) {
                                of.remove(&(at.off as usize));
                            }
                        }
                        None => {
                            if let Some(of) = marks.snapshots.get_mut(&(owner, doc)) {
                                of.remove(&(lv.0 as usize));
                            }
                        }
                    }
                }
            }
        }
        marks.events.retain(|_, (_, at)| !at.is_empty());
        marks.snapshots.retain(|_, at| !at.is_empty());
        Ok(())
    }

    /// The files of `marks`, and of the quarantine's rows.
    fn found(
        &mut self,
        b: &saman::Blocking,
        marks: &Marks,
        what: &Lost,
    ) -> villa::Result<Vec<Found>> {
        let mut records: BTreeMap<DocId, usize> = marks.live.iter().map(|d| (*d, 0)).collect();
        for (doc, _) in marks.events.values() {
            *records.entry(*doc).or_default() += 1;
        }
        for (_, doc) in marks.snapshots.keys() {
            *records.entry(*doc).or_default() += 1;
        }
        for row in self.quarantine_of(what)? {
            *records.entry(row.doc).or_default() += 1;
        }
        let mut out = Vec::with_capacity(records.len());
        for (doc, records) in records {
            let (repo, path) = self.name_of(b, doc)?;
            out.push(Found {
                doc,
                repo,
                path,
                records,
                live: marks.live.contains(&doc),
            });
        }
        Ok(out)
    }

    /// The repository and the path of `doc`: as a stream has it now, else as it was made.
    fn name_of(
        &mut self,
        b: &saman::Blocking,
        doc: DocId,
    ) -> villa::Result<(Option<PathBuf>, Option<PathBuf>)> {
        let mut made = (None, None);
        for s in self.all_streams()? {
            let repo = self.repo_branch_of(s)?.map(|r| r.repo);
            let now = self.paths(b, s)?;
            if let Some((path, _)) = now.iter().find(|(_, d)| **d == doc) {
                return Ok((repo, Some(path.clone())));
            }
            if made.1.is_none() {
                let path = self.list(b, s)?.iter().find_map(|e| match &e.op {
                    Op::Create { doc: d, path, .. } if *d == doc => Some(path.clone()),
                    _ => None,
                });
                if path.is_some() {
                    made = (repo, path);
                }
            }
        }
        if made.1.is_none() {
            let rel: Option<String> = self
                .owned
                .conn()
                .prepare("select rel from journal_base where doc = ?1 or stream_doc = ?1 limit 1")
                .map_err(db)?
                .query_map([doc.0 as i64], |r| r.get::<_, Option<String>>(0))
                .map_err(db)?
                .next()
                .transpose()
                .map_err(db)?
                .flatten();
            made.1 = rel.map(PathBuf::from);
        }
        Ok(made)
    }

    /// Writes the log of `s` again without the marked chars.
    fn mask_log(&mut self, b: &saman::Blocking, s: StreamId, marks: &Marks) -> villa::Result<()> {
        self.ensure_view(b, s)?;
        let unloaded = || villa::Error::internal("a stream is not loaded");
        let log = self.logs.get(&s).ok_or_else(unloaded)?;
        let mask = |rec: &mut Record| match rec {
            Record::Event(e) => {
                let Some((_, at)) = marks.events.get(&e.id) else {
                    return Rw::Keep;
                };
                match text_mut(&mut e.op).and_then(|t| masked(t, at).map(|new| *t = new)) {
                    Some(()) => Rw::Changed,
                    None => Rw::Keep,
                }
            }
            Record::Snapshot(sn) => {
                let mut what = Rw::Keep;
                for (doc, _, _, text) in &mut sn.docs {
                    if let Some(at) = marks.snapshots.get(&(s, *doc))
                        && let Some(new) = masked(text, at)
                    {
                        *text = new;
                        what = Rw::Changed;
                    }
                }
                what
            }
            _ => Rw::Keep,
        };
        let (prepared, (events, snapshots)) = log.rewrite_prepare(b, mask)?;
        if events + snapshots == 0 {
            return Ok(());
        }
        if self.crash_at(Crash::AfterNewFiles) {
            return Err(Store::crashed(Crash::AfterNewFiles));
        }
        let seals = self.reseal(s, prepared.events())?;
        let docs = self
            .logs
            .get(&s)
            .ok_or_else(unloaded)?
            .index_after(b, &prepared)?;
        let rewrite = StreamEvent::Rewrite(RewriteWrite {
            seals,
            folded: Vec::new(),
            docs,
            committed: prepared.committed(),
        });
        if let Err(e) = self.run(s, &rewrite, &[s], BTreeSet::new()) {
            if let Some(log) = self.logs.get(&s) {
                log.discard(b, &prepared)?;
            }
            return Err(e);
        }
        if self.crash_at(Crash::AfterCommit) {
            return Err(Store::crashed(Crash::AfterCommit));
        }
        let stop_mid = self.crash_at(Crash::MidApply);
        self.logs
            .get_mut(&s)
            .ok_or_else(unloaded)?
            .apply(b, prepared, stop_mid)
    }

    /// The rows of the quarantine that have `what`. The rows of one journal are read in its order, so a text that was
    /// typed key by key is found.
    fn quarantine_of(&self, what: &Lost) -> villa::Result<Vec<Row>> {
        let mut st = self
            .owned
            .conn()
            .prepare(
                "select root, doc, segment, offset, why, event from quarantine where event is not null \
                 order by root, doc, segment, offset",
            )
            .map_err(db)?;
        let rows = st
            .query_map([], |r| {
                Ok(Row {
                    root: r.get(0)?,
                    doc: DocId(r.get::<_, i64>(1)? as u64),
                    segment: r.get(2)?,
                    offset: r.get(3)?,
                    why: r.get(4)?,
                    event: r.get(5)?,
                })
            })
            .map_err(db)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(db)?;
        let mut hit = vec![false; rows.len()];
        // the rows of a run of typing: where the next char of it comes, and what it has so far
        let mut run: Vec<usize> = Vec::new();
        let mut said = String::new();
        let mut next: Option<(String, DocId, usize)> = None;
        for (i, row) in rows.iter().enumerate() {
            let event = row.read();
            match (what, &event) {
                (Lost::Typed { writer, from }, Some(e)) => {
                    hit[i] = e.id.writer == *writer && e.id.seq >= *from;
                }
                (Lost::Typed { .. }, None) => {}
                (Lost::Text(text), None) => {
                    let bytes = text.as_bytes();
                    hit[i] =
                        !bytes.is_empty() && row.event.windows(bytes.len()).any(|w| w == bytes);
                }
                (Lost::Text(text), Some(e)) => {
                    hit[i] = text_of(&e.op).is_some_and(|t| t.contains(text.as_str()));
                    let Op::Insert { pos, text: new, .. } = &e.op else {
                        next = None;
                        continue;
                    };
                    if next != Some((row.root.clone(), row.doc, *pos)) {
                        run.clear();
                        said.clear();
                    }
                    run.push(i);
                    said.push_str(new);
                    if said.contains(text.as_str()) {
                        for at in run.drain(..) {
                            hit[at] = true;
                        }
                        said.clear();
                    }
                    next = Some((row.root.clone(), row.doc, pos + new.chars().count()));
                }
            }
        }
        let hits = rows.into_iter().zip(hit);
        Ok(hits.filter_map(|(row, hit)| hit.then_some(row)).collect())
    }

    /// The rows of the quarantine with `what` keep their reason, and have no text any more.
    fn mask_quarantine(&mut self, what: &Lost, of: Option<&[DocId]>) -> villa::Result<()> {
        let rows = self.quarantine_of(what)?;
        for row in rows {
            if of.is_some_and(|of| !of.contains(&row.doc)) {
                continue;
            }
            let event = row.read().and_then(|mut e| {
                let text = text_mut(&mut e.op)?;
                *text = text.chars().map(|_| REDACTED).collect();
                why_text(&BadWhy::Clash { event: e }).1
            });
            let place = (row.root.as_str(), row.doc, row.segment, row.offset);
            mask_quarantined(self.owned.conn(), place, event)?;
        }
        Ok(())
    }
}

/// Marks each place of `needle` in the text of `e` itself.
fn mark_copies(e: &Event, needle: &[char], marks: &mut Marks) {
    let Some((doc, text)) = doc_of(&e.op).zip(text_of(&e.op)) else {
        return;
    };
    let text: Vec<char> = text.chars().collect();
    for at in starts(&text, needle) {
        let of = marks.events.entry(e.id).or_insert((doc, BTreeSet::new()));
        of.1.extend(at..at + needle.len());
    }
}

/// A row of the quarantine with a text.
struct Row {
    root: String,
    doc: DocId,
    segment: u32,
    offset: i64,
    why: String,
    event: Vec<u8>,
}

impl Row {
    /// The event that the row has; none for a record that does not decode.
    fn read(&self) -> Option<Event> {
        if self.why.starts_with("undecodable:") {
            return None;
        }
        match skra::decode(&self.event).ok()? {
            Record::Event(e) => Some(e),
            _ => None,
        }
    }
}
