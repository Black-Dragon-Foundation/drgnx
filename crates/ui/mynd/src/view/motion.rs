//! The cursors and the selections of a view: the moves of the keys, the press and the drag of the pointer, copy, and the
//! view that follows the main cursor, which is the newest. Each one acts on all of the user's cursors (what makes more of
//! them is in `many.rs`), and [`Documents::put`] is the one door through which they go. A view's selections are the
//! store's ([`super::ViewModel`] shows that they changed); the pane keeps only the columns that Up and Down want, the mark
//! and where the cursors were. A grapheme is one step, a move never goes past the last line that is drawn, and a line's
//! end is before its `\r`.

use std::ops::Range;

use kvardi::Lp;
use skjal::Sel;
use skuggsja::{DisplayMap, DisplayPoint};
use tafl::{Engine, Obj};
use unicode_segmentation::UnicodeSegmentation;

use super::many::TooMany;
use super::{Erase, Seen, ViewModel, columns, rows::sync_map};
use crate::block::BlockId;
use crate::host::Documents;

/// How many characters are read at a time to find the end of a word.
const CHUNK: usize = 256;

/// How many characters one grapheme is looked for in.
const CLUSTER: usize = 128;

/// What a copy, a cut or a kill took. It has no `Debug`: a text of the user must not get into a log.
#[derive(Clone, PartialEq, Eq)]
pub struct Taken {
    /// The text as the clipboard has it: a new line between two parts.
    pub text: String,
    /// What each cursor gave, in the order of the text; empty for one cursor.
    parts: Vec<String>,
    /// The line (from 0) of its first character.
    pub line: usize,
}

impl Taken {
    /// What the cursors gave (PARTS, in the order of the text); the first one starts in LINE.
    pub fn of(parts: Vec<String>, line: usize) -> Taken {
        Taken {
            text: parts.join("\n"),
            parts: if parts.len() > 1 { parts } else { Vec::new() },
            line,
        }
    }

    /// The parts of several cursors.
    pub fn parts(&self) -> Option<&[String]> {
        (!self.parts.is_empty()).then_some(self.parts.as_slice())
    }

    /// The bytes of each part; empty for one cursor.
    pub fn sizes(&self) -> Vec<u64> {
        self.parts.iter().map(|p| p.len() as u64).collect()
    }

    fn each(&self) -> Vec<&str> {
        match self.parts() {
            Some(parts) => parts.iter().map(String::as_str).collect(),
            None => vec![self.text.as_str()],
        }
    }

    /// This and NEXT as one text: a kill took NEXT at the same places just after this. BEFORE: it stood before this. None
    /// when they are not of as many cursors.
    pub fn joined(&self, next: &Taken, before: bool) -> Option<Taken> {
        let (first, second) = if before { (next, self) } else { (self, next) };
        let (a, z) = (first.each(), second.each());
        let parts = a.iter().zip(&z).map(|(a, z)| format!("{a}{z}")).collect();
        (a.len() == z.len()).then(|| Taken::of(parts, first.line))
    }
}

/// Where a cursor goes.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Motion {
    Up,
    Down,
    Left,
    Right,
    WordLeft,
    WordRight,
    LineStart,
    LineEnd,
    DocStart,
    DocEnd,
    PageUp,
    PageDown,
    /// The first letter of the line.
    LineText,
    /// The first letter; from there column 0, and back.
    LineHome,
    ParagraphUp,
    ParagraphDown,
}

/// What a press on a text does to the cursors that are there.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Press {
    /// One cursor at the press, and no other.
    One,
    /// One more cursor, which is the main one. On a cursor that is there, that one goes instead, unless it is the only one.
    Add,
    /// The main selection goes to the press, and no other stays.
    Extend,
    /// One cursor at the press; its drag selects a rectangle of rows and columns.
    Columns,
}

/// What a press of the secondary button is on in a view.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Pointed {
    Text,
    /// The line numbers, at this line (from 0).
    Line(usize),
}

/// What a drag selects by.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Unit {
    Char,
    Word,
    Line,
}

/// What the press of a drag selected: the drag keeps it in the selection ([`Documents::drag_text`]).
#[derive(Clone, Copy, Debug)]
pub struct Grip {
    unit: Unit,
    from: usize,
    to: usize,
    /// The corner of the rectangle that a drag of columns selects.
    corner: Option<DisplayPoint>,
    /// The press took a cursor away: its drag selects nothing.
    took: bool,
}

