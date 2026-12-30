//! Words that the user selects in a list that is only read (a conversation): from one text of it to another one, over
//! as many rows as there are between them. A text can be selected when its document gave it a number in its row
//! ([`crate::BlockRef::selectable`]). Only the rows in view have blocks, so a place in the words is the key of its row, the
//! number of the text there and a byte of it ([`Spot`]); what the rows out of view say, their host knows.
//!
//! The selection of a list is one for its group in its window. The frame says which bytes of each text are in it, and the
//! walk that draws a text says where its letters are ([`Words`]).

use std::collections::HashMap;

use kvardi::Lp;
use tafl::{Engine, Key};
use unicode_segmentation::UnicodeSegmentation;

use crate::block::{BlockId, Kind};
use crate::host::Documents;
use crate::layout::text::Piece;
use crate::scroll::Wheel;

/// A place in the words of a list: a byte of the text with the number PART in the row with the key ROW.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Spot {
    pub row: Key,
    pub part: usize,
    pub at: usize,
}

/// The bytes of a text that are selected, and whether its list has the keys.
pub(crate) type Marked = (usize, usize, bool);

/// A line of a drawn text: its first byte, and where its letters start (logical px from the text's own edge), with the end
/// of the last one.
pub(crate) type Letters = (usize, Vec<(f32, usize)>);

/// Where the letters of a text are, as it was drawn last.
#[derive(Clone, Default, Debug, PartialEq)]
pub(crate) struct Words {
    /// How high a line is (logical px).
    pub line: f32,
    pub lines: Vec<Letters>,
}

impl Words {
    /// The byte nearest to X in line ROW.
    fn at(&self, row: usize, x: f32) -> usize {
        let Some((first, edges)) = self.lines.get(row) else {
            return 0;
        };
        let far = |e: &&(f32, usize)| (e.0 - x).abs();
        let near = edges.iter().min_by(|a, b| far(a).total_cmp(&far(b)));
        near.map_or(*first, |e| e.1)
    }

    /// The line of byte AT, and its place in it.
    fn place(&self, at: usize) -> (usize, f32) {
        let row = self.lines.partition_point(|l| l.0 <= at).max(1) - 1;
        let edges = self.lines.get(row).map_or(&[][..], |l| &l.1);
        let x = edges.iter().find(|e| e.1 >= at).or(edges.last());
        (row, x.map_or(0.0, |e| e.0))
    }
}

/// The letters of PIECE: the byte of each in the piece and in WORDS, the whole text. A blank of the text is one blank of
/// the piece, whatever it is.
pub(crate) fn bytes_of(piece: &Piece, words: &str) -> Vec<(usize, usize)> {
    let from = words.get(piece.at..).unwrap_or_default();
    let here = piece.text.char_indices().map(|(i, _)| i);
    here.zip(from.char_indices().map(|(i, _)| piece.at + i))
        .collect()
}

/// The byte of the whole text WORDS after the last letter of PIECE.
pub(crate) fn end_of(piece: &Piece, words: &str) -> usize {
    let from = words.get(piece.at..).unwrap_or_default();
    let n = piece.text.chars().count();
    let end = from.char_indices().nth(n).map_or(from.len(), |(i, _)| i);
    piece.at + end
}

/// The place in TEXT one letter after byte AT, or before it (BACK); WORD: one word, with the blanks before it. None at the end
/// of the text.
pub fn step_in(text: &str, at: usize, back: bool, word: bool) -> Option<usize> {
    let (before, after) = text.split_at_checked(at)?;
    let rest = if back { before } else { after };
    let mut words = rest.split_word_bounds();
    let mut letters = rest.graphemes(true);
    let blank = |w: &&str| w.trim().is_empty();
    let mut n = 0;
    while let Some(piece) = match (word, back) {
        (true, true) => words.next_back(),
        (true, false) => words.next(),
        (false, true) => letters.next_back(),
        (false, false) => letters.next(),
    } {
        n += piece.len();
        if !word || !blank(&piece) {
            break;
        }
    }
    (n > 0).then(|| if back { at - n } else { at + n })
}

