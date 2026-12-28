//! Several cursors in one view: the commands that make more of them, the one that goes back to one, and the undo of the
//! cursors. One of them is the main one: the newest, and the first of the list. A command that would make more than
//! [`CURSORS_MOST`] changes nothing and says how many it asked for ([`TooMany`]). The moves and the pointer are in
//! `motion.rs`, the edits at all of them in `edit.rs`.

use std::collections::VecDeque;
use std::ops::Range;

use skjal::{CURSORS_MOST, Sel};
use tafl::{Engine, Obj};

use super::ViewModel;
use super::motion::{COPY_MAX, Text};
use crate::host::Documents;

/// How many changes of the cursors can be taken back.
const PAST: usize = 50;

/// N as a person reads it, with a comma between the thousands.
pub fn thousands(n: usize) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, d) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(d);
    }
    out
}

/// How many cursors N is, in words.
pub fn cursors_word(n: usize) -> String {
    let word = if n == 1 { "cursor" } else { "cursors" };
    format!("{} {word}", thousands(n))
}

/// A command asked for more cursors than a view has: it changed nothing.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct TooMany {
    /// How many cursors it asked for.
    pub places: usize,
    /// The text whose places they are, when the command looks for one.
    pub text: Option<String>,
}

impl TooMany {
    pub(super) fn places(places: usize) -> TooMany {
        TooMany { places, text: None }
    }
}

/// What a pane keeps for its cursors beside the store's list of them.
#[derive(Default)]
pub(crate) struct Many {
    /// Where the cursors were, the last change at the end, all in the text of version `version`.
    past: VecDeque<Vec<Sel>>,
    version: u64,
    /// The word that the next match is looked for as: the user selected none, so a part of a longer word is no match.
    pub whole: Option<String>,
    /// What the press of a drag left as it was, and the version of the text it is in.
    pub others: (u64, Vec<Sel>),
}

impl Many {
    /// The cursors moved in the text of version VERSION; WAS is where they were, when that comes back with an undo.
    pub fn moved(&mut self, version: u64, was: Option<Vec<Sel>>) {
        if self.version != version {
            self.past.clear();
            self.version = version;
        }
        if let Some(was) = was {
            if self.past.len() == PAST {
                self.past.pop_front();
            }
            self.past.push_back(was);
        }
    }

    /// Where the cursors were before their last change, when the text (of version VERSION) did not change since.
    fn back(&mut self, version: u64) -> Option<Vec<Sel>> {
        self.past.pop_back().filter(|_| self.version == version)
    }
}

/// The selection of the chars R, with its cursor at the side that S has it.
fn as_in(s: &Sel, r: Range<usize>) -> Sel {
    if s.head < s.anchor {
        Sel {
            anchor: r.end,
            head: r.start,
        }
    } else {
        Sel {
            anchor: r.start,
            head: r.end,
        }
    }
}

/// What a match is looked for as: the text of the main selection, or with nothing selected there the word at it.
struct Wanted {
    text: String,
    whole: bool,
    /// The text is the word at the main cursor, which is not selected yet.
    fresh: bool,
}

impl Text<'_> {
    /// What the next match is; WHOLE is the word that was looked for before.
    fn wanted(&self, whole: Option<&str>) -> Option<Wanted> {
        let main = self.main();
        if main.is_empty() {
            let text = self.buf.slice(self.word_at(main.head)?);
            return Some(Wanted {
                text,
                whole: true,
                fresh: true,
            });
        }
        // a match is no longer than what a copy takes
        if main.range().len() > COPY_MAX {
            return None;
        }
        let text = self.buf.slice(main.range());
        Some(Wanted {
            whole: whole == Some(text.as_str()),
            text,
            fresh: false,
        })
    }

    /// The places of W in CHARS.
    fn places(&self, w: &Wanted, chars: Range<usize>) -> impl Iterator<Item = Range<usize>> {
        let whole = w.whole;
        self.buf
            .find(&w.text, chars)
            .filter(move |r| !whole || self.whole_word(r))
    }
}

impl Documents {
    /// The user's cursors of view V are SELS after a command: they can be taken back, and the view shows the main one.
    pub(super) fn put_many(
        &mut self,
        e: &mut Engine,
        v: Obj<ViewModel>,
        sels: &[Sel],
        whole: Option<String>,
    ) {
        self.end_target(v);
        self.let_go(v);
        self.put(e, v, sels, true);
        if let Some(p) = self.text.panes.get_mut(&v.key()) {
            p.many.whole = whole;
        }
        self.show_cursor(v);
    }

