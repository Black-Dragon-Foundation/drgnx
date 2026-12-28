//! The cursor and the selection of a view: the moves of the keys, the press and the drag of the pointer, and the view
//! that follows the cursor. A view's selection is the store's ([`super::ViewModel`] shows that it changed); the pane
//! keeps only the column that Up and Down want and the mark. A grapheme is one step, a move never goes past the last
//! line that is drawn, and a line's end is before its `\r`.

use std::ops::Range;

use kvardi::Lp;
use skjal::Sel;
use skuggsja::{DisplayMap, DisplayPoint};
use tafl::{Engine, Obj};
use unicode_segmentation::UnicodeSegmentation;

use super::{Seen, ViewModel, rows::sync_map};
use crate::block::BlockId;
use crate::host::Documents;

/// How many characters are read at a time to find the end of a word.
const CHUNK: usize = 256;

/// How many characters one grapheme is looked for in.
const CLUSTER: usize = 128;

/// The most bytes of text that one copy takes, and a larger selection is refused with its size. The frame thread makes
/// the text, and the clipboard takes its bytes at once, once for each name it offers them under: it cannot ask for
/// them when a paste comes.
const COPY_MAX: usize = 8 << 20;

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
}

/// What a drag selects by.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Unit {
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
}

/// The lines of a text, as a move and an edit walk over them.
pub(super) struct Body<'a> {
    pub buf: &'a vefr::Buffer,
    /// The lines that are drawn ([`super::drawn_lines`]).
    lines: usize,
}

