//! One change taken out of the text of now, while the later ones stay (docs/develop/history.md, "Take out").
//!
//! The later changes are played again from the text right after the change. Those that were undone go first, with their
//! undo: together they are nothing, so they ask no question. The places of the change move along. A later change that
//! touches one of them makes it a question: the text of now there, or the text before the change. Of what a program wrote
//! only the texts are known, so there whole lines are judged.

use std::ops::Range;

use skra::EventId;
use skra::history::MASK;
use vefr::{Edit, Rope};

use super::picture::Ask;
use super::{Change, Picture, Scope, Stop, Timeline, chars};
use crate::delta::Delta;

/// Why a change cannot be taken out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cannot {
    /// It is undone already.
    Undone,
    /// Something after it was not kept.
    Gap,
    /// Its text was a secret, which was not kept.
    Secret,
    /// The history has no such change.
    Unknown,
}

/// A place of the text of now that the change has.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Place {
    /// Its chars in the text of now.
    pub at: Range<usize>,
    /// What stands there without the change.
    pub old: String,
    /// The number of the last later change that touched it; none: the place is clean.
    pub by: Option<usize>,
}

/// What it is to take a change out.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TakeOut {
    /// In the order of the text. None has text of another.
    pub places: Vec<Place>,
    /// The places are found by a comparison of texts: a program wrote them.
    pub found: bool,
    /// A later change put in the text that this one took out: together they moved it.
    pub same: Option<usize>,
}

/// A later change as it is played.
#[derive(Clone)]
struct Later {
    /// Its number in the list.
    change: usize,
    /// The undo step that it is of, or that it is about.
    of: EventId,
    /// It is an undo or a redo.
    is_back: bool,
    exact: bool,
    go: Delta,
    /// What takes it back, over the text after it.
    undo: Delta,
}

impl Timeline {
    /// The change `step` took the change `change` out: together they are nothing, as with an undo.
    pub fn pair(&mut self, change: EventId, step: EventId) {
        let Some(at) = self.place(step).filter(|i| !self.changes[*i].undone) else {
            return;
        };
        self.changes[at].undoes = Some(change);
        self.set_undone(change, true);
    }

    /// The newest changes of the user that touch `scope` and are not undone, which one undo takes back; none: the user
    /// changed nothing there.
    pub fn newest_in(&self, scope: &Scope) -> Option<Range<usize>> {
        let mine = |i: usize| {
            let c = &self.changes[i];
            c.user && c.undoes.is_none() && !c.undone && scope.has(i)
        };
        let last = (self.reach()..self.changes.len())
            .rev()
            .find(|i| mine(*i))?;
        let head = self.changes[last].head;
        let first = (self.reach()..=last).rev();
        let first = first.take_while(|i| self.changes[*i].head == head).last();
        Some(first.unwrap_or(last)..last + 1)
    }

