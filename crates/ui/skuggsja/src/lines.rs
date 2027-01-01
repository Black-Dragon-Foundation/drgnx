//! The display map: the buffer's lines, the view's folds hiding some of them, tabs expanded, long lines wrapped.
//!
//! The map owns no truth. The text is the buffer's, the folds and the wrap are the view's; the map holds what follows
//! from them (the hidden line ranges, and a number for each line: its rows with wrap on, its chars with wrap off) at
//! the buffer's `local_version` it was synced to. A sync after edits measures only the lines the edits touched. A text
//! of more than [`EXACT`] lines is measured where it is looked at ([`DisplayMap::ensure`]): a line that was not yet
//! measured counts as one row.

use crate::counts::Counts;
use crate::folds::{self, Hid};
use crate::{tabs, wrap};
use kvardi::Lp;
use skjal::{View, Wrap};
use std::ops::Range;
use std::sync::atomic::{AtomicU64, Ordering};
use unicode_segmentation::UnicodeSegmentation;
use vefr::Buffer;

/// How many chars of a long line are shaped beyond each edge of the window.
pub const SLICE_MARGIN: usize = 64;

/// A line of more chars than this, drawn without wrap, is cut to the window; its scroll column counts chars.
pub const LONG_LINE: usize = 4096;
/// The blank cells that a dot in a line takes.
pub const DOT_CELLS: usize = 2;

/// A text of up to this many lines is measured whole when its map is made.
pub const EXACT: usize = 5000;

/// What the map is made for: the tab width, and the width of the text area in logical px with the width of one column
/// of the code font (the wrap breaks by columns, and the code font is a monospace one).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DisplayCfg {
    pub tab_width: u32,
    pub width: Lp,
    pub cell: Lp,
    /// The empty place after a last newline is a line: text can be typed there. In a text that takes no typing it is none.
    pub last_empty: bool,
    /// The text is words in letters of many widths: a wrapped line breaks between two words.
    pub words: Option<wrap::Words>,
    /// The rows that continue a list item or a quote start under its text, as in Markdown.
    pub hang: bool,
}

impl DisplayCfg {
    /// Whether the rows for OTHER are those for this one: only the widths differ, and by less than a px or two.
    pub fn near(&self, other: &DisplayCfg) -> bool {
        let width = self.width;
        (width.0 - other.width.0).abs() < 1.5 && DisplayCfg { width, ..*other } == *self
    }
}

/// A position in the display: a row, and a column counted in cells (a wide char is two, a tab up to its stop).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DisplayPoint {
    pub row: u64,
    pub col: u32,
}

/// What a folded line says of the lines it hides.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FoldSummary {
    /// How many lines the fold hides.
    pub hidden: u32,
    /// The char where the fold ends (the end of its last hidden line).
    pub to: usize,
    /// The text of the last hidden line when it closes the block (`}`), with no blanks before it: it shows after the mark.
    pub tail: String,
    /// The char where the tail starts.
    pub tail_from: usize,
}

impl FoldSummary {
    /// The words of the fold's mark.
    pub fn words(&self) -> String {
        let lines = if self.hidden == 1 { "line" } else { "lines" };
        format!("⋯ {} {lines}", self.hidden)
    }
}

/// One row of the display.
#[derive(Clone, Debug, PartialEq)]
pub struct DisplayLine {
    pub row: u64,
    /// The buffer line the row is of.
    pub buffer_line: usize,
    /// The buffer chars the row shows (its slice, for a line cut to the window).
    pub chars: Range<usize>,
    /// The blank cells that `text` starts with and the buffer does not have: a wrapped line keeps its indent.
    pub pad: u32,
    /// The text that is drawn: tabs expanded, the inlay in. A fold's mark is no part of it.
    pub text: String,
    pub fold: Option<FoldSummary>,
    /// The highlight spans of the text, as char indices into `text` (set by the layout).
    pub spans: Vec<(Range<usize>, mot::Token)>,
}

