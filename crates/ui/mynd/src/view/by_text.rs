//! The moves, selections and edits that read the text only, with no grammar (docs/specs/drgnx/
//! 2026-12-30-move-through-code-design.md, "Group 1"): first letter, paragraph, bracket partner, the other end of a
//! selection, the view's middle, exchanges and case.

use std::ops::Range;

use skjal::Sel;
use tafl::{Engine, Obj};
use unicode_segmentation::UnicodeSegmentation as _;
use vefr::{Buffer, Edit};

use super::ViewModel;
use super::lines::{step, turned};
use super::motion::{Body, class};
use crate::host::Documents;
use crate::line::{Case, cased};
use crate::store::Typed;

/// How many chars a look for a bracket reads at a time.
const PART: usize = 4 << 10;

const PAIRS: [(char, char); 3] = [('(', ')'), ('[', ']'), ('{', '}')];

fn char_at(buf: &Buffer, at: usize) -> Option<char> {
    (at < buf.len_chars()).then(|| buf.slice(at..at + 1).chars().next())?
}

/// Where the partner of the bracket OF at AT is: forward for an opening one, back for a closing one.
fn partner(buf: &Buffer, at: usize, of: char) -> Option<usize> {
    let (open, close) = PAIRS.into_iter().find(|p| p.0 == of || p.1 == of)?;
    let mut depth = 0usize;
    if of == open {
        let mut from = at + 1;
        while from < buf.len_chars() {
            let to = (from + PART).min(buf.len_chars());
            for (i, c) in buf.slice(from..to).chars().enumerate() {
                if c == open {
                    depth += 1;
                } else if c == close {
                    if depth == 0 {
                        return Some(from + i);
                    }
                    depth -= 1;
                }
            }
            from = to;
        }
    } else {
        let mut to = at;
        while to > 0 {
            let from = to.saturating_sub(PART);
            let part: Vec<char> = buf.slice(from..to).chars().collect();
            for (i, c) in part.iter().enumerate().rev() {
                if *c == close {
                    depth += 1;
                } else if *c == open {
                    if depth == 0 {
                        return Some(from + i);
                    }
                    depth -= 1;
                }
            }
            to = from;
        }
    }
    None
}

/// The closing bracket of the pair around AT: the first one after it that no opening one after AT has.
fn around(buf: &Buffer, at: usize) -> Option<usize> {
    let mut depth = 0usize;
    let mut from = at;
    while from < buf.len_chars() {
        let to = (from + PART).min(buf.len_chars());
        for (i, c) in buf.slice(from..to).chars().enumerate() {
            if PAIRS.iter().any(|p| p.0 == c) {
                depth += 1;
            } else if PAIRS.iter().any(|p| p.1 == c) {
                if depth == 0 {
                    return Some(from + i);
                }
                depth -= 1;
            }
        }
        from = to;
    }
    None
}

/// Where the cursor at HEAD goes by its bracket: the one after it first, else the one before it. From before a bracket to
/// before its partner, from after one to after it, so two presses return. With no bracket there, to the end of the pair
/// around the cursor.
pub(super) fn bracket(buf: &Buffer, head: usize) -> Option<usize> {
    let paired = |c: char| PAIRS.iter().any(|p| p.0 == c || p.1 == c);
    if let Some(c) = char_at(buf, head).filter(|c| paired(*c)) {
        return partner(buf, head, c);
    }
    let before = head.checked_sub(1);
    if let Some((at, c)) = before.and_then(|at| Some((at, char_at(buf, at)?)))
        && paired(c)
    {
        return partner(buf, at, c).map(|p| p + 1);
    }
    around(buf, head)
}

