//! The pointer over a terminal: a drag marks cells, the wheel scrolls the rows, and a program that asked for the mouse
//! gets it (with Shift held, the editor keeps it).

use kvardi::WindowPos;
use serde_json::json;
use skel::event::{NHSHELL_MOD_SHIFT, ScrollEv};
use smidja::TabId;

use super::page;
use crate::frame::{App, Changed};

/// How many rows a notch of the wheel moves.
const NOTCH: f64 = 3.0;

/// Where the pointer is on a terminal: its tab, the row and the column of the screen.
struct On {
    tab: u64,
    row: u32,
    col: u32,
}

impl App {
    fn term_on(&mut self, os: u64, at: WindowPos) -> Option<On> {
        if self.terms.open.is_empty() {
            return None;
        }
        let lp = self.lp_at(os, at);
        let boxes = self.window_boxes(os);
        let scale = self.displays.scale(os).unwrap_or_default();
        let mine = self.terms.open.iter().filter(|(_, v)| v.os == os);
        mine.filter_map(|(tab, v)| {
            let name = page::name(&v.id);
            let rect = boxes.iter().find(|f| f.text == name)?.rect;
            let t = self.terms.all.get(&v.id)?;
            let (cols, rows, cell) = t.size;
            if !rect.contains(lp) || cell.0 == 0 || cell.1 == 0 {
                return None;
            }
            let px = scale.effective();
            let along = |d: f32, size: u32, n: u16| {
                let at = (d * px / size as f32).max(0.0) as u32;
                at.min(u32::from(n.saturating_sub(1)))
            };
            Some(On {
                tab: *tab,
                row: along(lp.1.0 - rect.y.0, cell.1, rows),
                col: along(lp.0.0 - rect.x.0, cell.0, cols),
            })
        })
        .next()
    }

    /// The row that is held at screen row ROW of tab TAB.
    fn term_row(&self, tab: u64, row: u32) -> Option<usize> {
        let v = self.terms.open.get(&tab)?;
        let t = self.terms.all.get(&v.id)?;
        let first = t.screen.first(usize::from(t.size.1.max(1)), v.back);
        Some(first + row as usize)
    }

    /// The program of tab TAB asked for the mouse, and Shift is not held.
    fn term_wants_mouse(&self, tab: u64) -> bool {
        let t = self.terms.open.get(&tab);
        let t = t.and_then(|v| self.terms.all.get(&v.id));
        t.is_some_and(|t| t.screen.meta.mouse_tracking) && self.mods & NHSHELL_MOD_SHIFT == 0
    }

    fn term_mouse(&self, on: &On, kind: &str, button: i32) {
        let Some(v) = self.terms.open.get(&on.tab) else {
            return;
        };
        let params = json!({
            "id": v.id, "kind": kind, "button": button, "col": on.col, "row": on.row,
        });
        self.term_send("term/mouse", params);
    }

    /// The left button went down at AT in window OS; none: not on a terminal.
    pub(crate) fn term_press(&mut self, os: u64, at: WindowPos) -> Option<Changed> {
        let on = self.term_on(os, at)?;
        self.work_in_tab(os, TabId(on.tab));
        self.docs.documents().clear_focus(os);
        self.terms.drag = Some(on.tab);
        if self.term_wants_mouse(on.tab) {
            self.term_mouse(&on, "press", 1);
        } else {
            let row = self.term_row(on.tab, on.row)?;
            if let Some(v) = self.terms.open.get_mut(&on.tab) {
                v.selected = Some(((row, on.col), (row, on.col)));
            }
        }
        Some(self.all_dirty())
    }

    /// The pointer moved to AT while the button is held on a terminal; none: no terminal holds it.
    pub(crate) fn term_motion(&mut self, os: u64, at: WindowPos) -> Option<Changed> {
        let tab = self.terms.drag?;
        let Some(on) = self.term_on(os, at).filter(|on| on.tab == tab) else {
            return Some(Changed::Nothing);
        };
        if self.term_wants_mouse(tab) {
            self.term_mouse(&on, "motion", 1);
            return Some(Changed::Nothing);
        }
        let row = self.term_row(tab, on.row)?;
        let v = self.terms.open.get_mut(&tab)?;
        let held = v.selected.as_mut()?;
        if held.1 == (row, on.col) {
            return Some(Changed::Nothing);
        }
        held.1 = (row, on.col);
        Some(self.all_dirty())
    }

    /// The left button went up at AT; none: no terminal holds it.
    pub(crate) fn term_release(&mut self, os: u64, at: WindowPos) -> Option<Changed> {
        let tab = self.terms.drag.take()?;
        if self.term_wants_mouse(tab)
            && let Some(on) = self.term_on(os, at)
        {
            self.term_mouse(&on, "release", 1);
        }
        // a press with no drag marks nothing
        if let Some(v) = self.terms.open.get_mut(&tab)
            && v.selected.is_some_and(|(a, b)| a == b)
        {
            v.selected = None;
        }
        Some(self.all_dirty())
    }

    /// The wheel S turned over window OS at AT; none: not on a terminal.
    pub(crate) fn term_scroll(&mut self, os: u64, at: WindowPos, s: &ScrollEv) -> Option<Changed> {
        let on = self.term_on(os, at)?;
        let rows = if s.v120y != 0 {
            f64::from(s.v120y) / 120.0 * NOTCH
        } else {
            let cell = self
                .terms
                .open
                .get(&on.tab)
                .and_then(|v| self.terms.all.get(&v.id))
                .map_or(1, |t| t.size.2.1.max(1));
            let scale = self.displays.scale(os).unwrap_or_default();
            s.dy * f64::from(scale.effective()) / f64::from(cell)
        };
        // a small turn moves one row
        let rows = if rows > 0.0 {
            rows.ceil() as i64
        } else {
            rows.floor() as i64
        };
        if rows == 0 {
            return Some(Changed::Nothing);
        }
        if self.term_wants_mouse(on.tab) {
            let button = if rows < 0 { 4 } else { 5 };
            for _ in 0..rows.unsigned_abs().min(8) {
                self.term_mouse(&on, "press", button);
            }
            return Some(Changed::Nothing);
        }
        self.term_scroll_by(on.tab, rows);
        Some(self.all_dirty())
    }
}
