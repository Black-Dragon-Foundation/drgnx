//! Reading a stream: the paths of its documents, the text of a document, and where a position of an older version stands
//! now. The engines are one for each `(stream, document)`; each takes the events of the stream's logical list that it has
//! not taken yet before it answers, so an answer is never from an old version of the log.

use std::collections::hash_map::Entry;
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

use skra::{DocId, Event, EventId, Op, StreamId, Version};

use crate::db;
use crate::egwalker::XfOp;
use crate::engine::DocEngine;
use crate::store::{PathIndex, Store, doc_of, is_text, maximal, past_of};
use crate::types::Cause;

/// The start of the reason of a `Base` that waits for a deny list that reads: no mark, the next pass looks at it again.
pub const NO_LIST: &str = "the deny list has a problem, so no file is read";

/// The start of the reason of a `Base` and of a row of typing that the hub keeps no text of.
pub const WITHHELD: &str = "no text of it is kept";

/// The start of the reason of the row that says: nobody can tell now whether the file is private, so its typing is not
/// taken and the next pass asks again. That pass drops the row ([`Store::drop_unasked`]).
pub const UNASKED: &str = "the hub cannot tell whether it is private";

/// Why a text is not known, when the file changed outside the editor.
pub const CHANGED_OUTSIDE: &str =
    "it changed outside the editor, and the hub has no record of that change yet";

/// The error of a read of a text that is not known. Not `Refused`: an agent's write takes that kind for a file held as
/// bytes and goes on without a word.
fn unknown_text(name: &str, why: &str) -> villa::Error {
    villa::Error::invalid(format!(
        "The text of {name} is not known: {why}. Save the file in the editor, or choose in the strip above it."
    ))
}

/// Which `journal_base` rows `j` make a text not known. `?2`, `?3`, `?4`: the reasons [`NO_LIST`], [`UNASKED`] and
/// [`WITHHELD`], as patterns. `?5`: the question is whether a take of the disk is refused.
///
/// The stream's text of a file with a withheld row is never known until a version of the file stands after the row (a
/// `Base` or a take of the disk, from a time when the file was normal). A take of the disk is such a version, so it is
/// refused only while the file is not the full truth (`unsaved`), as for the newest row of the other two reasons.
const STANDS: &str = "((why like ?2 or why like ?3 or (why like ?4 and unsaved)) and not exists(\
     select 1 from journal_base k where k.root = j.root and k.doc = j.doc \
     and (k.segment, k.offset) > (j.segment, j.offset)) \
     or (why like ?4 and not ?5 and not exists(\
     select 1 from journal_base k where k.root = j.root and k.doc = j.doc \
     and (k.segment, k.offset) > (j.segment, j.offset) and k.why is null and k.anchor is not null)))";

/// The files of a stream for a walk over all of it. A file that is left out is neither gone nor empty: the walk does
/// nothing to it, on the disk or in a tree that it writes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Walk {
    pub files: BTreeMap<PathBuf, DocId>,
    /// Each file whose text the store does not have, with why.
    pub left_out: BTreeMap<PathBuf, String>,
}
/// A document as a version of its stream had it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DocAt {
    /// The document's events that the version has, the maximal ones: the parents of an event written against this text.
    pub parents: Vec<EventId>,
    /// The text then, one char for each byte in a document held as bytes.
    pub text: Vec<char>,
    /// Whether the document existed then (its `Create` is in the version's past, or was folded into a snapshot).
    pub exists: bool,
}

/// One take of a stream: the batch of events one commit added, with its cause. A "record" of the stream.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TakeRow {
    /// The place of the take's first event in the stream's logical list.
    pub index: usize,
    /// How many events the take added.
    pub count: usize,
    pub cause: Cause,
}

/// One take that changed a document: what a list of the changes of a file shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DocTake {
    pub first: EventId,
    pub time_ms: u64,
    pub cause: Cause,
}

impl Store {
    /// How many events the logical list of stream `s` holds.
    pub fn list_len(&mut self, b: &saman::Blocking, s: StreamId) -> villa::Result<usize> {
        Ok(self.list(b, s)?.len())
    }

