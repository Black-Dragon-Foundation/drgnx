//! What of a history is a secret (docs/develop/history.md, "What is not kept"): one pass over the entries that follows
//! each character that they put in or take out, so that a secret is found however it came and went.

use std::collections::HashSet;

use super::{CHANGE_BYTES, Entry, MASK, Why};
use crate::event::Op;
use crate::step::Step;

/// The most characters on each side of a change that are looked at for the start of a secret.
const NEAR: usize = 128;
/// The most characters on each side of a change that are judged, when a start is near.
const SPAN: usize = 512;
/// The most characters that are passed over to find those of one side: what is gone from the text stays in its place.
const PASSED: usize = 4096;
/// How far after a secret a change still goes on with it, when a part of it was not kept.
const REACH: usize = 64;
/// Above this many characters that are followed, those far from every secret and from the last change are forgotten.
const CELLS: usize = 500_000;

/// A character that a secret without a blank is made of.
fn part(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || "_-+/=".contains(ch)
}

/// A character of an entry: the entry, its edit, and the place in the text that the edit puts in or takes out.
type Place = (usize, usize, usize);

/// A character that entries put into the text or took out of it.
#[derive(Clone, Copy)]
struct Cell {
    ch: char,
    ins: Option<Place>,
    del: Option<Place>,
    secret: bool,
}

impl Cell {
    fn gone(&self) -> bool {
        self.del.is_some()
    }
}

#[derive(Clone, Copy)]
enum Item {
    Cell(usize),
    /// So many characters that no entry showed.
    Hole(usize),
}

/// The text of now, as far as the entries show it, with what they took out in its place. It is cut at the place of the
/// last change: a change near it costs no more than what it is.
#[derive(Default)]
struct Text {
    cells: Vec<Cell>,
    left: Vec<Item>,
    /// From the end: the next one is last. After it is what no entry showed.
    right: Vec<Item>,
    /// The characters of the text of now in `left`.
    at: usize,
    /// Where a secret ended when a change after it was not kept: what is typed there goes on with it.
    goes_on: Option<usize>,
    /// The characters of the entries that are secrets, of what was put in and of what was taken out.
    ins: HashSet<Place>,
    del: HashSet<Place>,
    /// Above this many cells the next forget comes.
    next: usize,
    /// The most cells that were followed at one time.
    peak: usize,
}

impl Text {
    fn seek(&mut self, to: usize) {
        while self.at > to {
            match self.left.pop() {
                Some(Item::Cell(c)) => {
                    self.at -= usize::from(!self.cells[c].gone());
                    self.right.push(Item::Cell(c));
                }
                Some(Item::Hole(n)) => {
                    let back = n.min(self.at - to);
                    self.at -= back;
                    self.right.push(Item::Hole(back));
                    if n > back {
                        self.left.push(Item::Hole(n - back));
                    }
                }
                None => break,
            }
        }
        while self.at < to {
            match self.right.pop() {
                Some(Item::Cell(c)) => {
                    self.at += usize::from(!self.cells[c].gone());
                    self.left.push(Item::Cell(c));
                }
                Some(Item::Hole(n)) => {
                    let on = n.min(to - self.at);
                    self.at += on;
                    self.left.push(Item::Hole(on));
                    if n > on {
                        self.right.push(Item::Hole(n - on));
                    }
                }
                None => {
                    self.left.push(Item::Hole(to - self.at));
                    self.at = to;
                }
            }
        }
    }

    /// The `len` characters at the place go; `took` is what they were.
    fn delete(&mut self, len: usize, took: &str, place: (usize, usize), secret: bool) {
        let mut chars = took.chars();
        let mut mine = Vec::new();
        let mut k = 0;
        while k < len {
            let next = self.right.pop();
            if let Some(Item::Cell(c)) = next
                && self.cells[c].gone()
            {
                self.left.push(Item::Cell(c));
                continue;
            }
            let ch = chars.next().unwrap_or(MASK);
            let gone = Some((place.0, place.1, k));
            let secret = secret || ch == MASK;
            let c = if let Some(Item::Cell(c)) = next {
                self.cells[c].del = gone;
                self.cells[c].secret |= secret;
                c
            } else {
                if let Some(Item::Hole(n)) = next
                    && n > 1
                {
                    self.right.push(Item::Hole(n - 1));
                }
                self.cells.push(Cell {
                    ch,
                    ins: None,
                    del: gone,
                    secret,
                });
                self.cells.len() - 1
            };
            self.left.push(Item::Cell(c));
            mine.push(c);
            k += 1;
        }
        // alone too: what stood beside it can hide the start of a secret
        self.mark_alone(took, &mine);
    }