/// A view's text as a move reads it.
struct Text<'a> {
    body: Body<'a>,
    map: &'a DisplayMap,
    sel: Sel,
    seen: Seen,
    top: usize,
    left: usize,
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
    fn line_of(&self, c: usize) -> usize {
        self.buf
            .line_of_char(c.min(self.buf.len_chars()))
            .min(self.lines - 1)
    }

    fn range(&self, line: usize) -> Range<usize> {
        self.buf.line_chars(line).unwrap_or(0..0)
    }

    fn end_of(&self, line: usize) -> usize {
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
    /// The place N rows from HEAD (up when UP) in the column COL.
    fn vertical(&self, head: usize, up: bool, n: u64, col: u32) -> usize {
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

    fn selected(&self) -> Option<Range<usize>> {
        let (a, h) = (self.sel.anchor, self.sel.head);
        (a != h).then(|| a.min(h)..a.max(h))
    }
}

/// The class of a character for a move by words: a blank, a letter of a word, or another sign.
fn class(c: char) -> u8 {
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
    fn on_text<R>(&mut self, v: Obj<ViewModel>, f: impl FnOnce(&Text<'_>) -> R) -> Option<R> {
        let me = self.user_writer();
        let store = self.text.store.clone();
        let st = store.state();
        let p = self.text.panes.get_mut(&v.key())?;
        let view = st.view(p.n).ok()?;
        let doc = st.docs.get(view.doc).ok()?;
        let body = Body::of(doc);
        let buf = body.buf;
        let (seen, cfg) = (p.seen?, p.cfg?);
        let sel = view
            .cursors
            .get(me, buf)
            .ok()?
            .first()
            .copied()
            .unwrap_or(Sel { anchor: 0, head: 0 });
        sync_map(p, buf, view, cfg, Some(sel.head)).ok()?;
        Some(f(&Text {
            body,
            map: p.map.as_ref()?,
            sel,
            seen,
            top: view.scroll.top_line,
            left: view.scroll.left_col,
        }))
    }

    /// The user's one selection in view V goes from ANCHOR to HEAD.
    fn set_selection(&mut self, e: &mut Engine, v: Obj<ViewModel>, anchor: usize, head: usize) {
        let me = self.user_writer();
        if let Err(err) = self.set_cursors(e, v, me, &[Sel { anchor, head }]) {
            tracing::warn!("the selection was not set: {err}");
        }
    }

    /// The user's cursor of view V moves by MOTION, with its selection when EXTEND (or the mark) says so, and the view
    /// follows it. Whether V is a view that was drawn.
    pub fn move_cursor(
        &mut self,
        e: &mut Engine,
        v: Obj<ViewModel>,
        motion: Motion,
        extend: bool,
    ) -> bool {
        self.end_target(v);
        let Some((goal, mark)) = self.text.panes.get(&v.key()).map(|p| (p.goal, p.mark)) else {
            return false;
        };
        let extend = extend || mark;
        let Some((anchor, head, goal)) = self.on_text(v, |t| {
            let head = t.sel.head;
            let page = t.seen.rows.saturating_sub(1).max(1);
            let col = goal.unwrap_or_else(|| t.map.to_display(t.buf, head).col);
            let mut wanted = None;
            let selected = t.selected().filter(|_| !extend);
            let to = match motion {
                // a selection that is let go ends at its side
                Motion::Left => selected.map_or_else(|| t.left(head), |s| s.start),
                Motion::Right => selected.map_or_else(|| t.right(head), |s| s.end),
                Motion::WordLeft => t.word_left(head),
                Motion::WordRight => t.word_right(head),
                Motion::LineStart => t.range(t.line_of(head)).start,
                Motion::LineEnd => t.end_of(t.line_of(head)),
                Motion::DocStart => 0,
                Motion::DocEnd => t.end(),
                Motion::Up | Motion::Down | Motion::PageUp | Motion::PageDown => {
                    wanted = Some(col);
                    let up = matches!(motion, Motion::Up | Motion::PageUp);
                    let n = match motion {
                        Motion::PageUp | Motion::PageDown => page,
                        _ => 1,
                    };
                    t.vertical(head, up, n, col)
                }
            };
            (if extend { t.sel.anchor } else { to }, to, wanted)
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
        self.set_selection(e, v, anchor, head);
        if let Some(p) = self.text.panes.get_mut(&v.key()) {
            p.goal = goal;
        }
        self.show_cursor(v);
        true
    }

    /// The view V moves as little as it must to show the user's cursor; whether it moved. The move to the side is told
    /// to the next frame too ([`super::Pane::reveal`]): the frame has the cursor's row shaped, so it sets the edge right
    /// for a row that the last frame did not draw.
    pub(super) fn show_cursor(&mut self, v: Obj<ViewModel>) -> bool {
        let Some((n, line, at, top, left, seen)) =
            self.text.panes.get(&v.key()).map(|p| p.n).and_then(|n| {
                self.on_text(v, |t| {
                    let line = t.line_of(t.sel.head);
                    let at = t.map.to_display(t.buf, t.sel.head);
                    (n, line, at, t.top, t.left, t.seen)
                })
            })
        else {
            return false;
        };
        let rows = usize::try_from(seen.rows).unwrap_or(usize::MAX).max(1);
        let to = if line < top {
            line
        } else if line >= top.saturating_add(rows) {
            line + 1 - rows
        } else {
            top
        };
        let Some(p) = self.text.panes.get_mut(&v.key()) else {
            return false;
        };
        let was = *p.reveal.get_or_insert(left);
        let side = p.rows.row(at.row).side(
            at.col,
            u32::try_from(was).unwrap_or(u32::MAX),
            (seen.width * p.rows.eff).round() as i32,
            p.rows.caret(),
        );
        let down = to != top && self.scroll_top(v, i64::try_from(to).unwrap_or(i64::MAX));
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
        self.set_selection(e, v, 0, end);
        true
    }

    /// The mark is at the cursor of view V: the moves select from there, until a copy or a press.
    pub fn set_mark(&mut self, e: &mut Engine, v: Obj<ViewModel>) -> bool {
        let Some(head) = self.on_text(v, |t| t.sel.head) else {
            return false;
        };
        self.set_selection(e, v, head, head);
        if let Some(p) = self.text.panes.get_mut(&v.key()) {
            p.mark = true;
        }
        true
    }

    /// View V has no mark and no wanted column.
    pub(super) fn let_go(&mut self, v: Obj<ViewModel>) {
        if let Some(p) = self.text.panes.get_mut(&v.key()) {
            p.mark = false;
            p.goal = None;
        }
    }

    /// The text that the user selected in view V, for the clipboard; none with nothing selected. The mark ends. A
    /// selection of more than [`COPY_MAX`] bytes is refused, and its text is not made.
    pub fn copy_selection(&mut self, v: Obj<ViewModel>) -> villa::Result<Option<String>> {
        let read = self.on_text(v, |t| {
            t.selected().map(|r| {
                let size = t.buf.char_to_byte(r.end) - t.buf.char_to_byte(r.start);
                if size > COPY_MAX {
                    Err(size)
                } else {
                    Ok(t.buf.slice(r))
                }
            })
        });
        let Some(read) = read.flatten() else {
            return Ok(None);
        };
        let text = read.map_err(|size| {
            villa::Error::refused(format!(
                "The selection is {} MiB. A copy takes at most {} MiB.",
                size.div_ceil(1 << 20),
                COPY_MAX >> 20
            ))
        })?;
        if let Some(p) = self.text.panes.get_mut(&v.key()) {
            p.mark = false;
        }
        Ok(Some(text))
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
    /// and the cursor goes there; a second press selects the word, a third the line. None when AT is on no view's text.
    pub fn press_text(
        &mut self,
        e: &mut Engine,
        window: u64,
        at: (Lp, Lp),
        clicks: u32,
    ) -> Option<(Obj<ViewModel>, Grip)> {
        let (block, v) = self.view_under(window, at)?;
        self.inp.wanted.remove(&window);
        self.choose_block(window, block);
        self.end_target(v);
        self.let_go(v);
        let unit = match clicks {
            0 | 1 => Unit::Char,
            2 => Unit::Word,
            _ => Unit::Line,
        };
        // the map may be older than the text: the walk catches it up before the pointer is read
        self.on_text(v, |_| ())?;
        let c = self.view_char_at(v, at)?;
        let (from, to) = self.on_text(v, |t| t.unit_at(c, unit))?;
        self.set_selection(e, v, from, to);
        Some((v, Grip { unit, from, to }))
    }

    /// The pointer that holds ANCHOR is at AT: the selection goes to the character under it, inside what view V shows.
    /// Whether the selection changed.
    pub fn drag_text(
        &mut self,
        e: &mut Engine,
        v: Obj<ViewModel>,
        anchor: Grip,
        at: (Lp, Lp),
    ) -> bool {
        let Some(seen) = self.on_text(v, |t| t.seen) else {
            return false;
        };
        let low = seen.y + (seen.rows as f32 * seen.line_h - 1.0).max(0.0);
        let inside = (
            Lp(at.0.0.clamp(seen.x, seen.x + seen.width)),
            Lp(at.1.0.clamp(seen.y, low)),
        );
        let Some(c) = self.view_char_at(v, inside) else {
            return false;
        };
        let Some((from, to, old)) = self.on_text(v, |t| {
            let (from, to) = t.unit_at(c.min(t.buf.len_chars()), anchor.unit);
            (from, to, t.sel)
        }) else {
            return false;
        };
        let (a, head) = if from >= anchor.from {
            (anchor.from, to.max(anchor.to))
        } else {
            (anchor.to, from)
        };
        if old.anchor == a && old.head == head {
            return false;
        }
        self.set_selection(e, v, a, head);
        true
    }

    /// One step of a drag whose pointer at AT is beyond view V: the view moves one line (and, at a side, one column) and
    /// the selection goes on. Whether anything moved: at an end of the text nothing does.
    pub fn scroll_beyond(
        &mut self,
        e: &mut Engine,
        v: Obj<ViewModel>,
        anchor: Grip,
        at: (Lp, Lp),
    ) -> bool {
        let Some((n, seen, top, left)) = self
            .text
            .panes
            .get(&v.key())
            .map(|p| p.n)
            .and_then(|n| self.on_text(v, |t| (n, t.seen, t.top, t.left)))
        else {
            return false;
        };
        let top = i64::try_from(top).unwrap_or(i64::MAX);
        let mut moved = false;
        if at.1.0 < seen.y {
            moved = self.scroll_top(v, top - 1);
        } else if at.1.0 > seen.y + seen.height {
            moved = self.scroll_top(v, top.saturating_add(1));
        }
        if at.0.0 < seen.x && left > 0 {
            moved |= self.text.store.scroll_left(n, left - 1);
        }
        let selected = self.drag_text(e, v, anchor, at);
        // past the right edge the view follows the selection, as far as its line goes
        let across = at.0.0 > seen.x + seen.width && self.show_cursor(v);
        moved || selected || across
    }
}
