//! A text that the user deletes everywhere, in the changes of a file: which characters of them are it, and which files
//! have it.
//!
//! The changes are played from the first to the last with a number for each character, so the text is found by its place:
//! one that was typed key by key, or that went in parts, is found whole, and the same characters at another place stay.
//! What a file had before its first change is known as far as a change took it away.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::{Path, PathBuf};

use super::{Entry, MASK, NAME, pack_entries, packs_in};
use crate::event::{DocId, Op, Record};
use crate::journal::{self, Journal};

/// Characters that stand one after the other: their numbers go up by one.
#[derive(Clone, Copy)]
struct Run {
    from: u64,
    len: u64,
}

/// The numbers from here on are those of characters that a change put in; the others were there before.
const CAME: u64 = 1 << 63;
/// The most characters of a text that was there before.
const TEXT: u64 = 1 << 32;

/// The text at one moment, as the numbers of its characters. It has no end: how long the file was is not known.
struct Text(Vec<Run>);

impl Text {
    /// The `n`th text that nothing is known of.
    fn unknown(n: u64) -> Text {
        Text(vec![Run {
            from: n * TEXT,
            len: TEXT,
        }])
    }

    /// Which run starts at the place `at`: the one that goes over it is cut in two.
    fn cut(&mut self, at: u64) -> usize {
        let mut left = at;
        for i in 0..self.0.len() {
            let run = self.0[i];
            if left == 0 {
                return i;
            }
            if left < run.len {
                self.0[i].len = left;
                let rest = Run {
                    from: run.from + left,
                    len: run.len - left,
                };
                self.0.insert(i + 1, rest);
                return i + 1;
            }
            left -= run.len;
        }
        self.0.len()
    }

    /// `del` characters at `at` give way to `ins`. What went.
    fn change(&mut self, at: u64, del: u64, ins: Run) -> Vec<Run> {
        let i = self.cut(at);
        let j = self.cut(at + del);
        let came = (ins.len > 0).then_some(ins);
        let went = self.0.splice(i..j, came).collect();
        // a run of typing stays one run
        for k in [i + 1, i] {
            if k > 0 && k < self.0.len() && self.0[k - 1].from + self.0[k - 1].len == self.0[k].from
            {
                self.0[k - 1].len += self.0[k].len;
                self.0.remove(k);
            }
        }
        went
    }

    /// The numbers of the characters from the place `from` to `to`.
    fn numbers(&self, from: u64, to: u64) -> Vec<u64> {
        let mut out = Vec::new();
        let mut at = 0;
        for run in &self.0 {
            if at >= to {
                break;
            }
            let first = from.saturating_sub(at).min(run.len);
            let end = (to - at).min(run.len);
            out.extend((first..end).map(|n| run.from + n));
            at += run.len;
        }
        out
    }
}

/// One change of a text, of the entry and the edit with these numbers.
struct Change<'a> {
    entry: usize,
    edit: usize,
    at: u64,
    del: &'a str,
    ins: &'a str,
}

fn chars(s: &str) -> u64 {
    s.chars().count() as u64
}

/// The changes of `entries`, in order. None: what follows is made on a text that nothing says.
fn changes(entries: &[Entry]) -> Vec<Option<Change<'_>>> {
    let mut out = Vec::new();
    let mut known = None;
    for (entry, e) in entries.iter().enumerate() {
        match e {
            Entry::Step(s) => {
                known = None;
                out.extend(s.edits.iter().enumerate().map(|(edit, e)| {
                    Some(Change {
                        entry,
                        edit,
                        at: e.at as u64,
                        del: &e.del,
                        ins: &e.ins,
                    })
                }));
            }
            Entry::Other(ev) => {
                known = None;
                let (at, del, ins) = match &ev.op {
                    Op::Insert { pos, text, .. } => (*pos, "", text.as_str()),
                    Op::Delete { pos, text, .. } => (*pos, text.as_str(), ""),
                    _ => continue,
                };
                out.push(Some(Change {
                    entry,
                    edit: 0,
                    at: at as u64,
                    del,
                    ins,
                }));
            }
            Entry::Saved { hash, .. } => known = Some(*hash),
            // the step that takes the new text follows
            Entry::Moved { .. } => known = None,
            Entry::Base { hash, .. } => {
                if known.is_some_and(|k| k != *hash) {
                    out.push(None);
                }
                known = Some(*hash);
            }
            Entry::Gap { .. } => {
                known = None;
                out.push(None);
            }
        }
    }
    out
}