impl DisplayLine {
    /// What the row says: its text, and after it the mark of its fold.
    pub fn words(&self) -> String {
        match &self.fold {
            Some(f) if f.tail.is_empty() => format!("{} {}", self.text, f.words()),
            Some(f) => format!("{} {} {}", self.text, f.words(), f.tail),
            None => self.text.clone(),
        }
    }
}

/// The display of one buffer in one view.
pub struct DisplayMap {
    cfg: DisplayCfg,
    version: u64,
    wrap: bool,
    /// The lines of the text, as [`DisplayCfg::last_empty`] says.
    nlines: usize,
    /// The text ends with a newline, and the place after it is no line.
    ends_nl: bool,
    hides: Vec<Hid>,
    inlay: Option<(usize, String)>,
    /// The chars that a dot stands before, in order: each takes [`DOT_CELLS`] blank cells of its line.
    dots: Vec<usize>,
    /// With wrap on the rows of each line (a fold's head is one row, whatever this says), else its chars.
    counts: Counts,
    /// With wrap on: the rows that the folds take away, up to and with each fold.
    cut: Vec<u64>,
    measured: u64,
    /// The chars of the text that the map copied: what a frame costs.
    copied: AtomicU64,
}

/// One buffer line as the display shows it: its text with the inlay in, and where its rows start (both in chars of
/// `text`).
struct Shown {
    /// The buffer char the line starts at.
    start: usize,
    /// The chars of the line in the buffer.
    len: usize,
    text: String,
    total: usize,
    /// Where each inlay is (a char of the line) and how many chars it has, in order.
    inlays: Vec<(usize, usize)>,
    breaks: Vec<usize>,
    /// The indent of the rows after the first; only a text of code has one.
    indent: u32,
}

impl Shown {
    /// The index in `text` of the char REL of the line.
    fn to_text(&self, rel: usize) -> usize {
        let before = self.inlays.iter().take_while(|(at, _)| rel >= *at);
        rel + before.map(|(_, n)| n).sum::<usize>()
    }

    /// The char of the line that index D of `text` shows (the inlay shows the char it stands before).
    fn to_line(&self, d: usize) -> usize {
        let mut shift = 0;
        for &(at, n) in &self.inlays {
            if d < at + shift {
                break;
            }
            if d < at + shift + n {
                return at;
            }
            shift += n;
        }
        d - shift
    }

    /// The first and the end index of row SUB.
    /// The blank cells before row SUB of the line.
    fn pad(&self, sub: usize) -> u32 {
        if sub == 0 { 0 } else { self.indent }
    }

    fn seg(&self, sub: usize) -> (usize, usize) {
        let a = if sub == 0 {
            0
        } else {
            self.breaks.get(sub - 1).copied().unwrap_or(self.total)
        };
        (a, self.breaks.get(sub).copied().unwrap_or(self.total))
    }
}

/// The chars A..B of TEXT.
fn cut(text: &str, a: usize, b: usize) -> &str {
    if text.is_ascii() {
        return &text[a.min(text.len())..b.min(text.len())];
    }
    let byte = |n: usize| text.char_indices().nth(n).map_or(text.len(), |(i, _)| i);
    &text[byte(a)..byte(b)]
}

/// Whether the text of BUF ends with a newline.
fn ends_with_newline(buf: &Buffer) -> bool {
    let len = buf.len_chars();
    len > 0 && buf.slice(len - 1..len) == "\n"
}

/// How many lines BUF shows. With LAST_EMPTY the empty place after a last newline is one of them.
pub fn shown_lines(buf: &Buffer, last_empty: bool) -> usize {
    text_lines(buf, last_empty).0
}

/// The lines of BUF, and whether its text ends with a newline after which there is no line.
fn text_lines(buf: &Buffer, last_empty: bool) -> (usize, bool) {
    let ends_nl = !last_empty && ends_with_newline(buf);
    (buf.lines() - usize::from(ends_nl), ends_nl)
}

