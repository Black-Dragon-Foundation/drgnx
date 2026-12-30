//! The small list of the clipboard (`edit.paste-older`, docs/guide/clipboard.md): a Clipboard view over the text of a window,
//! at its cursor. It is one of [`super::view::Views`], with the number [`small_of`] in the place of a tab, so its rows, its
//! search and its preview are those of the Clipboard view. A window has one at most, and what it says is gone when it closes.
//!
//! After `edit.yank-older` directly after a paste, the list is PASSIVE: it only shows which piece is in the text now. The
//! keys stay in the text, and the list goes with the next thing that the user does.

use kvardi::Lp;
use lykill::{KeyCode, KeyEvent, Named};
use mynd::kit::size;
use mynd::{LpRect, TextEv};
use smidja::TabId;

use super::act::taken_of;
use super::copies::{LastPaste, hash};
use super::marks::Goes;
use super::rows::{Filter, Row};
use super::view::{View, is_small, small_of};
use super::{page, small_page};
use crate::chrome::LayerKind;
use crate::frame::{App, Changed};

/// The small list of a window.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Small {
    /// A piece goes into the field that had the keys, as one line, and not into a text.
    pub field: bool,
    /// It shows where the user is, and does not take the keys.
    pub passive: bool,
    /// The next pastes take the piece that is chosen here.
    pub yank: bool,
}

/// The width of the list, and the number of its rows: with fewer pieces there is still room for the words that say why.
const WIDTH: f32 = 420.0;
const ROWS: (usize, usize) = (3, 8);
/// The room over the head.
pub(super) const TOP: f32 = 6.0;
/// The room between the list and the row of the cursor, and how far the list stands to the left of it.
const GAP: f32 = 4.0;
const LEFT: f32 = 6.0;
/// Where a list stands that has no text and no field: as the palette does.
const ALONE: f32 = 64.0;

const WAITS: &str = "Pasting from another program\u{2026}";

/// Whether the command ID leaves the last paste the last thing that was done, and the small list open.
fn keeps_paste(id: &str) -> bool {
    let own = [
        "edit.paste-older",
        "edit.yank-older",
        "history.pause",
        "focus.next",
        "focus.previous",
    ];
    let of = ["clipboard.", "zoom.", "menu."];
    own.contains(&id) || of.iter().any(|of| id.starts_with(of))
}

/// The row after the one that the paste LAST put in, the first one after the last.
fn after<'a>(rows: &'a [Row], last: &LastPaste) -> Option<&'a Row> {
    let with: Vec<&Row> = rows.iter().filter(|r| r.has_text()).collect();
    let by_id = with.iter().position(|r| Some(r.id) == last.row);
    let at = by_id.or_else(|| with.iter().position(|r| hash(&r.text) == last.same));
    let next = at.map_or(0, |at| (at + 1) % with.len());
    with.get(next).copied()
}

impl App {
    /// `edit.paste-older` in window OS: the small list opens; in an open one, and in the Clipboard, the next row is selected.
    pub(crate) fn paste_older(&mut self, b: &saman::Blocking, os: u64) -> villa::Result<Changed> {
        self.open_small(b, os, false)
    }

    /// `edit.yank-older` in window OS.
    pub(crate) fn yank_older(&mut self, b: &saman::Blocking, os: u64) -> villa::Result<Changed> {
        let keys = self.docs.docs().keys_view(os);
        let last = self.last_paste(os).filter(|p| keys == Some(p.view));
        let Some(last) = last.filter(|_| self.clip_at(os).is_none()) else {
            return self.open_small(b, os, true);
        };
        let id = small_of(os);
        if self.clip.open.contains_key(&id) {
            self.sync_clipboard(b);
        } else {
            let small = Small {
                field: false,
                passive: true,
                yank: true,
            };
            self.show_small(b, os, small)?;
        }
        let v = self.clip.open.get(&id);
        let Some(row) = v.and_then(|v| after(v.rows(), &last)).cloned() else {
            return Ok(Changed::Nothing);
        };
        let goes = Goes::of(row.clone());
        if self.take_back(b, last.view)? && self.put_piece(b, os, last.view, &goes, false)? {
            self.copies.chosen = Some(taken_of(&row).into());
            if let Some(v) = self.clip.open.get_mut(&id) {
                v.choose(row.id);
            }
        }
        Ok(self.all_dirty())
    }