    /// Marks the secrets that `text` holds by itself; `cells` are its characters.
    fn mark_alone(&mut self, text: &str, cells: &[usize]) {
        for span in spans_of(text) {
            for &c in cells.get(span).unwrap_or_default() {
                self.cells[c].secret = true;
            }
        }
    }

    fn insert(&mut self, put: &str, place: (usize, usize), secret: bool) -> usize {
        let first = self.cells.len();
        let mut added = 0;
        for (k, ch) in put.chars().enumerate() {
            self.cells.push(Cell {
                ch,
                ins: Some((place.0, place.1, k)),
                del: None,
                secret: secret || ch == MASK,
            });
            self.left.push(Item::Cell(self.cells.len() - 1));
            added += 1;
        }
        self.at += added;
        let mine: Vec<usize> = (first..self.cells.len()).collect();
        self.mark_alone(put, &mine);
        added
    }

    /// The characters round the place: `before` of them at most before it, `after` after it, and how many are before.
    /// `gone`: those that were taken out there, else those of the text of now.
    fn round(&self, before: usize, after: usize, gone: bool) -> (Vec<usize>, usize) {
        let side = |items: &[Item], most: usize| {
            let mut found = Vec::new();
            for (passed, item) in items.iter().rev().enumerate() {
                let Item::Cell(c) = *item else {
                    break;
                };
                if found.len() == most || passed == most + PASSED {
                    break;
                }
                if self.cells[c].gone() == gone {
                    found.push(c);
                } else if gone {
                    break;
                }
            }
            found
        };
        let mut view = side(&self.left, before);
        view.reverse();
        let split = view.len();
        view.extend(side(&self.right, after));
        (view, split)
    }

    fn string(&self, view: &[usize]) -> String {
        view.iter().map(|&c| self.cells[c].ch).collect()
    }

    /// Marks the secrets round the last change: `before` and `after` characters of it are before and after the place.
    /// `dropped`: the text holds a secret that no pattern may see whole here, so a start of one is enough.
    fn judge(&mut self, before: usize, after: usize, gone: bool, dropped: bool) {
        let (near, split) = self.round(before + NEAR, after + NEAR, gone);
        if near.is_empty() {
            return;
        }
        if stig::secret::start(&self.string(&near)).is_some() {
            let (wide, at) = self.round(before + SPAN, after + SPAN, gone);
            let text = self.string(&wide);
            let chars = |byte: usize| text[..byte].chars().count();
            for span in stig::secret::spans(&text) {
                for &c in &wide[chars(span.start)..chars(span.end)] {
                    self.cells[c].secret = true;
                }
            }
            if dropped && let Some(byte) = stig::secret::start(&text) {
                let end = (at + after).min(wide.len());
                for &c in wide.get(chars(byte)..end).unwrap_or_default() {
                    self.cells[c].secret = true;
                }
            }
        }
        self.touch(&near[split.saturating_sub(before + 1)..]);
        if gone {
            self.touch_back(&near);
        }
    }

    /// What went before a masked character without a blank is a part of its secret too: a key can go from its end, and
    /// a write can stop when only that end is masked.
    fn touch_back(&mut self, view: &[usize]) {
        for i in (1..view.len()).rev() {
            let on = self.cells[view[i]].secret && part(self.cells[view[i - 1]].ch);
            self.cells[view[i - 1]].secret |= on;
        }
    }

    /// What goes on from a masked character without a blank is a part of its secret: one half can be masked and the
    /// other one not, when a write stopped between them.
    fn touch(&mut self, view: &[usize]) {
        for i in 1..view.len() {
            if !self.cells[view[i - 1]].secret || self.cells[view[i]].secret {
                continue;
            }
            let ch = self.cells[view[i]].ch;
            if part(ch) {
                self.cells[view[i]].secret = true;
            } else if ch == '\n' || ch == '\r' {
                // the next line of a key block
                let on = view[i..]
                    .iter()
                    .skip_while(|&&c| matches!(self.cells[c].ch, '\n' | '\r'));
                let line: Vec<usize> = on
                    .take_while(|&&c| part(self.cells[c].ch))
                    .copied()
                    .collect();
                if line.len() >= 16 {
                    for c in line {
                        self.cells[c].secret = true;
                    }
                }
            }
        }
    }