impl DisplayMap {
    pub fn new(buf: &Buffer, view: &View, cfg: DisplayCfg) -> villa::Result<DisplayMap> {
        let mut m = DisplayMap {
            cfg,
            version: 0,
            wrap: false,
            nlines: 1,
            ends_nl: false,
            hides: Vec::new(),
            inlay: None,
            dots: Vec::new(),
            counts: Counts::default(),
            cut: Vec::new(),
            measured: 0,
            copied: AtomicU64::new(0),
        };
        m.full(buf, view)?;
        Ok(m)
    }

    /// A copy that goes on from this one, for a copy of the text ([`Buffer::fork`]). It has no inlay.
    pub fn fork(&self) -> DisplayMap {
        DisplayMap {
            cfg: self.cfg,
            version: self.version,
            wrap: self.wrap,
            nlines: self.nlines,
            ends_nl: self.ends_nl,
            hides: self.hides.clone(),
            inlay: None,
            dots: Vec::new(),
            counts: self.counts.clone(),
            cut: self.cut.clone(),
            measured: self.measured,
            copied: AtomicU64::new(self.copied()),
        }
    }

    /// Catches up with BUF and VIEW, changing only what their edits touched: the lines the edits touched are the only ones
    /// measured, but for several edits with wrap on, which make the whole map again.
    pub fn sync(&mut self, buf: &Buffer, view: &View) -> villa::Result<()> {
        let wrap = view.wrap == Wrap::Soft;
        let edits = if wrap == self.wrap {
            buf.edits_since(self.version).ok()
        } else {
            None
        };
        let Some(edits) = edits else {
            return self.full(buf, view);
        };
        let (n, ends_nl) = text_lines(buf, self.cfg.last_empty);
        let last = n - 1;
        let touched = |at: usize, ins: usize| {
            let first = buf.line_of_char(at).min(last);
            (first, buf.line_of_char(at + ins).min(last).max(first))
        };
        if !wrap {
            for m in &edits {
                let (first, end) = touched(m.at, m.ins);
                self.measured += (end - first + 1) as u64;
            }
        }
        if let [m] = edits.as_slice() {
            let (first, end) = touched(m.at, m.ins);
            let old = (end - first + 1) as isize - (n as isize - self.nlines as isize);
            let old = usize::try_from(old)
                .ok()
                .filter(|o| first + o <= self.counts.len());
            let Some(old) = old else {
                return self.full(buf, view);
            };
            let many = end - first >= EXACT;
            let fresh: Vec<u32> = (first..=end)
                .map(|l| if many { 0 } else { self.number(buf, l, wrap) })
                .collect();
            if wrap && !many {
                self.measured += fresh.len() as u64;
            }
            self.counts.splice(first, old, fresh);
            if self.counts.len() != n {
                return self.full(buf, view);
            }
        } else if !edits.is_empty() {
            if wrap {
                return self.full(buf, view);
            }
            self.counts = self.numbers(buf, n, false);
        }
        self.nlines = n;
        self.ends_nl = ends_nl;
        self.hides = folds::merge(buf, &view.folds.ranges(buf)?, n);
        self.recut();
        self.version = buf.local_version();
        Ok(())
    }

    /// Everything again, from the text and the view.
    fn full(&mut self, buf: &Buffer, view: &View) -> villa::Result<()> {
        self.wrap = view.wrap == Wrap::Soft;
        (self.nlines, self.ends_nl) = text_lines(buf, self.cfg.last_empty);
        self.hides = folds::merge(buf, &view.folds.ranges(buf)?, self.nlines);
        self.counts = self.numbers(buf, self.nlines, self.wrap);
        if self.wrap && self.nlines <= EXACT {
            self.measured += self.nlines as u64;
        }
        self.recut();
        self.version = buf.local_version();
        Ok(())
    }

    /// The numbers of the N lines of BUF: each measured in a text of up to [`EXACT`] lines, none above it.
    fn numbers(&self, buf: &Buffer, n: usize, wrap: bool) -> Counts {
        let mut counts = Counts::new(n);
        if n <= EXACT {
            counts.splice(0, n, (0..n).map(|l| self.number(buf, l, wrap)).collect());
        }
        counts
    }

