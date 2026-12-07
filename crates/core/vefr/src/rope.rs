//! The rope: a `SumTree<Chunk>` on the vendored sum tree. A chunk either borrows a byte range of the mapped original (no
//! RAM for untouched text) or owns its bytes (edits, and files below the mapping threshold). Owned chunks are kept
//! between `MIN_OWNED` and `MAX_OWNED` bytes; a mapped remnant smaller than `MIN_MAPPED` is copied into its owned
//! neighbour. Chunks never split a UTF-8 sequence.

use std::ops::Range;
use std::sync::Arc;

use crate::original::Original;
use crate::sum_tree::{Bias, Dimension, Dimensions, SumTree};
use crate::summary::{Point, TextSummary};

pub const PIECE: usize = 16 * 1024;
pub const MAX_OWNED: usize = 2048;
pub const MIN_OWNED: usize = 512;
pub const MIN_MAPPED: usize = 1024;

/// How many owned bytes one compaction step rewrites, and the most chunks it looks at.
const STEP_BYTES: usize = 64 * MAX_OWNED;
const STEP_CHUNKS: usize = 512;

pub type Cx<'a> = Option<&'a Original>;

#[derive(Clone, Debug)]
pub enum Chunk {
    Mapped { off: u64, len: u32 },
    Owned(Arc<[u8]>),
}

impl Chunk {
    pub fn bytes<'a>(&'a self, cx: Cx<'a>) -> &'a [u8] {
        match self {
            Chunk::Mapped { off, len } => cx
                .expect("a mapped chunk needs its original")
                .slice_unchecked(*off as usize..*off as usize + *len as usize),
            Chunk::Owned(b) => b,
        }
    }

    pub fn len(&self) -> usize {
        match self {
            Chunk::Mapped { len, .. } => *len as usize,
            Chunk::Owned(b) => b.len(),
        }
    }
}

impl crate::sum_tree::Item for Chunk {
    type Summary = TextSummary;
    fn summary(&self, cx: Cx<'_>) -> TextSummary {
        TextSummary::of(self.bytes(cx))
    }
}

impl crate::sum_tree::Summary for TextSummary {
    type Context<'a> = Cx<'a>;
    fn zero(_: Cx<'_>) -> Self {
        TextSummary::default()
    }
    fn add_summary(&mut self, s: &Self, _: Cx<'_>) {
        *self += s;
    }
}

impl<'a> Dimension<'a, TextSummary> for usize {
    fn zero(_: Cx<'_>) -> Self {
        0
    }
    fn add_summary(&mut self, s: &'a TextSummary, _: Cx<'_>) {
        *self += s.len as usize;
    }
}

impl<'a> Dimension<'a, TextSummary> for Point {
    fn zero(_: Cx<'_>) -> Self {
        Point::default()
    }
    fn add_summary(&mut self, s: &'a TextSummary, _: Cx<'_>) {
        *self += s.lines;
    }
}

/// A char offset, as a tree dimension over the rope's summary.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct CharOffset(pub usize);

impl<'a> Dimension<'a, TextSummary> for CharOffset {
    fn zero(_: Cx<'_>) -> Self {
        CharOffset(0)
    }
    fn add_summary(&mut self, s: &'a TextSummary, _: Cx<'_>) {
        self.0 += s.chars as usize;
    }
}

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

/// Splits `0..len` of `bytes` into pieces of about `size` bytes at char boundaries.
fn cut(bytes: &[u8], base: usize, size: usize) -> Vec<Range<usize>> {
    let mut out = Vec::with_capacity(bytes.len() / size + 1);
    let mut s = 0;
    while s < bytes.len() {
        let e = ceil_boundary(bytes, (s + size).min(bytes.len()));
        out.push(base + s..base + e);
        s = e;
    }
    out
}

enum Seg {
    Mapped(u64, u32),
    Bytes(Vec<u8>),
}

#[derive(Clone)]
pub struct Rope {
    tree: SumTree<Chunk>,
    orig: Option<Arc<Original>>,
    /// first-paint snapshot only: the original's bytes from here on are not indexed yet
    pending: Option<usize>,
}

impl Rope {
    pub fn new() -> Rope {
        Rope {
            tree: SumTree::new(None),
            orig: None,
            pending: None,
        }
    }