/// The lines of a text, as a move and an edit walk over them.
pub(super) struct Body<'a> {
    pub buf: &'a vefr::Buffer,
    /// The lines that are drawn ([`super::drawn_lines`]).
    pub lines: usize,
}

/// A view's text as a move reads it.
pub(super) struct Text<'a> {
    body: Body<'a>,
    pub map: &'a DisplayMap,
    /// The user's selections, the main one first: never none.
    pub sels: Vec<Sel>,
    pub seen: Seen,
    pub scroll: skjal::Scroll,
    /// The row at the top of a view of words, which has its rows there and not its lines.
    pub down: Option<u64>,
    pub left: usize,
    /// Where the columns of the rows of the last frame are.
    pub rows: &'a columns::Rows,
}

impl<'a> std::ops::Deref for Text<'a> {
    type Target = Body<'a>;

    fn deref(&self) -> &Body<'a> {
        &self.body
    }
}

impl<'a> Body<'a> {
    pub(super) fn of(doc: &'a skjal::Document) -> Body<'a> {
        Body {
            buf: doc.buffer(),
            lines: super::drawn_lines(doc),
        }
    }

    pub(super) fn line_of(&self, c: usize) -> usize {
        self.buf
            .line_of_char(c.min(self.buf.len_chars()))
            .min(self.lines - 1)
    }

    pub(super) fn range(&self, line: usize) -> Range<usize> {
        self.buf.line_chars(line).unwrap_or(0..0)
    }

    pub(super) fn end_of(&self, line: usize) -> usize {
        let r = self.range(line);
        if r.end > r.start && self.buf.slice(r.end - 1..r.end) == "\r" {
            r.end - 1
        } else {
            r.end
        }
    }

    /// The end of the last line that is drawn.
    fn end(&self) -> usize {
        self.end_of(self.lines - 1)
    }

    fn class_at(&self, c: usize) -> u8 {
        self.buf.slice(c..c + 1).chars().next().map_or(0, class)
    }

    /// The first char from FROM, before END, that is not of class CLASS; else END.
    fn skip_right(&self, from: usize, end: usize, class_of: u8) -> usize {
        let mut at = from;
        while at < end {
            let to = end.min(at + CHUNK);
            for c in self.buf.slice(at..to).chars() {
                if class(c) != class_of {
                    return at;
                }
                at += 1;
            }
        }
        end
    }

    /// The first char of the run of class CLASS that ends before FROM, not before START.
    fn skip_left(&self, from: usize, start: usize, class_of: u8) -> usize {
        let mut at = from;
        while at > start {
            let to = at.saturating_sub(CHUNK).max(start);
            let text = self.buf.slice(to..at);
            for c in text.chars().rev() {
                if class(c) != class_of {
                    return at;
                }
                at -= 1;
            }
        }
        start
    }

    pub(super) fn right(&self, head: usize) -> usize {
        let line = self.line_of(head);
        let end = self.end_of(line);
        if head >= end {
            return if line + 1 < self.lines {
                self.range(line + 1).start
            } else {
                head
            };
        }
        let text = self.buf.slice(head..end.min(head + CLUSTER));
        head + text.graphemes(true).next().map_or(1, |g| g.chars().count())
    }

    pub(super) fn left(&self, head: usize) -> usize {
        let line = self.line_of(head);
        let start = self.range(line).start;
        if head <= start {
            return if line > 0 {
                self.end_of(line - 1)
            } else {
                head
            };
        }
        let text = self
            .buf
            .slice(start.max(head.saturating_sub(CLUSTER))..head);
        head - text
            .graphemes(true)
            .next_back()
            .map_or(1, |g| g.chars().count())
    }

    fn word_right(&self, head: usize) -> usize {
        let end = self.end();
        let at = self.skip_right(head.min(end), end, 0);
        if at >= end {
            return end;
        }
        self.skip_right(at, end, self.class_at(at))
    }

    fn word_left(&self, head: usize) -> usize {
        let at = self.skip_left(head, 0, 0);
        if at == 0 {
            return 0;
        }
        self.skip_left(at, 0, self.class_at(at - 1))
    }

    /// What WHAT deletes at HEAD, with nothing selected.
    pub(super) fn erased(&self, head: usize, what: Erase) -> Range<usize> {
        let line = self.line_of(head);
        let (start, end) = (self.range(line).start, self.end_of(line));
        match what {
            Erase::WordBack if head > start => self.word_left(head).max(start)..head,
            Erase::Back | Erase::WordBack => self.left(head)..head,
            Erase::WordForward if head < end => head..self.word_right(head).min(end),
            Erase::LineEnd if head < end => head..end,
            Erase::Forward | Erase::WordForward | Erase::LineEnd => head..self.right(head),
            Erase::Line => start..self.right(end),
            Erase::Through(letter) => head..self.past(head, letter).unwrap_or(head),
        }
    }

    /// The place behind the first LETTER from FROM.
    fn past(&self, from: usize, letter: char) -> Option<usize> {
        let mut at = from;
        while at < self.buf.len_chars() {
            let part = self
                .buf
                .slice(at..self.buf.len_chars().min(at + super::lines::PIECE));
            if let Some(i) = part.chars().position(|c| c == letter) {
                return Some(at + i + 1);
            }
            at += part.chars().count();
        }
        None
    }

    /// The word at AT, else the one that ends there; none between two blanks or signs.
    pub(super) fn word_at(&self, at: usize) -> Option<Range<usize>> {
        let r = self.range(self.line_of(at));
        let letter = |c: usize| r.contains(&c) && self.class_at(c) == 1;
        let c = [Some(at), at.checked_sub(1)]
            .into_iter()
            .flatten()
            .find(|c| letter(*c))?;
        Some(self.skip_left(c, r.start, 1)..self.skip_right(c, r.end, 1))
    }

    /// What a press of UNIT at AT selects.
    fn unit_at(&self, at: usize, unit: Unit) -> (usize, usize) {
        let line = self.line_of(at);
        match unit {
            Unit::Char => (at, at),
            Unit::Line => {
                let next = if line + 1 < self.lines {
                    self.range(line + 1).start
                } else {
                    self.buf.len_chars()
                };
                (self.range(line).start, next)
            }
            Unit::Word => {
                let (start, end) = (self.range(line).start, self.end_of(line));
                if start == end {
                    return (at, at);
                }
                // at the end of a line the word before the pointer is meant
                let c = at.clamp(start, end - 1);
                let class_of = self.class_at(c);
                (
                    self.skip_left(c, start, class_of),
                    self.skip_right(c, end, class_of),
                )
            }
        }
    }
}

impl Text<'_> {
    /// The row of the display at the top of the view.
    pub(super) fn top_row(&self) -> u64 {
        self.down.unwrap_or_else(|| self.map.top_row(&self.scroll))
    }