/// Plays the changes. `look` sees the text before and after each one, with the place and the length of what goes or came;
/// `did` gets the characters that went and those that came.
fn play(
    changes: &[Option<Change<'_>>],
    mut look: impl FnMut(&Text, u64, u64),
    mut did: impl FnMut(usize, Vec<Run>, Run),
) {
    let mut texts = 0;
    let mut text = Text::unknown(0);
    let mut came = CAME;
    for (i, change) in changes.iter().enumerate() {
        let Some(c) = change else {
            texts += 1;
            text = Text::unknown(texts);
            continue;
        };
        let (del, len) = (chars(c.del), chars(c.ins));
        look(&text, c.at, del);
        let ins = Run { from: came, len };
        let went = text.change(c.at, del, ins);
        came += len;
        look(&text, c.at, len);
        did(i, went, ins);
    }
}

/// The characters that are known: those that came, by their number, and those that were there and went, by the first
/// number of their run.
#[derive(Default)]
struct Known {
    came: Vec<char>,
    went: BTreeMap<u64, Vec<char>>,
}

impl Known {
    fn of(&self, number: u64) -> Option<char> {
        if number >= CAME {
            return self.came.get((number - CAME) as usize).copied();
        }
        let (from, run) = self.went.range(..=number).next_back()?;
        run.get((number - from) as usize).copied()
    }
}

/// The new text of a side of a change that has characters of the needle; none for a side that has none.
type Side = Option<String>;

/// What `needle` is of `entries`: for each entry and edit that has some of it, the two sides with [`MASK`] in its place.
fn found(entries: &[Entry], needle: &str) -> Vec<(usize, usize, Side, Side)> {
    let needle: Vec<char> = needle.chars().collect();
    if needle.is_empty() {
        return Vec::new();
    }
    let changes = changes(entries);
    let mut known = Known::default();
    let mut sides: Vec<(usize, Vec<Run>, Run)> = Vec::with_capacity(changes.len());
    play(
        &changes,
        |_, _, _| {},
        |i, went, came| {
            if let Some(c) = &changes[i] {
                known.came.extend(c.ins.chars());
                let mut del = c.del.chars();
                for run in &went {
                    let of: Vec<char> = del.by_ref().take(run.len as usize).collect();
                    if run.from < CAME {
                        known.went.insert(run.from, of);
                    }
                }
            }
            sides.push((i, went, came));
        },
    );
    let mut hit: HashSet<u64> = HashSet::new();
    let beside = needle.len() as u64 - 1;
    play(
        &changes,
        |text, at, len| {
            let near = text.numbers(at.saturating_sub(beside), at + len + beside);
            for part in near.windows(needle.len()) {
                if part
                    .iter()
                    .zip(&needle)
                    .all(|(n, c)| known.of(*n) == Some(*c))
                {
                    hit.extend(part);
                }
            }
        },
        |_, _, _| {},
    );
    if hit.is_empty() {
        return Vec::new();
    }
    let masked = |text: &str, runs: &[Run]| -> Side {
        let numbers = runs.iter().flat_map(|r| r.from..r.from + r.len);
        let mut some = false;
        let new = text
            .chars()
            .zip(numbers)
            .map(|(c, n)| {
                let it = hit.contains(&n);
                some |= it;
                if it { MASK } else { c }
            })
            .collect();
        some.then_some(new)
    };
    sides
        .iter()
        .filter_map(|(i, went, came)| {
            let c = changes[*i].as_ref()?;
            let (del, ins) = (masked(c.del, went), masked(c.ins, &[*came]));
            (del.is_some() || ins.is_some()).then_some((c.entry, c.edit, del, ins))
        })
        .collect()
}

/// Writes [`MASK`] over each character of `needle` in `entries`. Which entries changed.
pub(super) fn mask(entries: &mut [Entry], needle: &str) -> BTreeSet<usize> {
    let mut changed = BTreeSet::new();
    for (entry, edit, del, ins) in found(entries, needle) {
        changed.insert(entry);
        match &mut entries[entry] {
            Entry::Step(s) => {
                let e = &mut s.edits[edit];
                if let Some(del) = del {
                    e.del = del;
                    e.secret.0 = true;
                }
                if let Some(ins) = ins {
                    e.ins = ins;
                    e.secret.1 = true;
                }
            }
            Entry::Other(ev) => {
                if let Op::Insert { text, .. } | Op::Delete { text, .. } = &mut ev.op {
                    *text = del.or(ins).unwrap_or_default();
                }
            }
            _ => {}
        }
    }
    changed
}

/// A file whose older changes have a text ([`super::History::find_text`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileWithText {
    pub path: PathBuf,
    /// How many changes have it, or a part of it.
    pub changes: usize,
    /// The journal of the file has it.
    pub journal: bool,
    /// A part of the journal that was set aside has it: text of the user that is nowhere else.
    pub aside: bool,
}

