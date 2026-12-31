//! Several cursors in one view: the commands that make more of them, the one that goes back to one, and the undo of the
//! cursors. One of them is the main one: the newest, and the first of the list. A command that would make more than
//! [`CURSORS_MOST`] changes nothing and says how many it asked for ([`TooMany`]). The moves and the pointer are in
//! `motion.rs`, the edits at all of them in `edit.rs`.
//!
//! A look for the places of a text reads the whole file, so in a large one it runs on another thread: [`Documents::look`]
//! gives the [`Scan`] to run there, and [`Documents::looked`] takes what it found.

use std::collections::VecDeque;
use std::ops::Range;

use skjal::Sel;
use skra::DocId;
use tafl::{Engine, Obj};
use vefr::Buffer;

use super::motion::{Text, class};
use super::{ViewModel, by_text};
use crate::host::Documents;

/// A text of at most this many bytes is looked through at once.
const AT_ONCE: usize = 256 << 10;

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

impl Wanted {
    /// Its places in the chars CHARS of BUF.
    fn places(&self, buf: &Buffer, chars: Range<usize>) -> impl Iterator<Item = Range<usize>> {
        let whole = self.whole;
        let letter = |c: usize| buf.slice(c..c + 1).chars().next().map_or(0, class) == 1;
        buf.find(&self.text, chars).filter(move |r| {
            // a whole word has no letter of a word beside it
            !whole
                || (r.start == 0 || !letter(r.start - 1))
                    && (r.end >= buf.len_chars() || !letter(r.end))
        })
    }
}

impl Text<'_> {
    /// What the next match is; WHOLE is the word that was looked for before.
    fn wanted(&self, whole: Option<&str>, longest: usize) -> Option<Wanted> {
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
        if main.range().len() > longest {
            return None;
        }
        let text = self.buf.slice(main.range());
        Some(Wanted {
            whole: whole == Some(text.as_str()),
            text,
            fresh: false,
        })
    }
}

/// Which places of a text the cursors go to.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Look {
    /// The next one too, from the start again after the end.
    Next,
    /// The next one in the place of the main one.
    Skip,
    /// Every one.
    All,
    /// Not a place of the text: each cursor to the partner of its bracket, selecting when `true`.
    Bracket(bool),
}

/// What a look did ([`Documents::look`]).
pub enum Looked {
    /// It ended. Whether anything changed.
    Now(bool),
    /// The text is large: SCAN runs on another thread, and [`Documents::looked`] takes what it found for the cursors at
    /// PLACE.
    Later { place: LookPlace, scan: Box<Scan> },
}

/// The cursors that a look started from, and the text that they are in.
#[derive(PartialEq, Debug)]
pub struct LookPlace {
    view: Obj<ViewModel>,
    doc: DocId,
    version: u64,
    chars: usize,
    sels: Vec<Sel>,
}

impl LookPlace {
    /// The view of the look.
    pub fn view(&self) -> Obj<ViewModel> {
        self.view
    }
}

/// A look through a whole text. It holds the text as it was at the key.
pub struct Scan {
    buf: Buffer,
    sels: Vec<Sel>,
    look: Look,
    wanted: Wanted,
    /// The most cursors of a view ([`crate::Rules::cursors_most`]).
    most: usize,
}

/// What a [`Scan`] found.
pub struct Scanned {
    /// The selections then, the main one first; not all of them when they are too many.
    sels: Vec<Sel>,
    /// How many they are; 0: there is no other place.
    count: usize,
    wanted: Wanted,
}

impl Scan {
    pub fn run(self) -> Scanned {
        let (sels, count) = match self.look {
            Look::All => self.all(),
            Look::Bracket(extend) => self.brackets(extend),
            look => self.next(look == Look::Skip),
        };
        Scanned {
            sels,
            count,
            wanted: self.wanted,
        }
    }

    /// The next place that no selection has, and the selections that stay.
    fn next(&self, skip: bool) -> (Vec<Sel>, usize) {
        let main = self.sels[0];
        let mut taken: Vec<Range<usize>> = self.sels.iter().map(Sel::range).collect();
        taken.sort_by_key(|r| (r.start, r.end));
        let free = |r: &Range<usize>| {
            let next = taken.partition_point(|x| x.end <= r.start);
            taken.get(next).is_none_or(|x| x.start >= r.end)
        };
        let after = main.range().end..self.buf.len_chars();
        let before = 0..main.range().start;
        let places = |chars| self.wanted.places(&self.buf, chars);
        let Some(next) = places(after).chain(places(before)).find(free) else {
            return (Vec::new(), 0);
        };
        let rest = &self.sels[usize::from(skip)..];
        let sels: Vec<Sel> = std::iter::once(as_in(&main, next))
            .chain(rest.iter().copied())
            .collect();
        let count = sels.len();
        (sels, count)
    }

    /// Each cursor at the partner of its bracket; a count of 0 when none has one.
    fn brackets(&self, extend: bool) -> (Vec<Sel>, usize) {
        let mut any = false;
        let sels: Vec<Sel> = self
            .sels
            .iter()
            .map(|s| {
                let Some(to) = by_text::bracket(&self.buf, s.head) else {
                    return *s;
                };
                any = true;
                Sel {
                    anchor: if extend { s.anchor } else { to },
                    head: to,
                }
            })
            .collect();
        let sels: Vec<Sel> = skjal::join(&sels).into_iter().map(|j| j.1).collect();
        let count = if any { sels.len() } else { 0 };
        (sels, count)
    }

