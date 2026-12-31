//! Where a view is and where its cursor is: the scroll of a view (by lines, pages, ends and the wheel), the place of a
//! line, the cursor a click puts at a character, and the scroll bar's jump. All of it reads what the last frame drew of
//! the view ([`super::Seen`]), so a view that was never drawn does not scroll.

use kvardi::Lp;
use skjal::{Scroll, Sel};
use skuggsja::DisplayPoint;
use tafl::{Engine, Key, Obj};

use crate::block::{BlockId, Kind};
use crate::host::Documents;
use crate::layout::LpRect;

use super::{Seen, Source, Start, Under, ViewModel};

/// How many lines above and below the old place are looked at to find a line again: the UI thread looks.
const NEAR: usize = 500;

/// How many characters of a line are compared.
const PREFIX: usize = 200;

/// How many lines from the top one are kept to find the place again.
const KEPT: usize = 3;

fn line_text(buf: &vefr::Buffer, line: usize) -> Option<String> {
    let r = buf.line_chars(line)?;
    Some(buf.slice(r.start..r.start + r.len().min(PREFIX)))
}

/// What a view's last good draw stood on: the line at its top with the ones under it, and its cursor.
#[derive(Clone, Debug)]
pub(crate) struct Kept {
    pub top: usize,
    pub lines: Vec<String>,
    pub cursor: Option<(usize, usize)>,
}

/// The lines from TOP of BUF, when its text can be read: not of an empty text, and not of a file that was changed
/// under its mapping.
pub(super) fn lines_from(buf: &vefr::Buffer, top: usize) -> Option<Vec<String>> {
    if buf.len_bytes() == 0 {
        return None;
    }
    let lines: Vec<String> = (top..top + KEPT).map_while(|l| line_text(buf, l)).collect();
    (!lines.is_empty() && buf.rope().check().is_ok()).then_some(lines)
}