impl Body<'_> {
    /// The first letter of LINE; its start when it has only blanks.
    pub(super) fn first_letter(&self, line: usize) -> usize {
        let start = self.range(line).start;
        let end = self.end_of(line);
        let at = self.text_from(start, end);
        if at == end { start } else { at }
    }

    fn blank(&self, line: usize) -> bool {
        let end = self.end_of(line);
        self.text_from(self.range(line).start, end) == end
    }

    /// The empty line above the paragraph of HEAD, or the start of the text.
    pub(super) fn paragraph_up(&self, head: usize) -> usize {
        let mut at = Some(self.line_of(head));
        while at.is_some_and(|l| self.blank(l)) {
            at = at.and_then(|l| l.checked_sub(1));
        }
        while at.is_some_and(|l| !self.blank(l)) {
            at = at.and_then(|l| l.checked_sub(1));
        }
        at.map_or(0, |l| self.range(l).start)
    }

    /// The empty line below the paragraph of HEAD, or the end of the text.
    pub(super) fn paragraph_down(&self, head: usize) -> usize {
        let mut at = self.line_of(head);
        while at < self.lines && self.blank(at) {
            at += 1;
        }
        while at < self.lines && !self.blank(at) {
            at += 1;
        }
        if at < self.lines {
            self.range(at).start
        } else {
            self.end_of(self.lines - 1)
        }
    }

    /// The next word after FROM.
    fn word_after(&self, from: usize) -> Option<Range<usize>> {
        let len = self.buf.len_chars();
        let mut at = from;
        while at < len && char_at(self.buf, at).is_some_and(|c| class(c) != 1) {
            at += 1;
        }
        let start = at;
        while at < len && char_at(self.buf, at).is_some_and(|c| class(c) == 1) {
            at += 1;
        }
        (at > start).then_some(start..at)
    }

    /// The word that AT is in or after.
    fn word_before(&self, at: usize) -> Option<Range<usize>> {
        let mut to = at.min(self.buf.len_chars());
        while to > 0 && char_at(self.buf, to - 1).is_some_and(|c| class(c) != 1) {
            to -= 1;
        }
        if to == 0 {
            return None;
        }
        let mut start = to - 1;
        while start > 0 && char_at(self.buf, start - 1).is_some_and(|c| class(c) == 1) {
            start -= 1;
        }
        let mut end = to;
        while end < self.buf.len_chars() && char_at(self.buf, end).is_some_and(|c| class(c) == 1) {
            end += 1;
        }
        Some(start..end)
    }

    /// The letter that ends at AT in its line: what a reader sees as one.
    fn letter_before(&self, at: usize) -> usize {
        let start = self.range(self.line_of(at)).start;
        let text = self.buf.slice(start..at);
        let last = text.graphemes(true).next_back();
        last.map_or(at, |g| at - g.chars().count())
    }

    /// The end of the letter that starts at AT in its line.
    fn letter_after(&self, at: usize) -> usize {
        let end = self.end_of(self.line_of(at));
        let text = self.buf.slice(at..end);
        let first = text.graphemes(true).next();
        first.map_or(at, |g| at + g.chars().count())
    }
}

/// Exchange the letter before each cursor with the one after it, and go on; at the end of a line the two before it.
pub(super) fn swap_letters(body: &Body<'_>, sels: &[Sel]) -> Option<Typed> {
    let mut order: Vec<usize> = (0..sels.len()).collect();
    order.sort_by_key(|i| sels[*i].head);
    let mut after = sels.to_vec();
    let mut edits = Vec::new();
    let mut free = 0;
    for i in order {
        let head = sels[i].head;
        let (mid, end) = if head == body.end_of(body.line_of(head)) {
            (body.letter_before(head), head)
        } else {
            (head, body.letter_after(head))
        };
        let start = body.letter_before(mid);
        // a cursor whose letters the one before changed does nothing
        if start >= mid || mid >= end || start < free {
            continue;
        }
        let ins = format!("{}{}", body.buf.slice(mid..end), body.buf.slice(start..mid));
        edits.push(Edit {
            at: start,
            del: end - start,
            ins,
        });
        after[i] = Sel::caret(end);
        free = end;
    }
    step(edits, after)
}

/// Exchange the word before each cursor with the word after it.
pub(super) fn swap_words(body: &Body<'_>, sels: &[Sel]) -> Option<Typed> {
    let mut order: Vec<usize> = (0..sels.len()).collect();
    order.sort_by_key(|i| sels[*i].head);
    let mut after = sels.to_vec();
    let mut edits = Vec::new();
    let mut free = 0;
    for i in order {
        let Some(one) = body.word_before(sels[i].head) else {
            continue;
        };
        let Some(two) = body.word_after(one.end) else {
            continue;
        };
        if one.start < free {
            continue;
        }
        let ins = format!(
            "{}{}{}",
            body.buf.slice(two.clone()),
            body.buf.slice(one.end..two.start),
            body.buf.slice(one.clone())
        );
        edits.push(Edit {
            at: one.start,
            del: two.end - one.start,
            ins,
        });
        after[i] = Sel::caret(two.end);
        free = two.end;
    }
    step(edits, after)
}

/// The selection of each cursor in the other case, or with none the rest of its word. A text can get longer, so the
/// selection grows with it.
pub(super) fn case(body: &Body<'_>, sels: &[Sel], case: Case) -> Option<Typed> {
    let mut order: Vec<usize> = (0..sels.len()).collect();
    order.sort_by_key(|i| sels[*i].range().start);
    let mut after = sels.to_vec();
    let mut edits = Vec::new();
    let (mut free, mut grown) = (0, 0isize);
    for i in order {
        let s = sels[i];
        let at = if s.is_empty() {
            match body.word_at(s.head) {
                Some(word) if word.end > s.head => s.head..word.end,
                _ => match body.word_after(s.head) {
                    Some(word) => word,
                    None => continue,
                },
            }
        } else {
            s.range()
        };
        let was = body.buf.slice(at.clone());
        let now = cased(&was, case);
        let start = at.start.saturating_add_signed(grown);
        let long = now.chars().count();
        after[i] = if s.is_empty() {
            Sel::caret(start + long)
        } else {
            turned(&s, start, start + long)
        };
        if at.start < free || now == was {
            continue;
        }
        grown += long as isize - at.len() as isize;
        free = at.end;
        edits.push(Edit {
            at: at.start,
            del: at.len(),
            ins: now,
        });
    }
    step(edits, after)
}

