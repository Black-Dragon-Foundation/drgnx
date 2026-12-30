//! The rope: the text on the text tree (`text_tree.rs`). An entry of the tree is a range of the mapped original (no RAM
//! for untouched text) or a page of typed text (edits, and files below the mapping threshold). Entries never split a
//! UTF-8 sequence.

use std::ops::Range;
use std::sync::Arc;

use crate::original::Original;
use crate::summary::{Point, TextSummary};
use crate::text_tree::{By, Entry, Item, Sum, Tree, pages};

/// The size of an entry of the mapped original.
pub const PIECE: usize = 16 * 1024;

pub type Cx<'a> = Option<&'a Original>;

fn is_boundary(b: &[u8], i: usize) -> bool {
    i == 0 || i >= b.len() || (b[i] as i8) >= -0x40
}

/// The nearest char boundary at or after `i` (at most 3 bytes on).
fn ceil_boundary(b: &[u8], mut i: usize) -> usize {
    while !is_boundary(b, i) {
        i += 1;
    }
    i
}

/// The byte offset in `b` after its first `chars` chars (the end when it has fewer).
fn skip_chars(b: &[u8], chars: usize) -> usize {
    // ASCII up to the char: one vectorised check instead of a char-by-char walk
    if chars <= b.len() && b[..chars].is_ascii() {
        return chars;
    }
    let (mut need, mut i) = (chars, 0);
    while need > 0 && i < b.len() {
        i += 1;
        while i < b.len() && !is_boundary(b, i) {
            i += 1;
        }
        need -= 1;
    }
    i
}

#[derive(Clone)]
pub struct Rope {
    tree: Tree,
    orig: Option<Arc<Original>>,
    /// first-paint snapshot only: the original's bytes from here on are not indexed yet
    pending: Option<usize>,
    /// the sums of the whole tree, written by [`Rope::sum_up`] after each change
    summary: TextSummary,
}

impl Rope {
    pub fn new() -> Rope {
        Rope::of(Tree::default(), None, None)
    }

    fn of(tree: Tree, orig: Option<Arc<Original>>, pending: Option<usize>) -> Rope {
        let mut rope = Rope {
            tree,
            orig,
            pending,
            summary: TextSummary::default(),
        };
        rope.sum_up();
        rope
    }

    fn sum_up(&mut self) {
        let total = self.tree.total();
        let last_line = self.line_start(total.lines).unwrap_or_default();
        self.summary = TextSummary {
            len: total.bytes as u64,
            chars: total.chars as u64,
            lines: Point {
                row: total.lines as u32,
                column: (total.bytes - last_line) as u32,
            },
        };
    }