    /// The small list of window OS opens and has the keys; YANK: the next pastes take the piece that is chosen in it.
    fn open_small(&mut self, b: &saman::Blocking, os: u64, yank: bool) -> villa::Result<Changed> {
        match self.palette.at {
            Some(at) if at == os => {
                return Err(villa::Error::refused(
                    "Close the palette first: it is over the text.",
                ));
            }
            Some(at) => {
                self.palette_close(at);
            }
            None => {}
        }
        if self.edits_piece(os) {
            // the next row would end the edit
            return Ok(Changed::Nothing);
        }
        if self.clip_at(os).is_some() {
            return self.clip_command(b, os, "clipboard.next");
        }
        // the text that has the keys now is where the piece goes in
        self.note_targets();
        let small = Small {
            field: self.docs.docs().text_focused(os),
            passive: false,
            yank,
        };
        self.show_small(b, os, small)?;
        Ok(self.all_dirty())
    }

    fn show_small(&mut self, b: &saman::Blocking, os: u64, small: Small) -> villa::Result<()> {
        self.lay_over(os, LayerKind::Small);
        self.close_small(os);
        let (id, name) = (small_of(os), format!("clipboard-small:{os}"));
        self.bind_small(os, &name, small, small_page::install);
        // the text of another program is asked for, and the row to start at is chosen when it is there
        self.copies.opened |= self.copies.theirs && !small.passive;
        self.sync_clipboard(b);
        let v = self.clip.open.get(&id);
        let rows = v.map_or(0, |v| v.rows().len() + usize::from(v.opened));
        let rect = self.small_rect(os, small.field, rows);
        let docs = &mut self.docs;
        if let Err(e) = docs.open_small(&mut self.engine, os, &name, rect, !small.passive) {
            self.unbind_clipboard(id);
            return Err(e);
        }
        // its list is there from now, not from the next frame: the next key may be for it
        self.docs.documents().sync(&mut self.engine);
        if let Some(v) = self.clip.open.get_mut(&id) {
            v.select = true;
        }
        self.keys_to_small(os);
        Ok(())
    }

    /// Where a list of ROWS rows stands in window OS: over the row of the cursor, or below the FIELD that has the keys. With
    /// no room there it stands in the lower right corner of the text.
    fn small_rect(&mut self, os: u64, field: bool, rows: usize) -> LpRect {
        let scale = self.scale_of(os);
        let px = self.windows.get(&os).map_or((1024, 768), |w| w.size);
        let lp = |px: i32| px as f32 * scale.output / scale.effective();
        let (w, h) = (lp(px.0), lp(px.1));
        let rows = rows.clamp(ROWS.0, ROWS.1) as f32;
        let high = TOP + small_page::HEAD + rows * size::TREE_ROW + TOP + small_page::FOOT;
        let rect = |x: f32, y: f32, wide: f32| {
            let x = x.clamp(0.0, (w - wide).max(0.0));
            let y = y.clamp(0.0, (h - high).max(0.0));
            LpRect::new(Lp(x), Lp(y), Lp(wide), Lp(high))
        };
        let wide = WIDTH.min(w);
        let alone = rect((w - wide) / 2.0, ALONE, wide);
        if field {
            let docs = self.docs.docs();
            let caret = docs.focused(os).and_then(|f| docs.field_caret(os, f));
            let Some(c) = caret else {
                return alone;
            };
            let lp = |px: i32| px as f32 / scale.effective();
            let (x, top, end) = (lp(c.x), lp(c.y), lp(c.y + c.h));
            let below = end + size::S2;
            let y = if below + high <= h {
                below
            } else {
                top - size::S2 - high
            };
            return rect(x - LEFT, y, wide);
        }
        let target = self.clip_target(os).filter(|t| t.shows);
        let seen = target.and_then(|t| self.docs.documents().cursor_row(t.view));
        let Some((text, row)) = seen else {
            return alone;
        };
        let wide = WIDTH.min(text.w.0).min(w);
        let over = row.map(|r| r.y.0 - GAP - high);
        if let Some(y) = over.filter(|y| *y >= text.y.0) {
            return rect(text.x.0 - LEFT, y, wide);
        }
        let (right, end) = (text.x.0 + text.w.0, text.y.0 + text.h.0);
        rect(right - size::S2 - wide, end - size::S2 - high, wide)
    }