    /// Takes what is marked.
    fn take_marks(&mut self) {
        for cell in self.cells.iter().filter(|c| c.secret) {
            self.ins.extend(cell.ins);
            self.del.extend(cell.del);
        }
    }

    /// Takes what is marked, and follows nothing of the text any more.
    fn end(&mut self) {
        self.take_marks();
        self.cells.clear();
        self.left.clear();
        self.right.clear();
        self.at = 0;
        self.goes_on = None;
    }

    /// A change that is not kept for its secret: what was followed ends, and the secret that was just typed goes on.
    fn drop_secret(&mut self) {
        let (last, _) = self.round(1, 0, false);
        let ends = last.first().is_some_and(|&c| self.cells[c].secret);
        let goes_on = if ends { Some(self.at) } else { self.goes_on };
        self.end();
        self.goes_on = goes_on;
    }

    /// Keeps only the characters within [`SPAN`] of a masked one that is in the text, of a start of a pattern and of the
    /// last change: of the others, those that are in the text become what no entry showed, and those that went are gone.
    /// A masked character that went is taken already, and a file that is written again and again keeps no old secret.
    fn forget(&mut self) {
        self.take_marks();
        let cursor = self.left.len();
        let mut all = std::mem::take(&mut self.left);
        all.extend(std::mem::take(&mut self.right).into_iter().rev());
        let keep = self.near(&all, cursor);
        let cells = std::mem::take(&mut self.cells);
        let mut right = Vec::new();
        for (i, item) in all.into_iter().enumerate() {
            let side = if i < cursor {
                &mut self.left
            } else {
                &mut right
            };
            let hole = match item {
                Item::Cell(c) if keep[i] => {
                    self.cells.push(cells[c]);
                    side.push(Item::Cell(self.cells.len() - 1));
                    continue;
                }
                Item::Cell(c) if cells[c].gone() => continue,
                Item::Cell(_) => 1,
                Item::Hole(n) => n,
            };
            match side.last_mut() {
                Some(Item::Hole(n)) => *n += hole,
                _ => side.push(Item::Hole(hole)),
            }
        }
        right.reverse();
        self.right = right;
    }

    /// Which of `all` are within [`SPAN`] of what a later change can need; the last change is before `all[cursor]`.
    fn near(&self, all: &[Item], cursor: usize) -> Vec<bool> {
        let mut anchor = vec![false; all.len()];
        // the text of now, and what went at one place, each with the place of each character
        let mut now = (String::new(), Vec::new());
        let mut gone = (String::new(), Vec::new());
        let starts = |(text, places): &mut (String, Vec<usize>), anchor: &mut [bool]| {
            let (mut from, mut chars, mut counted) = (0, 0, 0);
            while let Some(found) = stig::secret::start(&text[from..]) {
                let byte = from + found;
                chars += text[counted..byte].chars().count();
                counted = byte;
                anchor[places[chars]] = true;
                from = byte + 1;
            }
            text.clear();
            places.clear();
        };
        for (i, item) in all.iter().enumerate() {
            let Item::Cell(c) = *item else {
                starts(&mut now, &mut anchor);
                starts(&mut gone, &mut anchor);
                continue;
            };
            let cell = &self.cells[c];
            anchor[i] |= cell.secret;
            let side = if cell.gone() {
                &mut gone
            } else {
                starts(&mut gone, &mut anchor);
                &mut now
            };
            side.0.push(cell.ch);
            side.1.push(i);
        }
        starts(&mut now, &mut anchor);
        starts(&mut gone, &mut anchor);
        for (i, item) in all.iter().enumerate() {
            if let Item::Cell(c) = *item
                && self.cells[c].gone()
                && self.cells[c].secret
            {
                anchor[i] = false;
            }
        }
        for i in [cursor.saturating_sub(1), cursor] {
            if let Some(a) = anchor.get_mut(i) {
                *a = true;
            }
        }
        let mut keep = anchor.clone();
        let mut reach = |i: usize, left: &mut usize| {
            if anchor[i] {
                *left = SPAN + 1;
            }
            keep[i] |= *left > 0;
            *left = left.saturating_sub(1);
        };
        let mut left = 0;
        (0..all.len()).for_each(|i| reach(i, &mut left));
        left = 0;
        (0..all.len()).rev().for_each(|i| reach(i, &mut left));
        keep
    }