    /// The number of line LINE: its rows at the wrap width, or its chars.
    fn number(&self, buf: &Buffer, line: usize, wrap: bool) -> u32 {
        let r = buf.line_chars(line).unwrap_or(0..0);
        let n = if wrap {
            self.breaks(&buf.slice(r)).len() + 1
        } else {
            r.len()
        };
        u32::try_from(n).unwrap_or(u32::MAX)
    }

    /// Measures the lines round line LINE that are not measured yet, until ROWS rows before it and after it are known:
    /// what a window of ROWS rows that shows it needs.
    pub fn ensure(&mut self, buf: &Buffer, line: usize, rows: u64) {
        if self.nlines <= EXACT {
            return;
        }
        let line = self.visible_line(line.min(self.nlines - 1));
        let mut changed = false;
        for back in [false, true] {
            let (mut at, mut got) = (Some(line), 0);
            while let Some(l) = at.filter(|l| *l < self.nlines && got <= rows) {
                let head = self.visible_line(l);
                if head != l {
                    at = if back {
                        Some(head)
                    } else {
                        folds::cover(&self.hides, l).map(|h| h.last + 1)
                    };
                    continue;
                }
                let mut n = self.counts.get(l);
                if n == 0 {
                    n = self.number(buf, l, self.wrap);
                    self.counts.set(l, n);
                    changed = true;
                    self.measured += u64::from(self.wrap);
                }
                got += if self.wrap && !self.is_head(l) {
                    u64::from(n.max(1))
                } else {
                    1
                };
                at = if back { l.checked_sub(1) } else { Some(l + 1) };
            }
        }
        if changed {
            self.recut();
        }
    }

    /// The columns of the widest line: of the lines that are measured (their chars, held by block, so that no frame
    /// looks at each line) and of the ROWS rows from row FROM. 0 with wrap on, which has no line wider than the view.
    pub fn widest(&self, buf: &Buffer, from: u64, rows: u64) -> u32 {
        if self.wrap {
            return 0;
        }
        let mut most = self.counts.most();
        for row in from..(from + rows).min(self.display_lines()) {
            let (line, _) = self.line_of_row(row);
            let r = buf.line_chars(line).unwrap_or(0..0);
            let cols = if r.len() > LONG_LINE {
                u32::try_from(r.len()).unwrap_or(u32::MAX)
            } else {
                tabs::cols(&self.copy(buf, r), self.cfg.tab_width)
            };
            most = most.max(cols);
        }
        most
    }

    /// Where RAW, a line of the text, goes on in the next row.
    fn breaks(&self, raw: &str) -> Vec<usize> {
        match &self.cfg.words {
            Some(words) => words.breaks(raw, self.cfg.width.0),
            None => wrap::breaks_hung(raw, self.cols(), self.cfg.tab_width, self.pad_of(raw)),
        }
    }

    /// The cells that the rows of the line RAW after the first are moved in.
    fn pad_of(&self, raw: &str) -> u32 {
        let (cols, tab_width) = (self.cols(), self.cfg.tab_width);
        if self.cfg.hang {
            wrap::hang(raw, cols, tab_width)
        } else {
            wrap::indent(raw, cols, tab_width)
        }
    }

    /// What each fold takes away (wrap on): its rows but for the one of its head.
    fn recut(&mut self) {
        self.cut.clear();
        if !self.wrap {
            return;
        }
        let mut acc = 0;
        for h in &self.hides {
            acc += self.counts.before(h.last + 1) - self.counts.before(h.head) - 1;
            self.cut.push(acc);
        }
    }

    /// The columns of a row.
    pub fn cols(&self) -> u32 {
        let (w, c) = (self.cfg.width.0, self.cfg.cell.0);
        if c <= 0.0 {
            return 1;
        }
        ((w / c).floor() as u32).max(1)
    }

    pub fn tab_width(&self) -> u32 {
        self.cfg.tab_width
    }

    /// The buffer's `local_version` the map was synced to.
    pub fn version(&self) -> u64 {
        self.version
    }

    /// How many lines the map has measured since it was made: what a sync costs.
    pub fn measured(&self) -> u64 {
        self.measured
    }