/// The line of BUF where the lines BLOCK stand, the nearest to line AT; else AT. None when BUF has no line AT and
/// BLOCK is not in it: a text that is being written is shorter for a moment.
fn find_again(buf: &vefr::Buffer, block: &[String], at: usize) -> Option<usize> {
    if buf.len_bytes() == 0 {
        return None;
    }
    let last = buf.lines().saturating_sub(1);
    let there = (at <= last).then_some(at);
    let at = at.min(last);
    let stands = |from: usize| {
        block
            .iter()
            .enumerate()
            .all(|(i, l)| line_text(buf, from + i).as_ref() == Some(l))
    };
    (0..=NEAR)
        .flat_map(|d| [at.checked_sub(d), at.checked_add(d).filter(|n| *n <= last)])
        .flatten()
        .find(|n| !block.is_empty() && stands(*n))
        .or(there)
}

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
    /// The text of the document D changed outside the editor: it is D now. Each of its views keeps the line at its
    /// top, found again in the new text also when lines above it changed, and its cursor's line and column.
    /// The text before is given back ([`Documents::close_text`]).
    pub fn reload_text(&mut self, e: &mut Engine, d: skjal::Document) -> Option<skjal::Document> {
        let doc = d.id;
        // the text before can be a part of the file, from a later line on
        let from = self.text_doc(doc, |d| d.begins().line).unwrap_or(0);
        let panes: Vec<(Obj<ViewModel>, u64)> = {
            let st = self.text.store.state();
            self.text
                .panes
                .values()
                .filter(|p| st.view(p.n).is_ok_and(|v| v.doc == doc))
                .map(|p| (p.obj, p.n))
                .collect()
        };
        let kept: Vec<_> = panes
            .into_iter()
            .filter_map(|(v, n)| {
                let top = self.top_line(v)?;
                // what the last good draw stood on, when the view has not moved since
                let last = self.text.panes.get(&v.key())?.kept.clone();
                if let Some(k) = last.filter(|k| k.top == top) {
                    return Some((v, n, top, k.lines, k.cursor));
                }
                let cursor = self
                    .view_cursor(v)
                    .map(|(line, col)| (line.saturating_sub(from), col));
                let st = self.text.store.state();
                let buf = st.docs.get(doc).ok()?.buffer();
                Some((v, n, top, lines_from(buf, top).unwrap_or_default(), cursor))
            })
            .collect();
        // where a view waits to go: it goes there after the views are on this text
        let starts: Vec<_> = kept
            .iter()
            .filter_map(|(v, ..)| Some((*v, self.text.panes.get_mut(&v.key())?.start.take()?)))
            .collect();
        let old = self.text.store.replace(d);
        if let Some(h) = self.text.highlights.get_mut(&doc)
            && let Ok(d) = self.text.store.state().docs.get(doc)
        {
            h.replaced(d.buffer());
        }
        for (v, n, top, block, cursor) in kept {
            let (top, cursor) = (top + from, cursor.map(|(line, col)| (line + from, col)));
            let found = {
                let st = self.text.store.state();
                st.docs.get(doc).ok().and_then(|d| {
                    let buf = d.buffer();
                    let at = cursor.and_then(|(line, col)| {
                        let range = buf.line_chars(line.min(buf.lines().saturating_sub(1)))?;
                        Some(range.start + col.min(range.len()))
                    });
                    Some((find_again(buf, &block, top)?, at))
                })
            };
            if let Some(p) = self.text.panes.get_mut(&v.key()) {
                p.map = None;
                // the selections were of the text before
                p.mark = false;
                p.goal.clear();
                p.many = super::many::Many::default();
            }
            if let Some((top, at)) = found {
                self.text.store.scroll(n, top);
                if let Some(at) = at {
                    self.put(e, v, &[Sel::caret(at)], false);
                }
            }
            e.write(tafl::Origin::Model, |w| v.update(w, |m| m.version += 1));
        }
        for (v, start) in starts {
            match start {
                Start::Jump {
                    to: Some((line, col)),
                    ..
                } => self.goto_line(e, v, line, col),
                Start::Jump { to: None, .. } => {}
                Start::Place(place) => self.start_at(e, v, &place),
            }
        }
        old
    }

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

    /// The view that takes what the user types in window WINDOW: the one that has the focus, or the one that the user's
    /// last command sent it to ([`Documents::focus_view`]) when a frame drew that view before. The next frame gives it the
    /// focus, and a key that comes sooner is not lost.
    pub fn keys_view(&self, window: u64) -> Option<Obj<ViewModel>> {
        // another part has the keys, or the one that opened over the window gets them
        if self.focused(window).is_some() || self.has_overlay(window) {
            return self.focused_view(window);
        }
        let view = self.wanted_view(window)?.get()?;
        self.seen(view.key()).map(|_| view)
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

    /// The rows of view V as they are now, and the row at its top: the scale of its scroll bar and of each scroll.
    fn rows_now(&mut self, v: Obj<ViewModel>) -> Option<(Seen, u64)> {
        self.on_text(v, |t| (t.seen, t.top_row()))
    }

    /// Put row ROW of the display at the top of view V, as far as the text allows; whether the view moved.
    pub(super) fn scroll_to_row(&mut self, v: Obj<ViewModel>, row: i64) -> bool {
        let Some(((line, part), row)) = self.on_text(v, |t| {
            let last = t.seen.total.saturating_sub(t.seen.rows);
            let row = u64::try_from(row.max(0)).unwrap_or(0).min(last);
            (t.map.line_of_row(row), row)
        }) else {
            return false;
        };
        let Some(p) = self.text.panes.get_mut(&v.key()) else {
            return false;
        };
        if let Some(was) = p.words_top() {
            p.down = row;
            return row != was;
        }
        let n = p.n;
        self.text.store.scroll_at(n, line, part)
    }

    /// Scroll view V by BY; whether it moved.
    pub fn scroll_view(&mut self, v: Obj<ViewModel>, by: ScrollBy) -> bool {
        // the user looks elsewhere now: the view must not jump away later
        self.end_target(v);
        let Some((seen, top)) = self.rows_now(v) else {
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
        self.scroll_to_row(v, to)
    }

    /// View V waits no more to go somewhere.
    pub(super) fn end_target(&mut self, v: Obj<ViewModel>) {
        if let Some(p) = self.text.panes.get_mut(&v.key()) {
            p.start = None;
        }
    }

    /// The wheel over view V: PX logical px and LINES rows more, down when positive; whether what it shows moved. The
    /// view stands at any device pixel; at the first and the last row it stands on a whole one.
    pub(crate) fn wheel_view(&mut self, v: Obj<ViewModel>, px: f32, lines: f32) -> bool {
        let Some((seen, was)) = self.rows_now(v) else {
            return false;
        };
        let held = self.text.panes.get(&v.key()).map(|p| p.under);
        let Some(held) = held else {
            return false;
        };
        let held = if held.top == was { held.px } else { 0.0 };
        let lh = seen.line_h.max(1.0);
        let all = held + lines * lh + px;
        let mut rows = (all / lh).floor();
        let mut rest = all - rows * lh;
        // a sum of floats just under a whole row is that row
        if lh - rest < 0.01 {
            rows += 1.0;
            rest = 0.0;
        }
        let last = seen.total.saturating_sub(seen.rows);
        let to = (was as i64).saturating_add(rows as i64);
        if to < 0 {
            rest = 0.0;
        }
        let to = u64::try_from(to.max(0)).unwrap_or(0);
        if to >= last {
            rest = 0.0;
        }
        let to = to.min(last);
        self.end_target(v);
        let rowed = self.scroll_to_row(v, i64::try_from(to).unwrap_or(i64::MAX));
        let head = self.main_head(v);
        let Some(p) = self.text.panes.get_mut(&v.key()) else {
            return rowed;
        };
        let dots = |px: f32| (px / seen.px).round();
        let moved = rowed || dots(rest) != dots(held);
        p.under = Under {
            px: rest,
            top: to,
            head,
        };
        moved
    }

    /// The height of a row of view V and of the view, as the last frame drew them.
    pub(crate) fn view_sizes(&self, v: Obj<ViewModel>) -> Option<(f32, f32)> {
        let (_, seen) = self.seen(v.key())?;
        Some((seen.line_h, seen.height))
    }

    /// The char of the user's main cursor in view V.
    pub(super) fn main_head(&self, v: Obj<ViewModel>) -> Option<usize> {
        let n = self.text.panes.get(&v.key())?.n;
        let st = self.text.store.state();
        let view = st.view(n).ok()?;
        let buf = st.docs.get(view.doc).ok()?.buffer();
        let own = view.cursors.get(st.me, buf).ok()?;
        own.first().map(|s| s.head)
    }

    /// The user's main cursor in view V: its line in the file and its column, from 0. While the text at the place of an
    /// earlier time is still read, that place has it.
    pub fn view_cursor(&self, v: Obj<ViewModel>) -> Option<(usize, usize)> {
        let p = self.text.panes.get(&v.key())?;
        if let Some(Start::Place(place)) = &p.start
            && let Some((_, head)) = place.selections.first()
        {
            return Some((head.line as usize, head.col as usize));
        }
        let st = self.text.store.state();
        let view = st.view(p.n).ok()?;
        let doc = st.docs.get(view.doc).ok()?;
        let buf = doc.buffer();
        let head = view.cursors.get(st.me, buf).ok()?.first()?.head;
        let line = buf.line_of_char(head);
        let start = buf.line_chars(line)?.start;
        Some((line + doc.begins().line, head.saturating_sub(start)))
    }

    /// The box of view V's text in the last frame (window logical px), and in it the row of the user's main cursor; no row
    /// while the cursor is out of the view.
    pub fn cursor_row(&mut self, v: Obj<ViewModel>) -> Option<(LpRect, Option<LpRect>)> {
        self.on_text(v, |t| {
            let seen = t.seen;
            let rect = |y: f32, h: f32| LpRect::new(Lp(seen.x), Lp(y), Lp(seen.width), Lp(h));
            let row = t.map.to_display(t.buf, t.sels[0].head).row;
            let down = row.checked_sub(t.top_row());
            let row = down.map(|down| seen.y - seen.up + down as f32 * seen.line_h);
            let ends = seen.y + seen.height;
            let shows = row.filter(|y| *y >= seen.y && y + seen.line_h <= ends + 0.5);
            (
                rect(seen.y, seen.height),
                shows.map(|y| rect(y, seen.line_h)),
            )
        })
    }

    /// The user has one cursor in view V, at char AT, and nothing else.
    fn put_cursor(&mut self, e: &mut Engine, v: Obj<ViewModel>, at: usize) {
        self.let_go(v);
        self.put(e, v, &[Sel::caret(at)], true);
    }

    /// The user's cursor of view V goes to line LINE and column COL (from 0; past the end is the end), and the line
    /// comes into the middle of the view when it is not in it. A line that a text which is still read does not have yet
    /// is kept: the cursor goes to the last line now, and to LINE when the text has it ([`Documents::reload_text`]). A view
    /// that no frame drew yet goes there with its first one.
    pub fn goto_line(&mut self, e: &mut Engine, v: Obj<ViewModel>, line: usize, col: usize) {
        self.end_target(v);
        let Some(at) = self.view_line_char(v, line, col) else {
            return;
        };
        self.put_cursor(e, v, at.0);
        let to = (at.1 + self.begins_at(v) != line && self.is_partial(v)).then_some((line, col));
        if let Some(p) = self.text.panes.get_mut(&v.key())
            && to.is_some()
        {
            p.start = Some(Start::Jump { to, line: None });
        }
        let rows = self.on_text(v, |t| (t.map.row_of_line(at.1), t.top_row(), t.seen.rows));
        let Some((row, top, rows)) = rows else {
            if let Some(p) = self.text.panes.get_mut(&v.key()) {
                let line = Some(at.1);
                p.start = Some(Start::Jump { to, line });
            }
            return;
        };
        if row < top || row >= top + rows {
            let to = row.saturating_sub(rows / 2);
            self.scroll_to_row(v, i64::try_from(to).unwrap_or(0));
        }
        // and to the side, when the column is out of it
        self.show_cursor(v);
    }

    /// View V shows LINE (from 0) at its top; the cursor stays. A view that no frame drew yet does not move.
    pub fn scroll_to_line(&mut self, v: Obj<ViewModel>, line: usize) {
        if let Some(row) = self.on_text(v, |t| t.map.row_of_line(line)) {
            self.scroll_to_row(v, i64::try_from(row).unwrap_or(0));
        }
    }

    /// The user's cursors of view V are SELS, the main one first: the line and the column (from 0) of the anchor and of the
    /// head of each. A picture and a test put them there so.
    pub fn place_cursors(
        &mut self,
        e: &mut Engine,
        v: Obj<ViewModel>,
        sels: &[[(usize, usize); 2]],
    ) {
        let at = |(line, col)| self.view_line_char(v, line, col).map(|(at, _)| at);
        let sels: Vec<Sel> = sels
            .iter()
            .filter_map(|&[anchor, head]| {
                Some(Sel {
                    anchor: at(anchor)?,
                    head: at(head)?,
                })
            })
            .collect();
        self.put_many(e, v, &sels, None);
    }

    /// The line of its file that view V's text begins with.
    fn begins_at(&self, v: Obj<ViewModel>) -> usize {
        self.view_doc(v)
            .and_then(|doc| self.text_doc(doc, |d| d.begins().line))
            .unwrap_or(0)
    }

    /// Whether view V's text is a part of a file whose whole is not there yet.
    pub(super) fn is_partial(&self, v: Obj<ViewModel>) -> bool {
        let Some(n) = self.text.panes.get(&v.key()).map(|p| p.n) else {
            return false;
        };
        let st = self.text.store.state();
        st.view(n)
            .ok()
            .and_then(|view| st.docs.get(view.doc).ok())
            .is_some_and(|d| d.buffer().rope().is_pending())
    }

    /// The char of line LINE of the file and column COL in view V's text, and the line of the text that it really is.
    fn view_line_char(&self, v: Obj<ViewModel>, line: usize, col: usize) -> Option<(usize, usize)> {
        let p = self.text.panes.get(&v.key())?;
        let st = self.text.store.state();
        let view = st.view(p.n).ok()?;
        let doc = st.docs.get(view.doc).ok()?;
        let buf = doc.buffer();
        // the empty place after a last newline is not always a line that is drawn
        let line = line
            .saturating_sub(doc.begins().line)
            .min(super::drawn_lines(doc) - 1);
        let range = buf.line_chars(line)?;
        Some((range.start + col.min(range.len()), line))
    }

    /// The char of view V's text at AT (window logical px): the nearest place between two characters.
    pub fn view_char_at(&self, v: Obj<ViewModel>, at: (Lp, Lp)) -> Option<usize> {
        let point = self.view_point(v, at)?;
        let p = self.text.panes.get(&v.key())?;
        let st = self.text.store.state();
        let buf = st.docs.get(st.view(p.n).ok()?.doc).ok()?.buffer();
        Some(p.map.as_ref()?.to_buffer(buf, point))
    }

    /// The row and the column of view V at AT (window logical px), also past the end of the row's text.
    pub(super) fn view_point(&self, v: Obj<ViewModel>, at: (Lp, Lp)) -> Option<DisplayPoint> {
        let p = self.text.panes.get(&v.key())?;
        let seen = p.seen?;
        // a preview: the rows on the screen are those of its copy
        let map = p.through.as_ref().map(|t| &t.map).or(p.map.as_ref())?;
        let st = self.text.store.state();
        let view = st.view(p.n).ok()?;
        let row = ((at.1.0 - seen.y + seen.up) / seen.line_h.max(1.0))
            .floor()
            .max(0.0) as u64;
        let top = p.words_top();
        let top = top.unwrap_or_else(|| map.top_row(&view.scroll));
        let row = (top + row).min(map.display_lines().max(1) - 1);
        // the pointer's place from where column 0 of the row is, and no further than a cursor that shows
        let edges = p.rows.row(row);
        let origin = edges.edge_of(u32::try_from(view.scroll.left_col).unwrap_or(u32::MAX));
        let width = (seen.width * p.rows.eff).round() as i32;
        let x = (((at.0.0 - seen.x) * p.rows.eff).round() as i32).clamp(0, width);
        let col = edges.col_near(
            origin.saturating_add(x),
            origin.saturating_add(width - p.rows.caret()),
        );
        let point = DisplayPoint { row, col };
        let Some(t) = &p.through else {
            return Some(point);
        };
        let buf = st.docs.get(view.doc).ok()?.buffer();
        let char = t.base_of(t.map.to_buffer(&t.buf, point));
        Some(p.map.as_ref()?.to_display(buf, char))
    }

    /// A primary press at AT on view block B: on its scroll bar the thumb comes under the pointer, else the cursor goes
    /// to the character under the pointer. Whether B is a view.
    pub(crate) fn view_click(&mut self, e: &mut Engine, b: BlockId, at: (Lp, Lp)) -> bool {
        let Some(v) = self.view_at_block(b) else {
            return false;
        };
        let Some((_, seen)) = self.seen(v.key()) else {
            return false;
        };
        self.end_target(v);
        if seen.bar_x.is_some_and(|x| at.0.0 >= x) {
            self.hold_thumb(v, at, false);
        } else if seen.on_across(at.1.0) {
            self.hold_thumb(v, at, true);
        } else if let Some(c) = self.view_char_at(v, at) {
            self.put_cursor(e, v, c);
            // the click is on text that shows, so the view stays: also on the row that stands partly above it, which a
            // key's move of the cursor shows whole
            let head = self.main_head(v);
            if let Some(p) = self.text.panes.get_mut(&v.key()) {
                p.under.head = head;
            }
        }
        true
    }

    /// A press of the primary button at AT in window WINDOW on a scroll bar of a view: the view has the focus, the
    /// thumb is held, and it comes under the pointer when the press was beside it. The view, and how its thumb is held
    /// ([`Documents::drag_thumb`]); none when AT is on no scroll bar.
    pub fn press_bar(&mut self, window: u64, at: (Lp, Lp)) -> Option<(Obj<ViewModel>, BarGrab)> {
        let (block, v) = self.view_under(window, at)?;
        let (_, seen) = self.seen(v.key())?;
        let across = !seen.bar_x.is_some_and(|x| at.0.0 >= x);
        if across && !seen.on_across(at.1.0) {
            return None;
        }
        self.inp.wanted.remove(&window);
        self.choose_block(window, block);
        self.end_target(v);
        Some((v, self.hold_thumb(v, at, across)?))
    }

    /// The bar of view V that is ACROSS, or the one at the side: its track, its thumb and where it stands.
    fn bar(&mut self, v: Obj<ViewModel>, across: bool) -> Option<Bar> {
        let (seen, top, left) = self.on_text(v, |t| (t.seen, t.top_row(), t.left))?;
        Some(if across {
            let a = seen.across?;
            Bar {
                start: seen.x,
                track: seen.width,
                thumb: a.thumb,
                at: left as u64,
                last: u64::from(a.cols.saturating_sub(a.fit)),
                px: seen.px,
            }
        } else {
            Bar {
                start: seen.y,
                track: seen.height,
                thumb: seen.thumb,
                at: top,
                last: seen.total.saturating_sub(seen.rows),
                px: seen.px,
            }
        })
    }

    /// The pointer at AT takes hold of a thumb of view V; a thumb that is not there comes, with its middle, to the
    /// pointer.
    fn hold_thumb(&mut self, v: Obj<ViewModel>, at: (Lp, Lp), across: bool) -> Option<BarGrab> {
        let bar = self.bar(v, across)?;
        let pointer = if across { at.0.0 } else { at.1.0 };
        // whether the pointer is on the thumb: where it is painted, at a whole device px
        let room = ((bar.track - bar.thumb) / bar.px).round() as i32;
        let under =
            pointer - bar.start - super::rows::thumb_offset(room, bar.at, bar.last) as f32 * bar.px;
        if under >= 0.0 && under < bar.thumb {
            // the grab: from where the thumb's start is for this row, not rounded, so that a drag to the same place
            // says the same row
            let exact =
                (bar.track - bar.thumb) * (bar.at.min(bar.last) as f32 / bar.last.max(1) as f32);
            let under = pointer - bar.start - exact;
            return Some(BarGrab { under, across });
        }
        let grab = BarGrab {
            under: bar.thumb / 2.0,
            across,
        };
        self.drag_thumb(v, grab, at);
        Some(grab)
    }

    /// A thumb of view V is held as GRAB says by a pointer at AT (window logical px); whether the view moved. The
    /// pointer may be anywhere, outside the window too: the thumb stays at its end.
    pub fn drag_thumb(&mut self, v: Obj<ViewModel>, grab: BarGrab, at: (Lp, Lp)) -> bool {
        let Some(bar) = self.bar(v, grab.across) else {
            return false;
        };
        let room = bar.track - bar.thumb;
        if room <= 0.0 {
            return false;
        }
        let pointer = if grab.across { at.0.0 } else { at.1.0 };
        let to = ((pointer - bar.start - grab.under) / room * bar.last as f32).round();
        if !grab.across {
            return self.scroll_to_row(v, to as i64);
        }
        let Some(n) = self.text.panes.get(&v.key()).map(|p| p.n) else {
            return false;
        };
        let to = (to.max(0.0) as u64).min(bar.last);
        self.text.store.scroll_left(n, to as usize)
    }

    /// A sideways wheel over view V: PX logical px and COLS columns; whether it moved.
    pub(crate) fn wheel_across(&mut self, v: Obj<ViewModel>, px: f32, cols: f32) -> bool {
        let Some(p) = self.text.panes.get_mut(&v.key()) else {
            return false;
        };
        let Some(a) = p.seen.and_then(|s| s.across) else {
            return false;
        };
        let all = p.wheel_side + cols + px / a.cell.max(1.0);
        let whole = all.trunc();
        p.wheel_side = all - whole;
        let n = p.n;
        let Some(left) = self
            .text
            .store
            .state()
            .view(n)
            .ok()
            .map(|v| v.scroll.left_col)
        else {
            return false;
        };
        // a cursor past the widest line that is known keeps the view where it is
        let most = (a.cols.saturating_sub(a.fit) as usize).max(left);
        let to = left.saturating_add_signed(whole as isize).min(most);
        self.text.store.scroll_left(n, to)
    }
}

/// How a pointer holds the thumb of a view's scroll bar.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct BarGrab {
    /// How far past the thumb's start the pointer holds it, logical px.
    under: f32,
    /// The bar is the one at the lower edge.
    across: bool,
}

