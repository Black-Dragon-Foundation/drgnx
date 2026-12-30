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
    /// The rows of the top line that are above the view: only a wrapped line has more than one.
    pub top_sub: usize,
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
    ///
    /// The rule, for each fold: the edits kept since its anchors are carried to the text now, and the fold goes when one
    /// of them touches its head line (the line its range starts in). An insertion touches the line when it starts at or
    /// before the line's end and ends after the line's start, so a whole line typed above the head touches nothing. A
    /// deletion touches it when it leaves its cut inside the line, not at the line's start. A fold whose anchors are
    /// older than the edits the text remembers goes too: it cannot be placed.
    pub fn drop_edited(&mut self, buf: &Buffer) -> villa::Result<usize> {
        let before = self.ranges.len();
        let mut keep = Vec::with_capacity(before);
        for (a, b) in std::mem::take(&mut self.ranges) {
            let Ok(edits) = buf.edits_since(a.version) else {
                continue;
            };
            let head = buf.resolve(&Anchor {
                bias: Bias::Left,
                ..a
            })?;
            let line = buf.line_chars(buf.line_of_char(head)).unwrap_or(head..head);
            let touched = edits.iter().enumerate().any(|(i, m)| {
                let at = carry(m.at, &edits[i + 1..]);
                let end = carry(m.at + m.ins, &edits[i + 1..]);
                if m.ins > 0 && at <= line.end && end > line.start {
                    return true;
                }
                m.del > 0 && at > line.start && at <= line.end
            });
            if !touched {
                keep.push((a, b));
            }
        }
        self.ranges = keep;
        Ok(before - self.ranges.len())
    }

    /// Drops every fold that lies inside the chars FROM..TO.
    pub fn remove_within(&mut self, buf: &Buffer, from: usize, to: usize) -> villa::Result<()> {
        let mut keep = Vec::with_capacity(self.ranges.len());
        for (a, b) in std::mem::take(&mut self.ranges) {
            let (x, y) = (buf.resolve(&a)?, buf.resolve(&b)?);
            if !(from <= x && y <= to) {
                keep.push((a, b));
            }
        }
        self.ranges = keep;
        Ok(())
    }

    /// Opens every fold that hides one of PLACES (chars now): the user changed the text there. A fold whose text is all
    /// gone goes too.
    pub fn open_at(&mut self, buf: &Buffer, places: &[usize]) -> villa::Result<()> {
        if self.ranges.is_empty() {
            return Ok(());
        }
        let mut places = places.to_vec();
        places.sort_unstable();
        let mut keep = Vec::with_capacity(self.ranges.len());
        for (a, b) in std::mem::take(&mut self.ranges) {
            let (from, to) = (buf.resolve(&a)?, buf.resolve(&b)?);
            if from >= to {
                continue;
            }
            // the line that a fold starts in shows
            let head = buf
                .line_chars(buf.line_of_char(from))
                .map_or(from, |r| r.end);
            let next = places.partition_point(|p| *p <= head);
            if places.get(next).is_none_or(|p| *p > to) {
                keep.push((a, b));
            }
        }
        self.ranges = keep;
        Ok(())
    }

    /// Drops every fold.
    pub fn clear(&mut self) {
        self.ranges.clear();
    }
}

/// The char P carried through the edits `later` (a position before the first of them): at or inside an edit goes to
/// its start.
fn carry(mut p: usize, later: &[vefr::Moved]) -> usize {
    for m in later {
        p = if p < m.at {
            p
        } else if p > m.at + m.del {
            p + m.ins - m.del
        } else {
            m.at
        };
    }
    p
}

#[derive(Clone, Debug)]
pub struct View {
    pub doc: DocId,
    pub cursors: Cursors,
    pub scroll: Scroll,
    pub folds: Folds,
    pub wrap: Wrap,
    /// The wrap that the user chose for this view; none: as the settings say for its language.
    pub chosen_wrap: Option<Wrap>,
    /// The writer this pane follows: its scroll tracks that writer's main cursor.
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
            chosen_wrap: None,
            follow: None,
        }
    }

    /// Where the followed writer's main cursor is now (its head, in chars); `None` when nobody is followed or the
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