    /// The main selection: the newest one.
    pub(super) fn main(&self) -> Sel {
        self.sels[0]
    }

    /// The place N rows from HEAD (up when UP) in the column COL.
    pub(super) fn vertical(&self, head: usize, up: bool, n: u64, col: u32) -> usize {
        let row = self.map.to_display(self.buf, head).row;
        let last = self.map.display_lines().max(1) - 1;
        // one step past an end goes to that end of the text
        if n == 1 && up && row == 0 {
            return 0;
        }
        if n == 1 && !up && row >= last {
            return self.end();
        }
        let row = if up {
            row.saturating_sub(n)
        } else {
            (row + n).min(last)
        };
        let at = self.map.to_buffer(self.buf, DisplayPoint { row, col });
        at.min(self.end_of(self.line_of(at)))
    }

    /// The place where MOTION brings the selection S (which it lets go, unless it EXTENDs it), and the column that it
    /// wants there: COL, or the one it is in.
    fn moved(&self, s: &Sel, motion: Motion, extend: bool, col: Option<u32>) -> (usize, u32) {
        let head = s.head;
        let chosen = !s.is_empty() && !extend;
        let to = match motion {
            // a selection that is let go ends at its side
            Motion::Left if chosen => s.range().start,
            Motion::Right if chosen => s.range().end,
            Motion::Left => self.left(head),
            Motion::Right => self.right(head),
            Motion::WordLeft => self.word_left(head),
            Motion::WordRight => self.word_right(head),
            // of a wrapped line first the row's end, then, from there, the line's
            Motion::LineStart => {
                let start = self.range(self.line_of(head)).start;
                match self.row_ends(head) {
                    Some((row, _)) if row != head => row,
                    _ => start,
                }
            }
            Motion::LineEnd => {
                let end = self.end_of(self.line_of(head));
                match self.row_ends(head) {
                    Some((_, row)) if row != head => row,
                    _ => end,
                }
            }
            Motion::DocStart => 0,
            Motion::DocEnd => self.end(),
            Motion::LineText => self.first_letter(self.line_of(head)),
            // of a wrapped line first the row's start
            Motion::LineHome => {
                let line = self.line_of(head);
                let start = self.range(line).start;
                let first = self.first_letter(line);
                match self.row_ends(head) {
                    Some((row, _)) if row > start && row != head => row,
                    _ if head == first => start,
                    _ => first,
                }
            }
            Motion::ParagraphUp => self.paragraph_up(head),
            Motion::ParagraphDown => self.paragraph_down(head),
            Motion::Up | Motion::Down | Motion::PageUp | Motion::PageDown => {
                let col = col.unwrap_or_else(|| self.map.to_display(self.buf, head).col);
                let up = matches!(motion, Motion::Up | Motion::PageUp);
                let n = match motion {
                    Motion::PageUp | Motion::PageDown => self.seen.rows.saturating_sub(1).max(1),
                    _ => 1,
                };
                return (self.vertical(head, up, n, col), col);
            }
        };
        (to, 0)
    }