    /// How many chars the map has copied out of the text since it was made.
    pub fn copied(&self) -> u64 {
        self.copied.load(Ordering::Relaxed)
    }

    /// The text of CHARS, counted.
    fn copy(&self, buf: &Buffer, chars: Range<usize>) -> String {
        self.copied.fetch_add(chars.len() as u64, Ordering::Relaxed);
        buf.slice(chars)
    }

    /// The chars of line LINE when it is cut to the window: longer than [`LONG_LINE`], drawn without wrap. A place in
    /// such a line is found with no copy of the whole line.
    fn long_line(&self, buf: &Buffer, line: usize) -> Option<Range<usize>> {
        let r = buf.line_chars(line)?;
        (!self.wrap && r.len() > LONG_LINE && !self.is_head(line)).then_some(r)
    }

    /// Whether long lines go on in the next row.
    pub fn wraps(&self) -> bool {
        self.wrap
    }

    /// The row at the top of a view that stands at SCROLL.
    pub fn top_row(&self, scroll: &skjal::Scroll) -> u64 {
        let row = self.row_of_line(scroll.top_line);
        if !self.wrap || scroll.top_sub == 0 {
            return row;
        }
        let line = self.visible_line(scroll.top_line.min(self.nlines - 1));
        let rows = if self.is_head(line) {
            1
        } else {
            self.counts.get(line).max(1)
        };
        row + (scroll.top_sub as u64).min(u64::from(rows) - 1)
    }

    /// The rows of the display.
    pub fn display_lines(&self) -> u64 {
        if self.wrap {
            self.counts.total() - self.cut.last().copied().unwrap_or(0)
        } else {
            let hidden: usize = self.hides.iter().map(Hid::hidden).sum();
            (self.nlines - hidden) as u64
        }
    }

    /// LINE, or the head of the fold that hides it.
    fn visible_line(&self, line: usize) -> usize {
        match folds::cover(&self.hides, line) {
            Some(h) => h.head,
            None => line,
        }
    }

    /// The first row of buffer line LINE (of the fold's head, for a hidden line).
    pub fn row_of_line(&self, line: usize) -> u64 {
        let l = self.visible_line(line.min(self.nlines - 1));
        if self.wrap {
            let k = self.hides.partition_point(|h| h.last < l);
            let cut = k.checked_sub(1).map_or(0, |i| self.cut[i]);
            self.counts.before(l) - cut
        } else {
            (l - folds::hidden_before(&self.hides, l)) as u64
        }
    }

    /// The row that shows the char CHAR; none when it is in the hidden lines of a fold.
    pub fn row_of_char(&self, buf: &Buffer, char: usize) -> Option<u64> {
        let line = buf
            .line_of_char(char.min(buf.len_chars()))
            .min(self.nlines - 1);
        if self.visible_line(line) != line {
            return None;
        }
        // with no wrap a line is a row, and its text need not be read
        Some(if self.wrap {
            self.to_display(buf, char).row
        } else {
            self.row_of_line(line)
        })
    }

    /// The start of the text of line LINE with no blanks before it, when it closes a block; and the char it starts at.
    fn closing(&self, buf: &Buffer, line: usize) -> (usize, String) {
        let r = buf.line_chars(line).unwrap_or(0..0);
        let text = buf.slice(r.start..r.end.min(r.start + 2 * SLICE_MARGIN));
        let body = text.trim_start();
        let from = r.start + text.chars().count() - body.chars().count();
        let closes = body.starts_with(['}', ')', ']']);
        // a tab in it is one blank: a char of the tail is a char of the text
        let tail = if closes { body.trim_end() } else { "" };
        (from, tail.replace('\t', " "))
    }

