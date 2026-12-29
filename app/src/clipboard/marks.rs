//! The marked pieces of a window, and what a paste puts in: the text that is edited, the marked pieces, or the selected one.
//! The marks belong to the window, not to a view, so they stay when the Clipboard closes and the small list goes on with them.

use mynd::view::ViewModel;
use mynd::{Obj, PASTE_MAX};

use super::rows::{Row, RowId};
use super::view::View;
use crate::frame::App;

/// The marks of a window, in their order.
#[derive(Default)]
pub(super) struct Marks {
    rows: Vec<RowId>,
    /// So many of them were pasted from the small list, and are no marks any more.
    done: usize,
    /// Another number after each change.
    revision: u64,
}

impl Marks {
    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    /// The number of the mark of the row ID, from 1.
    pub fn number(&self, id: RowId) -> Option<usize> {
        self.rows.iter().position(|r| *r == id).map(|at| at + 1)
    }

    /// The number of the mark of the row ID with those that were pasted before it, and how many there are with them.
    pub fn step(&self, id: RowId) -> Option<(usize, usize)> {
        let number = self.number(id)?;
        Some((self.done + number, self.done + self.rows.len()))
    }

    /// The row that comes next.
    pub fn first(&self) -> Option<RowId> {
        self.rows.first().copied()
    }

    /// The row ID gets a mark, after the others, or loses the one that it has. The count begins again.
    fn toggle(&mut self, id: RowId) {
        match self.number(id) {
            Some(n) => {
                self.rows.remove(n - 1);
            }
            None => self.rows.push(id),
        }
        self.done = 0;
        self.revision += 1;
    }

    /// The marks of the rows that are not THERE go.
    pub fn keep(&mut self, there: impl Fn(RowId) -> bool) {
        let before = self.rows.len();
        self.rows.retain(|id| there(*id));
        self.revision += u64::from(self.rows.len() != before);
    }

    /// The row ID was pasted from the small list: its mark goes.
    fn pasted(&mut self, id: RowId) {
        if let Some(n) = self.number(id) {
            self.rows.remove(n - 1);
            self.done = if self.rows.is_empty() {
                0
            } else {
                self.done + 1
            };
            self.revision += 1;
        }
    }

    pub fn clear(&mut self) {
        self.rows.clear();
        self.done = 0;
        self.revision += 1;
    }
}

/// The word for the mark with the number N.
pub(super) fn ordinal(n: usize) -> String {
    const WORDS: [&str; 10] = [
        "first", "second", "third", "fourth", "fifth", "sixth", "seventh", "eighth", "ninth",
        "tenth",
    ];
    let word = n.checked_sub(1).and_then(|at| WORDS.get(at));
    word.map_or_else(|| format!("number {n}"), |w| (*w).to_owned())
}

/// What a paste puts in now.
pub(super) struct Goes {
    /// The text, and where it is from.
    pub row: Row,
    /// What each cursor gets, where the row does not say it.
    each: Option<Vec<String>>,
    /// The row that it is, when it is one as it stands in the list.
    pub id: Option<RowId>,
    /// How many marked pieces it has; 0: it is no marked one.
    pub marks: usize,
    /// Each cursor gets a marked piece of its own.
    pub one_each: bool,
}

impl Goes {
    pub fn of(row: Row) -> Goes {
        Goes {
            id: Some(row.id),
            row,
            each: None,
            marks: 0,
            one_each: false,
        }
    }