    /// The places of the changes `run`, which follow each other, in `now`, the text with all changes.
    pub fn take_out(&self, now: &Rope, run: &Range<usize>) -> Result<TakeOut, Cannot> {
        let of = self.changes.get(run.clone()).ok_or(Cannot::Unknown)?;
        if of.is_empty() || of.iter().any(|c| c.undoes.is_some()) {
            return Err(Cannot::Unknown);
        }
        if of.iter().any(|c| c.undone) {
            return Err(Cannot::Undone);
        }
        let after = self.state(now, run.end).map_err(|e| match e {
            Stop::Gap => Cannot::Gap,
            Stop::Unknown => Cannot::Unknown,
        })?;
        if run.start < self.reach() {
            return Err(Cannot::Gap);
        }
        let back = of.iter().fold(Delta::default(), |back, c| {
            Delta::back_of_step(&c.edits).compose(&back)
        });
        let places: Vec<Place> = back
            .edits()
            .into_iter()
            .map(|(at, del, old)| Place {
                at: at..at + del,
                old,
                by: None,
            })
            .collect();
        if places.iter().any(|p| p.old.contains(MASK)) {
            return Err(Cannot::Secret);
        }
        let exact = of.iter().all(|c| c.user);
        let places = if exact {
            places
        } else {
            whole_lines(places, &after.text, |_| true).ok_or(Cannot::Unknown)?
        };
        let later = self.later(run.end);
        // the pairs are left out by a calculation over the texts; the end of it says whether it is right
        let without = without_pairs(&later);
        let played = play(places.clone(), after.text.clone(), &without)
            .filter(|(_, text)| text.to_vec().ok() == now.to_vec().ok());
        let (places, _) = match played {
            Some(played) => played,
            None => play(places, after.text, &later).ok_or(Cannot::Unknown)?,
        };
        let places = whole_lines(places, now, |p| p.by.is_some()).ok_or(Cannot::Unknown)?;
        // a later change that took a secret out is in the lines of a place that asks
        if places.iter().any(|p| p.old.contains(MASK)) {
            return Err(Cannot::Secret);
        }
        Ok(TakeOut {
            places,
            found: !exact,
            same: self.same_text(run, exact),
        })
    }

    fn later(&self, from: usize) -> Vec<Later> {
        let changes = self.changes.iter().enumerate().skip(from);
        changes
            .map(|(change, c)| Later {
                change,
                of: c.undoes.unwrap_or(c.head),
                is_back: c.undoes.is_some(),
                exact: c.user,
                go: Delta::of_step(&c.edits),
                undo: Delta::back_of_step(&c.edits),
            })
            .collect()
    }

    /// The first later change that put in what the changes `run` took out, when that is a line or more.
    fn same_text(&self, run: &Range<usize>, exact: bool) -> Option<usize> {
        let did = self.did(run);
        let went = did.went.trim();
        if !exact || went.is_empty() || !did.went.contains('\n') || !did.came.trim().is_empty() {
            return None;
        }
        let puts = |c: &Change| c.edits.iter().any(|e| e.ins.trim() == went);
        (run.end..self.changes.len()).find(|i| {
            let c = &self.changes[*i];
            c.undoes.is_none() && !c.undone && puts(c)
        })
    }
}

impl TakeOut {
    /// The numbers of the places that wait for a choice.
    pub fn asks(&self) -> Vec<usize> {
        let places = self.places.iter().enumerate();
        places.filter_map(|(i, p)| p.by.map(|_| i)).collect()
    }

    /// What changes the text of now: each clean place, and each other one that `takes` the old text.
    pub fn edits(&self, takes: impl Fn(usize) -> bool) -> Vec<Edit> {
        let places = self.places.iter().enumerate().rev();
        places
            .filter(|(i, p)| p.by.is_none() || takes(*i))
            .map(|(_, p)| Edit {
                at: p.at.start,
                del: p.at.len(),
                ins: p.old.clone(),
            })
            .collect()
    }

    /// The text of now and what becomes of it. `choice` says of a place that is not clean whether it takes the old text;
    /// none: it waits, and the picture has both texts ([`super::Spot::ask`] is the number of the place).
    pub fn picture(&self, now: &Rope, choice: impl Fn(usize) -> Option<bool>) -> Option<Picture> {
        let mut then = now.clone();
        for e in self.edits(|i| choice(i) == Some(true)) {
            let at = then.offset_of_char(e.at)..then.offset_of_char(e.at + e.del);
            then.replace(at, e.ins.as_bytes()).ok()?;
        }
        let row = |at: usize| now.row_of_offset(now.offset_of_char(at)) as usize;
        let asks: Vec<Ask> = self
            .places
            .iter()
            .enumerate()
            .filter(|(i, p)| p.by.is_some() && choice(*i).is_none())
            .map(|(place, p)| {
                let first = row(p.at.start);
                let end = if p.at.is_empty() {
                    first
                } else {
                    row(p.at.end - 1) + 1
                };
                Ask {
                    place,
                    lines: first..end,
                    old: p.old.clone(),
                }
            })
            .collect();
        let text = |r: &Rope| String::from_utf8(r.to_vec().ok()?).ok();
        Some(Picture::asking(text(now)?, text(&then)?, &asks))
    }
}