    /// Marks what goes on with the secret before a change that was not kept: `added` characters came at `at`, and
    /// `gone` ones went.
    fn follow_secret(&mut self, at: usize, gone: usize, added: usize) {
        let Some(end) = self.goes_on else {
            return;
        };
        if at >= end && at <= end + REACH {
            let (view, split) = self.round(added, 0, false);
            let typed = &view[..split];
            let parts = typed
                .iter()
                .take_while(|&&c| part(self.cells[c].ch))
                .count();
            for &c in &typed[..parts] {
                self.cells[c].secret = true;
            }
            if added > 0 {
                self.goes_on = (parts == added).then_some(at + added);
            }
        } else if at < end && gone > 0 {
            self.goes_on = None;
        }
    }

    /// At `at`, `gone` characters that were `took` go and `put` comes.
    fn change(
        &mut self,
        at: usize,
        (gone, took): (usize, &str),
        put: &str,
        place: (usize, usize),
        flags: (bool, bool),
        dropped: bool,
    ) {
        self.seek(at);
        self.delete(gone, took, place, flags.0);
        // before the new text stands in front of what went
        if gone > 0 {
            self.judge(gone, gone, true, dropped);
        }
        let added = self.insert(put, place, flags.1);
        self.follow_secret(at, gone, added);
        // also after a deletion: what stood apart stands together now
        self.judge(added, 0, false, dropped);
        self.peak = self.peak.max(self.cells.len());
    }

    /// Forgets what is far, when too much is followed; the next time from what is left.
    fn bound(&mut self, limit: usize) {
        if self.cells.len() > self.next.max(limit) {
            self.forget();
            self.next = self.cells.len() + limit / 8;
        }
    }
}

/// The characters of `text` that are secrets by themselves, as ranges.
fn spans_of(text: &str) -> Vec<std::ops::Range<usize>> {
    if stig::secret::start(text).is_none() {
        return Vec::new();
    }
    let chars = |byte: usize| text[..byte].chars().count();
    let spans = stig::secret::spans(text).into_iter();
    spans.map(|s| chars(s.start)..chars(s.end)).collect()
}

/// `text` with [`MASK`] at each character that `places` names; none when it names none.
fn covered(text: &str, places: &HashSet<Place>, entry: usize, edit: usize) -> Option<String> {
    if places.is_empty() {
        return None;
    }
    let mut some = false;
    let out = text
        .chars()
        .enumerate()
        .map(|(k, c)| {
            let hit = places.contains(&(entry, edit, k));
            some |= hit && c != MASK;
            if hit { MASK } else { c }
        })
        .collect();
    some.then_some(out)
}

/// Writes [`MASK`] over every character of `entries` that is a part of a secret, and says which entry is the first that
/// it changed. `dropped`: the entries from this one on are of a text that holds a secret and are not kept.
pub(super) fn mask(entries: &mut [Entry], dropped: Option<usize>) -> Option<usize> {
    pass(entries, dropped, CELLS).0
}