    /// The buffer line of row ROW, and which of the line's rows it is.
    pub fn line_of_row(&self, row: u64) -> (usize, usize) {
        let row = row.min(self.display_lines().saturating_sub(1));
        if self.wrap {
            // the folds whose head is at ROW or above it
            let head_row = |i: usize| {
                let cut = i.checked_sub(1).map_or(0, |i| self.cut[i]);
                self.counts.before(self.hides[i].head) - cut
            };
            let (mut lo, mut hi) = (0, self.hides.len());
            while lo < hi {
                let mid = lo.midpoint(hi);
                if head_row(mid) <= row {
                    lo = mid + 1;
                } else {
                    hi = mid;
                }
            }
            return match lo.checked_sub(1) {
                None => self.counts.at(row),
                Some(i) if row == head_row(i) => (self.hides[i].head, 0),
                Some(i) => self.counts.at(row + self.cut[i]),
            };
        }
        let mut l = row as usize;
        for h in &self.hides {
            if l > h.head {
                l += h.hidden();
            } else {
                break;
            }
        }
        (l, 0)
    }

    fn shown(&self, buf: &Buffer, line: usize, head: bool) -> Shown {
        let r = buf.line_chars(line).unwrap_or(0..0);
        let raw = self.copy(buf, r.clone());
        let len = r.end - r.start;
        let rel_breaks = if self.wrap && !head {
            self.breaks(&raw)
        } else {
            Vec::new()
        };
        // the inlays of this line: the dots, and the preedit
        let blanks = " ".repeat(DOT_CELLS);
        let from = self.dots.partition_point(|at| *at < r.start);
        let mut put: Vec<(usize, &str)> = self.dots[from..]
            .iter()
            .take_while(|at| **at <= r.end)
            .map(|at| (*at - r.start, blanks.as_str()))
            .collect();
        if let Some((at, t)) = &self.inlay
            && r.start <= *at
            && *at <= r.end
        {
            let i = put.partition_point(|(a, _)| *a <= *at - r.start);
            put.insert(i, (*at - r.start, t));
        }
        let inlays: Vec<(usize, usize)> =
            put.iter().map(|(a, t)| (*a, t.chars().count())).collect();
        let indent = match self.cfg.words {
            None if !rel_breaks.is_empty() => self.pad_of(&raw),
            _ => 0,
        };
        let (text, breaks) = if put.is_empty() {
            (raw, rel_breaks)
        } else {
            let mut s = String::with_capacity(raw.len() + put.len() * DOT_CELLS);
            let mut done = 0;
            for (rel, t) in &put {
                let byte = raw.char_indices().nth(*rel).map_or(raw.len(), |(i, _)| i);
                s.push_str(&raw[done..byte]);
                s.push_str(t);
                done = byte;
            }
            s.push_str(&raw[done..]);
            let moved = rel_breaks
                .into_iter()
                .map(|b| {
                    let before = inlays.iter().filter(|(a, _)| *a < b);
                    b + before.map(|(_, n)| n).sum::<usize>()
                })
                .collect();
            (s, moved)
        };
        let total = text.chars().count();
        Shown {
            indent,
            start: r.start,
            len,
            text,
            total,
            inlays,
            breaks,
        }
    }

    fn is_head(&self, line: usize) -> bool {
        folds::cover(&self.hides, line).is_some_and(|h| h.head == line)
    }

    /// Row ROW, whole: its text with the tabs expanded, and what a folded line says of its fold.
    pub fn line(&self, buf: &Buffer, row: u64) -> DisplayLine {
        let (line, sub) = self.line_of_row(row);
        self.build(buf, row, line, sub)
    }

    fn build(&self, buf: &Buffer, row: u64, line: usize, sub: usize) -> DisplayLine {
        let head = folds::cover(&self.hides, line).filter(|h| h.head == line);
        let sh = self.shown(buf, line, head.is_some());
        let (a, b) = sh.seg(sub);
        let pad = sh.pad(sub);
        let mut text = tabs::expand(cut(&sh.text, a, b), self.cfg.tab_width);
        if pad > 0 {
            text.insert_str(0, &" ".repeat(pad as usize));
        }
        let fold = head.map(|h| {
            let (tail_from, tail) = self.closing(buf, h.last);
            FoldSummary {
                hidden: u32::try_from(h.hidden()).unwrap_or(u32::MAX),
                to: h.to,
                tail,
                tail_from,
            }
        });
        DisplayLine {
            row,
            buffer_line: line,
            chars: sh.start + sh.to_line(a)..sh.start + sh.to_line(b),
            pad,
            text,
            fold,
            spans: Vec::new(),
        }
    }