/// Each place, moved through `later` from `text`, and the text after them; none when a change does not fit.
fn play(mut places: Vec<Place>, mut text: Rope, later: &[Later]) -> Option<(Vec<Place>, Rope)> {
    for l in later {
        let edits = l.go.edits();
        // a program's change is judged as the lines that it changed
        let judged: Vec<(usize, usize, usize)> = if l.exact {
            let of = |(at, del, ins): &(usize, usize, String)| (*at, *del, chars(ins));
            edits.iter().map(of).collect()
        } else {
            let of = |(at, del, ins): &(usize, usize, String)| Place {
                at: *at..at + del,
                old: ins.clone(),
                by: None,
            };
            let lines = whole_lines(edits.iter().map(of).collect(), &text, |_| true)?;
            let lines = lines.iter();
            lines
                .map(|p| (p.at.start, p.at.len(), chars(&p.old)))
                .collect()
        };
        places = through(places, &judged, &text, l.change)?;
        for (at, del, ins) in edits.iter().rev() {
            if at + del > text.char_len() {
                return None;
            }
            let bytes = text.offset_of_char(*at)..text.offset_of_char(at + del);
            text.replace(bytes, ins.as_bytes()).ok()?;
        }
    }
    Some((places, text))
}

fn text_of(text: &Rope, chars: Range<usize>) -> Option<String> {
    let bytes = text.offset_of_char(chars.start)..text.offset_of_char(chars.end);
    String::from_utf8(text.bytes_in(bytes).ok()?).ok()
}

/// `all`, places of `text` in order, as one place: the text between two of them is in the old text too.
fn as_one(all: &[Place], over: Range<usize>, text: &Rope) -> Option<Place> {
    let (mut old, mut at) = (String::new(), over.start);
    for p in all {
        old.push_str(&text_of(text, at..p.at.start)?);
        old.push_str(&p.old);
        at = p.at.end;
    }
    old.push_str(&text_of(text, at..over.end)?);
    Some(Place {
        at: over,
        old,
        by: all.iter().filter_map(|p| p.by).max(),
    })
}

/// The places of `text` after the change number `change` with `edits` (the place, the chars that go, the chars that come;
/// in the order of the text). One that the change touches grows over all of the change's edit.
fn through(
    places: Vec<Place>,
    edits: &[(usize, usize, usize)],
    text: &Rope,
    change: usize,
) -> Option<Vec<Place>> {
    let touches = |p: &Range<usize>, (at, del, ins): &(usize, usize, usize)| {
        let end = at + del;
        if p.is_empty() {
            *at == p.start && *ins > 0 || *at < p.start && p.start < end
        } else if *del == 0 {
            p.start < *at && *at < p.end
        } else {
            *at < p.end && p.start < end
        }
    };
    let mut out: Vec<Place> = Vec::with_capacity(places.len());
    let mut left = places.into_iter().peekable();
    while let Some(first) = left.next() {
        // the places that one edit touches are one, and so is what the next edit touches of them
        let (mut over, mut group) = (first.at.clone(), vec![first]);
        let mut hit = false;
        loop {
            let was = over.clone();
            for e in edits {
                if touches(&over, e) {
                    hit = true;
                    over = over.start.min(e.0)..over.end.max(e.0 + e.1);
                }
            }
            while let Some(next) = left.next_if(|n| n.at.start < over.end) {
                over.end = over.end.max(next.at.end);
                group.push(next);
            }
            if over == was {
                break;
            }
        }
        let mut place = as_one(&group, over, text)?;
        if hit {
            place.by = Some(change);
        }
        out.push(place);
    }
    for p in &mut out {
        let (mut before, mut inside) = ((0, 0), (0, 0));
        for e in edits {
            let sum = if touches(&p.at, e) {
                &mut inside
            } else if e.0 + e.1 <= p.at.start {
                &mut before
            } else {
                break;
            };
            sum.0 += e.1;
            sum.1 += e.2;
        }
        let start = p.at.start + before.1 - before.0;
        p.at = start..start + p.at.len() + inside.1 - inside.0;
    }
    Some(out)
}