/// [`mask`] with `limit` cells before a forget; also the most cells that it followed.
fn pass(entries: &mut [Entry], dropped: Option<usize>, limit: usize) -> (Option<usize>, usize) {
    let mut text = Text::default();
    // the hash of the text that the last entry with one says
    let mut known = None;
    for (i, e) in entries.iter().enumerate() {
        let dropped = dropped.is_some_and(|from| i >= from);
        match e {
            // too large to follow (the owner keeps a gap for it): each of its texts is judged by itself
            Entry::Step(s) if too_large(s) => {
                text.end();
                for (j, e) in s.edits.iter().enumerate() {
                    let del = spans_of(&e.del).into_iter().flatten();
                    text.del.extend(del.map(|k| (i, j, k)));
                    let ins = spans_of(&e.ins).into_iter().flatten();
                    text.ins.extend(ins.map(|k| (i, j, k)));
                }
            }
            Entry::Step(s) => {
                for (j, e) in s.edits.iter().enumerate() {
                    let gone = (e.del.chars().count(), e.del.as_str());
                    text.change(e.at, gone, &e.ins, (i, j), e.secret, dropped);
                    text.bound(limit);
                }
            }
            Entry::Other(ev) => match &ev.op {
                Op::Insert { pos, text: put, .. } => {
                    text.change(*pos, (0, ""), put, (i, 0), (false, false), dropped);
                    text.bound(limit);
                }
                Op::Delete {
                    pos,
                    len,
                    text: took,
                    ..
                } => {
                    text.change(*pos, (*len, took), "", (i, 0), (false, false), dropped);
                    text.bound(limit);
                }
                _ => {}
            },
            Entry::Saved { hash, .. } | Entry::Moved { hash, .. } => known = Some(*hash),
            Entry::Base { hash, .. } => {
                if known.is_some_and(|k| k != *hash) {
                    text.end();
                }
                known = Some(*hash);
            }
            // a change that was not kept: what follows it is judged alone
            Entry::Gap {
                why: Why::Secret, ..
            } => text.drop_secret(),
            Entry::Gap { .. } => text.end(),
        }
    }
    text.end();
    let Text { ins, del, peak, .. } = text;
    let marked = ins.iter().chain(&del).map(|p| p.0).min();
    let mut changed: Option<usize> = None;
    for (i, e) in entries
        .iter_mut()
        .enumerate()
        .skip(marked.unwrap_or(usize::MAX))
    {
        let mut now = false;
        match e {
            Entry::Step(s) => {
                for (j, e) in s.edits.iter_mut().enumerate() {
                    if let Some(masked) = covered(&e.del, &del, i, j) {
                        e.del = masked;
                        e.secret.0 = true;
                        now = true;
                    }
                    if let Some(masked) = covered(&e.ins, &ins, i, j) {
                        e.ins = masked;
                        e.secret.1 = true;
                        now = true;
                    }
                }
            }
            Entry::Other(ev) => match &mut ev.op {
                Op::Insert { text, .. } => {
                    if let Some(masked) = covered(text, &ins, i, 0) {
                        *text = masked;
                        now = true;
                    }
                }
                Op::Delete { text, .. } => {
                    if let Some(masked) = covered(text, &del, i, 0) {
                        *text = masked;
                        now = true;
                    }
                }
                _ => {}
            },
            _ => {}
        }
        if now {
            changed = changed.or(Some(i));
        }
    }
    (changed, peak)
}

