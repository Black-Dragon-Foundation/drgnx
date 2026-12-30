//! What of a history is a secret (docs/develop/history.md, "What is not kept"): one pass over the entries that follows
//! each character that they put in or take out, so that a secret is found however it came and went.

use std::collections::HashSet;

use super::{Entry, MASK, Why};
use crate::event::Op;

/// The most characters on each side of a change that are looked at for the start of a secret.
const NEAR: usize = 128;
/// The most characters on each side of a change that are judged, when a start is near.
const SPAN: usize = 512;
/// The most characters that are passed over to find those of one side: what is gone from the text stays in its place.
const PASSED: usize = 4096;
/// How far after a secret a change still goes on with it, when a part of it was not kept.
const REACH: usize = 64;

/// A character that a secret without a blank is made of.
fn part(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || "_-+/=".contains(ch)
}

/// A character of an entry: the entry, its edit, and the place in the text that the edit puts in or takes out.
type Place = (usize, usize, usize);

/// A character that entries put into the text or took out of it.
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
            k += 1;
        }
    }

    fn insert(&mut self, put: &str, place: (usize, usize), secret: bool) -> usize {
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

    /// Takes what is marked, and follows nothing of the text any more.
    fn harvest(&mut self, ins: &mut HashSet<Place>, del: &mut HashSet<Place>) {
        for cell in self.cells.iter().filter(|c| c.secret) {
            ins.extend(cell.ins);
            del.extend(cell.del);
        }
        *self = Text::default();
    }

    /// A change that is not kept for its secret: what was followed ends, and the secret that was just typed goes on.
    fn drop_secret(&mut self, ins: &mut HashSet<Place>, del: &mut HashSet<Place>) {
        let (last, _) = self.round(1, 0, false);
        let ends = last.first().is_some_and(|&c| self.cells[c].secret);
        let goes_on = if ends { Some(self.at) } else { self.goes_on };
        self.harvest(ins, del);
        self.goes_on = goes_on;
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
        let added = self.insert(put, place, flags.1);
        self.follow_secret(at, gone, added);
        if gone > 0 {
            self.judge(gone, gone, true, dropped);
        }
        // also after a deletion: what stood apart stands together now
        self.judge(added, 0, false, dropped);
    }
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
            some |= hit;
            if hit { MASK } else { c }
        })
        .collect();
    some.then_some(out)
}

/// Writes [`MASK`] over every character of `entries` that is a part of a secret. `dropped`: the entries from this one on
/// are of a text that holds a secret and are not kept.
pub(super) fn mask(entries: &mut [Entry], dropped: Option<usize>) {
    let mut text = Text::default();
    let (mut ins, mut del) = (HashSet::new(), HashSet::new());
    // the hash of the text that the last entry with one says
    let mut known = None;
    for (i, e) in entries.iter().enumerate() {
        let dropped = dropped.is_some_and(|from| i >= from);
        match e {
            Entry::Step(s) => {
                for (j, e) in s.edits.iter().enumerate() {
                    let gone = (e.del.chars().count(), e.del.as_str());
                    text.change(e.at, gone, &e.ins, (i, j), e.secret, dropped);
                }
            }
            Entry::Other(ev) => match &ev.op {
                Op::Insert { pos, text: put, .. } => {
                    text.change(*pos, (0, ""), put, (i, 0), (false, false), dropped);
                }
                Op::Delete {
                    pos,
                    len,
                    text: took,
                    ..
                } => text.change(*pos, (*len, took), "", (i, 0), (false, false), dropped),
                _ => {}
            },
            Entry::Saved { hash, .. } | Entry::Moved { hash, .. } => known = Some(*hash),
            Entry::Base { hash, .. } => {
                if known.is_some_and(|k| k != *hash) {
                    text.harvest(&mut ins, &mut del);
                }
                known = Some(*hash);
            }
            // a change that was not kept: what follows it is judged alone
            Entry::Gap {
                why: Why::Secret, ..
            } => text.drop_secret(&mut ins, &mut del),
            Entry::Gap { .. } => text.harvest(&mut ins, &mut del),
        }
    }
    text.harvest(&mut ins, &mut del);
    for (i, e) in entries.iter_mut().enumerate() {
        match e {
            Entry::Step(s) => {
                for (j, e) in s.edits.iter_mut().enumerate() {
                    if let Some(masked) = covered(&e.del, &del, i, j) {
                        e.del = masked;
                        e.secret.0 = true;
                    }
                    if let Some(masked) = covered(&e.ins, &ins, i, j) {
                        e.ins = masked;
                        e.secret.1 = true;
                    }
                }
            }
            Entry::Other(ev) => match &mut ev.op {
                Op::Insert { text, .. } => {
                    if let Some(masked) = covered(text, &ins, i, 0) {
                        *text = masked;
                    }
                }
                Op::Delete { text, .. } => {
                    if let Some(masked) = covered(text, &del, i, 0) {
                        *text = masked;
                    }
                }
                _ => {}
            },
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;
    use crate::step::{Step, StepEdit, StepKind};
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

    #[derive(Clone, Debug)]
    enum Does {
        Key,
        Wrong,
        Word(u8),
        Remove,
    }

    fn does() -> impl Strategy<Value = Does> {
        prop_oneof![
            6 => Just(Does::Key),
            1 => Just(Does::Wrong),
            3 => any::<u8>().prop_map(Does::Word),
            1 => Just(Does::Remove),
        ]
    }

    fn word(d: &mut Doc, n: u8) {
        let c = if n.is_multiple_of(5) {
            ' '
        } else {
            char::from(b'a' + n % 26)
        };
        d.edit(d.chars.len(), 0, &c.to_string());
    }

    proptest! {
        /// A key among other typing, taken into packs in pieces, with a stop between the writes of two packs.
        #[test]
        fn a_planted_key_is_in_nothing_that_is_taken(
            does in prop::collection::vec(does(), 0..60),
            cuts in prop::collection::vec(1usize..12, 1..20),
            stop in 0usize..20,
        ) {
            let key: Vec<char> = key().chars().collect();
            let mut d = Doc::default();
            // the words stand on a line of their own, which starts with a blank
            d.edit(0, 0, "\n ");
            let mut typed = 0;
            for does in does {
                match does {
                    Does::Key if typed < key.len() => {
                        d.edit(typed, 0, &key[typed].to_string());
                        typed += 1;
                    }
                    Does::Wrong if typed < key.len() => {
                        d.edit(typed, 0, "7");
                        d.edit(typed, 1, "");
                    }
                    Does::Word(n) => word(&mut d, n),
                    Does::Remove if d.chars.len() > typed + 2 => d.edit(d.chars.len() - 1, 1, ""),
                    _ => word(&mut d, 1),
                }
            }
            while typed < key.len() {
                d.edit(typed, 0, &key[typed].to_string());
                typed += 1;
            }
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
            no_key(&d.masked());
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