/// The places of `text` for which `which` is true, over whole lines, with all others in these lines.
fn whole_lines(
    places: Vec<Place>,
    text: &Rope,
    which: impl Fn(&Place) -> bool,
) -> Option<Vec<Place>> {
    let lines = |p: &Place| {
        let start_of = |row: u32| {
            let offset = text.offset_for_row(row);
            offset.map_or(text.char_len(), |o| text.char_of_offset(o))
        };
        let row = |at: usize| text.row_of_offset(text.offset_of_char(at));
        let start = start_of(row(p.at.start));
        let from_start = start == p.at.start;
        // the lines after it stay as they are
        let ends = start_of(row(p.at.end)) == p.at.end
            && if p.old.is_empty() {
                from_start
            } else {
                p.old.ends_with('\n') && (from_start || !p.at.is_empty())
            };
        if ends {
            start..p.at.end
        } else {
            start..start_of(row(p.at.end) + 1)
        }
    };
    let mut out: Vec<Place> = Vec::with_capacity(places.len());
    let mut left = places.into_iter().peekable();
    while let Some(first) = left.next() {
        let mut over = if which(&first) {
            lines(&first)
        } else {
            first.at.clone()
        };
        let mut group = vec![first];
        while let Some(next) = left.next_if(|n| {
            let at = if which(n) { lines(n) } else { n.at.clone() };
            at.start < over.end
        }) {
            let at = if which(&next) {
                lines(&next)
            } else {
                next.at.clone()
            };
            over = over.start.min(at.start)..over.end.max(at.end);
            group.push(next);
        }
        // a line that the place before has too is one with it
        while let Some(last) = out.pop_if(|last| over.start < last.at.end) {
            over.start = over.start.min(last.at.start);
            group.insert(0, last);
        }
        out.push(as_one(&group, over, text)?);
    }
    Some(out)
}

/// `later` without the changes that were undone, each with its undo. A pair of which a part was made before the first of
/// `later`, or that others changed since, stays.
fn without_pairs(later: &[Later]) -> Vec<Later> {
    let mut out: Vec<Later> = Vec::with_capacity(later.len());
    for l in later {
        out.push(l.clone());
        if !l.is_back {
            continue;
        }
        // what it takes back: the undo or redo of the same step before it, or the changes of the step
        let end = out.len() - 1;
        let of: Vec<usize> = match out[..end].iter().rposition(|x| x.of == l.of) {
            Some(i) if out[i].is_back => vec![i],
            Some(_) => (0..end).filter(|i| out[*i].of == l.of).collect(),
            None => continue,
        };
        if let Some(new) = cancel(&out, &of) {
            out = new;
        }
    }
    out
}

/// `list` without its last change and the changes `of`, which that one takes back exactly; none when it does not.
fn cancel(list: &[Later], of: &[usize]) -> Option<Vec<Later>> {
    let (last, before) = list.split_last()?;
    let first = *of.first()?;
    let mut out: Vec<Later> = Vec::with_capacity(list.len());
    out.extend_from_slice(&before[..first]);
    // what takes the changes back, over the text at this place
    let mut back = Delta::default();
    for (i, l) in before.iter().enumerate().skip(first) {
        if of.contains(&i) {
            back = l.undo.compose(&back);
            continue;
        }
        let (moved, go) = back.cross(&l.go);
        let (undo, _) = l.undo.cross(&moved);
        back = moved;
        out.push(Later {
            go,
            undo,
            ..l.clone()
        });
    }
    (back == last.go).then_some(out)
}