    /// Where the cursor at HEAD stands first and last on its row: with wrap on only, and never on the next row.
    fn row_ends(&self, head: usize) -> Option<(usize, usize)> {
        if !self.map.wraps() {
            return None;
        }
        let row = self.map.to_display(self.buf, head).row;
        let at = |col| self.map.to_buffer(self.buf, DisplayPoint { row, col });
        let (start, end) = (at(0), at(u32::MAX));
        // the end of a row that goes on is the start of the next: the cursor stops before the character there
        let end = if self.map.to_display(self.buf, end).row > row {
            end.saturating_sub(1)
        } else {
            end.min(self.end_of(self.line_of(head)))
        };
        Some((start, end))
    }

    /// The selections of a drag of columns from FROM to TO: one for each row whose text goes into the columns, the row of
    /// the pointer first. The cursor of each is at the side of the pointer.
    fn columns(&self, from: DisplayPoint, to: DisplayPoint) -> Vec<Sel> {
        let (lo, hi) = (from.col.min(to.col), from.col.max(to.col));
        let part = |row: u64| {
            let r = self.map.chars_in(self.buf, row, lo, hi)?;
            Some(if to.col < from.col {
                Sel {
                    anchor: r.end,
                    head: r.start,
                }
            } else {
                Sel {
                    anchor: r.start,
                    head: r.end,
                }
            })
        };
        if to.row >= from.row {
            (from.row..=to.row).rev().filter_map(part).collect()
        } else {
            (to.row..=from.row).filter_map(part).collect()
        }
    }
}

/// The class of a character for a move by words: a blank, a letter of a word, or another sign.
pub(crate) fn class(c: char) -> u8 {
    if c.is_whitespace() {
        0
    } else if c.is_alphanumeric() || c == '_' {
        1
    } else {
        2
    }
}

