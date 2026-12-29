//! One document's engine: the event graph of its text events, the chars of every op (by local version), and the text at the
//! graph's tip. It is built from a stream's logical list and follows it: an engine that is behind the list replays the
//! missing events before it answers (so it can never answer from an old version).
//!
//! After a compaction the list starts at a snapshot: the document's text there is the engine's *base* (one insert by a
//! synthetic writer), and an event whose parents were folded has the base as a parent (`lenient`).

use std::collections::HashSet;

use skra::{Event, EventId, Op};
use vefr::WriterKey;

use crate::egwalker::{CharId, Frontier, Graph, ListOp, Lv, XfOp};

/// The writer of the synthetic insert that holds a snapshot's text.
const BASE: WriterKey = WriterKey([0xff; 16]);

fn key(id: &EventId) -> (WriterKey, u64) {
    (WriterKey(id.writer.0), id.seq)
}

pub(crate) struct DocEngine {
    g: Graph,
    /// The char of each local version: an insert's chars, `'\0'` for the chars a delete removes.
    chars: Vec<char>,
    /// `(first local version, event)` of each event of the graph, ascending (the base is not in it).
    spans: Vec<(u32, EventId)>,
    seen: HashSet<EventId>,
    /// The text at `at`.
    text: Vec<char>,
    at: Frontier,
    /// The log was folded: a parent that is not in the graph is folded into the base.
    lenient: bool,
    base: Option<Frontier>,
    /// How many events of the stream's logical list the engine has taken.
    pub(crate) consumed: usize,
}

fn err(why: &str) -> villa::Error {
    villa::Error::invalid(format!("a document's events are not valid: {why}"))
}

impl DocEngine {
    /// An engine for a document whose text at the start of the list is `base` (a snapshot's), if any.
    pub(crate) fn new(base: Option<&str>, lenient: bool) -> villa::Result<DocEngine> {
        let mut e = DocEngine {
            g: Graph::new(),
            chars: Vec::new(),
            spans: Vec::new(),
            seen: HashSet::new(),
            text: Vec::new(),
            at: Frontier::root(),
            lenient,
            base: None,
            consumed: 0,
        };
        if let Some(t) = base.filter(|t| !t.is_empty()) {
            let n = t.chars().count();
            let f =
                e.g.add(BASE, 0, &Frontier::root(), ListOp::Ins { pos: 0, len: n })?;
            e.chars.extend(t.chars());
            e.text.extend(t.chars());
            e.at = f.clone();
            e.base = Some(f);
        }
        Ok(e)
    }

    /// The versions of the ids this engine has; an id it has not (an event of another document, a path event, a folded
    /// one) is left out, and in a folded log it stands for the base.
    fn known(&self, ids: &[EventId]) -> villa::Result<Frontier> {
        let mut known = Vec::with_capacity(ids.len());
        let mut dropped = false;
        for id in ids {
            if self.seen.contains(id) {
                known.push(key(id));
            } else {
                dropped = true;
            }
        }
        let f = self.g.version_of(&known)?;
        match (&self.base, dropped && self.lenient) {
            (Some(b), true) => Ok(f.union(b)),
            _ => Ok(f),
        }
    }

    /// Adds an event of the document (other ops are not the engine's). The text catches up at [`DocEngine::settle`].
    pub(crate) fn add(&mut self, ev: &Event) -> villa::Result<()> {
        let (op, n, content): (ListOp, usize, Option<&str>) = match &ev.op {
            Op::Insert { pos, text, .. } if !text.is_empty() => {
                let n = text.chars().count();
                (ListOp::Ins { pos: *pos, len: n }, n, Some(text))
            }
            Op::Delete { pos, len, .. } if *len > 0 => (
                ListOp::Del {
                    pos: *pos,
                    len: *len,
                },
                *len,
                None,
            ),
            _ => return Ok(()),
        };
        if !self.seen.insert(ev.id) {
            return Ok(());
        }
        if !self.lenient && ev.parents.0.iter().any(|p| !self.seen.contains(p)) {
            self.seen.remove(&ev.id);
            return Err(err("an event names a parent the document does not have"));
        }
        let parents = self.known(&ev.parents.0)?;
        let first = u32::try_from(self.chars.len())
            .map_err(|_| err("a document of more than 2^32 chars"))?;
        self.g
            .add(WriterKey(ev.id.writer.0), ev.id.seq, &parents, op)?;
        match content {
            Some(t) => self.chars.extend(t.chars()),
            None => self.chars.extend(std::iter::repeat_n('\0', n)),
        }
        self.spans.push((first, ev.id));
        Ok(())
    }

    /// Brings the text to the graph's tip.
    pub(crate) fn settle(&mut self) -> villa::Result<()> {
        let head = self.g.frontier().clone();
        if head == self.at {
            return Ok(());
        }
        let ops = self.g.transform(&self.at, &head, self.text.len())?;
        apply(&mut self.text, &self.chars, &ops)?;
        self.at = head;
        Ok(())
    }

    /// The text at the tip (call [`DocEngine::settle`] first).
    pub(crate) fn text(&self) -> &[char] {
        &self.text
    }

    /// The version that holds the events with these ids (ids the engine has not are left out).
    pub(crate) fn frontier_of(&self, ids: &[EventId]) -> villa::Result<Frontier> {
        self.known(ids)
    }

    pub(crate) fn tip(&self) -> &Frontier {
        self.g.frontier()
    }