impl Documents {
    /// The texts of list LIST that can be selected and are in its view, from the top down, each with its row.
    fn words_in_view(&self, list: BlockId) -> Vec<(BlockId, Key, usize)> {
        let (Some(Kind::Each { items, .. }), Some(view)) =
            (self.tree.get(list).map(|n| &n.kind), self.placed(list))
        else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for (key, item) in items {
            for b in self.tree.subtree(*item) {
                let part = self.tree.get(b).and_then(|n| n.mods.part);
                let at = self.placed(b).filter(|_| self.lay.words.contains_key(&b));
                if let (Some(part), Some(p)) = (part, at)
                    && p.rect.bottom().0 > view.rect.y.0
                    && p.rect.y.0 < view.rect.bottom().0
                {
                    out.push((b, *key, part));
                }
            }
        }
        out
    }

    /// The place in the words of list LIST that is nearest to AT; a point over or under the list is one at its edge.
    fn spot_near(&self, list: BlockId, at: (Lp, Lp)) -> Option<Spot> {
        let view = self.placed(list)?.rect;
        let y = at.1.0.min(view.bottom().0 - 1.0).max(view.y.0);
        let far = |b: BlockId| {
            let rect = self.placed(b).map(|p| p.rect).unwrap_or_default();
            (rect.y.0 - y).max(y - rect.bottom().0).max(0.0)
        };
        let all = self.words_in_view(list).into_iter();
        let (b, row, part) = all.min_by(|a, b| far(a.0).total_cmp(&far(b.0)))?;
        let (rect, words) = (self.placed(b)?.rect, self.lay.words.get(&b)?);
        let line = ((y - rect.y.0) / words.line.max(1.0)).floor().max(0.0) as usize;
        let line = line.min(words.lines.len().saturating_sub(1));
        let at = words.at(line, at.0.0 - rect.x.0);
        Some(Spot { row, part, at })
    }

    /// The whole text of block B.
    fn text_of_words(&self, b: BlockId) -> String {
        let rich = self.tree.get(b).and_then(|n| n.mods.rich.as_deref());
        let runs = rich.unwrap_or_default().iter();
        runs.map(|(_, words)| words.as_str()).collect()
    }

    /// The text at AT in window WINDOW, when it can be selected and a click there runs nothing.
    fn words_at(&self, window: u64, at: (Lp, Lp)) -> Option<BlockId> {
        let hit = self.hit(window, at)?;
        let nodes = hit.blocks.iter().filter_map(|b| self.tree.get(*b));
        if nodes.into_iter().any(|n| n.mods.press.is_some()) {
            return None;
        }
        let can = |b: &BlockId| self.tree.get(*b).is_some_and(|n| n.mods.part.is_some());
        hit.blocks.iter().copied().find(can)
    }

    /// Whether AT in window WINDOW is on a text that can be selected.
    pub(crate) fn on_words(&self, window: u64, at: (Lp, Lp)) -> bool {
        self.words_at(window, at).is_some()
    }

    /// The primary button went down at AT in window WINDOW for the COUNT-th time in a row: on a text of a list that can be
    /// selected a selection starts there (the second press selects the word, the third one the whole text), and the list
    /// has the keys. With EXTEND the selection that is there goes to AT. The list's group; none when AT is on no such text.
    pub fn press_words(
        &mut self,
        window: u64,
        at: (Lp, Lp),
        count: u32,
        extend: bool,
    ) -> Option<String> {
        let b = self.words_at(window, at)?;
        let (list, _) = self.row_of_block(b)?;
        let group = self.tree.get(list)?.mods.group.clone()?;
        let spot = self.spot_near(list, at)?;
        let name = (window, group.clone());
        let from = self.inp.words.get(&name).map(|w| w.0);
        let ends = match (count, from.filter(|_| extend)) {
            (_, Some(from)) => (from, spot),
            (0 | 1, None) => (spot, spot),
            (n, None) => {
                let text = self.text_of_words(b);
                let (from, to) = if n == 2 {
                    let mut words = text.split_word_bound_indices();
                    let on = words.find(|(i, w)| i + w.len() > spot.at);
                    on.map_or((spot.at, spot.at), |(i, w)| (i, i + w.len()))
                } else {
                    (0, text.len())
                };
                (Spot { at: from, ..spot }, Spot { at: to, ..spot })
            }
        };
        // one list of a window has a selection
        self.inp.words.retain(|(w, _), _| *w != window);
        self.inp.words.insert(name, ends);
        self.choose_block(window, list);
        Some(group)
    }