/// One scroll bar of a view, as a pointer reads it: logical px, and rows or columns.
struct Bar {
    start: f32,
    track: f32,
    thumb: f32,
    at: u64,
    last: u64,
    px: f32,
}

impl crate::DocStore {
    /// Column COL is at the left edge of view N; whether that changed.
    pub(crate) fn scroll_left(&self, n: u64, col: usize) -> bool {
        self.update(|s| {
            s.views.get_mut(&n).is_some_and(|v| {
                let moved = v.scroll.left_col != col;
                v.scroll.left_col = col;
                moved
            })
        })
    }

    /// Line LINE is at the top of view N; whether that changed.
    pub(crate) fn scroll(&self, n: u64, line: usize) -> bool {
        self.scroll_at(n, line, 0)
    }

    /// Row SUB of line LINE is at the top of view N; whether that changed.
    pub(crate) fn scroll_at(&self, n: u64, line: usize, sub: usize) -> bool {
        self.update(|s| {
            s.views.get_mut(&n).is_some_and(|v| {
                let moved = (v.scroll.top_line, v.scroll.top_sub) != (line, sub);
                v.scroll = Scroll {
                    top_line: line,
                    left_col: v.scroll.left_col,
                    top_sub: sub,
                };
                moved
            })
        })
    }
}