    pub fn cx(&self) -> Cx<'_> {
        self.orig.as_deref()
    }

    pub fn original(&self) -> Option<&Arc<Original>> {
        self.orig.as_ref()
    }

    /// Pages of `bytes` (a file below the mapping threshold, or a test text).
    pub fn from_bytes(bytes: &[u8]) -> Rope {
        Rope::of(Tree::from_items(pages(bytes)), None, None)
    }

    /// The first-paint snapshot of a mapped original: pieces are indexed from the start until `rows` complete lines
    /// are resolvable; the rest stays pending until [`Rope::index_rest`].
    pub fn first_paint(orig: Arc<Original>, rows: u32) -> villa::Result<Rope> {
        Rope::paint_from(orig, 0, rows)
    }

    /// [`Rope::first_paint`] of the part that starts at the byte FROM, the start of a line. With a FROM above 0 the text
    /// before it is never there, so the rope stays pending and is only for a look until the whole is read.
    pub(crate) fn paint_from(orig: Arc<Original>, from: usize, rows: u32) -> villa::Result<Rope> {
        let len = orig.len();
        let starts =
            from == 0 || (from < len && orig.read(from - 1..from, |b| b == b"\n".as_slice())?);
        if !starts {
            return Err(villa::Error::invalid(
                "No line of the file starts at this byte.",
            ));
        }
        let mut items = Vec::new();
        let (mut at, mut lines) = (from, 0usize);
        while at < len && lines <= rows as usize {
            let end = orig.read(at..len.min(at + PIECE + 4), |b| {
                ceil_boundary(b, PIECE.min(b.len()))
            })? + at;
            let end = end.min(len);
            let sum = orig.read(at..end, Sum::of)?;
            lines += sum.lines;
            items.push(Item {
                sum,
                entry: Entry::Mapped(at as u64),
            });
            at = end;
        }
        orig.check()?;
        let pending = (at < len || from > 0).then_some(at);
        Ok(Rope::of(Tree::from_items(items), Some(orig), pending))
    }

    /// Ends the indexed part of a first paint before its last line end, so that its last row is a whole line and no
    /// empty row follows it. The bytes from there on are pending. A part with no line end stays as it is (one very long
    /// line). Only before an edit: the entries are then ranges of the original.
    pub(crate) fn end_at_a_line(&mut self) -> villa::Result<()> {
        let (Some(upto), Some(orig)) = (self.pending, self.orig.clone()) else {
            return Ok(());
        };
        // the end of the file is there
        if upto >= orig.len() {
            return Ok(());
        }
        let mut items = self.tree.items();
        let Some(i) = items.iter().rposition(|item| item.sum.lines > 0) else {
            return Ok(());
        };
        let Some(Item {
            sum,
            entry: Entry::Mapped(at),
        }) = items.get(i)
        else {
            return Ok(());
        };
        let at = *at as usize;
        let (end, sum) = orig.read(at..at + sum.bytes, |b| {
            let end = memchr::memrchr(b'\n', b).unwrap_or(b.len());
            (at + end, Sum::of(&b[..end]))
        })?;
        // nothing before the line end: the part stays, as an empty text says less than the start of the long line
        if end == 0 {
            return Ok(());
        }
        items.truncate(i);
        if sum.bytes > 0 {
            items.push(Item {
                sum,
                entry: Entry::Mapped(at as u64),
            });
        }
        self.tree = Tree::from_items(items);
        self.pending = Some(end);
        self.sum_up();
        orig.check()
    }

    /// Whether a part of the original is not indexed yet: the lengths and the number of lines are then not final.
    pub fn is_pending(&self) -> bool {
        self.pending.is_some()
    }

    /// Indexes the rest of the original in parallel (rayon) and puts it after the indexed text and its edits.
    pub fn index_rest(&mut self) -> villa::Result<()> {
        self.index_rest_until(&saman::Cancel::new())
    }

    /// [`Rope::index_rest`] that ends with an error soon after STOP is cancelled.
    pub fn index_rest_until(&mut self, stop: &saman::Cancel) -> villa::Result<()> {
        use rayon::prelude::*;
        let Some(from) = self.pending.take() else {
            return Ok(());
        };
        let Some(orig) = self.orig.clone() else {
            return Ok(());
        };
        let len = orig.len();
        // piece boundaries: every PIECE bytes, moved on to a char boundary
        let mut ranges = Vec::with_capacity((len - from) / PIECE + 1);
        let all = orig.slice_unchecked(0..len);
        let mut s = from;
        while s < len {
            let e = ceil_boundary(all, (s + PIECE).min(len));
            ranges.push(s..e);
            s = e;
        }
        let rest: Option<Vec<Item>> = ranges
            .into_par_iter()
            .map(|r| {
                if stop.is_cancelled() {
                    return None;
                }
                let item = Item {
                    sum: Sum::of(orig.slice_unchecked(r.clone())),
                    entry: Entry::Mapped(r.start as u64),
                };
                orig.release(r);
                Some(item)
            })
            .collect();
        let Some(rest) = rest else {
            self.pending = Some(from);
            return Err(villa::Error::unavailable("The indexing was stopped."));
        };
        let mut items = self.tree.items();
        items.extend(rest);
        self.tree = Tree::from_items(items);
        self.sum_up();
        orig.check()
    }

    /// A whole mapped original, indexed (first paint + the rest).
    pub fn from_original(orig: Arc<Original>) -> villa::Result<Rope> {
        Rope::from_original_until(orig, &saman::Cancel::new())
    }

    /// [`Rope::from_original`] that STOP ends.
    pub fn from_original_until(orig: Arc<Original>, stop: &saman::Cancel) -> villa::Result<Rope> {
        let mut r = Rope::first_paint(orig, 0)?;
        r.index_rest_until(stop)?;
        Ok(r)
    }

    pub fn summary(&self) -> &TextSummary {
        &self.summary
    }

    pub fn len(&self) -> usize {
        self.summary.len as usize
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn chunk_count(&self) -> usize {
        self.tree.iter_from(0).count()
    }

    pub fn check(&self) -> villa::Result<()> {
        match &self.orig {
            Some(o) => o.check(),
            None => Ok(()),
        }
    }

    pub fn is_char_boundary(&self, off: usize) -> bool {
        if off == 0 || off >= self.len() {
            return true;
        }
        self.tree
            .find(By::Bytes, off)
            .is_none_or(|f| is_boundary(f.bytes(self.cx()), off - f.before.bytes))
    }

    /// The nearest char boundary at or before `off`.
    pub fn clip(&self, mut off: usize) -> usize {
        off = off.min(self.len());
        while !self.is_char_boundary(off) {
            off -= 1;
        }
        off
    }

    /// Replaces `range` (char boundaries) with `text`. While a part of the original is not indexed, the indexed part
    /// can be edited.
    pub fn replace(&mut self, range: Range<usize>, text: &[u8]) -> villa::Result<()> {
        if range.start <= range.end && range.end > self.len() && self.pending.is_some() {
            return Err(villa::Error::unavailable(
                "that part of the file is still being indexed; it cannot be edited yet",
            ));
        }
        if range.start > range.end || range.end > self.len() {
            return Err(villa::Error::invalid(format!(
                "the range {range:?} is outside the text (0..{})",
                self.len()
            )));
        }
        self.check()?;
        let orig = self.orig.clone();
        self.tree.replace(range, text, orig.as_deref());
        self.sum_up();
        self.check()
    }

    /// Every entry's bytes, in order.
    pub fn chunks(&self) -> impl Iterator<Item = &[u8]> {
        let cx = self.cx();
        self.tree.iter_from(0).map(move |f| f.bytes(cx))
    }

    /// Contiguous runs: adjacent mapped entries that are contiguous in the original are one slice.
    pub fn runs(&self) -> Vec<&[u8]> {
        let mut out: Vec<&[u8]> = Vec::new();
        let mut mapped: Option<(u64, u64)> = None;
        let o = self.orig.as_deref();
        for f in self.tree.iter_from(0) {
            match f.entry {
                Entry::Mapped(off) => match &mut mapped {
                    Some((_, e)) if *e == *off => *e += f.sum.bytes as u64,
                    _ => {
                        if let (Some((s, e)), Some(o)) = (mapped.take(), o) {
                            out.push(o.slice_unchecked(s as usize..e as usize));
                        }
                        mapped = Some((*off, *off + f.sum.bytes as u64));
                    }
                },
                Entry::Page(_) => {
                    if let (Some((s, e)), Some(o)) = (mapped.take(), o) {
                        out.push(o.slice_unchecked(s as usize..e as usize));
                    }
                    out.push(f.bytes(o));
                }
            }
        }
        if let (Some((s, e)), Some(o)) = (mapped.take(), o) {
            out.push(o.slice_unchecked(s as usize..e as usize));
        }
        out
    }

    pub fn to_vec(&self) -> villa::Result<Vec<u8>> {
        let mut v = Vec::with_capacity(self.len());
        for c in self.chunks() {
            v.extend_from_slice(c);
        }
        self.check()?;
        Ok(v)
    }

    pub fn bytes_in(&self, range: Range<usize>) -> villa::Result<Vec<u8>> {
        self.check()?;
        let cx = self.cx();
        let mut out = Vec::with_capacity(range.len());
        for f in self.tree.iter_from(range.start) {
            let s = f.before.bytes;
            if s >= range.end {
                break;
            }
            let b = f.bytes(cx);
            let a = range.start.saturating_sub(s);
            let e = (range.end - s).min(b.len());
            out.extend_from_slice(&b[a..e]);
        }
        self.check()?;
        Ok(out)
    }

    /// Where the line after newline `n` starts (the start of the text for 0), if the text has `n` newlines.
    fn line_start(&self, n: usize) -> Option<usize> {
        if n == 0 {
            return Some(0);
        }
        let f = self.tree.find(By::Lines, n)?;
        let b = f.bytes(self.cx());
        let nl = memchr::memchr_iter(b'\n', b).nth(n - f.before.lines - 1)?;
        Some(f.before.bytes + nl + 1)
    }

    /// The byte offset where `row` starts, if the row exists.
    pub fn offset_for_row(&self, row: u32) -> Option<usize> {
        self.line_start(row as usize)
    }

    /// The byte range of `row` without its newline.
    pub fn line_range(&self, row: u32) -> Option<Range<usize>> {
        let s = self.offset_for_row(row)?;
        let e = match self.offset_for_row(row + 1) {
            Some(n) => n - 1,
            None => self.len(),
        };
        Some(s..e)
    }

    /// The row that holds the byte offset `off` (the last row when `off` is past the end).
    pub fn row_of_offset(&self, off: usize) -> u32 {
        let Some(f) = self.tree.find(By::Bytes, off) else {
            return self.summary.lines.row;
        };
        let b = f.bytes(self.cx());
        let upto = (off - f.before.bytes).min(b.len());
        (f.before.lines + memchr::memchr_iter(b'\n', &b[..upto]).count()) as u32
    }

    /// The number of chars.
    pub fn char_len(&self) -> usize {
        self.summary.chars as usize
    }

    /// The char offset of byte `off` (the end when `off` is past it; inside a char, that char's start).
    pub fn char_of_offset(&self, off: usize) -> usize {
        let Some(f) = self.tree.find(By::Bytes, off) else {
            return self.char_len();
        };
        let chars = f.before.chars;
        let b = f.bytes(self.cx());
        let upto = (off - f.before.bytes).min(b.len());
        // the sums say that each byte of the entry is a char: no scan is then necessary
        if f.sum.chars == f.sum.bytes || b[..upto].is_ascii() {
            return chars + upto;
        }
        let started = (0..upto).filter(|&i| is_boundary(b, i)).count();
        // inside a char: that char's start, so the char itself is not counted
        let inside = upto < b.len() && !is_boundary(b, upto);
        chars + started - usize::from(inside)
    }

    /// The byte offset of char `ch` (the end when `ch` is past it).
    pub fn offset_of_char(&self, ch: usize) -> usize {
        let Some(f) = self.tree.find(By::Chars, ch) else {
            return self.len();
        };
        let skip = ch - f.before.chars;
        if f.sum.chars == f.sum.bytes {
            return f.before.bytes + skip;
        }
        f.before.bytes + skip_chars(f.bytes(self.cx()), skip)
    }
}

impl Default for Rope {
    fn default() -> Self {
        Rope::new()
    }
}

/// Its size only: a text of the user never goes into a log.
impl std::fmt::Debug for Rope {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Rope")
            .field("summary", &self.summary)
            .finish_non_exhaustive()
    }
}