    /// The events a version names.
    pub(crate) fn ids_of(&self, f: &Frontier) -> Vec<EventId> {
        f.0.iter().filter_map(|lv| self.event_of(*lv)).collect()
    }

    /// The text at a version.
    pub(crate) fn text_at(&self, f: &Frontier) -> villa::Result<Vec<char>> {
        Ok(self
            .ids_at(f)?
            .into_iter()
            .map(|lv| self.chars[lv.0 as usize])
            .collect())
    }

    /// The char of each position of the text at a version, as local versions.
    pub(crate) fn ids_at(&self, f: &Frontier) -> villa::Result<Vec<Lv>> {
        let ops = self.g.transform(&Frontier::root(), f, 0)?;
        let mut t: Vec<Lv> = Vec::new();
        for op in ops {
            match op {
                XfOp::Ins { pos, lv, len } => {
                    if pos > t.len() {
                        return Err(err("an insert is beyond the text"));
                    }
                    let n = u32::try_from(len).map_err(|_| err("an insert is too long"))?;
                    t.splice(pos..pos, (0..n).map(|k| Lv(lv.0 + k)));
                }
                XfOp::Del { pos, len, .. } => {
                    if pos + len > t.len() {
                        return Err(err("a delete is beyond the text"));
                    }
                    t.drain(pos..pos + len);
                }
            }
        }
        Ok(t)
    }

    /// The ops of the version `to` that the version `from` lacks, at the positions they have after `from`'s text.
    pub(crate) fn ops_between(
        &self,
        from: &Frontier,
        to: &Frontier,
        from_len: usize,
    ) -> villa::Result<Vec<XfOp>> {
        self.g.transform(from, to, from_len)
    }

    /// Where chars are at a version.
    pub(crate) fn locate(
        &self,
        ids: &[CharId],
        at: &Frontier,
    ) -> villa::Result<Vec<crate::egwalker::Loc>> {
        self.g.locate(ids, at)
    }

    /// The event that holds local version `lv` (none for the base).
    pub(crate) fn event_of(&self, lv: Lv) -> Option<EventId> {
        let i = self.spans.partition_point(|(s, _)| *s <= lv.0);
        (i > 0).then(|| self.spans[i - 1].1)
    }

    /// The char with local version `lv`: its event and its offset in it.
    pub(crate) fn char_id(&self, lv: Lv) -> Option<CharId> {
        let i = self.spans.partition_point(|(s, _)| *s <= lv.0);
        let Some((first, id)) = i.checked_sub(1).and_then(|i| self.spans.get(i)) else {
            // before the first event: a char of the base
            return self.base.as_ref().map(|_| CharId {
                writer: BASE,
                seq: 0,
                off: lv.0,
            });
        };
        Some(CharId {
            writer: WriterKey(id.writer.0),
            seq: id.seq,
            off: lv.0 - first,
        })
    }

    /// About how many bytes the engine holds.
    pub(crate) fn bytes(&self) -> u64 {
        ((self.chars.len() + self.text.len()) * size_of::<char>()
            + self.spans.len() * size_of::<(u32, EventId)>()
            + self.seen.len() * size_of::<EventId>()) as u64
    }

    /// The char of a local version (a delete's chars are `'\0'`).
    pub(crate) fn char_of(&self, lv: Lv) -> char {
        self.chars.get(lv.0 as usize).copied().unwrap_or('\0')
    }

    /// The first local version and the length of an event's op.
    pub(crate) fn span_of(&self, id: &EventId) -> Option<(Lv, usize)> {
        let i = self.spans.iter().position(|(_, e)| e == id)?;
        let first = self.spans[i].0;
        let end = self
            .spans
            .get(i + 1)
            .map_or(self.chars.len() as u32, |(s, _)| *s);
        Some((Lv(first), (end - first) as usize))
    }

    /// Every op up to the tip, in an order in which each can be applied to an empty text. The base is the first one.
    pub(crate) fn ops_from_start(&self) -> villa::Result<Vec<XfOp>> {
        self.g.transform(&Frontier::root(), self.tip(), 0)
    }

    /// The length of the event's op that starts at the local version `first`.
    pub(crate) fn len_at(&self, first: Lv) -> usize {
        let i = self.spans.partition_point(|(s, _)| *s <= first.0);
        let end = self
            .spans
            .get(i)
            .map_or(self.chars.len(), |(s, _)| *s as usize);
        end - first.0 as usize
    }

    /// Whether the document ever had each char of `needle`.
    pub(crate) fn has_chars(&self, needle: &[char]) -> bool {
        let had: HashSet<char> = self.chars.iter().copied().collect();
        !needle.is_empty() && needle.iter().all(|c| had.contains(c))
    }
}

/// Applies `ops` to `text`; `chars` has the chars of each local version.
fn apply(text: &mut Vec<char>, chars: &[char], ops: &[XfOp]) -> villa::Result<()> {
    for op in ops {
        match *op {
            XfOp::Ins { pos, lv, len } => {
                let at = lv.0 as usize;
                let (Some(src), true) = (chars.get(at..at + len), pos <= text.len()) else {
                    return Err(err("an insert is beyond the text"));
                };
                text.splice(pos..pos, src.iter().copied());
            }
            XfOp::Del { pos, len, .. } => {
                if pos + len > text.len() {
                    return Err(err("a delete is beyond the text"));
                }
                text.drain(pos..pos + len);
            }
        }
    }
    Ok(())
}