    /// The selection of the list of group GROUP in window WINDOW goes to the pointer at AT; whether it is another one.
    pub fn drag_words(&mut self, window: u64, group: &str, at: (Lp, Lp)) -> bool {
        let list = self.list_in_window(window, group);
        let Some(spot) = list.and_then(|l| self.spot_near(l, at)) else {
            return false;
        };
        let held = self.inp.words.get_mut(&(window, group.to_owned()));
        held.is_some_and(|w| std::mem::replace(&mut w.1, spot) != spot)
    }

    /// The pointer that drags the selection is at AT, over or under the list: the list scrolls one step, and the selection
    /// goes with it. Whether anything moved.
    pub fn scroll_words(&mut self, e: &mut Engine, window: u64, group: &str, at: (Lp, Lp)) -> bool {
        let list = self.list_in_window(window, group);
        let Some((b, rect)) = list.and_then(|b| Some((b, self.placed(b)?.rect))) else {
            return false;
        };
        let beyond = (at.1.0 - rect.bottom().0).max(0.0) - (rect.y.0 - at.1.0).max(0.0);
        if beyond == 0.0 {
            return false;
        }
        // the farther the pointer is, the faster it goes
        let step = beyond.signum() * (beyond.abs() / 4.0).clamp(2.0, 40.0);
        let moved = self.scroll_words_by(e, b, step);
        self.drag_words(window, group, at) || moved
    }

    fn scroll_words_by(&mut self, e: &mut Engine, b: BlockId, by: f32) -> bool {
        let Some(Kind::Each { list, .. }) = self.tree.get(b).map(|n| &n.kind) else {
            return false;
        };
        let list = *list;
        self.scroll_list(e, b, list, Wheel::Px(by))
    }

    /// From FROM to TO the words of the list of group GROUP in window WINDOW are selected.
    pub fn pick_words(&mut self, window: u64, group: &str, from: Spot, to: Spot) {
        self.inp.words.retain(|(w, _), _| *w != window);
        let name = (window, group.to_owned());
        self.inp.words.insert(name, (from, to));
    }

    /// Nothing is selected in the words of the list of group GROUP in window WINDOW; whether something was.
    pub fn drop_words(&mut self, window: u64, group: &str) -> bool {
        let gone = self.inp.words.remove(&(window, group.to_owned()));
        gone.is_some_and(|(from, to)| from != to)
    }

    /// Where the selection of the list of group GROUP in window WINDOW began and where it goes to.
    pub fn held_words(&self, window: u64, group: &str) -> Option<(Spot, Spot)> {
        self.inp.words.get(&(window, group.to_owned())).copied()
    }

    /// What is selected in the words of the list of group GROUP in window WINDOW: its first place and the one after its
    /// last letter. None when nothing is, or when a row of its ends is gone.
    pub fn picked_words(&self, e: &mut Engine, window: u64, group: &str) -> Option<(Spot, Spot)> {
        let (from, to) = self.held_words(window, group)?;
        let b = self.list_in_window(window, group)?;
        let place = |i: usize, s: Spot| (i, s.part, s.at);
        let a = place(self.row_index(e, b, from.row)?, from);
        let z = place(self.row_index(e, b, to.row)?, to);
        match a.cmp(&z) {
            std::cmp::Ordering::Less => Some((from, to)),
            std::cmp::Ordering::Equal => None,
            std::cmp::Ordering::Greater => Some((to, from)),
        }
    }

    /// The first place in the words that are in view in the list of group GROUP in window WINDOW.
    pub fn first_words(&self, window: u64, group: &str) -> Option<Spot> {
        let list = self.list_in_window(window, group)?;
        let (_, row, part) = self.words_in_view(list).into_iter().next()?;
        Some(Spot { row, part, at: 0 })
    }

