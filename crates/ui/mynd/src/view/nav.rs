//! Where a view is and where its cursor is: the scroll of a view (by lines, pages, ends and the wheel), the place of a
//! line, the cursor a click puts at a character, and the scroll bar's jump. All of it reads what the last frame drew of
//! the view ([`super::Seen`]), so a view that was never drawn does not scroll.

use kvardi::Lp;
use skjal::{Scroll, Sel};
use skuggsja::DisplayPoint;
use tafl::{Engine, Key, Obj};

use crate::block::{BlockId, Kind};
use crate::host::Documents;

use super::{Seen, Source, ViewModel};

/// How far a view scrolls.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum ScrollBy {
    /// Lines; negative goes up.
    Lines(i64),
    /// Views of lines; a page keeps one line of the page before.
    Pages(i64),
    Top,
    Bottom,
}

impl Documents {
    /// The view block B's view.
    pub(crate) fn view_at_block(&self, b: BlockId) -> Option<Obj<ViewModel>> {
        let key = match &self.tree.get(b)?.kind {
            Kind::View(v) => match v.src {
                Source::View(o) => o.key(),
                Source::Excerpts(_) => return None,
            },
            _ => return None,
        };
        self.text.panes.get(&key).map(|p| p.obj)
    }

    /// The view that has the focus of window WINDOW.
    pub fn focused_view(&self, window: u64) -> Option<Obj<ViewModel>> {
        self.view_at_block(self.focused(window)?)
    }

    fn seen(&self, key: Key) -> Option<(u64, Seen)> {
        let p = self.text.panes.get(&key)?;
        Some((p.n, p.seen?))
    }

    /// The line at the top of view V.
    pub fn top_line(&self, v: Obj<ViewModel>) -> Option<usize> {
        let n = self.text.panes.get(&v.key())?.n;
        self.text
            .store
            .state()
            .view(n)
            .ok()
            .map(|x| x.scroll.top_line)
    }

    /// Put line LINE at the top of view V, as far as the text allows; whether the view moved.
    fn scroll_top(&mut self, v: Obj<ViewModel>, line: i64) -> bool {
        let Some((n, seen)) = self.seen(v.key()) else {
            return false;
        };
        let last = seen.total.saturating_sub(seen.rows);
        let line = usize::try_from(line.max(0)).unwrap_or(0);
        let line = line.min(usize::try_from(last).unwrap_or(usize::MAX));
        self.text.store.scroll(n, line)
    }

    /// Scroll view V by BY; whether it moved.
    pub fn scroll_view(&mut self, v: Obj<ViewModel>, by: ScrollBy) -> bool {
        let Some((_, seen)) = self.seen(v.key()) else {
            return false;
        };
        let Some(top) = self.top_line(v) else {
            return false;
        };
        let top = i64::try_from(top).unwrap_or(i64::MAX);
        let page = i64::try_from(seen.rows.saturating_sub(1).max(1)).unwrap_or(1);
        let to = match by {
            ScrollBy::Lines(n) => top.saturating_add(n),
            ScrollBy::Pages(n) => top.saturating_add(n.saturating_mul(page)),
            ScrollBy::Top => 0,
            ScrollBy::Bottom => i64::MAX,
        };
        self.scroll_top(v, to)
    }

    /// The wheel over view V: PX logical px, or LINES rows; whether it moved. A touchpad's part of a line is kept for
    /// the next step.
    pub(crate) fn wheel_view(&mut self, v: Obj<ViewModel>, px: f32, lines: f32) -> bool {
        let Some(p) = self.text.panes.get_mut(&v.key()) else {
            return false;
        };
        let Some(seen) = p.seen else {
            return false;
        };
        let all = p.wheel_rest + lines + px / seen.line_h.max(1.0);
        let whole = all.trunc();
        p.wheel_rest = all - whole;
        whole != 0.0 && self.scroll_view(v, ScrollBy::Lines(whole as i64))
    }

    /// The user's cursor in view V: its line and column, from 0.
    pub fn view_cursor(&self, v: Obj<ViewModel>) -> Option<(usize, usize)> {
        let n = self.text.panes.get(&v.key())?.n;
        let st = self.text.store.state();
        let view = st.view(n).ok()?;
        let buf = st.docs.get(view.doc).ok()?.buffer();
        let head = view.cursors.get(st.me, buf).ok()?.first()?.head;
        let line = buf.line_of_char(head);
        let start = buf.line_chars(line)?.start;
        Some((line, head.saturating_sub(start)))
    }