impl Documents {
    /// F over view V's text, its display map caught up with it. None for a view that no frame drew yet.
    pub(super) fn on_text<R>(
        &mut self,
        v: Obj<ViewModel>,
        f: impl FnOnce(&Text<'_>) -> R,
    ) -> Option<R> {
        let me = self.user_writer();
        let store = self.text.store.clone();
        let st = store.state();
        let p = self.text.panes.get_mut(&v.key())?;
        let view = st.view(p.n).ok()?;
        let doc = st.docs.get(view.doc).ok()?;
        let body = Body::of(doc);
        let buf = body.buf;
        let cfg = p.seen.and(p.cfg)?;
        let mut sels = view.cursors.get(me, buf).ok()?;
        if sels.is_empty() {
            sels.push(Sel::caret(0));
        }
        sync_map(p, buf, view, cfg, Some(sels[0].head)).ok()?;
        Some(f(&Text {
            body,
            map: p.map.as_ref()?,
            sels,
            seen: p.seen?,
            scroll: view.scroll,
            down: p.words_top(),
            left: view.scroll.left_col,
            rows: &p.rows,
        }))
    }

    /// The user's selections in view V are SELS, the main one first. With KEEP the ones before come back with
    /// [`Documents::undo_cursors`]; a drag keeps none of its steps.
    pub(super) fn put(&mut self, e: &mut Engine, v: Obj<ViewModel>, sels: &[Sel], keep: bool) {
        let me = self.user_writer();
        let was = self.cursors_of(v, me).unwrap_or_default();
        if let Err(err) = self.set_cursors(e, v, me, sels) {
            tracing::warn!("the cursors did not move: {err}");
            return;
        }
        let version = self.text_version(v);
        if let Some(p) = self.text.panes.get_mut(&v.key()) {
            let was = (keep && was != sels).then_some(was);
            p.many.moved(version, was);
        }
    }

    /// The version of view V's text.
    pub(super) fn text_version(&self, v: Obj<ViewModel>) -> u64 {
        self.view_doc(v)
            .and_then(|doc| self.text_doc(doc, |d| d.buffer().local_version()))
            .unwrap_or(0)
    }

    /// The user's cursors of view V move by MOTION, with their selections when EXTEND (or the mark) says so, and the view
    /// follows the main one. Those that meet become one. Whether V is a view that was drawn.
    pub fn move_cursor(
        &mut self,
        e: &mut Engine,
        v: Obj<ViewModel>,
        motion: Motion,
        extend: bool,
    ) -> bool {
        self.end_target(v);
        let Some(p) = self.text.panes.get_mut(&v.key()) else {
            return false;
        };
        p.many.whole = None;
        let extend = extend || p.mark;
        let vertical = matches!(
            motion,
            Motion::Up | Motion::Down | Motion::PageUp | Motion::PageDown
        );
        let goals = std::mem::take(&mut p.goal);
        let Some((sels, goals)) = self.on_text(v, |t| {
            // a cursor of another writer's change may be gone: the columns are of the cursors that they were kept for
            let known = goals.len() == t.sels.len();
            let moved: Vec<(Sel, u32)> = t
                .sels
                .iter()
                .enumerate()
                .map(|(i, s)| {
                    let (to, col) = t.moved(s, motion, extend, known.then(|| goals[i]));
                    let anchor = if extend { s.anchor } else { to };
                    (Sel { anchor, head: to }, col)
                })
                .collect();
            let all: Vec<Sel> = moved.iter().map(|m| m.0).collect();
            let joined = skjal::join(&all);
            let goals: Vec<u32> = joined.iter().map(|j| moved[j.0].1).collect();
            let sels: Vec<Sel> = joined.into_iter().map(|j| j.1).collect();
            (sels, goals)
        }) else {
            return false;
        };
        // a page moves the text too, not only as far as the cursor needs
        match motion {
            Motion::PageUp => {
                self.scroll_view(v, super::ScrollBy::Pages(-1));
            }
            Motion::PageDown => {
                self.scroll_view(v, super::ScrollBy::Pages(1));
            }
            _ => {}
        }
        self.put(e, v, &sels, true);
        if let Some(p) = self.text.panes.get_mut(&v.key())
            && vertical
        {
            p.goal = goals;
        }
        self.show_cursor(v);
        true
    }

    /// The view V moves as little as it must to show the user's main cursor; whether it moved. The move to the side is told
    /// to the next frame too ([`super::Pane::reveal`]): the frame has the cursor's row shaped, so it sets the edge right
    /// for a row that the last frame did not draw.
    pub(super) fn show_cursor(&mut self, v: Obj<ViewModel>) -> bool {
        let Some((n, at, top, left, seen, wrapped)) =
            self.text.panes.get(&v.key()).map(|p| p.n).and_then(|n| {
                self.on_text(v, |t| {
                    let at = t.map.to_display(t.buf, t.main().head);
                    (n, at, t.top_row(), t.left, t.seen, t.map.wraps())
                })
            })
        else {
            return false;
        };
        let rows = seen.rows.max(1);
        let to = if at.row < top {
            at.row
        } else if at.row >= top.saturating_add(rows) {
            at.row + 1 - rows
        } else {
            top
        };
        let Some(p) = self.text.panes.get_mut(&v.key()) else {
            return false;
        };
        if p.words_top().is_some() || wrapped {
            // its rows are never wider than it is
            return to != top && self.scroll_to_row(v, i64::try_from(to).unwrap_or(i64::MAX));
        }
        let was = *p.reveal.get_or_insert(left);
        let side = p.rows.row(at.row).side(
            at.col,
            u32::try_from(was).unwrap_or(u32::MAX),
            (seen.width * p.rows.eff).round() as i32,
            p.rows.caret(),
        );
        let down = to != top && self.scroll_to_row(v, i64::try_from(to).unwrap_or(i64::MAX));
        let across = self.text.store.scroll_left(n, side as usize);
        down || across
    }

    /// Select all of view V's text. The view stays where it is.
    pub fn select_all(&mut self, e: &mut Engine, v: Obj<ViewModel>) -> bool {
        self.end_target(v);
        let Some(end) = self.on_text(v, |t| t.buf.len_chars()) else {
            return false;
        };
        self.let_go(v);
        let all = Sel {
            anchor: 0,
            head: end,
        };
        self.put(e, v, &[all], true);
        true
    }

    /// The mark is at each cursor of view V: the moves select from there, until a copy or a press.
    pub fn set_mark(&mut self, e: &mut Engine, v: Obj<ViewModel>) -> bool {
        let heads = |t: &Text<'_>| t.sels.iter().map(|s| Sel::caret(s.head)).collect();
        let Some(heads) = self.on_text::<Vec<Sel>>(v, heads) else {
            return false;
        };
        self.put(e, v, &heads, true);
        if let Some(p) = self.text.panes.get_mut(&v.key()) {
            p.mark = true;
        }
        true
    }

    /// View V has no mark, no wanted columns and no word that is looked for.
    pub(super) fn let_go(&mut self, v: Obj<ViewModel>) {
        if let Some(p) = self.text.panes.get_mut(&v.key()) {
            p.mark = false;
            p.goal.clear();
            p.many.whole = None;
        }
    }

    /// The text that the user selected in view V; none with nothing selected. Several cursors give one part each, in the
    /// order of the text, with a new line between two. Nothing changes. A selection of more than
    /// [`crate::Rules::copy_most`] bytes is refused, and its text is not made: the frame thread makes the text, and the
    /// clipboard takes its bytes at once.
    pub fn selected(&mut self, v: Obj<ViewModel>) -> villa::Result<Option<Taken>> {
        let most = self.shared.rules.copy_most;
        let read = self.on_text(v, |t| {
            let mut parts: Vec<Range<usize>> = t.sels.iter().map(Sel::range).collect();
            parts.sort_by_key(|r| (r.start, r.end));
            let size = |r: &Range<usize>| t.buf.char_to_byte(r.end) - t.buf.char_to_byte(r.start);
            let size: usize = parts.iter().map(size).sum();
            if size > most {
                return Err(size);
            }
            let line = parts.first().map_or(0, |r| t.buf.line_of_char(r.start));
            Ok((size > 0).then(|| {
                let parts = parts.into_iter().map(|r| t.buf.slice(r)).collect();
                Taken::of(parts, line)
            }))
        });
        let Some(read) = read else {
            return Ok(None);
        };
        read.map_err(|size| {
            villa::Error::refused(format!(
                "The selection is {} MiB. A copy takes at most {} MiB (editor.copy-limit).",
                size.div_ceil(1 << 20),
                most >> 20
            ))
        })
    }

    /// The [`Documents::selected`] text of view V, for the clipboard. The mark ends.
    pub fn copy_selection(&mut self, v: Obj<ViewModel>) -> villa::Result<Option<Taken>> {
        let Some(taken) = self.selected(v)? else {
            return Ok(None);
        };
        if let Some(p) = self.text.panes.get_mut(&v.key()) {
            p.mark = false;
        }
        self.on_clipboard(&taken);
        Ok(Some(taken))
    }

    /// The clipboard gets TAKEN: a paste of the same text at as many cursors gives one part to each.
    pub fn on_clipboard(&mut self, taken: &Taken) {
        self.text.copied = taken.parts().is_some().then(|| taken.clone());
    }

    /// The view block that takes the focus at AT in window WINDOW, when it is a view's.
    pub(super) fn view_under(
        &self,
        window: u64,
        at: (Lp, Lp),
    ) -> Option<(BlockId, Obj<ViewModel>)> {
        let hit = self.hit(window, at)?;
        let block = hit.blocks.iter().copied().find(|b| self.focusable(*b))?;
        Some((block, self.view_at_block(block)?))
    }

    /// The CLICKS-th press of the primary button at AT on the text of a view of window WINDOW: the view has the focus,
    /// and PRESS says what the cursors do; a second press selects the word, a third the line. None when AT is on no view's
    /// text. A press that would add a cursor over the limit changes nothing.
    pub fn press_text(
        &mut self,
        e: &mut Engine,
        window: u64,
        at: (Lp, Lp),
        (clicks, press): (u32, Press),
    ) -> Option<(Obj<ViewModel>, Result<Grip, TooMany>)> {
        let (block, v) = self.view_under(window, at)?;
        // a press ends a composition, in whichever view it is
        for p in self.text.panes.values_mut() {
            p.preedit = None;
        }
        self.inp.wanted.remove(&window);
        self.choose_block(window, block);
        self.end_target(v);
        self.let_go(v);
        let unit = match (press, clicks) {
            (Press::Extend | Press::Columns, _) | (_, 0 | 1) => Unit::Char,
            (_, 2) => Unit::Word,
            _ => Unit::Line,
        };
        // the map may be older than the text: the walk catches it up before the pointer is read
        self.on_text(v, |_| ())?;
        let point = self.view_point(v, at)?;
        let (from, to, mut now) = self.on_text(v, |t| {
            let (from, to) = t.unit_at(t.map.to_buffer(t.buf, point), unit);
            (from, to, t.sels.clone())
        })?;
        let new = Sel {
            anchor: from,
            head: to,
        };
        let mut grip = Grip {
            unit,
            from,
            to,
            corner: None,
            took: false,
        };
        let on = now.iter().position(|s| {
            let r = s.range();
            r.start <= to && to <= r.end
        });
        let mut others = Vec::new();
        let sels = match press {
            Press::One => vec![new],
            Press::Columns => {
                grip.corner = Some(point);
                vec![new]
            }
            Press::Extend => {
                let anchor = now[0].anchor;
                (grip.from, grip.to) = (anchor, anchor);
                vec![Sel { anchor, head: to }]
            }
            Press::Add => {
                if let Some(on) = on.filter(|_| unit == Unit::Char && now.len() > 1) {
                    now.remove(on);
                    grip.took = true;
                    now
                } else {
                    others.clone_from(&now);
                    let all: Vec<Sel> = std::iter::once(new).chain(now).collect();
                    if skjal::join(&all).len() > self.shared.rules.cursors_most {
                        return Some((v, Err(TooMany::places(all.len()))));
                    }
                    all
                }
            }
        };
        self.put(e, v, &sels, true);
        let version = self.text_version(v);
        // the press is on text that shows, so the view stays: also on the row that stands partly above it
        let head = self.main_head(v);
        if let Some(p) = self.text.panes.get_mut(&v.key()) {
            p.under.head = head;
            p.many.others = (version, others);
        }
        Some((v, Ok(grip)))
    }

    /// A press of the secondary button at AT in window WINDOW, on the text or the line numbers of a view: the view has the
    /// focus. In a selection nothing else changes, with several cursors too; beside it the user has one cursor there. A
    /// press on the line numbers moves no cursor. None when AT is on no view, or on its scroll bar.
    pub fn press_for_menu(
        &mut self,
        e: &mut Engine,
        window: u64,
        at: (Lp, Lp),
    ) -> Option<(Obj<ViewModel>, Pointed)> {
        let (block, v) = self.view_under(window, at)?;
        // the map may be older than the text: the walk catches it up before the pointer is read
        let seen = self.on_text(v, |t| t.seen)?;
        if seen.bar_x.is_some_and(|x| at.0.0 >= x) || seen.on_across(at.1.0) {
            return None;
        }
        let point = self.view_point(v, at)?;
        let (char, line, inside) = self.on_text(v, |t| {
            let char = t.map.to_buffer(t.buf, point);
            let inside = t.sels.iter().any(|s| {
                let r = s.range();
                r.start < r.end && r.start <= char && char <= r.end
            });
            (char, t.buf.line_of_char(char), inside)
        })?;
        // a press ends a composition, in whichever view it is
        for p in self.text.panes.values_mut() {
            p.preedit = None;
        }
        self.inp.wanted.remove(&window);
        self.choose_block(window, block);
        if at.0.0 < seen.x {
            return Some((v, Pointed::Line(line)));
        }
        if !inside {
            self.end_target(v);
            self.let_go(v);
            self.put(e, v, &[Sel::caret(char)], true);
        }
        Some((v, Pointed::Text))
    }

    /// The pointer that holds GRIP is at AT: the selection goes to the character under it, inside what view V shows, and
    /// the ones that the press left stay; a drag of columns selects in each row. Whether a selection changed.
    pub fn drag_text(
        &mut self,
        e: &mut Engine,
        v: Obj<ViewModel>,
        grip: Grip,
        at: (Lp, Lp),
    ) -> Result<bool, TooMany> {
        if grip.took {
            return Ok(false);
        }
        let Some(seen) = self.on_text(v, |t| t.seen) else {
            return Ok(false);
        };
        let low = seen.y + (seen.rows as f32 * seen.line_h - 1.0).max(0.0);
        let inside = (
            Lp(at.0.0.clamp(seen.x, seen.x + seen.width)),
            Lp(at.1.0.clamp(seen.y, low)),
        );
        let Some(point) = self.view_point(v, inside) else {
            return Ok(false);
        };
        let version = self.text_version(v);
        let kept = self
            .text
            .panes
            .get(&v.key())
            .map(|p| &p.many.others)
            .filter(|o| o.0 == version)
            .map(|o| o.1.clone());
        let Some((sels, now)) = self.on_text(v, |t| {
            let sels = if let Some(corner) = grip.corner {
                let sels = t.columns(corner, point);
                if sels.is_empty() {
                    vec![Sel::caret(grip.from)]
                } else {
                    sels
                }
            } else {
                let (from, to) = t.unit_at(t.map.to_buffer(t.buf, point), grip.unit);
                let new = if from >= grip.from {
                    Sel {
                        anchor: grip.from,
                        head: to.max(grip.to),
                    }
                } else {
                    Sel {
                        anchor: grip.to,
                        head: from,
                    }
                };
                // another writer changed the text since the press: the places are the ones of now
                let others = kept.unwrap_or_else(|| t.sels[1..].to_vec());
                std::iter::once(new).chain(others).collect()
            };
            let sels: Vec<Sel> = skjal::join(&sels).into_iter().map(|j| j.1).collect();
            (sels, t.sels.clone())
        }) else {
            return Ok(false);
        };
        if sels.len() > self.shared.rules.cursors_most {
            return Err(TooMany::places(sels.len()));
        }
        if sels == now {
            return Ok(false);
        }
        self.put(e, v, &sels, false);
        Ok(true)
    }

    /// One step of a drag whose pointer at AT is beyond view V: the view moves one line (and, at a side, one column) and
    /// the selection goes on. Whether anything moved: at an end of the text nothing does.
    pub fn scroll_beyond(
        &mut self,
        e: &mut Engine,
        v: Obj<ViewModel>,
        grip: Grip,
        at: (Lp, Lp),
    ) -> Result<bool, TooMany> {
        if grip.took {
            return Ok(false);
        }
        let Some((n, seen, top, left)) = self
            .text
            .panes
            .get(&v.key())
            .map(|p| p.n)
            .and_then(|n| self.on_text(v, |t| (n, t.seen, t.top_row(), t.left)))
        else {
            return Ok(false);
        };
        let top = i64::try_from(top).unwrap_or(i64::MAX);
        let mut moved = false;
        if at.1.0 < seen.y {
            moved = self.scroll_to_row(v, top - 1);
        } else if at.1.0 > seen.y + seen.height {
            moved = self.scroll_to_row(v, top.saturating_add(1));
        }
        if at.0.0 < seen.x && left > 0 {
            moved |= self.text.store.scroll_left(n, left - 1);
        }
        let selected = self.drag_text(e, v, grip, at)?;
        // past the right edge the view follows the selection, as far as its line goes
        let across = at.0.0 > seen.x + seen.width && self.show_cursor(v);
        Ok(moved || selected || across)
    }
}