/// A journal that could not be read and was moved out of the way.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Damaged {
    pub folder: PathBuf,
    /// Its file, when a record that can be read names it.
    pub path: Option<PathBuf>,
}

/// Where a text is ([`super::History::find_text`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Places {
    /// In the order of their paths.
    pub files: Vec<FileWithText>,
    /// The damaged journals that have it.
    pub damaged: Vec<Damaged>,
    /// What could not be read, and why: it may have the text.
    pub unread: Vec<(PathBuf, String)>,
}

impl Places {
    fn file(&mut self, path: &Path) -> &mut FileWithText {
        let i = match self.files.binary_search_by(|f| f.path.as_path().cmp(path)) {
            Ok(i) => i,
            Err(i) => {
                let new = FileWithText {
                    path: path.to_owned(),
                    changes: 0,
                    journal: false,
                    aside: false,
                };
                self.files.insert(i, new);
                i
            }
        };
        &mut self.files[i]
    }
}

pub(crate) fn has(bytes: &[u8], needle: &str) -> bool {
    let needle = needle.as_bytes();
    !needle.is_empty() && bytes.windows(needle.len()).any(|w| w == needle)
}

/// The changes of the journal records `records` as entries, saved or not, and whether a whole text among them has
/// `needle`.
fn of_journal(records: Vec<Record>, needle: &str) -> (Vec<Entry>, bool) {
    let base = |time_ms, hash| Entry::Base {
        time_ms,
        hash,
        branch: None,
    };
    let (mut entries, mut whole) = (Vec::new(), false);
    for record in records {
        match record {
            Record::Step(s) => entries.push(Entry::Step(s)),
            Record::Event(ev) | Record::Applied(ev) => entries.push(Entry::Other(ev)),
            Record::Disk(record) => {
                let d = record.disk;
                let of_edits = |t: &str| has(t.as_bytes(), needle);
                whole |= d.edits.iter().any(|e| of_edits(&e.del) || of_edits(&e.ins));
                entries.extend(d.step.map(Entry::Step));
            }
            Record::Base { hash, time_ms, .. } => entries.push(base(time_ms, hash)),
            Record::Whole(w) => {
                whole |= has(&w.text, needle);
                entries.push(base(w.time_ms, w.hash));
            }
            Record::Text { text, .. } => whole |= has(&text, needle),
            _ => {}
        }
    }
    (entries, whole)
}

/// The journals under a folder that have a text ([`journals_with`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Journals {
    pub docs: Vec<DocId>,
    /// The folders of the damaged ones that have it.
    pub damaged: Vec<PathBuf>,
    /// What could not be read: it may have the text.
    pub unread: Vec<PathBuf>,
}

/// Which journals under `root`, which are of no file, have `needle`: in what is in them now, or in what was.
pub fn journals_with(b: &saman::Blocking, root: &Path, needle: &str) -> Journals {
    let mut out = Journals::default();
    for doc in Journal::documents(b, root).unwrap_or_default() {
        match journal::records_of(b, root, doc, |_| true) {
            Ok(records) => {
                let (entries, whole) = of_journal(records, needle);
                if whole || count(&entries, needle) > 0 {
                    out.docs.push(doc);
                }
            }
            Err(_) => out.unread.push(Journal::folder(root, doc)),
        }
    }
    for folder in journal::damaged(b, root) {
        let (records, bytes) = journal::left_of(b, &folder);
        let (entries, whole) = of_journal(records, needle);
        if whole || has(&bytes, needle) || count(&entries, needle) > 0 {
            out.damaged.push(folder);
        }
    }
    out
}

/// How many of `entries` have some of `needle`.
fn count(entries: &[Entry], needle: &str) -> usize {
    let of: BTreeSet<usize> = found(entries, needle).iter().map(|f| f.0).collect();
    of.len()
}