impl Documents {
    /// The cursor of each selection of view V goes to its other end. Whether there was one.
    pub fn swap_ends(&mut self, e: &mut Engine, v: Obj<ViewModel>) -> bool {
        let turned = self.on_text(v, |t| {
            let any = t.sels.iter().any(|s| !s.is_empty());
            let sels: Vec<Sel> = t
                .sels
                .iter()
                .map(|s| Sel {
                    anchor: s.head,
                    head: s.anchor,
                })
                .collect();
            any.then_some(sels)
        });
        let Some(sels) = turned.flatten() else {
            return false;
        };
        self.put(e, v, &sels, true);
        self.show_cursor(v);
        true
    }

    /// Each selection of view V takes its whole lines; when it has them already, the next one too.
    pub fn select_lines(&mut self, e: &mut Engine, v: Obj<ViewModel>) -> bool {
        self.end_target(v);
        let sels = self.on_text(v, |t| {
            let sels = t.sels.iter().map(|s| {
                let r = s.range();
                let start = t.range(t.line_of(r.start)).start;
                let line = t.line_of(r.end);
                let next = t.range(line + 1).start;
                let end = if line + 1 < t.lines {
                    next
                } else {
                    t.buf.len_chars()
                };
                Sel {
                    anchor: start,
                    head: end,
                }
            });
            sels.collect::<Vec<_>>()
        });
        let Some(sels) = sels else {
            return false;
        };
        self.let_go(v);
        self.put(
            e,
            v,
            &skjal::join(&sels)
                .into_iter()
                .map(|j| j.1)
                .collect::<Vec<_>>(),
            true,
        );
        self.show_cursor(v);
        true
    }

    /// Each selection of view V takes its paragraph; when it has one already, the next one too.
    pub fn select_paragraphs(&mut self, e: &mut Engine, v: Obj<ViewModel>) -> bool {
        self.end_target(v);
        let sels = self.on_text(v, |t| {
            let sels = t.sels.iter().map(|s| {
                let r = s.range();
                let start = if s.is_empty() {
                    t.paragraph_up(r.start)
                } else {
                    r.start
                };
                Sel {
                    anchor: start,
                    head: t.paragraph_down(r.end),
                }
            });
            sels.collect::<Vec<_>>()
        });
        let Some(sels) = sels else {
            return false;
        };
        self.let_go(v);
        self.put(
            e,
            v,
            &skjal::join(&sels)
                .into_iter()
                .map(|j| j.1)
                .collect::<Vec<_>>(),
            true,
        );
        self.show_cursor(v);
        true
    }

    /// The row of view V's main cursor goes to the middle of the view; again, to the top; again, to the bottom.
    pub fn recenter(&mut self, v: Obj<ViewModel>) -> bool {
        let at = self.on_text(v, |t| {
            let row = t.map.to_display(t.buf, t.main().head).row;
            (row, t.top_row(), t.seen.rows.max(1))
        });
        let Some((row, top, rows)) = at else {
            return false;
        };
        let places = [
            row.saturating_sub(rows / 2),
            row,
            row.saturating_sub(rows - 1),
        ];
        let now = places.iter().position(|p| *p == top);
        let to = places[now.map_or(0, |i| (i + 1) % places.len())];
        self.end_target(v);
        self.scroll_to_row(v, i64::try_from(to).unwrap_or(i64::MAX))
    }

    /// The main cursor of view V goes to the middle row that shows, then to the top one, then to the bottom one.
    pub fn view_spot(&mut self, e: &mut Engine, v: Obj<ViewModel>) -> bool {
        let to = self.on_text(v, |t| {
            let (top, rows) = (t.top_row(), t.seen.rows.max(1));
            let last = t.map.display_lines().max(1) - 1;
            let places = [top + rows / 2, top, top + rows - 1].map(|r| r.min(last));
            let row = t.map.to_display(t.buf, t.main().head).row;
            let now = places.iter().position(|p| *p == row);
            let next = places[now.map_or(0, |i| (i + 1) % places.len())];
            let head = t.main().head;
            let at = if next < row {
                t.vertical(head, true, row - next, 0)
            } else {
                t.vertical(head, false, next - row, 0)
            };
            Sel::caret(at)
        });
        let Some(sel) = to else {
            return false;
        };
        self.end_target(v);
        self.let_go(v);
        self.put(e, v, &[sel], true);
        true
    }
}