    /// Every place, the one of the main selection first.
    fn all(&self) -> (Vec<Sel>, usize) {
        let main = self.sels[0];
        let mut count = 0;
        let mut all: Vec<Range<usize>> = Vec::new();
        for r in self.wanted.places(&self.buf, 0..self.buf.len_chars()) {
            count += 1;
            if count <= self.most {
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
        (all.into_iter().map(|r| as_in(&main, r)).collect(), count)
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
        if sels.len() > self.shared.rules.cursors_most {
            return Err(TooMany::places(sels.len()));
        }
        self.put_many(e, v, &sels, None);
        if let Some(p) = self.text.panes.get_mut(&v.key()) {
            p.goal = goals;
        }
        Ok(true)
    }

    /// The places of the text of view V's main selection that LOOK says are selected too. With nothing selected at the main
    /// cursor, [`Look::Next`] and [`Look::Skip`] select the word at each cursor, and [`Look::All`] looks for the word; its
    /// places are whole words. A small text is looked through at once.
    pub fn look(
        &mut self,
        e: &mut Engine,
        v: Obj<ViewModel>,
        look: Look,
    ) -> Result<Looked, TooMany> {
        let whole = self.whole_of(v);
        let rules = self.shared.rules;
        let found = self.on_text(v, |t| {
            let wanted = match look {
                Look::Bracket(_) => Wanted {
                    text: String::new(),
                    whole: false,
                    fresh: false,
                },
                _ => t.wanted(whole.as_deref(), rules.copy_most)?,
            };
            if wanted.fresh && look != Look::All {
                let words = t.sels.iter().map(|s| {
                    let word = t.word_at(s.head).filter(|_| s.is_empty());
                    word.map_or(*s, |r| as_in(s, r))
                });
                return Some((words.collect::<Vec<Sel>>(), Err(wanted.text)));
            }
            let scan = Scan {
                most: rules.cursors_most,
                buf: t.buf.view(),
                sels: t.sels.clone(),
                look,
                wanted,
            };
            Some((t.sels.clone(), Ok(scan)))
        });
        let Some((sels, scan)) = found.flatten() else {
            return Ok(Looked::Now(false));
        };
        let scan = match scan {
            Ok(scan) => scan,
            Err(word) => {
                self.put_many(e, v, &sels, Some(word));
                return Ok(Looked::Now(true));
            }
        };
        let Ok(doc) = self.view_doc(v) else {
            return Ok(Looked::Now(false));
        };
        let place = LookPlace {
            view: v,
            doc,
            version: self.text_version(v),
            chars: scan.buf.len_chars(),
            sels,
        };
        if scan.buf.len_bytes() > AT_ONCE {
            let scan = Box::new(scan);
            return Ok(Looked::Later { place, scan });
        }
        self.looked(e, &place, scan.run()).map(Looked::Now)
    }

    /// Whether the cursors and the text are as they were when a look started from PLACE.
    pub fn look_holds(&mut self, place: &LookPlace) -> bool {
        let v = place.view;
        if self.view_doc(v).ok() != Some(place.doc) || self.text_version(v) != place.version {
            return false;
        }
        let same = |t: &Text<'_>| t.sels == place.sels && t.buf.len_chars() == place.chars;
        self.on_text(v, same).unwrap_or(false)
    }

    /// What a look from PLACE FOUND is selected. Whether anything changed: a look whose cursors or text are other ones now
    /// changes nothing.
    pub fn looked(
        &mut self,
        e: &mut Engine,
        place: &LookPlace,
        found: Scanned,
    ) -> Result<bool, TooMany> {
        if found.count == 0 || !self.look_holds(place) {
            return Ok(false);
        }
        let Wanted { text, whole, .. } = found.wanted;
        if found.count > self.shared.rules.cursors_most {
            return Err(TooMany {
                places: found.count,
                text: Some(text),
            });
        }
        self.put_many(e, place.view, &found.sels, whole.then_some(text));
        Ok(true)
    }

    /// The word that view V's next match is looked for as.
    fn whole_of(&self, v: Obj<ViewModel>) -> Option<String> {
        self.text.panes.get(&v.key())?.many.whole.clone()
    }

    /// One cursor at the end of each line that is selected in view V, the last one the main one. A line whose start alone is
    /// in a selection is not. Whether anything was selected.
    pub fn each_line(&mut self, e: &mut Engine, v: Obj<ViewModel>) -> Result<bool, TooMany> {
        let most = self.shared.rules.cursors_most;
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
            if count > most {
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
            let top = t.top_row();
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

    /// CHANGE gets the text of view V and the view itself, to change its folds; the lines are laid out again after it. None
    /// when V shows no text.
    pub fn change_folds<T>(
        &mut self,
        e: &mut Engine,
        v: Obj<ViewModel>,
        change: impl FnOnce(&vefr::Buffer, &mut skjal::View) -> T,
    ) -> Option<T> {
        let p = self.text.panes.get_mut(&v.key())?;
        // the map holds the folds of its view: it is made again
        p.map = None;
        let n = p.n;
        let done = self.text.store.update(|s| {
            let crate::store::State { docs, views, .. } = s;
            let view = views.get_mut(&n)?;
            let doc = docs.get(view.doc).ok()?;
            Some(change(doc.buffer(), view))
        });
        e.write(tafl::Origin::User, |w| v.update(w, |m| m.cursors += 1));
        done
    }
}
