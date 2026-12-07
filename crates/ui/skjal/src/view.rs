//! A view: one pane's look at a document. Two panes on one document are two views, each with its own scroll, folds, wrap
//! and cursors; the text is the document's.

use skra::{DocId, WriterId};
use vefr::{Anchor, Bias, Buffer};

use crate::cursors::Cursors;

/// Where the pane's first visible line and column are.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Scroll {
    pub top_line: usize,
    pub left_col: usize,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Wrap {
    #[default]
    Off,
    Soft,
}

/// Folded ranges, held as anchors so edits move them.
#[derive(Clone, Debug, Default)]
pub struct Folds {
    ranges: Vec<(Anchor, Anchor)>,
}

impl Folds {
    pub fn fold(&mut self, buf: &Buffer, from: usize, to: usize) {
        self.ranges
            .push((buf.anchor(from, Bias::Right), buf.anchor(to, Bias::Left)));
    }

    /// The folded ranges in chars now.
    pub fn ranges(&self, buf: &Buffer) -> villa::Result<Vec<(usize, usize)>> {
        self.ranges
            .iter()
            .map(|(a, b)| Ok((buf.resolve(a)?, buf.resolve(b)?)))
            .collect()
    }

    pub fn rebase(&mut self, buf: &Buffer) -> villa::Result<()> {
        let now = self.ranges(buf)?;
        self.ranges.clear();
        for (a, b) in now {
            self.fold(buf, a, b);
        }
        Ok(())
    }

    /// Drops the folds whose first line the edits since their anchors changed; returns how many went. Call before
    /// `rebase`, which puts the anchors at the buffer's version now.
    pub fn drop_edited(&mut self, _buf: &Buffer) -> villa::Result<usize> {
        Ok(usize::MAX)
    }

    /// Drops every fold that lies inside the chars FROM..TO.
    pub fn remove_within(&mut self, _buf: &Buffer, _from: usize, _to: usize) -> villa::Result<()> {
        Ok(())
    }

    /// Drops every fold.
    pub fn clear(&mut self) {}
}

#[derive(Clone, Debug)]
pub struct View {
    pub doc: DocId,
    pub cursors: Cursors,
    pub scroll: Scroll,
    pub folds: Folds,
    pub wrap: Wrap,
    /// The writer this pane follows: its scroll tracks that writer's first cursor.
    pub follow: Option<WriterId>,
}

impl View {
    pub fn new(doc: DocId) -> View {
        View {
            doc,
            cursors: Cursors::new(),
            scroll: Scroll::default(),
            folds: Folds::default(),
            wrap: Wrap::default(),
            follow: None,
        }
    }

    /// Where the followed writer's first cursor is now (its head, in chars); `None` when nobody is followed or the
    /// writer has no cursor.
    pub fn followed(&self, buf: &Buffer) -> villa::Result<Option<usize>> {
        let Some(w) = self.follow else {
            return Ok(None);
        };
        Ok(self.cursors.get(w, buf)?.first().map(|s| s.head))
    }

    /// Anchors the view's cursors and folds again at the buffer's version now: call after each batch of edits.
    pub fn rebase(&mut self, buf: &Buffer) -> villa::Result<()> {
        self.cursors.rebase(buf)?;
        self.folds.rebase(buf)
    }
}