    /// The marked rows ROWS for CURSORS cursors: one for each, when they are as many; else all, each on a new line, at
    /// each cursor.
    fn marked(rows: &[&Row], cursors: usize) -> Option<Goes> {
        let first = *rows.first()?;
        let marks = rows.len();
        if marks == 1 {
            return Some(Goes {
                marks,
                ..Goes::of(first.clone())
            });
        }
        let one_each = marks == cursors;
        let mut text = String::with_capacity(rows.iter().map(|r| r.text.len() + 1).sum());
        for (i, row) in rows.iter().enumerate() {
            if i > 0 && (one_each || !text.ends_with('\n')) {
                text.push('\n');
            }
            text.push_str(&row.text);
        }
        let parts = if one_each {
            rows.iter().map(|r| r.text.len() as u64).collect()
        } else {
            Vec::new()
        };
        // a text with as many lines as there are cursors would give each of them a line; one that is too large for all of
        // them is refused by the paste itself
        let all = !one_each && text.len().saturating_mul(cursors) <= PASTE_MAX;
        Some(Goes {
            each: all.then(|| vec![text.clone(); cursors]),
            row: first.with_text(text, parts),
            id: None,
            marks,
            one_each,
        })
    }

    /// What each cursor of view VIEW gets, where it is not all of the text: its part, or with INDENT the text with the
    /// indent of the cursor.
    pub fn parts_at(
        &self,
        docs: &mynd::Documents,
        view: Obj<ViewModel>,
        indent: bool,
    ) -> Option<Vec<String>> {
        let parts = self.each.clone().or_else(|| self.row.part_texts());
        if !indent {
            return parts;
        }
        let place = docs.paste_place(view).ok();
        let fitted = place.and_then(|p| docs.fitted(&p, &self.row.text, parts.as_deref()));
        fitted.or(parts)
    }
}

impl App {
    /// The marked rows that a paste from the view V takes, in the order of their marks. The small list pastes one row at a
    /// time, and a text that is edited goes alone.
    pub(super) fn marked<'a>(&self, v: &'a View) -> Vec<&'a Row> {
        let marks = self.clip.marks.get(&v.os);
        let marks = marks.filter(|_| v.small.is_none() && v.edit.is_none());
        let rows = marks.map_or(&[][..], |m| &m.rows);
        let row = |id: &RowId| v.all.iter().find(|r| r.id == *id && r.has_text());
        rows.iter().filter_map(row).collect()
    }

    /// What a paste from the view V puts in at the cursors of view TO. It has no text when the row is what the clipboard
    /// has.
    pub(super) fn goes(&self, v: &View, to: Option<Obj<ViewModel>>) -> Option<Goes> {
        if let Some(edit) = &v.edit {
            let row = edit.row.with_text(edit.text.clone(), Vec::new());
            return Some(Goes {
                id: None,
                ..Goes::of(row)
            });
        }
        let marked = self.marked(v);
        if marked.is_empty() {
            return v.row().cloned().map(Goes::of);
        }
        Goes::marked(&marked, to.map_or(1, |view| self.cursors_in(view)))
    }

    /// How many cursors the user has in view VIEW.
    pub(super) fn cursors_in(&self, view: Obj<ViewModel>) -> usize {
        let place = self.docs.docs().paste_place(view);
        place.map_or(1, |p| p.cursors())
    }

    /// The row ID of the view of tab TAB gets a mark or loses it.
    pub(super) fn mark_piece(&mut self, tab: u64, id: RowId) {
        let Some(v) = self.clip.open.get_mut(&tab) else {
            return;
        };
        if !v.rows().iter().any(|r| r.id == id && r.has_text()) {
            return;
        }
        let marks = self.clip.marks.entry(v.os).or_default();
        marks.toggle(id);
        v.say(match marks.number(id) {
            Some(n) => format!("Marked, {}.", ordinal(n)),
            None => "Not marked.".to_owned(),
        });
    }

    /// The marked row ID was pasted from the small list of window OS.
    pub(super) fn mark_pasted(&mut self, os: u64, id: Option<RowId>) {
        if let (Some(marks), Some(id)) = (self.clip.marks.get_mut(&os), id) {
            marks.pasted(id);
        }
    }

    /// The marked pieces of window OS went in: they are not marked any more.
    pub(super) fn clear_marks(&mut self, os: u64) {
        if let Some(marks) = self.clip.marks.get_mut(&os) {
            marks.clear();
        }
    }
}