    /// The small list of window OS closes, and the keys are where they were before it; whether there was one.
    pub(crate) fn close_small(&mut self, os: u64) -> bool {
        let id = small_of(os);
        let Some(v) = self.clip.open.get(&id) else {
            return false;
        };
        let had_keys = self.has_clip_keys(id, v);
        if had_keys {
            // nothing of the list waits for the keys any more
            self.docs.documents().clear_focus(os);
        }
        self.docs.close_small(&mut self.engine, os);
        self.unbind_clipboard(id);
        let docs = self.docs.docs();
        if had_keys && docs.focused(os).is_none() {
            let tab = self.current_tab(os);
            self.keys_to(os, tab);
        }
        true
    }

    /// The command ID comes in window OS: most of them end the small list, and nothing is directly after the last paste.
    pub(crate) fn small_for(&mut self, os: u64, id: &str) {
        if !keeps_paste(id) {
            self.copies.pasted.take_if(|p| p.os == os);
            self.close_small(os);
        }
    }

    /// Esc in window OS ends a list that only shows; whether there was one.
    pub(crate) fn end_yank(&mut self, os: u64) -> bool {
        let v = self.clip.open.get(&small_of(os));
        let passive = v.is_some_and(|v| v.small.is_some_and(|s| s.passive));
        if passive {
            self.copies.pasted = None;
            self.close_small(os);
        }
        passive
    }

    /// The lists that only show go when something was done after their paste; whether one did.
    pub(super) fn end_yanks(&mut self) -> bool {
        let passive = |v: &&View| v.small.is_some_and(|s| s.passive);
        let open = self.clip.open.values().filter(passive).map(|v| v.os);
        let open: Vec<u64> = open.collect();
        let mut some = false;
        for os in open {
            if self.last_paste(os).is_none() {
                some |= self.close_small(os);
            }
        }
        some
    }

    /// A click at AT in window OS ends the small list when it is outside of it; whether it does nothing more.
    pub(crate) fn click_ends_small(&mut self, os: u64, at: (Lp, Lp)) -> bool {
        let Some((_, r)) = self.docs.small(os) else {
            return false;
        };
        if self.end_yank(os) {
            let (x, y) = (at.0.0 - r.x.0, at.1.0 - r.y.0);
            return (0.0..r.w.0).contains(&x) && (0.0..r.h.0).contains(&y);
        }
        self.docs.docs().hit(os, at).is_none() && self.close_small(os)
    }

    /// Whether TAB, which has a Clipboard view, is a tab of the workbench.
    pub(crate) fn is_page_tab(&self, tab: u64) -> bool {
        !is_small(tab)
    }

    /// Whether an Enter now waits in the small list of window OS: the text of another program can still come before its rows.
    pub(super) fn waits_for_outside(&mut self, os: u64) -> bool {
        let looks = self.copies.looks();
        let v = self.clip.open.get_mut(&small_of(os));
        let v = v.filter(|v| v.opened && looks && v.small.is_some_and(|s| !s.passive));
        let waits = v.is_some();
        if let Some(v) = v {
            v.enter = Some(false);
            v.line = WAITS.to_owned();
        }
        waits
    }

