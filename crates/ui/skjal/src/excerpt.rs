//! Excerpts: live ranges of real documents, shown together (search hits, diagnostics, a review). An excerpt holds anchors
//! only, never a copy of the text, so it follows edits above it and an edit in it lands in its document.

use std::ops::Range;

use skra::{DocId, WriterId};
use vefr::{Anchor, Edit};

use crate::document::Docs;
use crate::projection::{TextProjection, rows_of};

#[derive(Clone, Copy, Debug)]
struct Part {
    doc: DocId,
    from: Anchor,
    to: Anchor,
}

/// Which excerpt an edit is in (its index in the `Excerpts`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct ExcerptPos(pub usize);

#[derive(Clone, Debug, Default)]
pub struct Excerpts {
    parts: Vec<Part>,
}

impl Excerpts {
    pub fn new() -> Excerpts {
        Excerpts::default()
    }

    /// Adds an excerpt of `doc` between the two anchors (made with `Buffer::anchor`; their biases say what an edit at
    /// the boundary does).
    pub fn push(&mut self, doc: DocId, range: Range<Anchor>) {
        self.parts.push(Part {
            doc,
            from: range.start,
            to: range.end,
        });
    }

    pub fn len(&self) -> usize {
        self.parts.len()
    }

    pub fn is_empty(&self) -> bool {
        self.parts.is_empty()
    }

    fn part(&self, i: usize) -> villa::Result<&Part> {
        self.parts
            .get(i)
            .ok_or_else(|| villa::Error::not_found("There is no such excerpt."))
    }

    /// The document of excerpt `i` and its range in chars now.
    pub fn range(&self, i: usize, docs: &Docs) -> villa::Result<(DocId, Range<usize>)> {
        let p = self.part(i)?;
        let doc = docs.get(p.doc)?;
        let from = doc.buffer().resolve(&p.from)?;
        let to = doc.buffer().resolve(&p.to)?;
        Ok((p.doc, from..to.max(from)))
    }

    /// The text of excerpt `i` now.
    pub fn text_of(&self, i: usize, docs: &Docs) -> villa::Result<String> {
        let (doc, r) = self.range(i, docs)?;
        Ok(docs.get(doc)?.buffer().slice(r))
    }

    /// Edit `e` in the excerpt `at`: `e.at` counts from the excerpt's start. It lands in the real document (written by
    /// `by`); the excerpt follows through its anchors. `Invalid` when the edit reaches outside the excerpt.
    pub fn edit(
        &mut self,
        b: &saman::Blocking,
        at: ExcerptPos,
        e: Edit,
        by: WriterId,
        docs: &mut Docs,
    ) -> villa::Result<()> {
        let (doc, r) = self.range(at.0, docs)?;
        let end = e.at.checked_add(e.del);
        if end.is_none_or(|end| end > r.len()) {
            return Err(villa::Error::invalid(
                "The edit reaches outside its excerpt.",
            ));
        }
        docs.get_mut(doc)?.edit(
            b,
            by,
            Edit {
                at: r.start + e.at,
                ..e
            },
        )
    }

    /// Anchors every excerpt again at its document's version now: call after each batch of edits.
    pub fn rebase(&mut self, docs: &Docs) -> villa::Result<()> {
        for i in 0..self.parts.len() {
            let (doc, r) = self.range(i, docs)?;
            let buf = docs.get(doc)?.buffer();
            let p = self.part(i)?;
            let (bf, bt) = (p.from.bias, p.to.bias);
            self.parts[i].from = buf.anchor(r.start, bf);
            self.parts[i].to = buf.anchor(r.end, bt);
        }
        Ok(())
    }
}

/// Excerpts with the documents they point into: the text projection of the whole set, each excerpt's rows in order.
pub struct ExcerptsView<'a> {
    pub excerpts: &'a Excerpts,
    pub docs: &'a Docs,
}

impl ExcerptsView<'_> {
    /// Every excerpt's text, each ending in a newline. An excerpt whose document is gone adds nothing.
    fn joined(&self) -> String {
        let mut out = String::new();
        for i in 0..self.excerpts.len() {
            if let Ok(t) = self.excerpts.text_of(i, self.docs) {
                out.push_str(&t);
                if !t.ends_with('\n') {
                    out.push('\n');
                }
            }
        }
        out
    }
}

impl TextProjection for ExcerptsView<'_> {
    fn text(&self, rows: Range<usize>) -> String {
        rows_of(&self.joined(), rows)
    }

    fn len_rows(&self) -> usize {
        self.joined().split_inclusive('\n').count().max(1)
    }
}