/// A step that is not kept for its size.
pub(super) fn too_large(s: &Step) -> bool {
    let bytes: usize = s.edits.iter().map(|e| e.del.len() + e.ins.len()).sum();
    bytes > CHANGE_BYTES
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;
    use crate::step::{StepEdit, StepKind};
    use crate::{DocId, Event, EventId, Version, WriterId};

    /// A text and the steps that made it.
    #[derive(Default)]
    struct Doc {
        chars: Vec<char>,
        entries: Vec<Entry>,
    }

    impl Doc {
        fn edit(&mut self, at: usize, del: usize, ins: &str) {
            let del: String = self.chars.splice(at..at + del, ins.chars()).collect();
            let seq = self.entries.len() as u64;
            self.entries.push(Entry::Step(Step {
                doc: DocId(1),
                first: EventId {
                    writer: WriterId([1; 16]),
                    seq,
                },
                parents: Version(Vec::new()),
                time_ms: seq,
                kind: StepKind::Typed { continues: false },
                user: true,
                made: crate::Made::Other,
                group: None,
                line: 0,
                edits: vec![StepEdit {
                    at,
                    del,
                    ins: ins.into(),
                    secret: (false, false),
                }],
                before: Vec::new(),
                after: Vec::new(),
            }));
        }

        fn typed(&mut self, at: usize, s: &str) {
            for (i, c) in s.chars().enumerate() {
                self.edit(at + i, 0, &c.to_string());
            }
        }

        fn masked(&self) -> Vec<Entry> {
            let mut all = self.entries.clone();
            mask(&mut all, None);
            all
        }
    }

    /// What each entry puts in and takes out.
    fn texts(entries: &[Entry]) -> Vec<String> {
        let mut out = Vec::new();
        for e in entries {
            match e {
                Entry::Step(s) => {
                    out.extend(s.edits.iter().flat_map(|e| [e.del.clone(), e.ins.clone()]));
                }
                Entry::Other(ev) => match &ev.op {
                    Op::Insert { text, .. } | Op::Delete { text, .. } => out.push(text.clone()),
                    _ => {}
                },
                _ => {}
            }
        }
        out
    }

    fn other(op: Op) -> Entry {
        Entry::Other(Event {
            id: EventId {
                writer: WriterId([2; 16]),
                seq: 1,
            },
            parents: Version(Vec::new()),
            task: None,
            time_ms: 1,
            op,
        })
    }

    /// The letters of the keys of the tests, which no other text of them has.
    fn key() -> String {
        format!("AKIA{}", "QZJXVKBD".repeat(2))
    }

    fn no_key(entries: &[Entry]) {
        let all = texts(entries).concat();
        assert!(!all.contains(|c: char| c.is_ascii_uppercase()), "{all:?}");
    }

    #[test]
    fn a_key_that_a_deletion_completes_is_masked() {
        let mut d = Doc::default();
        let key = key();
        d.typed(0, &format!("{}7{}", &key[..12], &key[12..]));
        d.edit(12, 1, "");
        no_key(&d.masked());
    }

    #[test]
    fn a_key_block_is_found_over_its_line_ends() {
        let mut d = Doc::default();
        // in two pieces: the source is public
        d.edit(0, 0, concat!("-----BEGIN ", "RSA PRIVATE KEY-----\n"));
        let at = d.chars.len();
        d.edit(at, 0, "QZJXVKBD");
        d.edit(at + 8, 0, "QZJXVKBDQZ\nJXV");
        let all = texts(&d.masked()).concat();
        assert!(!all.contains("QZ") && !all.contains("JXV"), "{all:?}");
        assert!(!all.contains("BEGIN"), "{all:?}");
    }

    #[test]
    fn what_goes_on_from_a_masked_half_is_masked() {
        let mut d = Doc::default();
        d.edit(0, 0, &MASK.to_string().repeat(10));
        d.typed(10, &key()[10..]);
        no_key(&d.masked());
    }

    #[test]
    fn a_key_that_an_agent_deletes_is_masked() {
        let mut all = vec![other(Op::Delete {
            doc: DocId(1),
            pos: 4,
            len: 20,
            text: key(),
        })];
        mask(&mut all, None);
        no_key(&all);
    }

    #[test]
    fn a_key_of_the_file_that_is_removed_letter_by_letter_is_masked() {
        let mut d = Doc {
            chars: key().chars().collect(),
            entries: Vec::new(),
        };
        while !d.chars.is_empty() {
            d.edit(d.chars.len() - 1, 1, "");
        }
        no_key(&d.masked());
    }

    #[test]
    fn the_places_of_a_key_follow_the_changes_of_others() {
        let mut d = Doc::default();
        d.typed(0, &key());
        let line = "one two three four five \n";
        d.entries.push(other(Op::Insert {
            doc: DocId(1),
            pos: 0,
            text: line.into(),
        }));
        d.chars.splice(0..0, line.chars());
        // a normal word where the key was, then the key from its end
        d.edit(4, 4, "");
        let end = d.chars.len();
        for i in 0..20 {
            d.edit(end - 1 - i, 1, "");
        }
        let all = d.masked();
        no_key(&all);
        assert!(
            texts(&all).contains(&"two ".to_owned()),
            "{:?}",
            texts(&all)
        );
    }

    #[test]
    fn only_the_characters_of_a_secret_are_masked() {
        let mut d = Doc::default();
        let lines = "a line of text\n".repeat(30);
        d.edit(0, 0, &format!("{lines}k = {} # a note\n{lines}", key()));
        d.edit(0, 0, "x");
        let all = texts(&d.masked()).concat();
        let covered = MASK.to_string().repeat(20);
        assert_eq!(all, format!("{lines}k = {covered} # a note\n{lines}x"));
    }

    #[test]
    fn a_key_typed_at_many_places_apart_is_one() {
        let mut d = Doc::default();
        let key = key();
        d.edit(0, 0, &"\n ".repeat(80));
        d.typed(0, &key[..10]);
        for place in 0..70 {
            let at = d.chars.len() - 1 - place;
            d.edit(at, 0, "z");
        }
        d.typed(10, &key[10..]);
        no_key(&d.masked());
    }

    /// A file that had `text` at the open: no entry shows it.
    fn opened(text: &str) -> Doc {
        Doc {
            chars: text.chars().collect(),
            entries: Vec::new(),
        }
    }

    #[test]
    fn a_key_that_a_paste_replaces_is_masked() {
        let mut d = opened(&format!("k = {}", key()));
        d.edit(4, 20, "something else");
        no_key(&d.masked());
    }

    #[test]
    fn a_key_on_a_line_that_the_disk_changes_is_masked() {
        let mut d = opened(&format!("k = {}\n", key()));
        d.edit(0, d.chars.len(), "k = nothing\n");
        no_key(&d.masked());
    }

    #[test]
    fn a_key_is_masked_after_a_letter_before_it_came_and_went() {
        let mut d = opened(&format!("k = {}", key()));
        d.edit(4, 0, "x");
        d.edit(4, 1, "");
        d.edit(4, 20, "");
        no_key(&d.masked());
    }

    #[test]
    fn a_key_that_is_pasted_after_a_letter_is_masked() {
        let mut d = opened("x");
        d.edit(1, 0, &key());
        no_key(&d.masked());
    }

    #[test]
    fn a_key_that_goes_from_its_end_after_a_stopped_write_is_masked() {
        let key = key();
        let mut d = opened(&key);
        for at in (0..key.len()).rev() {
            d.edit(at, 1, "");
        }
        // the older pack was written with its masks, the newer one was not
        let mut kept = d.masked();
        kept.truncate(13);
        kept.extend_from_slice(&d.entries[13..]);
        mask(&mut kept, None);
        no_key(&kept);
    }

    #[test]
    fn the_cells_of_a_file_rewritten_many_times_stay_under_the_bound() {
        let (size, limit) = (50_000, 50_000);
        let text = |n: usize| {
            let line = format!("line {} of words\n", n % 10);
            format!("k = {}\n{}", key(), line.repeat(size / line.len()))
        };
        let mut d = opened(&text(0));
        for n in 1..=100 {
            d.edit(0, d.chars.len(), &text(n));
        }
        let (_, peak) = pass(&mut d.entries, None, limit);
        // one change takes out a text and puts one in
        assert!(peak <= limit + 2 * (size + 30), "{peak}");
        no_key(&d.entries);
    }

    #[derive(Clone, Debug)]
    enum Does {
        Key,
        Paste(usize),
        Wrong,
        Word(u8),
        Far(u8),
        Agent(u8),
        Remove,
        Replace,
        ReplacedByAgent,
        RemoveByLetter,
        Gap,
    }

    fn does() -> impl Strategy<Value = Does> {
        prop_oneof![
            6 => Just(Does::Key),
            1 => (2usize..8).prop_map(Does::Paste),
            1 => Just(Does::Wrong),
            2 => any::<u8>().prop_map(Does::Word),
            1 => any::<u8>().prop_map(Does::Far),
            1 => any::<u8>().prop_map(Does::Agent),
            1 => Just(Does::Remove),
            1 => Just(Does::Replace),
            1 => Just(Does::ReplacedByAgent),
            1 => Just(Does::RemoveByLetter),
            1 => Just(Does::Gap),
        ]
    }

    fn letter(n: u8) -> String {
        let c = if n.is_multiple_of(5) {
            ' '
        } else {
            char::from(b'a' + n % 26)
        };
        c.to_string()
    }

    impl Doc {
        fn agent_puts(&mut self, at: usize, text: &str) {
            self.chars.splice(at..at, text.chars());
            self.entries.push(other(Op::Insert {
                doc: DocId(1),
                pos: at,
                text: text.into(),
            }));
        }

        fn agent_takes(&mut self, at: usize, len: usize) {
            let text = self.chars.drain(at..at + len).collect();
            self.entries.push(other(Op::Delete {
                doc: DocId(1),
                pos: at,
                len,
                text,
            }));
        }
    }

    /// A key at the start of a file, then a line of words and more lines: the key is in the file at the open or comes
    /// in typed or pasted, and can be replaced or removed.
    fn story(at_open: bool, does: &[Does]) -> Doc {
        let key = key();
        let mut d = opened(&format!("{}\n ", if at_open { key.as_str() } else { "" }));
        // the characters of the key, or of what replaced it, before the line end
        let mut head = if at_open { key.len() } else { 0 };
        let mut left = !at_open;
        let mut removed = false;
        d.edit(d.chars.len(), 0, &"ab cd ef gh\n".repeat(120));
        for does in does {
            // a start of less than four letters is no start yet: nothing moves far away from it
            let near = left && head < 4;
            let whole = !removed && head == key.len();
            match *does {
                Does::Key if left && head < key.len() => {
                    d.edit(head, 0, &key[head..=head]);
                    head += 1;
                }
                Does::Paste(n) if left && head < key.len() => {
                    let to = (head + n).min(key.len());
                    d.edit(head, 0, &key[head..to]);
                    head = to;
                }
                Does::Wrong if left && head < key.len() => {
                    d.edit(head, 0, "7");
                    d.edit(head, 1, "");
                }
                Does::Word(n) => d.edit(head + 2, 0, &letter(n)),
                Does::Far(n) if !near => d.edit(d.chars.len(), 0, &letter(n)),
                Does::Agent(n) if !near => d.agent_puts(d.chars.len(), &letter(n)),
                Does::Remove if !near => d.edit(d.chars.len() - 1, 1, ""),
                Does::Replace if whole => {
                    d.edit(0, head, "zz");
                    (head, left, removed) = (2, false, true);
                }
                Does::ReplacedByAgent if whole => {
                    d.agent_takes(0, head);
                    d.agent_puts(0, "zz");
                    (head, left, removed) = (2, false, true);
                }
                Does::RemoveByLetter if whole => {
                    for at in (0..head).rev() {
                        d.edit(at, 1, "");
                    }
                    (head, left, removed) = (0, false, true);
                }
                Does::Gap if head == 0 || head == key.len() || removed => {
                    d.entries.push(Entry::Gap {
                        time_ms: 0,
                        why: Why::TooLarge,
                    });
                }
                _ => {}
            }
        }
        if left && head < key.len() {
            d.edit(head, 0, &key[head..]);
        }
        d
    }

    proptest! {
        /// A key among other changes, taken into packs in pieces, with a stop between the writes of two packs.
        #[test]
        fn a_planted_key_is_in_nothing_that_is_taken(
            at_open in any::<bool>(),
            does in prop::collection::vec(does(), 0..60),
            cuts in prop::collection::vec(1usize..12, 1..20),
            stop in 0usize..20,
        ) {
            let d = story(at_open, &does);
            let mut kept: Vec<Entry> = Vec::new();
            let mut rest = d.entries.as_slice();
            for (i, &n) in cuts.iter().chain(std::iter::repeat(&12)).enumerate() {
                if rest.is_empty() {
                    break;
                }
                let (new, after) = rest.split_at(n.min(rest.len()));
                rest = after;
                let mut all = kept.clone();
                all.extend_from_slice(new);
                mask(&mut all, None);
                if i == stop {
                    // the older part is written, the newer is not: the journal gives it again
                    all.truncate(kept.len());
                    all.extend_from_slice(new);
                    mask(&mut all, None);
                }
                kept = all;
            }
            no_key(&kept);
            let (mut few, mut all) = (d.entries.clone(), d.entries.clone());
            pass(&mut few, None, 16);
            pass(&mut all, None, usize::MAX);
            no_key(&all);
            prop_assert_eq!(&few, &all);
            // a reader masks what was taken once more
            let mut again = kept.clone();
            mask(&mut again, None);
            prop_assert_eq!(again.len(), d.entries.len());
            for (got, was) in texts(&again).iter().zip(texts(&d.entries)) {
                prop_assert_eq!(got.chars().count(), was.chars().count());
                for (g, w) in got.chars().zip(was.chars()) {
                    let of_key = w.is_ascii_uppercase() || w == '7';
                    prop_assert!(g == w || (g == MASK && of_key), "{:?} {:?}", got, was);
                }
            }
        }
    }
}