    /// The place one line under SPOT, or over it (UP), in the list of group GROUP in window WINDOW, and the list shows it.
    /// While that line is not in view yet, the list goes on to it and the place stays.
    pub fn beside_words(
        &mut self,
        e: &mut Engine,
        window: u64,
        group: &str,
        (spot, up): (Spot, bool),
    ) -> Option<Spot> {
        let list = self.list_in_window(window, group)?;
        let all = self.words_in_view(list);
        let here = |(_, k, p): &(BlockId, Key, usize)| (*k, *p) == (spot.row, spot.part);
        let Some(at) = all.iter().position(here) else {
            // its row was scrolled away: the row comes back, and the next key goes on from there
            if let Some(i) = self.row_index(e, list, spot.row) {
                self.reveal(e, list, i);
            }
            return Some(spot);
        };
        let words = self.lay.words.get(&all[at].0)?;
        let (row, x) = words.place(spot.at);
        let x = self.placed(all[at].0)?.rect.x.0 + x;
        let by = if up { -words.line } else { words.line };
        let within = if up {
            row.checked_sub(1)
        } else {
            Some(row + 1)
        };
        let next = match within.filter(|r| *r < words.lines.len()) {
            Some(row) => Some((at, row)),
            None if up => at.checked_sub(1).map(|i| (i, usize::MAX)),
            None => Some((at + 1, 0)),
        };
        let found = next.and_then(|(i, row)| {
            let (b, key, part) = *all.get(i)?;
            let (words, rect) = (self.lay.words.get(&b)?, self.placed(b)?.rect);
            let row = row.min(words.lines.len().saturating_sub(1));
            let y = rect.y.0 + row as f32 * words.line;
            let at = words.at(row, x - rect.x.0);
            Some((Spot { row: key, part, at }, y, words.line))
        });
        let Some((next, y, line)) = found else {
            self.scroll_words_by(e, list, by);
            return Some(spot);
        };
        let view = self.placed(list)?.rect;
        let (over, under) = (view.y.0 - y, y + line - view.bottom().0);
        if over > 0.0 {
            self.scroll_words_by(e, list, -over);
        } else if under > 0.0 {
            self.scroll_words_by(e, list, under);
        }
        Some(next)
    }

    /// Where the row with the key ROW is in list block B.
    fn row_index(&self, e: &mut Engine, b: BlockId, row: Key) -> Option<usize> {
        let Some(Kind::Each { list, .. }) = self.tree.get(b).map(|n| &n.kind) else {
            return None;
        };
        let list = *list;
        list.pull(e);
        list.index_now(e, row)
    }

    /// The bytes of each built text of window WINDOW that are selected. A selection whose rows are gone is over.
    pub(crate) fn words_to_draw(
        &mut self,
        e: &mut Engine,
        window: u64,
    ) -> HashMap<BlockId, Marked> {
        let mut out = HashMap::new();
        let held = self.inp.words.keys().find(|(w, _)| *w == window);
        let Some((_, group)) = held.cloned() else {
            return out;
        };
        let Some((from, to)) = self.held_words(window, &group) else {
            return out;
        };
        let list = self.list_in_window(window, &group);
        let rows = list.and_then(|b| {
            let rows = (
                self.row_index(e, b, from.row)?,
                self.row_index(e, b, to.row)?,
            );
            Some((b, rows))
        });
        let Some((b, (first, last))) = rows else {
            self.inp.words.remove(&(window, group));
            return out;
        };
        let (mut a, mut z) = ((first, from.part, from.at), (last, to.part, to.at));
        if a > z {
            std::mem::swap(&mut a, &mut z);
        }
        let Some(Kind::Each { list, items, .. }) = self.tree.get(b).map(|n| &n.kind) else {
            return out;
        };
        let has = self.focused(window) == Some(b);
        for (key, item) in items {
            let i = list.index_now(e, *key);
            let Some(i) = i.filter(|i| (a.0..=z.0).contains(i)) else {
                continue;
            };
            for text in self.tree.subtree(*item) {
                let Some(part) = self.tree.get(text).and_then(|n| n.mods.part) else {
                    continue;
                };
                let place = (i, part);
                if place < (a.0, a.1) || place > (z.0, z.1) {
                    continue;
                }
                let start = if place == (a.0, a.1) { a.2 } else { 0 };
                let end = if place == (z.0, z.1) { z.2 } else { usize::MAX };
                if start < end {
                    out.insert(text, (start, end, has));
                }
            }
        }
        out
    }
}