    pub fn cx(&self) -> Cx<'_> {
        self.orig.as_deref()
    }

    pub fn original(&self) -> Option<&Arc<Original>> {
        self.orig.as_ref()
    }

    /// Owned chunks for `bytes` (a file below the mapping threshold, or a test text).
    pub fn from_bytes(bytes: &[u8]) -> Rope {
        use rayon::prelude::*;
        let pieces = cut(bytes, 0, MAX_OWNED);
        let chunks: Vec<Chunk> = pieces
            .into_par_iter()
            .map(|r| Chunk::Owned(Arc::from(&bytes[r])))
            .collect();
        Rope {
            tree: SumTree::from_par_iter(chunks, None),
            orig: None,
            pending: None,
        }
    }

    /// The first-paint snapshot of a mapped original: pieces are indexed from the start until `rows` complete lines
    /// are resolvable; the rest stays pending until [`Rope::index_rest`].
    pub fn first_paint(orig: Arc<Original>, rows: u32) -> villa::Result<Rope> {
        let len = orig.len();
        let mut tree = SumTree::new(Some(&*orig));
        let mut at = 0usize;
        let mut lines = 0u32;
        while at < len && lines <= rows {
            let end = orig.read(at..len.min(at + PIECE + 4), |b| {
                ceil_boundary(b, PIECE.min(b.len()))
            })? + at;
            let end = end.min(len);
            let chunk = Chunk::Mapped {
                off: at as u64,
                len: (end - at) as u32,
            };
            tree.push(chunk, Some(&*orig));
            lines = tree.summary().lines.row;
            at = end;
        }
        orig.check()?;
        let pending = (at < len).then_some(at);
        Ok(Rope {
            tree,
            orig: Some(orig),
            pending,
        })
    }

    pub fn is_pending(&self) -> bool {
        self.pending.is_some()
    }

    /// Indexes the rest of the original in parallel (rayon) and appends it.
    pub fn index_rest(&mut self) -> villa::Result<()> {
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
        let chunks: Vec<Chunk> = ranges
            .into_par_iter()
            .map(|r| Chunk::Mapped {
                off: r.start as u64,
                len: r.len() as u32,
            })
            .collect();
        let rest = SumTree::from_par_iter(chunks, Some(&*orig));
        self.tree.append(rest, Some(&*orig));
        orig.check()
    }

    /// A whole mapped original, indexed (first paint + the rest).
    pub fn from_original(orig: Arc<Original>) -> villa::Result<Rope> {
        let mut r = Rope::first_paint(orig, 0)?;
        r.index_rest()?;
        Ok(r)
    }

    pub fn summary(&self) -> &TextSummary {
        self.tree.summary()
    }

    pub fn len(&self) -> usize {
        self.tree.summary().len as usize
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn chunk_count(&self) -> usize {
        self.tree.iter().count()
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
        let cx = self.cx();
        let (start, _, item) = self.tree.find::<usize, _>(cx, &off, Bias::Right);
        match item {
            Some(c) => is_boundary(c.bytes(cx), off - start),
            None => true,
        }
    }

    /// The nearest char boundary at or before `off`.
    pub fn clip(&self, mut off: usize) -> usize {
        off = off.min(self.len());
        while !self.is_char_boundary(off) {
            off -= 1;
        }
        off
    }

    /// Replaces `range` (char boundaries) with `text`.
    pub fn replace(&mut self, range: Range<usize>, text: &[u8]) -> villa::Result<()> {
        if self.pending.is_some() {
            return Err(villa::Error::unavailable(
                "the file is still being indexed; it cannot be edited yet",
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
        let cx = orig.as_deref();
        let (mut left, mut segs, mut right) = {
            let mut cursor = self.tree.cursor::<usize>(cx);
            let left = cursor.slice(&range.start, Bias::Right);
            let mut segs: Vec<Seg> = Vec::with_capacity(3);
            if let Some(item) = cursor.item() {
                let s = *cursor.start();
                if s < range.start {
                    segs.push(sub(item, 0..range.start - s, cx));
                }
            }
            if !text.is_empty() {
                segs.push(Seg::Bytes(text.to_vec()));
            }
            cursor.seek_forward(&range.end, Bias::Right);
            if let Some(item) = cursor.item() {
                let s = *cursor.start();
                if s < range.end {
                    segs.push(sub(item, range.end - s..item.len(), cx));
                    cursor.next();
                }
            }
            (left, segs, cursor.suffix())
        };
        // glue: merge small owned neighbours into the edited run
        if segs.is_empty() {
            segs.push(Seg::Bytes(Vec::new()));
        }
        if let (Some(Seg::Bytes(first)), Some(Chunk::Owned(b))) = (segs.first_mut(), left.last())
            && (b.len() < MIN_OWNED
                || first.len() < MIN_OWNED
                || b.len() + first.len() <= MAX_OWNED)
        {
            let mut v = b.to_vec();
            v.extend_from_slice(first);
            *first = v;
            let keep = left.summary().len as usize - b.len();
            let kept = left.cursor::<usize>(cx).slice(&keep, Bias::Right);
            left = kept;
        }
        if let (Some(Seg::Bytes(last)), Some(Chunk::Owned(b))) = (segs.last_mut(), right.first())
            && (b.len() < MIN_OWNED || last.len() < MIN_OWNED || b.len() + last.len() <= MAX_OWNED)
        {
            last.extend_from_slice(b);
            let skip = b.len();
            let rest = {
                let mut c = right.cursor::<usize>(cx);
                c.seek(&skip, Bias::Right);
                c.suffix()
            };
            right = rest;
        }
        let mut chunks: Vec<Chunk> = Vec::with_capacity(4);
        let mut acc: Vec<u8> = Vec::new();
        for seg in segs {
            match seg {
                Seg::Bytes(b) => acc.extend_from_slice(&b),
                Seg::Mapped(off, len) => {
                    flush(&mut acc, &mut chunks);
                    chunks.push(Chunk::Mapped { off, len });
                }
            }
        }
        flush(&mut acc, &mut chunks);
        left.extend(chunks, cx);
        left.append(right, cx);
        self.tree = left;
        self.check()
    }

    /// One step of idle compaction from the byte offset `at` (a hint: the step starts at the chunk that holds it).
    /// The owned chunks it meets are rewritten into fresh full chunks, up to `STEP_BYTES` owned bytes or `STEP_CHUNKS`
    /// chunks; mapped chunks stay as they are. Returns where the next step starts, or `None` when the pass reached the
    /// end of the text. The text never changes.
    pub fn repack_step(&mut self, at: usize) -> Option<usize> {
        let cx = self.cx();
        let (left, mid, rest, resume) = {
            let mut cursor = self.tree.cursor::<usize>(cx);
            let left = cursor.slice(&at.min(self.len()), Bias::Right);
            let mut mid: Vec<Chunk> = Vec::new();
            let mut acc: Vec<u8> = Vec::new();
            let mut owned = 0usize;
            let mut seen = 0usize;
            while let Some(item) = cursor.item() {
                if owned >= STEP_BYTES || seen >= STEP_CHUNKS {
                    break;
                }
                seen += 1;
                match item {
                    Chunk::Mapped { .. } => {
                        flush(&mut acc, &mut mid);
                        mid.push(item.clone());
                    }
                    Chunk::Owned(b) => {
                        acc.extend_from_slice(b);
                        owned += b.len();
                    }
                }
                cursor.next();
            }
            flush(&mut acc, &mut mid);
            let resume = *cursor.start();
            (left, mid, cursor.suffix(), resume)
        };
        let mut tree = left;
        tree.extend(mid, cx);
        let at_end = rest.is_empty();
        tree.append(rest, cx);
        self.tree = tree;
        (!at_end).then_some(resume)
    }

    /// Every chunk's bytes, in order.
    pub fn chunks(&self) -> impl Iterator<Item = &[u8]> {
        let cx = self.cx();
        self.tree.iter().map(move |c| c.bytes(cx))
    }

    /// Contiguous runs: adjacent mapped chunks that are contiguous in the original are one slice.
    pub fn runs(&self) -> Vec<&[u8]> {
        let cx = self.cx();
        let mut out: Vec<&[u8]> = Vec::new();
        let mut mapped: Option<(u64, u64)> = None;
        let o = self.orig.as_deref();
        for c in self.tree.iter() {
            match c {
                Chunk::Mapped { off, len } => match &mut mapped {
                    Some((_, e)) if *e == *off => *e += *len as u64,
                    _ => {
                        if let (Some((s, e)), Some(o)) = (mapped.take(), o) {
                            out.push(o.slice_unchecked(s as usize..e as usize));
                        }
                        mapped = Some((*off, *off + *len as u64));
                    }
                },
                Chunk::Owned(_) => {
                    if let (Some((s, e)), Some(o)) = (mapped.take(), o) {
                        out.push(o.slice_unchecked(s as usize..e as usize));
                    }
                    out.push(c.bytes(cx));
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
        let mut c = self.tree.cursor::<usize>(cx);
        c.seek(&range.start, Bias::Right);
        while let Some(item) = c.item() {
            let s = *c.start();
            if s >= range.end {
                break;
            }
            let b = item.bytes(cx);
            let a = range.start.saturating_sub(s);
            let e = (range.end - s).min(b.len());
            out.extend_from_slice(&b[a..e]);
            c.next();
        }
        self.check()?;
        Ok(out)
    }

    /// The byte offset where `row` starts, if the row exists.
    pub fn offset_for_row(&self, row: u32) -> Option<usize> {
        if row == 0 {
            return Some(0);
        }
        let cx = self.cx();
        let mut c = self.tree.cursor::<Dimensions<Point, usize>>(cx);
        c.seek(&Point { row, column: 0 }, Bias::Right);
        let Some(item) = c.item() else {
            return (self.summary().lines == Point { row, column: 0 }).then_some(self.len());
        };
        let Dimensions(p, off, ()) = *c.start();
        if p.row == row {
            return Some(off);
        }
        let need = (row - p.row) as usize;
        let b = item.bytes(cx);
        let nl = memchr::memchr_iter(b'\n', b).nth(need - 1)?;
        Some(off + nl + 1)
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
        let cx = self.cx();
        let mut c = self.tree.cursor::<Dimensions<usize, Point>>(cx);
        c.seek(&off.min(self.len()), Bias::Right);
        let Some(item) = c.item() else {
            return self.summary().lines.row;
        };
        let Dimensions(start, p, ()) = *c.start();
        let b = item.bytes(cx);
        let upto = (off - start).min(b.len());
        p.row + memchr::memchr_iter(b'\n', &b[..upto]).count() as u32
    }

    /// The number of chars.
    pub fn char_len(&self) -> usize {
        self.summary().chars as usize
    }

    /// The char offset of byte `off` (the end when `off` is past it; inside a char, that char's start).
    pub fn char_of_offset(&self, off: usize) -> usize {
        if off >= self.len() {
            return self.char_len();
        }
        let cx = self.cx();
        let mut c = self.tree.cursor::<Dimensions<usize, CharOffset>>(cx);
        c.seek(&off, Bias::Right);
        let Some(item) = c.item() else {
            return self.char_len();
        };
        let Dimensions(start, CharOffset(chars), ()) = *c.start();
        let b = item.bytes(cx);
        let upto = (off - start).min(b.len());
        let head = &b[..upto];
        if head.is_ascii() {
            return chars + upto;
        }
        let started = (0..upto).filter(|&i| is_boundary(b, i)).count();
        // inside a char: that char's start, so the char itself is not counted
        let inside = upto < b.len() && !is_boundary(b, upto);
        chars + started - usize::from(inside)
    }

    /// The byte offset of char `ch` (the end when `ch` is past it).
    pub fn offset_of_char(&self, ch: usize) -> usize {
        let cx = self.cx();
        let mut c = self.tree.cursor::<Dimensions<CharOffset, usize>>(cx);
        c.seek(&CharOffset(ch), Bias::Right);
        let Some(item) = c.item() else {
            return self.len();
        };
        let Dimensions(CharOffset(cs), off, ()) = *c.start();
        let b = item.bytes(cx);
        let mut need = ch.saturating_sub(cs);
        // ASCII up to the char: one vectorised check instead of a char-by-char walk
        if need <= b.len() && b[..need].is_ascii() {
            return off + need;
        }
        let mut i = 0;
        while need > 0 && i < b.len() {
            i += 1;
            while i < b.len() && !is_boundary(b, i) {
                i += 1;
            }
            need -= 1;
        }
        off + i
    }
}

impl Default for Rope {
    fn default() -> Self {
        Rope::new()
    }
}

fn sub(item: &Chunk, r: Range<usize>, cx: Cx<'_>) -> Seg {
    match item {
        Chunk::Mapped { off, .. } if r.len() >= MIN_MAPPED => {
            Seg::Mapped(*off + r.start as u64, r.len() as u32)
        }
        _ => Seg::Bytes(item.bytes(cx)[r].to_vec()),
    }
}

fn flush(acc: &mut Vec<u8>, out: &mut Vec<Chunk>) {
    if acc.is_empty() {
        return;
    }
    let n = acc.len().div_ceil(MAX_OWNED);
    let size = acc.len().div_ceil(n);
    for r in cut(acc, 0, size) {
        out.push(Chunk::Owned(Arc::from(&acc[r])));
    }
    acc.clear();
}