    /// Row ROW as the window shows it: a line longer than `LONG_LINE` chars, drawn without wrap, is cut to the chars
    /// from scroll column LEFT_COL (counted in chars, for such a line) over COLS columns, with a margin on each side.
    /// Any other row is whole. The inlay is not shown in a cut slice.
    pub fn window_line(&self, buf: &Buffer, row: u64, left_col: usize, cols: usize) -> DisplayLine {
        let (line, sub) = self.line_of_row(row);
        let r = buf.line_chars(line).unwrap_or(0..0);
        if self.wrap || r.end - r.start <= LONG_LINE || self.is_head(line) {
            return self.build(buf, row, line, sub);
        }
        let len = r.end - r.start;
        let a = left_col.saturating_sub(SLICE_MARGIN).min(len);
        let b = (left_col + cols + SLICE_MARGIN).min(len);
        let chars = r.start + a..r.start + b;
        DisplayLine {
            row,
            buffer_line: line,
            text: tabs::expand(&buf.slice(chars.clone()), self.cfg.tab_width),
            chars,
            pad: 0,
            fold: None,
            spans: Vec::new(),
        }
    }

    /// How many chars the inlay and the dots of the chars ROW add before the buffer char C.
    pub fn inlaid(&self, row: Range<usize>, c: usize) -> usize {
        let preedit = self
            .inlay
            .as_ref()
            .filter(|(at, _)| row.contains(at) && c >= *at)
            .map_or(0, |(_, t)| t.chars().count());
        let from = self.dots.partition_point(|at| *at < row.start);
        let dots = self.dots[from..].iter();
        preedit + DOT_CELLS * dots.take_while(|at| **at <= c && **at < row.end).count()
    }

    /// The display position of buffer char CHAR. A char in a fold is at the end of the fold's head. The place after a
    /// last newline is the line before it, one column past the end of its last row.
    pub fn to_display(&self, buf: &Buffer, char: usize) -> DisplayPoint {
        let len = buf.len_chars();
        let c = char.min(len);
        let past = self.ends_nl && c == len;
        let line = if past {
            self.nlines - 1
        } else {
            buf.line_of_char(c).min(self.nlines - 1)
        };
        let vis = self.visible_line(line);
        if vis != line {
            let sh = self.shown(buf, vis, true);
            return DisplayPoint {
                row: self.row_of_line(vis),
                col: tabs::cols(&sh.text, self.cfg.tab_width),
            };
        }
        if let Some(r) = self.long_line(buf, line) {
            let rel = if past { r.len() } else { c - r.start }.min(r.len());
            // past the first part of the line, a char counts as one column: it is out of the window anyway
            let upto = rel.min(LONG_LINE);
            let text = self.copy(buf, r.start..r.start + upto);
            let col = tabs::cols(&text, self.cfg.tab_width);
            let rest = u32::try_from(rel - upto + usize::from(past)).unwrap_or(u32::MAX);
            return DisplayPoint {
                row: self.row_of_line(line),
                col: col.saturating_add(rest),
            };
        }
        let sh = self.shown(buf, line, self.is_head(line));
        let rel = if past { sh.len } else { c - sh.start };
        let d = sh.to_text(rel.min(sh.len));
        let sub = sh.breaks.partition_point(|&b| b <= d);
        let (a, _) = sh.seg(sub);
        let mut col = tabs::cols(cut(&sh.text, a, d), self.cfg.tab_width);
        if past {
            col += 1;
        }
        col += sh.pad(sub);
        DisplayPoint {
            row: self.row_of_line(line) + sub as u64,
            col,
        }
    }