    /// One more cursor in the row above each cursor of view V (UP), or below it, in the column that the cursor wants. The
    /// outermost new one is the main one. Whether there are more now.
    pub fn add_beside(
        &mut self,
        e: &mut Engine,
        v: Obj<ViewModel>,
        up: bool,
    ) -> Result<bool, TooMany> {
        let goals = self
            .text
            .panes
            .get(&v.key())
            .map(|p| p.goal.clone())
            .unwrap_or_default();
        let Some((sels, goals, more)) = self.on_text(v, |t| {
            let last = t.map.display_lines().max(1) - 1;
            let known = goals.len() == t.sels.len();
            let mut old = Vec::with_capacity(t.sels.len());
            let mut new = Vec::new();
            for (i, s) in t.sels.iter().enumerate() {
                let at = t.map.to_display(t.buf, s.head);
                let col = if known { goals[i] } else { at.col };
                old.push((*s, col));
                if at.row != if up { 0 } else { last } {
                    new.push((Sel::caret(t.vertical(s.head, up, 1, col)), col));
                }
            }
            new.sort_by_key(|(s, _)| s.head);
            if !up {
                new.reverse();
            }
            new.append(&mut old);
            let all: Vec<Sel> = new.iter().map(|n| n.0).collect();
            let joined = skjal::join(&all);
            let more = joined.len() > t.sels.len();
            let goals: Vec<u32> = joined.iter().map(|j| new[j.0].1).collect();
            let sels: Vec<Sel> = joined.into_iter().map(|j| j.1).collect();
            (sels, goals, more)
        }) else {
            return Ok(false);
        };
        if !more {
            return Ok(false);
        }
        if sels.len() > CURSORS_MOST {
            return Err(TooMany::places(sels.len()));
        }
        self.put_many(e, v, &sels, None);
        if let Some(p) = self.text.panes.get_mut(&v.key()) {
            p.goal = goals;
        }
        Ok(true)
    }

    /// One more selection in view V: the next place of the text of the main one, from the start again after the end. With
    /// SKIP the main one goes there instead. With nothing selected at the main cursor the word at each cursor is selected
    /// first, and its next places are whole words. Whether anything changed.
    pub fn next_match(
        &mut self,
        e: &mut Engine,
        v: Obj<ViewModel>,
        skip: bool,
    ) -> Result<bool, TooMany> {
        let whole = self.whole_of(v);
        let found = self.on_text(v, |t| {
            let w = t.wanted(whole.as_deref())?;
            if w.fresh {
                let words = t.sels.iter().map(|s| {
                    let word = t.word_at(s.head).filter(|_| s.is_empty());
                    word.map_or(*s, |r| as_in(s, r))
                });
                return Some((words.collect::<Vec<Sel>>(), w));
            }
            let main = t.main();
            let mut taken: Vec<Range<usize>> = t.sels.iter().map(Sel::range).collect();
            taken.sort_by_key(|r| (r.start, r.end));
            let free = |r: &Range<usize>| {
                let next = taken.partition_point(|x| x.end <= r.start);
                taken.get(next).is_none_or(|x| x.start >= r.end)
            };
            let next = t
                .places(&w, main.range().end..t.buf.len_chars())
                .chain(t.places(&w, 0..main.range().start))
                .find(free)?;
            let rest = &t.sels[usize::from(skip)..];
            let sels = std::iter::once(as_in(&main, next)).chain(rest.iter().copied());
            Some((sels.collect(), w))
        });
        let Some((sels, w)) = found.flatten() else {
            return Ok(false);
        };
        if sels.len() > CURSORS_MOST {
            return Err(TooMany {
                places: sels.len(),
                text: Some(w.text),
            });
        }
        self.put_many(e, v, &sels, w.whole.then_some(w.text));
        Ok(true)
    }

    /// The word that view V's next match is looked for as.
    fn whole_of(&self, v: Obj<ViewModel>) -> Option<String> {
        self.text.panes.get(&v.key())?.many.whole.clone()
    }

    /// Every place of the text of the main selection of view V is selected (of the word at the main cursor, with nothing
    /// selected there). The main one stays the main one. Whether there is such a text.
    pub fn all_matches(&mut self, e: &mut Engine, v: Obj<ViewModel>) -> Result<bool, TooMany> {
        let whole = self.whole_of(v);
        let found = self.on_text(v, |t| {
            let w = t.wanted(whole.as_deref())?;
            let main = t.main();
            let mut count = 0;
            let mut all: Vec<Range<usize>> = Vec::new();
            for r in t.places(&w, 0..t.buf.len_chars()) {
                count += 1;
                if count <= CURSORS_MOST {
                    all.push(r);
                }
            }
            // the place that the main one is at: none starts later and before its end
            let here = main.range().end.max(main.range().start + 1);
            let at = all.partition_point(|r| r.start < here).saturating_sub(1);
            if at < all.len() {
                let first = all.remove(at);
                all.insert(0, first);
            }
            let sels: Vec<Sel> = all.into_iter().map(|r| as_in(&main, r)).collect();
            Some((sels, count, w))
        });
        let Some((sels, count, w)) = found.flatten().filter(|f| f.1 > 0) else {
            return Ok(false);
        };
        if count > CURSORS_MOST {
            return Err(TooMany {
                places: count,
                text: Some(w.text),
            });
        }
        self.put_many(e, v, &sels, w.whole.then_some(w.text));
        Ok(true)
    }