/// Which files under the folder `dir` of the history, and which journals under `journals`, have `needle`.
pub(super) fn find(b: &saman::Blocking, dir: &Path, journals: &Path, needle: &str) -> Places {
    let mut out = Places::default();
    let folders = eitri::fs::read_dir(b, dir.join("files"))
        .into_iter()
        .flatten()
        .filter_map(|f| Some(f.ok()?.path()));
    for folder in folders {
        let Ok(path) = eitri::fs::read(b, folder.join(NAME)) else {
            continue;
        };
        let path = <std::ffi::OsString as std::os::unix::ffi::OsStringExt>::from_vec(path);
        let mut entries = Vec::new();
        let read = packs_in(b, &folder).and_then(|packs| {
            for (_, pack) in packs {
                entries.extend(pack_entries(b, &pack)?);
            }
            Ok(())
        });
        if let Err(e) = read {
            out.unread.push((folder, e.message().to_owned()));
        }
        let n = count(&entries, needle);
        if n > 0 {
            out.file(Path::new(&path)).changes += n;
        }
    }
    for doc in Journal::documents(b, journals).unwrap_or_default() {
        let folder = Journal::folder(journals, doc);
        let mut read = || -> villa::Result<()> {
            let records = journal::records_of(b, journals, doc, |_| true)?;
            let (entries, whole) = of_journal(records, needle);
            let n = count(&entries, needle);
            let Some(path) = Journal::file_of(b, journals, doc).filter(|_| n > 0 || whole) else {
                return Ok(());
            };
            let aside = Journal::read_unsaved(b, journals, doc, &|_| Ok(false))?.aside;
            let aside: Vec<Entry> = aside.into_iter().map(Entry::Other).collect();
            let file = out.file(&path);
            file.changes += n;
            file.journal = true;
            file.aside = count(&aside, needle) > 0;
            Ok(())
        };
        if let Err(e) = read() {
            out.unread.push((folder, e.message().to_owned()));
        }
    }
    for folder in journal::damaged(b, journals) {
        let (records, bytes) = journal::left_of(b, &folder);
        let path = records.iter().find_map(journal::path_in);
        let (entries, whole) = of_journal(records, needle);
        if whole || has(&bytes, needle) || count(&entries, needle) > 0 {
            out.damaged.push(Damaged { folder, path });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    //! test-pattern: pure (memory).

    use super::*;
    use crate::event::{DocId, EventId, Version, WriterId};
    use crate::step::{Made, Step, StepEdit, StepKind};

    fn step(at: usize, del: &str, ins: &str) -> Entry {
        Entry::Step(Step {
            doc: DocId(1),
            first: EventId {
                writer: WriterId([1; 16]),
                seq: 0,
            },
            parents: Version::default(),
            time_ms: 0,
            kind: StepKind::Typed { continues: false },
            user: true,
            made: Made::Typed,
            group: None,
            line: 0,
            edits: vec![StepEdit {
                at,
                del: del.into(),
                ins: ins.into(),
                secret: (false, false),
            }],
            before: Vec::new(),
            after: Vec::new(),
        })
    }

    fn sides(entries: &[Entry]) -> Vec<(String, String)> {
        let side = |e: &Entry| match e {
            Entry::Step(s) => (s.edits[0].del.clone(), s.edits[0].ins.clone()),
            _ => (String::new(), String::new()),
        };
        entries.iter().map(side).collect()
    }

    // Proves: three characters that were typed one by one, with another change between them, go, and the same characters
    // that never stood together stay.
    #[test]
    fn a_text_that_was_typed_in_parts_is_found_by_its_place() {
        let mut entries = vec![
            step(10, "", "k"),
            step(11, "", "y"),
            step(0, "", "e"),
            // between the two, which are one place further now
            step(12, "", "e"),
        ];
        assert_eq!(mask(&mut entries, "key"), BTreeSet::from([0, 1, 3]));
        let ins: Vec<String> = sides(&entries).into_iter().map(|s| s.1).collect();
        assert_eq!(ins, ["\0", "\0", "e", "\0"]);
    }

    // Proves: a text of the file from before the first change, which went key by key, is known from what went.
    #[test]
    fn a_text_that_went_key_by_key_is_found() {
        let mut entries = vec![
            step(7, "y", ""),
            step(6, "e", ""),
            step(5, "k", ""),
            step(5, "", "key"),
            step(4, "akeyb", ""),
        ];
        assert_eq!(mask(&mut entries, "key").len(), 5);
        assert_eq!(sides(&entries)[4].0, "a\0\0\0b");
    }

    // Proves: over a gap nothing is joined.
    #[test]
    fn two_halves_on_the_two_sides_of_a_gap_are_no_text() {
        let gap = Entry::Gap {
            time_ms: 0,
            why: crate::history::Why::Paused,
        };
        let mut entries = vec![step(0, "", "ke"), gap, step(2, "", "y")];
        assert!(mask(&mut entries, "key").is_empty());
    }
}