    /// Put the user's cursor of view V at char AT, and nothing else.
    fn put_cursor(&mut self, e: &mut Engine, v: Obj<ViewModel>, at: usize) {
        let me = self.user_writer();
        let sel = Sel {
            anchor: at,
            head: at,
        };
        if let Err(err) = self.set_cursors(e, v, me, &[sel]) {
            tracing::warn!("the cursor was not moved: {err}");
        }
    }

    /// The user's cursor of view V goes to line LINE and column COL (from 0; past the end is the end), and the line
    /// comes into the middle of the view when it is not in it.
    pub fn goto_line(&mut self, e: &mut Engine, v: Obj<ViewModel>, line: usize, col: usize) {
        let Some(at) = self.view_line_char(v, line, col) else {
            return;
        };
        self.put_cursor(e, v, at.0);
        let Some((_, seen)) = self.seen(v.key()) else {
            return;
        };
        let top = self.top_line(v).unwrap_or(0) as u64;
        let line = at.1 as u64;
        if line < top || line >= top + seen.rows {
            self.scroll_top(
                v,
                i64::try_from(line.saturating_sub(seen.rows / 2)).unwrap_or(0),
            );
        }
    }

    /// The char of line LINE and column COL of view V's text, and the line it really is.
    fn view_line_char(&self, v: Obj<ViewModel>, line: usize, col: usize) -> Option<(usize, usize)> {
        let p = self.text.panes.get(&v.key())?;
        let st = self.text.store.state();
        let view = st.view(p.n).ok()?;
        let buf = st.docs.get(view.doc).ok()?.buffer();
        // the empty place after a last newline is not a line that is drawn
        let lines = p.seen.map_or_else(
            || buf.lines(),
            |s| usize::try_from(s.total).unwrap_or(usize::MAX),
        );
        let line = line.min(lines.saturating_sub(1));
        let range = buf.line_chars(line)?;
        Some((range.start + col.min(range.len()), line))
    }

    /// The char of view V's text at AT (window logical px): the nearest place between two characters.
    pub fn view_char_at(&self, v: Obj<ViewModel>, at: (Lp, Lp)) -> Option<usize> {
        let p = self.text.panes.get(&v.key())?;
        let (seen, map) = (p.seen?, p.map.as_ref()?);
        let st = self.text.store.state();
        let view = st.view(p.n).ok()?;
        let buf = st.docs.get(view.doc).ok()?.buffer();
        let row = ((at.1.0 - seen.y) / seen.line_h.max(1.0)).floor().max(0.0) as u64;
        let row = (map.row_of_line(view.scroll.top_line) + row).min(map.display_lines().max(1) - 1);
        let col = ((at.0.0 - seen.x) / seen.cell.max(1.0)).round().max(0.0) as u32;
        Some(map.to_buffer(buf, DisplayPoint { row, col }))
    }

    /// A primary press at AT on view block B: on its scroll bar the view jumps there, else the cursor goes to the
    /// character under the pointer. Whether B is a view.
    pub(crate) fn view_click(&mut self, e: &mut Engine, b: BlockId, at: (Lp, Lp)) -> bool {
        let Some(v) = self.view_at_block(b) else {
            return false;
        };
        let Some((_, seen)) = self.seen(v.key()) else {
            return false;
        };
        if seen.bar_x.is_some_and(|x| at.0.0 >= x) {
            // the thumb's middle goes where the pointer is
            let height = seen.rows as f32 * seen.line_h;
            let part = ((at.1.0 - seen.y) / height.max(1.0)).clamp(0.0, 1.0);
            let line = (part * seen.total as f32 - seen.rows as f32 / 2.0).round();
            self.scroll_top(v, line as i64);
        } else if let Some(c) = self.view_char_at(v, at) {
            self.put_cursor(e, v, c);
        }
        true
    }
}

impl crate::DocStore {
    /// Line LINE is at the top of view N; whether that changed.
    pub(crate) fn scroll(&self, n: u64, line: usize) -> bool {
        self.update(|s| {
            s.views.get_mut(&n).is_some_and(|v| {
                let moved = v.scroll.top_line != line;
                v.scroll = Scroll {
                    top_line: line,
                    left_col: v.scroll.left_col,
                };
                moved
            })
        })
    }
}
