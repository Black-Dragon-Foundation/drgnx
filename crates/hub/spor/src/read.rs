//! Reading a stream: the paths of its documents, the text of a document, and where a position of an older version stands
//! now. The engines are one for each `(stream, document)`; each takes the events of the stream's logical list that it has
//! not taken yet before it answers, so an answer is never from an old version of the log.

use std::collections::BTreeMap;
use std::collections::hash_map::Entry;
use std::path::{Path, PathBuf};

use skra::{DocId, StreamId, Version};

use crate::egwalker::XfOp;
use crate::engine::DocEngine;
use crate::store::{PathIndex, Store, doc_of, is_text};

impl Store {
    /// Brings the path index of `s` up to the end of the list.
    fn paths_update(&mut self, s: StreamId) -> villa::Result<()> {
        self.ensure_view(s)?;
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
    pub fn paths(&mut self, s: StreamId) -> villa::Result<BTreeMap<PathBuf, DocId>> {
        self.paths_update(s)?;
        Ok(self
            .pathidx
            .get(&s)
            .map(|i| i.paths.clone())
            .unwrap_or_default())
    }

    /// Whether the document is held as bytes (one char per byte).
    pub(crate) fn doc_is_bytes(&mut self, s: StreamId, doc: DocId) -> villa::Result<bool> {
        self.paths_update(s)?;
        Ok(self
            .pathidx
            .get(&s)
            .and_then(|i| i.bytes.get(&doc).copied())
            .unwrap_or(false))
    }

    /// The engine of a document of stream `s`, at the end of the list.
    pub(crate) fn engine(&mut self, s: StreamId, doc: DocId) -> villa::Result<&mut DocEngine> {
        self.ensure_view(s)?;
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

    /// The bytes of the document at `path` in stream `s` now, or none when no document is there.
    pub fn text(&mut self, s: StreamId, path: &Path) -> villa::Result<Option<Vec<u8>>> {
        self.paths_update(s)?;
        let Some(doc) = self
            .pathidx
            .get(&s)
            .and_then(|i| i.paths.get(path).copied())
        else {
            return Ok(None);
        };
        let bytes = self.doc_is_bytes(s, doc)?;
        let eng = self.engine(s, doc)?;
        Ok(Some(chars_to_bytes(eng.text(), bytes)?))
    }

    /// Where the position `pos` of the text of `doc` at version `from` is in the text now.
    pub fn transform_pos(
        &mut self,
        s: StreamId,
        doc: DocId,
        pos: usize,
        from: &Version,
    ) -> villa::Result<usize> {
        let eng = self.engine(s, doc)?;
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