    /// The buffer char at display position P: a column past the end of a row is the end of the row, one inside a wide
    /// char or a tab is its start, one in the inlay is the char the inlay stands before.
    pub fn to_buffer(&self, buf: &Buffer, p: DisplayPoint) -> usize {
        let (line, sub) = self.line_of_row(p.row);
        if let Some(r) = self.long_line(buf, line) {
            let take = (p.col as usize).saturating_add(SLICE_MARGIN).min(r.len());
            let text = self.copy(buf, r.start..r.start + take);
            let (found, acc) = self.under(&text, 0, p.col);
            let d = found.unwrap_or(take);
            let at_end = found.is_none() && take == r.len();
            if at_end && self.ends_nl && line == self.nlines - 1 && p.col > acc {
                return buf.len_chars();
            }
            return r.start + d;
        }
        let sh = self.shown(buf, line, self.is_head(line));
        let (a, b) = sh.seg(sub);
        let col = p.col.saturating_sub(sh.pad(sub));
        let (found, acc) = self.under(cut(&sh.text, a, b), a, col);
        if found.is_none() && self.ends_nl && line == self.nlines - 1 && b == sh.total && col > acc
        {
            return buf.len_chars();
        }
        sh.start + sh.to_line(found.unwrap_or(b))
    }

    /// The char of TEXT, counted from FROM, whose cells hold column COL, when one does; and the columns of TEXT up to
    /// it.
    fn under(&self, text: &str, from: usize, col: u32) -> (Option<usize>, u32) {
        let (mut acc, mut d) = (0u32, from);
        for g in text.graphemes(true) {
            let w = if g == "\t" {
                tabs::tab_cells(acc, self.cfg.tab_width)
            } else {
                tabs::width(g)
            };
            if acc + w > col {
                return (Some(d), acc);
            }
            acc += w;
            d += g.chars().count();
        }
        (None, acc)
    }

    /// The chars of row ROW in the columns LO..HI, counted in cells in the order of the text: a character is in when half
    /// of it or more is. None when the text of the row ends before LO, or at it. With no width it is the place at LO, and
    /// a row whose text comes to LO has it.
    pub fn chars_in(&self, buf: &Buffer, row: u64, lo: u32, hi: u32) -> Option<Range<usize>> {
        let (line, sub) = self.line_of_row(row);
        let r = buf.line_chars(line)?;
        let (mut lo, mut hi) = (lo, hi);
        let (a, b) = if self.wrap && !self.is_head(line) {
            let sh = self.shown(buf, line, false);
            let (a, b) = sh.seg(sub);
            (lo, hi) = (
                lo.saturating_sub(sh.pad(sub)),
                hi.saturating_sub(sh.pad(sub)),
            );
            (sh.to_line(a), sh.to_line(b))
        } else {
            (0, r.len().min(hi as usize + SLICE_MARGIN))
        };
        let text = self.copy(buf, r.start + a..r.start + b);
        let text = text.strip_suffix('\r').unwrap_or(&text);
        let (mut acc, mut at) = (0u32, r.start + a);
        let mut found: Option<Range<usize>> = None;
        for g in text.graphemes(true) {
            let w = if g == "\t" {
                tabs::tab_cells(acc, self.cfg.tab_width)
            } else {
                tabs::width(g)
            };
            let end = at + g.chars().count();
            if lo == hi {
                if 2 * lo.saturating_sub(acc) < w {
                    return Some(at..at);
                }
            } else {
                if acc >= hi {
                    break;
                }
                if 2 * hi.min(acc + w).saturating_sub(lo.max(acc)) >= w {
                    found = Some(found.map_or(at, |f| f.start)..end);
                }
            }
            acc += w;
            at = end;
        }
        if lo == hi {
            return (acc >= lo).then_some(at..at);
        }
        found
    }

    /// Shows TEXT before the char AT, in its line: the preedit of an input method. It maps no buffer char, and it does
    /// not change the wrap of its line (a row may run over by it).
    pub fn set_inlay(&mut self, at: usize, text: &str) {
        self.inlay = (!text.is_empty()).then(|| (at, text.to_string()));
    }

    pub fn clear_inlay(&mut self) {
        self.inlay = None;
    }

    /// A dot stands before each of the chars AT (in order). Like the inlay it maps no buffer char and does not change
    /// the wrap.
    pub fn set_dots(&mut self, at: Vec<usize>) {
        self.dots = at;
    }
}