    /// The documents that an event of stream `s` after its first `len` changed.
    pub fn docs_since(
        &mut self,
        b: &saman::Blocking,
        s: StreamId,
        len: usize,
    ) -> villa::Result<HashSet<DocId>> {
        let list = self.list(b, s)?;
        Ok(list
            .iter()
            .skip(len)
            .filter_map(|e| doc_of(&e.op))
            .collect())
    }

    /// The version of stream `s` after its first `len` events (the maximal ones of them): a place in the list as a version.
    /// A `len` past the end is the whole list.
    pub fn version_at(
        &mut self,
        b: &saman::Blocking,
        s: StreamId,
        len: usize,
    ) -> villa::Result<Version> {
        let list = self.list(b, s)?;
        let n = len.min(list.len());
        Ok(maximal(list[..n].iter().map(|e| &**e)))
    }

    /// The takes of stream `s` in order: each with the place of its first event in the list and its cause. Events a fork
    /// has from its parent's prefix are not takes of this stream (the first take's `index` counts them).
    pub fn takes(&mut self, b: &saman::Blocking, s: StreamId) -> villa::Result<Vec<TakeRow>> {
        self.ensure_view(b, s)?;
        let (prefix, _) = self.parts(s)?;
        let mut start = prefix.events.len();
        let mut st = self
            .owned
            .conn()
            .prepare("select count, cause_json from causes where stream = ?1 order by rowid")
            .map_err(db)?;
        let rows = st
            .query_map([s.0 as i64], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
            })
            .map_err(db)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(db)?;
        let mut out = Vec::with_capacity(rows.len());
        for (count, json) in rows {
            let count = count as usize;
            let cause = serde_json::from_str(&json).map_err(|e| {
                villa::Error::invalid("a cause in streams.db does not read").with_source(e)
            })?;
            out.push(TakeRow {
                index: start,
                count,
                cause,
            });
            start += count;
        }
        Ok(out)
    }

    /// The writer of the event at list index `at` of stream `s` (the writer of the take that starts there).
    pub fn writer_at(
        &mut self,
        b: &saman::Blocking,
        s: StreamId,
        at: usize,
    ) -> villa::Result<Option<skra::WriterId>> {
        Ok(self.list(b, s)?.get(at).map(|e| e.id.writer))
    }

    /// The take of stream `s` (its first list index) that holds each of the events `ids`; none for an event the stream's
    /// list does not hold, or one from a parent's prefix that no take of this stream added.
    pub fn takes_of(
        &mut self,
        b: &saman::Blocking,
        s: StreamId,
        ids: &[EventId],
    ) -> villa::Result<Vec<Option<usize>>> {
        let takes = self.takes(b, s)?;
        let list = self.list(b, s)?;
        let place: std::collections::HashMap<EventId, usize> =
            list.iter().enumerate().map(|(i, e)| (e.id, i)).collect();
        Ok(ids
            .iter()
            .map(|id| {
                let at = *place.get(id)?;
                let i = takes.partition_point(|t| t.index <= at).checked_sub(1)?;
                (at < takes[i].index + takes[i].count).then_some(takes[i].index)
            })
            .collect())
    }

    /// The event that wrote each char of the document at `path` now (none for a char of a snapshot's base text); none when
    /// no document is there.
    pub fn char_authors(
        &mut self,
        b: &saman::Blocking,
        s: StreamId,
        path: &Path,
    ) -> villa::Result<Option<Vec<Option<EventId>>>> {
        self.paths_update(b, s)?;
        let Some(doc) = self
            .pathidx
            .get(&s)
            .and_then(|i| i.paths.get(path).copied())
        else {
            return Ok(None);
        };
        let eng = self.engine(b, s, doc)?;
        let tip = eng.tip().clone();
        let lvs = eng.ids_at(&tip)?;
        Ok(Some(lvs.into_iter().map(|lv| eng.event_of(lv)).collect()))
    }

    /// The takes of stream `s` that changed the document at `path` now, the oldest first; none when no document is
    /// there.
    pub fn takes_of_doc(
        &mut self,
        b: &saman::Blocking,
        s: StreamId,
        path: &Path,
    ) -> villa::Result<Vec<DocTake>> {
        let Some(doc) = self.paths(b, s)?.get(path).copied() else {
            return Ok(Vec::new());
        };
        let takes = self.takes(b, s)?;
        let list = self.list(b, s)?;
        Ok(takes
            .into_iter()
            .filter_map(|t| {
                let own = list.get(t.index..t.index + t.count)?;
                let first = own.iter().find(|e| doc_of(&e.op) == Some(doc))?;
                Some(DocTake {
                    first: first.id,
                    time_ms: first.time_ms,
                    cause: t.cause,
                })
            })
            .collect())
    }

    /// The events that a new `Create`, `Rename` or `Remove` of stream `s` names as its parents now: the maximal path
    /// events.
    pub fn path_parents(
        &mut self,
        b: &saman::Blocking,
        s: StreamId,
    ) -> villa::Result<Vec<EventId>> {
        let list = self.list(b, s)?;
        let path = list.iter().filter(|e| {
            matches!(
                e.op,
                Op::Create { .. } | Op::Rename { .. } | Op::Remove { .. }
            )
        });
        Ok(maximal(path.map(|e| &**e)).0)
    }

    /// The document `doc` of stream `s` as version `v` had it: its text and the events that an edit against that text
    /// names as its parents. A document that `v` does not have yet is empty with no parents.
    pub fn doc_at(
        &mut self,
        b: &saman::Blocking,
        s: StreamId,
        doc: DocId,
        v: &Version,
    ) -> villa::Result<DocAt> {
        self.known_text(b, s, doc)?;
        self.doc_at_any(b, s, doc, v)
    }

    /// [`Store::doc_at`] also for a document whose text is not known: for the intake, which makes it known again.
    pub fn doc_at_any(
        &mut self,
        b: &saman::Blocking,
        s: StreamId,
        doc: DocId,
        v: &Version,
    ) -> villa::Result<DocAt> {
        let list = self.list(b, s)?;
        let past = past_of(&list, v);
        let creates = |e: &Event| matches!(&e.op, Op::Create { doc: d, .. } if *d == doc);
        let exists = list.iter().zip(&past).any(|(e, p)| *p && creates(e))
            || !list.iter().any(|e| creates(e));
        let own = list
            .iter()
            .zip(&past)
            .filter(|(e, p)| **p && is_text(&e.op) && doc_of(&e.op) == Some(doc))
            .map(|(e, _)| &**e);
        let parents = maximal(own).0;
        let eng = self.engine(b, s, doc)?;
        let f = eng.frontier_of(&parents)?;
        let text = eng.text_at(&f)?;
        Ok(DocAt {
            parents,
            text,
            exists,
        })
    }

    /// Brings the path index of `s` up to the end of the list.
    fn paths_update(&mut self, b: &saman::Blocking, s: StreamId) -> villa::Result<()> {
        self.ensure_view(b, s)?;
        let (Some(p), Some(l)) = (self.prefixes.get(&s), self.logs.get(&s)) else {
            return Err(villa::Error::internal("a stream is not loaded"));
        };
        let snap = l.snapshot.as_ref().or(p.snapshot.as_ref());
        let idx = self
            .pathidx
            .entry(s)
            .or_insert_with(|| PathIndex::new(snap));
        let pn = p.events.len();
        let total = pn + l.events.len();
        while idx.consumed < total {
            let i = idx.consumed;
            let ev = if i < pn {
                &p.events[i]
            } else {
                &l.events[i - pn]
            };
            idx.apply(ev);
        }
        Ok(())
    }

    /// The live documents of stream `s` by path.
    pub fn paths(
        &mut self,
        b: &saman::Blocking,
        s: StreamId,
    ) -> villa::Result<BTreeMap<PathBuf, DocId>> {
        self.paths_update(b, s)?;
        Ok(self
            .pathidx
            .get(&s)
            .map(|i| i.paths.clone())
            .unwrap_or_default())
    }

    /// Whether the document is held as bytes (one char per byte).
    pub fn doc_is_bytes(
        &mut self,
        b: &saman::Blocking,
        s: StreamId,
        doc: DocId,
    ) -> villa::Result<bool> {
        self.paths_update(b, s)?;
        Ok(self
            .pathidx
            .get(&s)
            .and_then(|i| i.bytes.get(&doc).copied())
            .unwrap_or(false))
    }

    /// The engine of a document of stream `s`, at the end of the list.
    pub(crate) fn engine(
        &mut self,
        b: &saman::Blocking,
        s: StreamId,
        doc: DocId,
    ) -> villa::Result<&mut DocEngine> {
        self.ensure_view(b, s)?;
        let key = (s, doc);
        let (Some(p), Some(l)) = (self.prefixes.get(&s), self.logs.get(&s)) else {
            return Err(villa::Error::internal("a stream is not loaded"));
        };
        let eng = match self.engines.entry(key) {
            Entry::Occupied(e) => e.into_mut(),
            Entry::Vacant(v) => {
                let snap = l.snapshot.as_ref().or(p.snapshot.as_ref());
                let base = snap
                    .and_then(|sn| sn.docs.iter().find(|d| d.0 == doc))
                    .map(|d| d.3.as_str());
                v.insert(DocEngine::new(base, snap.is_some())?)
            }
        };
        let pn = p.events.len();
        let total = pn + l.events.len();
        while eng.consumed < total {
            let i = eng.consumed;
            let ev = if i < pn {
                &p.events[i]
            } else {
                &l.events[i - pn]
            };
            if is_text(&ev.op) && doc_of(&ev.op) == Some(doc) {
                eng.add(ev)?;
            }
            eng.consumed += 1;
        }
        eng.settle()?;
        Ok(eng)
    }

    /// Whether the text of `doc` is not known ([`Store::why_not_known`]). An answer over many files leaves such a file
    /// out and names it; a read of the file itself is refused.
    pub fn not_known(&self, doc: DocId) -> villa::Result<bool> {
        Ok(self.why_not_known(doc)?.is_some())
    }

    /// Why the text of `doc` is not known, or none: an editor's journal of it has a mark (`unknown`,
    /// [`Store::mark_unknown`]), a `Base` row says that the hub cannot say now whether the file is private ([`NO_LIST`],
    /// [`UNASKED`]), or a row says that typing was kept out of the store ([`WITHHELD`]).
    pub fn why_not_known(&self, doc: DocId) -> villa::Result<Option<String>> {
        self.why_of(doc, false)
    }

    /// Whether a take of the disk into `doc` is refused: the file is not the full truth of its text.
    pub fn not_known_for_disk(&self, doc: DocId) -> villa::Result<bool> {
        Ok(self.why_of(doc, true)?.is_some())
    }

    fn why_of(&self, doc: DocId, disk: bool) -> villa::Result<Option<String>> {
        // the mark is keyed by the journal's document, which its `Base` rows tie to the stream's
        self.first_why(
            &format!(
                "select why from unknown u where u.doc = ?1 or exists(\
                 select 1 from journal_base j where j.root = u.root and j.doc = u.doc and j.stream_doc = ?1) \
                 union all select why from journal_base j where stream_doc = ?1 and {STANDS}"
            ),
            (
                doc.0 as i64,
                format!("{NO_LIST}%"),
                format!("{UNASKED}%"),
                format!("{WITHHELD}%"),
                disk,
            ),
        )
    }

    /// Whether the text of the file at `rel`, which stream `s` has no document for, is not known.
    pub fn not_known_at(&self, stream: StreamId, rel: &Path) -> villa::Result<bool> {
        Ok(self.why_not_known_at(stream, rel, false)?.is_some())
    }

    /// [`Store::not_known_for_disk`] for the file at `rel`, which no document of the store has.
    pub fn not_known_for_disk_at(&self, stream: StreamId, rel: &Path) -> villa::Result<bool> {
        Ok(self.why_not_known_at(stream, rel, true)?.is_some())
    }

    /// [`Store::why_not_known`] for the file at `rel`, which no document of the store has.
    fn why_not_known_at(
        &self,
        stream: StreamId,
        rel: &Path,
        disk: bool,
    ) -> villa::Result<Option<String>> {
        // a journal's rows name its stream: a file at this path in another repository is not this one
        let parent = self.stream(stream)?.parent.unwrap_or(stream);
        self.first_why(
            &format!(
                "select why from unknown u where exists(\
                 select 1 from journal_base j where j.root = u.root and j.doc = u.doc and j.rel = ?1 \
                 and j.stream in (?6, ?7)) \
                 union all select why from journal_base j where rel = ?1 and stream in (?6, ?7) and {STANDS}"
            ),
            (
                rel.to_string_lossy().into_owned(),
                format!("{NO_LIST}%"),
                format!("{UNASKED}%"),
                format!("{WITHHELD}%"),
                disk,
                stream.0 as i64,
                parent.0 as i64,
            ),
        )
    }

    fn first_why(
        &self,
        sql: &str,
        params: impl urdr::sql::Params,
    ) -> villa::Result<Option<String>> {
        let mut st = self.owned.conn().prepare(sql).map_err(db)?;
        let why = st
            .query_map(params, |r| r.get::<_, String>(0))
            .map_err(db)?
            .next()
            .transpose()
            .map_err(db)?;
        Ok(why)
    }

    /// Refuses a document that is [`Store::not_known`], by its file's path in stream `s`.
    fn known_text(&mut self, b: &saman::Blocking, s: StreamId, doc: DocId) -> villa::Result<()> {
        let Some(why) = self.why_not_known(doc)? else {
            return Ok(());
        };
        let mut name = self
            .paths(b, s)?
            .into_iter()
            .find(|(_, d)| *d == doc)
            .map(|(p, _)| p);
        // a file that the stream removed since: the path it was made at
        if name.is_none() {
            name = self.list(b, s)?.iter().find_map(|e| match &e.op {
                Op::Create { doc: d, path, .. } if *d == doc => Some(path.clone()),
                _ => None,
            });
        }
        let name = name.map_or_else(
            || format!("document {}", doc.0),
            |p| p.display().to_string(),
        );
        if !self.not_known_for_disk(doc)? {
            return Err(no_history(&name));
        }
        Err(unknown_text(&name, &why))
    }

    /// Whether the file at `path` of stream `s` is not known only because the hub keeps no text of it: the file on the
    /// disk is the full truth, and a reader that is allowed to read it can answer from there.
    pub fn kept_out_of_history(
        &mut self,
        b: &saman::Blocking,
        s: StreamId,
        path: &Path,
    ) -> villa::Result<bool> {
        self.paths_update(b, s)?;
        match self
            .pathidx
            .get(&s)
            .and_then(|i| i.paths.get(path).copied())
        {
            Some(doc) => Ok(self.not_known(doc)? && !self.not_known_for_disk(doc)?),
            None => Ok(self.not_known_at(s, path)? && !self.not_known_for_disk_at(s, path)?),
        }
    }

    /// The bytes of the document at `path` in stream `s` now, or none when no document is there.
    pub fn text(
        &mut self,
        b: &saman::Blocking,
        s: StreamId,
        path: &Path,
    ) -> villa::Result<Option<Vec<u8>>> {
        self.paths_update(b, s)?;
        let Some(doc) = self
            .pathidx
            .get(&s)
            .and_then(|i| i.paths.get(path).copied())
        else {
            let name = path.display().to_string();
            return match self.why_not_known_at(s, path, false)? {
                Some(_) if !self.not_known_for_disk_at(s, path)? => Err(no_history(&name)),
                Some(why) => Err(unknown_text(&name, &why)),
                None => Ok(None),
            };
        };
        self.known_text(b, s, doc)?;
        self.held(b, s, doc).map(Some)
    }

    fn held(&mut self, b: &saman::Blocking, s: StreamId, doc: DocId) -> villa::Result<Vec<u8>> {
        let bytes = self.doc_is_bytes(b, s, doc)?;
        let eng = self.engine(b, s, doc)?;
        chars_to_bytes(eng.text(), bytes)
    }

    /// [`Store::text`] also for a text that is not known: for the store's own comparisons, never for a reader.
    pub(crate) fn text_held(
        &mut self,
        b: &saman::Blocking,
        s: StreamId,
        path: &Path,
    ) -> villa::Result<Option<Vec<u8>>> {
        match self.paths(b, s)?.get(path).copied() {
            Some(doc) => self.held(b, s, doc).map(Some),
            None => Ok(None),
        }
    }

    /// The one place that says which files a walk over all of stream `s` reads, and which it leaves out.
    pub fn walk(&mut self, b: &saman::Blocking, s: StreamId) -> villa::Result<Walk> {
        let mut walk = Walk::default();
        for (path, doc) in self.paths(b, s)? {
            match self.why_not_known(doc)? {
                Some(why) => {
                    walk.left_out.insert(path, why);
                }
                None => {
                    walk.files.insert(path, doc);
                }
            }
        }
        Ok(walk)
    }

    /// Whether a walk leaves out the one file at `path` of stream `s`, also one that the stream has no document for.
    pub fn left_out(
        &mut self,
        b: &saman::Blocking,
        s: StreamId,
        path: &Path,
    ) -> villa::Result<bool> {
        match self.paths(b, s)?.get(path).copied() {
            Some(doc) => self.not_known(doc),
            None => self.not_known_at(s, path),
        }
    }

    /// The hub puts `bytes` (none: no file) in the worktree of stream `s` at `path`, a file that a walk leaves out.
    pub fn note_kept(&mut self, s: StreamId, path: &Path, bytes: Option<&[u8]>) {
        let at = (s, path.to_path_buf());
        match bytes {
            Some(bytes) => self.kept.insert(at, skra::content_hash(bytes)),
            None => self.kept.remove(&at),
        };
    }

    /// Whether `bytes` are those that the hub itself put at `path`: then nobody changed the file.
    pub fn is_kept(&self, s: StreamId, path: &Path, bytes: &[u8]) -> bool {
        self.kept.get(&(s, path.to_path_buf())) == Some(&skra::content_hash(bytes))
    }
    /// Where the position `pos` of the text of `doc` at version `from` is in the text now.
    pub fn transform_pos(
        &mut self,
        b: &saman::Blocking,
        s: StreamId,
        doc: DocId,
        pos: usize,
        from: &Version,
    ) -> villa::Result<usize> {
        let eng = self.engine(b, s, doc)?;
        let f = eng.frontier_of(&from.0)?;
        let from_len = eng.text_at(&f)?.len();
        let tip = eng.tip().clone();
        let mut at = pos;
        for op in eng.ops_between(&f, &tip, from_len)? {
            match op {
                XfOp::Ins { pos: p, len, .. } => {
                    if p <= at {
                        at += len;
                    }
                }
                XfOp::Del { pos: p, len, .. } => {
                    if at >= p + len {
                        at -= len;
                    } else if at > p {
                        at = p;
                    }
                }
            }
        }
        Ok(at)
    }
}

/// The error of a read of the history of a file that the hub keeps no text of, while the disk has its text.
pub fn no_history(name: &str) -> villa::Error {
    villa::Error::invalid(format!(
        "{name}: drgnx keeps no history of this file, because it is private or ignored."
    ))
}

/// The bytes of a text: its UTF-8, or one byte for each char of a document held as bytes.
pub(crate) fn chars_to_bytes(chars: &[char], bytes: bool) -> villa::Result<Vec<u8>> {
    if !bytes {
        return Ok(chars.iter().collect::<String>().into_bytes());
    }
    chars
        .iter()
        .map(|c| {
            u8::try_from(u32::from(*c))
                .map_err(|_| villa::Error::invalid("a document held as bytes has a char above 255"))
        })
        .collect()
}