    /// One cursor at the end of each line that is selected in view V, the last one the main one. A line whose start alone is
    /// in a selection is not. Whether anything was selected.
    pub fn each_line(&mut self, e: &mut Engine, v: Obj<ViewModel>) -> Result<bool, TooMany> {
        let found = self.on_text(v, |t| {
            if t.sels.iter().all(Sel::is_empty) {
                return None;
            }
            let mut lines: Vec<Range<usize>> = Vec::new();
            let mut carets: Vec<usize> = Vec::new();
            for s in &t.sels {
                let r = s.range();
                if r.is_empty() {
                    carets.push(r.start);
                    continue;
                }
                let (first, last) = (t.line_of(r.start), t.line_of(r.end));
                let part = last > first && t.range(last).start == r.end;
                lines.push(first..last + usize::from(!part));
            }
            let count = carets.len() + lines.iter().map(Range::len).sum::<usize>();
            if count > CURSORS_MOST {
                return Some(Err(TooMany::places(count)));
            }
            carets.extend(lines.into_iter().flatten().map(|l| t.end_of(l)));
            carets.sort_unstable();
            Some(Ok(carets
                .into_iter()
                .rev()
                .map(Sel::caret)
                .collect::<Vec<Sel>>()))
        });
        let Some(found) = found.flatten() else {
            return Ok(false);
        };
        self.put_many(e, v, &found?, None);
        Ok(true)
    }

    /// Only the main cursor of view V stays, with its selection; when it is the only one, its selection goes. Whether
    /// anything changed.
    pub fn one_cursor(&mut self, e: &mut Engine, v: Obj<ViewModel>) -> bool {
        let Some((main, many)) = self.on_text(v, |t| (t.main(), t.sels.len() > 1)) else {
            return false;
        };
        let marked = self.text.panes.get(&v.key()).is_some_and(|p| p.mark);
        if !many && main.is_empty() && !marked {
            return false;
        }
        let to = if many { main } else { Sel::caret(main.head) };
        self.put_many(e, v, &[to], None);
        true
    }

    /// The user's cursors of view V go back to where they were before their last change. A change of the text ends that.
    /// Whether they did.
    pub fn undo_cursors(&mut self, e: &mut Engine, v: Obj<ViewModel>) -> bool {
        let version = self.text_version(v);
        let was = self
            .text
            .panes
            .get_mut(&v.key())
            .and_then(|p| p.many.back(version));
        let Some(was) = was else {
            return false;
        };
        self.end_target(v);
        let whole = self.whole_of(v);
        self.let_go(v);
        self.put(e, v, &was, false);
        if let Some(p) = self.text.panes.get_mut(&v.key()) {
            p.many.whole = whole;
        }
        self.show_cursor(v);
        true
    }

    /// How many cursors the user has in view V, and how many of them are outside of what it shows: above or below its
    /// whole rows, beyond a side, or in a closed fold.
    pub fn count_cursors(&mut self, v: Obj<ViewModel>) -> (usize, usize) {
        self.on_text(v, |t| {
            if t.sels.len() == 1 {
                return (1, 0);
            }
            let top = t.map.row_of_line(t.top);
            let left = u32::try_from(t.left).unwrap_or(u32::MAX);
            let width = (t.seen.width * t.rows.eff).round() as i32;
            let shows = |s: &Sel| {
                let Some(row) = t.map.row_of_char(t.buf, s.head) else {
                    return false;
                };
                if row < top || row >= top + t.seen.rows {
                    return false;
                }
                let edges = t.rows.row(row);
                let col = t.map.to_display(t.buf, s.head).col;
                let x = edges.x_of(col).saturating_sub(edges.edge_of(left));
                (0..=width).contains(&x)
            };
            let outside = t.sels.iter().filter(|s| !shows(s)).count();
            (t.sels.len(), outside)
        })
        .unwrap_or((1, 0))
    }

    /// The chars FROM..TO of view V's text are folded: the rest of the line of FROM and the lines after it, up to TO.
    pub fn fold_text(&mut self, e: &mut Engine, v: Obj<ViewModel>, from: usize, to: usize) {
        let Some(p) = self.text.panes.get_mut(&v.key()) else {
            return;
        };
        // the map holds the folds of its view: it is made again
        p.map = None;
        let n = p.n;
        self.text.store.update(|s| {
            let crate::store::State { docs, views, .. } = s;
            if let Some(view) = views.get_mut(&n)
                && let Ok(d) = docs.get(view.doc)
            {
                view.folds.fold(d.buffer(), from, to);
            }
        });
        e.write(tafl::Origin::User, |w| v.update(w, |m| m.cursors += 1));
    }
}