    /// The keys of window OS are in its small list again after a click on one of its parts, and stay in its field. A question
    /// keeps them.
    pub(super) fn keys_to_small(&mut self, os: u64) {
        let id = small_of(os);
        let v = self.clip.open.get(&id);
        let has = |v: &View| {
            v.asks.is_none() && v.naming.is_none() && v.small.is_some_and(|s| !s.passive)
        };
        if !v.is_some_and(has) {
            return;
        }
        let docs = self.docs.documents();
        let at = docs.focused(os).and_then(|b| docs.tag(b));
        if docs.text_focused(os) || at.is_some_and(|t| *t == page::list(id)) {
            return;
        }
        let group = page::tag(id);
        if !docs.focus_list(os, &group) {
            docs.focus_field(os, &group);
        }
    }

    /// The key EV in the small list of window OS, when it is one of the list's own.
    pub(super) fn small_key(
        &mut self,
        b: &saman::Blocking,
        os: u64,
        ev: KeyEvent,
    ) -> Option<Changed> {
        if ev.alt || ev.sup {
            return None;
        }
        match ev.key {
            KeyCode::Named(Named::Enter) if !ev.shift && ev.ctrl => {
                let done = self.whole_view(b, os);
                Some(done.unwrap_or_else(|e| self.command_failed("clipboard.open", &e)))
            }
            KeyCode::Named(Named::Enter) if !ev.shift => {
                Some(self.run_id(b, os, "clipboard.paste", serde_json::Value::Null))
            }
            KeyCode::Named(Named::Tab) if !ev.ctrl => {
                let v = self.clip.open.get_mut(&small_of(os))?;
                let all = Filter::SMALL;
                let at = all.iter().position(|f| *f == v.filter).unwrap_or(0);
                let step = if ev.shift { all.len() - 1 } else { 1 };
                v.filter = all[(at + step) % all.len()];
                Some(self.all_dirty())
            }
            _ => None,
        }
    }

    /// The Clipboard view opens with the words, the filter and the row of the small list of window OS.
    pub(super) fn whole_view(&mut self, b: &saman::Blocking, os: u64) -> villa::Result<Changed> {
        let Some(v) = self.clip.open.get(&small_of(os)) else {
            return Ok(Changed::Nothing);
        };
        let (filter, picked, words) = (v.filter, v.picked, self.engine.peek(v.core.words));
        let done = self.open_clipboard(b, os)?;
        let tab = self.current_tab(os).map(|TabId(tab)| tab);
        if let Some(v) = tab.and_then(|tab| self.clip.open.get_mut(&tab)) {
            (v.filter, v.here) = (filter, false);
            let field = v.core.words;
            self.engine
                .write(tafl::Origin::User, |w| field.set(w, words));
            if let Some(id) = picked {
                v.choose(id);
                v.brings = true;
            }
        }
        self.sync_clipboard(b);
        if let Some(v) = tab.and_then(|tab| self.clip.open.get_mut(&tab)) {
            v.brings = false;
        }
        Ok(done)
    }

    /// The text of ROW goes into the field that had the keys of window OS before the small list, as one line.
    pub(super) fn paste_in_field(
        &mut self,
        b: &saman::Blocking,
        os: u64,
        row: &Row,
    ) -> villa::Result<Changed> {
        if !row.has_text() {
            return Ok(Changed::Nothing);
        }
        let line = row.text.trim_end_matches(['\r', '\n']).replace("\r\n", " ");
        let line = line.replace(['\r', '\n'], " ");
        self.close_small(os);
        if !self.docs.docs().text_focused(os) {
            return Err(villa::Error::refused("The field is not there any more."));
        }
        Ok(self.field_input(b, os, TextEv::Commit(line)))
    }
}
