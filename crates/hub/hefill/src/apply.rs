//! `change edit` and `change patch` (spec §5.3, plan Task 10): ordered changes to the text of files, by handle. Pure: the
//! overlay's texts and the changes in, the new texts and one outcome for each change out.
//!
//! The changes of one call go in the order given, and every one of them is judged against the texts as the call found them:
//! its handle (or its lines) names lines of those texts. A later change needs no new read, because the lines of an earlier
//! change in the same call move it (this module knows them). A change whose range an earlier change of the call removed,
//! replaced or cut is refused (`RangeRemovedBy`).
//!
//! A handle names the place that was shown ([`crate::handle::Index::find`]): its text can have moved, and then a change of the
//! whole handle follows it and says so, and a change of a part is refused.
//!
//! The request has no field for the old text: the hash of a handle is the proof that the agent saw the lines.

use std::collections::BTreeMap;
use std::sync::Arc;

use crate::handle::{Checkout, Found as Place, Handle, Index, MAX_K, hash_of};
use crate::ledger::{diff, numbered};

/// What a change is about.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    /// The lines a handle names (its hash must be the hash of those lines now).
    Handle(Handle),
    /// The lines START to END of the file, inside the range of HELD, whose hash is the proof.
    Within { held: Handle, start: u32, end: u32 },
    /// New lines after line AFTER of the file, a line of the range of HELD, whose hash is the proof.
    WithinAfter { held: Handle, after: u32 },
    /// The lines START to END of a file that a caller named with no proof, and that it cannot be trusted to have seen
    /// as they are ([`crate::ledger::may_serve_many`]): refused, and the answer gives their handle and their text.
    Bare { path: String, start: u32, end: u32 },
    /// The lines START to END of a file (1-based, both in), with no hash.
    Range { path: String, start: u32, end: u32 },
    /// New lines after line AFTER of a file (0: at the start).
    Insert { path: String, after: u32 },
    /// A file that does not exist yet.
    NewFile { path: String },
}

/// One change: the new text for the target.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Change {
    pub at: Target,
    pub new: String,
}

/// Why a change did not go in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RefuseWhy {
    /// The lines are not what the handle's hash says.
    HashDiffers,
    /// The change before it (its place in the call, from 0) removed, replaced or cut these lines.
    RangeRemovedBy(usize),
    /// The path is absolute or leaves the worktree.
    PathOutsideWorktree,
    /// The file is not there.
    NoSuchFile,
    /// A new file named a file that is there.
    FileExists,
    /// The lines are past the end of the file.
    PastEnd,
    /// The handle is of text that the user's editor holds and has not saved.
    Unsaved,
    /// The place has no hash.
    NoHash,
    /// The lines are not of the handle's range, which is these two lines.
    OutsideHandle(u32, u32),
    /// The text stands in more than one place, so none is known to be the one that was shown.
    Several,
    /// The handle says that its text repeats too often to name a place.
    Repeats,
    /// The handle's text moved to these two lines, and the change names a part of it by number.
    PartMoved(u32, u32),
    /// The handle's window is at these two lines, and that is not certain enough to follow ([`Place::Near`]).
    MovedUnsure(u32, u32),
    /// The text is at the first two lines and the handle's window at the last two ([`Place::Either`]).
    TwoPlaces(u32, u32, u32, u32),
}

/// Names the refusal of a handle that is of UNSAVED text: of the outcomes of CHANGES that say the hash differs, those whose
/// handle is of the editor's lines of the file.
pub fn name_unsaved(changes: &[Change], out: &mut [Outcome], unsaved: &[(String, Arc<[u8]>)]) {
    for (ch, o) in changes.iter().zip(out) {
        let h = match &ch.at {
            Target::Handle(h)
            | Target::Within { held: h, .. }
            | Target::WithinAfter { held: h, .. } => h,
            _ => continue,
        };
        let Outcome::Refused {
            why: why @ RefuseWhy::HashDiffers,
            ..
        } = o
        else {
            continue;
        };
        let typed = unsaved.iter().find(|(path, _)| *path == h.path);
        let Some((_, typed)) = typed else {
            continue;
        };
        let lines = split(&String::from_utf8_lossy(typed));
        let range = (h.start as usize).checked_sub(1).map(|s| s..h.end as usize);
        if let Some(these) = range.and_then(|r| lines.get(r))
            && hash_of(&these.concat()) == h.text_hash()
        {
            *why = RefuseWhy::Unsaved;
        }
    }
}

/// What became of one change.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// The change went in; HANDLE names its new lines as the call leaves them (a deletion names an empty range at its
    /// place). MOVED says that the text of the place was not at the handle's numbers: those, and where it was.
    In {
        handle: Handle,
        moved: Option<Moved>,
        /// With MOVED: the new lines of the place, with their numbers, so that a wrong place is seen at once.
        place: Option<String>,
        /// The lines that the change replaced, with their numbers: of a place that moved, and of a text that stands
        /// elsewhere too.
        replaced: Option<String>,
    },
    /// The change did not go in. CURRENT is the handle of the lines now (for a stale handle), DIFF what changed since the
    /// text the agent was sent (when the hub still has it); for a place with no hash, the lines as they are.
    Refused {
        why: RefuseWhy,
        current: Option<Handle>,
        diff: Option<String>,
    },
}

/// The lines of a handle and the lines where its text was.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Moved {
    pub was: (u32, u32),
    pub now: (u32, u32),
}

impl RefuseWhy {
    /// The reason in words, as the one line of an outcome says it.
    fn words(&self) -> String {
        match self {
            RefuseWhy::HashDiffers => "hash differs".to_owned(),
            RefuseWhy::RangeRemovedBy(n) => format!("range removed by change {}", n + 1),
            RefuseWhy::PathOutsideWorktree => {
                "path outside the worktree, or not a plain path (`./a`, `a//b`)".to_owned()
            }
            RefuseWhy::NoSuchFile => "no such file".to_owned(),
            RefuseWhy::FileExists => "file exists".to_owned(),
            RefuseWhy::Unsaved => "the handle is of unsaved editor text: save it first".to_owned(),
            RefuseWhy::PastEnd => "past the end of the file".to_owned(),
            RefuseWhy::NoHash => {
                "no hash: give the handle, with `lines` or `after` for a part of it".to_owned()
            }
            RefuseWhy::OutsideHandle(a, b) => format!("outside the handle's range {a}-{b}"),
            RefuseWhy::Several => "this text stands in more than one place".to_owned(),
            RefuseWhy::Repeats => format!(
                "these lines repeat, also with {MAX_K} lines on each side: name a longer range"
            ),
            RefuseWhy::TwoPlaces(a, b, c, d) => format!(
                "the text of the handle is at lines {a}-{b}, and the lines as they were shown stand at {c}-{d} too: \
                 read both and send the handle of the right one"
            ),
            RefuseWhy::PartMoved(a, b) => format!(
                "the text of the handle is at lines {a}-{b} now: name the part by the numbers of that place"
            ),
            RefuseWhy::MovedUnsure(a, b) => format!(
                "the place of the handle is at lines {a}-{b} now, and that is not certain enough to follow: send the \
                 handle of that place"
            ),
        }
    }
}

impl Outcome {
    /// The one line (or the line and the diff) that tells the agent what became of the change.
    pub fn line(&self, at: &Checkout) -> String {
        match self {
            Outcome::In {
                handle,
                moved: None,
                replaced,
                ..
            } => {
                let mut s = format!("in {}", handle.text(at));
                push_replaced(&mut s, replaced.as_deref());
                s
            }
            Outcome::In {
                handle,
                moved: Some(Moved { was, now }),
                place,
                replaced,
            } => {
                let mut s = format!(
                    "in {} (moved: lines {}-{} are now {}-{})",
                    handle.text(at),
                    was.0,
                    was.1,
                    now.0,
                    now.1
                );
                if let Some(place) = place {
                    s.push('\n');
                    s.push_str(place);
                }
                push_replaced(&mut s, replaced.as_deref());
                s
            }
            Outcome::Refused { why, current, diff } => {
                let mut s = format!("refused ({})", why.words());
                if let Some(h) = current {
                    s.push_str(&format!(" current {}", h.text(at)));
                }
                if let Some(d) = diff {
                    s.push('\n');
                    s.push_str(d);
                }
                s
            }
        }
    }
}

fn push_replaced(s: &mut String, replaced: Option<&str>) {
    if let Some(replaced) = replaced {
        s.push_str("\nreplaced:\n");
        s.push_str(replaced);
    }
}

/// The most lines of a place that moved that an outcome shows.
const PLACE_SHOWN: usize = 40;

/// TEXT, the new lines of a place from line FIRST, as an outcome shows them.
fn place_of(text: &str, first: u32) -> String {
    let lines = text.split_inclusive('\n').count();
    let shown: String = text.split_inclusive('\n').take(PLACE_SHOWN).collect();
    let mut out = numbered(&shown, first);
    if lines == 0 {
        out = format!("(no lines: the place at line {first} is deleted)");
    } else if lines > PLACE_SHOWN {
        out.push_str(&format!("… {} more lines", lines - PLACE_SHOWN));
    }
    out
}

fn refused(why: RefuseWhy) -> Outcome {
    Outcome::Refused {
        why,
        current: None,
        diff: None,
    }
}

/// A path that is empty, absolute, leaves the worktree, or is not written the one way (`./a`, `a//b`): the files of an
/// overlay are known by these strings, and one file must have one.
fn outside(path: &str) -> bool {
    path.split('/').any(|c| matches!(c, "" | "." | ".."))
}

/// TEXT as its lines, each with its line end.
fn split(text: &str) -> Vec<String> {
    text.split_inclusive('\n').map(str::to_owned).collect()
}

/// The lines of a change's new text: each ends with a line end.
fn new_lines(new: &str) -> Vec<String> {
    let mut v = split(new);
    if let Some(last) = v.last_mut()
        && !last.ends_with('\n')
    {
        last.push('\n');
    }
    v
}

/// One accepted change of a file: the lines `start..end` (0-based, `end` out) of the file as the call found it become `new`.
struct Edit {
    change: usize,
    start: usize,
    end: usize,
    new: Vec<String>,
    /// The range of the handle that proved the place, when the place is a part of it: the outcome names that range.
    held: Option<(usize, usize)>,
    /// Where the handle's text was, when it was not at the handle's numbers.
    moved: Option<Moved>,
    /// [`Outcome::In`]'s replaced lines.
    replaced: Option<String>,
}

/// A file as the call found it, and the changes accepted so far.
struct Found {
    lines: Vec<String>,
    edits: Vec<Edit>,
}

/// Whether the lines `s..e` meet an accepted edit: two ranges that share a line, or an insert inside a range.
fn meets(s: usize, e: usize, prev: &Edit) -> bool {
    if s == e && prev.start == prev.end {
        false
    } else if s == e {
        prev.start < s && s < prev.end
    } else if prev.start == prev.end {
        s < prev.start && prev.start < e
    } else {
        s < prev.end && prev.start < e
    }
}

/// The lines `start..end` of the file that are the place H was shown for, and where that is when the text moved; else the
/// refusal of the change.
fn held_by(
    file: &Index,
    path: &str,
    h: &Handle,
    seen: &dyn Fn(&Handle) -> Option<String>,
) -> Result<(usize, usize, Option<Moved>), Box<Outcome>> {
    if h.start == 0 {
        return Err(Box::new(refused(RefuseWhy::PastEnd)));
    }
    let n = file.line_count();
    let why = match file.find(h.start, h.end, &h.hash) {
        Place::At(at) => {
            let len = (h.end - h.start) as usize + 1;
            let (s, last) = (at as usize - 1, at + (h.end - h.start));
            let moved = (at != h.start).then_some(Moved {
                was: (h.start, h.end),
                now: (at, last),
            });
            return Ok((s, s + len, moved));
        }
        Place::Near(at) => {
            let last = at + (h.end - h.start);
            return Err(Box::new(refused_at(
                file,
                path,
                h,
                RefuseWhy::MovedUnsure(at, last),
                (at, last),
            )));
        }
        Place::Either(at) => {
            let last = at + (h.end - h.start);
            let why = RefuseWhy::TwoPlaces(h.start, h.end, at, last);
            return Err(Box::new(refused_at(file, path, h, why, (at, last))));
        }
        Place::Gone if h.end as usize > n => return Err(Box::new(refused(RefuseWhy::PastEnd))),
        Place::Gone => RefuseWhy::HashDiffers,
        Place::Several => RefuseWhy::Several,
        Place::Repeats => RefuseWhy::Repeats,
    };
    let last = (h.end as usize).min(n) as u32;
    if h.start > last {
        return Err(Box::new(refused(why)));
    }
    // the lines that changed come first in a long range, when the text that was sent is known
    let old = seen(h);
    let now = file.text(h.start, last);
    let from = old.as_deref().map_or(h.start, |old| {
        let same = old
            .split_inclusive('\n')
            .zip(now.split_inclusive('\n'))
            .take_while(|(a, b)| a == b)
            .count() as u32;
        (h.start + same).saturating_sub(LINES_BEFORE_A_CHANGE)
    });
    let (current, shown) = current_of(file, path, h.symbol.as_deref(), (h.start, last), from);
    let shown = match old {
        Some(old) => format!("{}{shown}", diff(&old, &now, h.start)),
        None => shown,
    };
    Err(Box::new(Outcome::Refused {
        why,
        current: Some(current),
        diff: Some(shown),
    }))
}

/// The unchanged lines that are shown before the first changed one.
const LINES_BEFORE_A_CHANGE: u32 = 3;

/// The handle that an answer gives for the lines RANGE of FILE, with those lines. The one place that makes such a handle:
/// it names the lines that are shown and no other. Of a range with more lines than an answer shows, it names the shown
/// part, from line FROM or as near to it as the range allows.
pub fn current_of(
    file: &Index,
    path: &str,
    symbol: Option<&str>,
    range: (u32, u32),
    from: u32,
) -> (Handle, String) {
    let (start, end) = range;
    let most = PLACE_SHOWN as u32;
    let first = from.min((end + 1).saturating_sub(most)).max(start);
    let last = end.min(first + most - 1);
    let mut shown = numbered(&file.text(first, last), first);
    if (first, last) != range {
        if !shown.ends_with('\n') {
            shown.push('\n');
        }
        shown.push_str(&format!(
            "(lines {first}-{last} of {start}-{end}: the handle names only these; read the range again for the rest)"
        ));
    }
    (file.handle(path, symbol, first, last), shown)
}

/// The refusal that names the lines AT of FILE: their handle, with their text.
fn refused_at(file: &Index, path: &str, h: &Handle, why: RefuseWhy, at: (u32, u32)) -> Outcome {
    let (current, shown) = current_of(file, path, h.symbol.as_deref(), at, at.0);
    Outcome::Refused {
        why,
        current: Some(current),
        diff: Some(shown),
    }
}

/// The refusal of a part of H whose text is at MOVED's lines now: the handle of that place, to name the part again.
fn part_moved(file: &Index, path: &str, h: &Handle, moved: Moved) -> Outcome {
    let (start, end) = moved.now;
    refused_at(
        file,
        path,
        h,
        RefuseWhy::PartMoved(start, end),
        (start, end),
    )
}

/// Where the line boundary AT of the file as the call found it is after EDITS, which are in the file's order: the start
/// of a range (END false) or its end. An edit that lies across the boundary takes it to its own start or end.
fn moved(edits: &[(usize, usize, usize, usize)], at: usize, end: bool) -> usize {
    let mut now = at;
    for &(s, e, from, to) in edits {
        if s < at && at < e {
            return if end { to } else { from };
        }
        if e <= at {
            now = now + (to - from) - (e - s);
        }
    }
    now
}

/// Applies CHANGES, in order, to TEXTS (path to the text the call found): a file that a change made new is added. SEEN gives
/// the text that was sent for a handle, so that a refusal can show what changed. One outcome for each change.
pub fn apply(
    texts: &mut BTreeMap<String, String>,
    changes: &[Change],
    seen: &dyn Fn(&Handle) -> Option<String>,
) -> Vec<Outcome> {
    apply_as(texts, changes, seen, true)
}

/// [`apply`]. Without HANDLES, the handle of a change that went in names its lines and their text only: a caller that
/// shows no handle pays for no window.
pub fn apply_as(
    texts: &mut BTreeMap<String, String>,
    changes: &[Change],
    seen: &dyn Fn(&Handle) -> Option<String>,
    handles: bool,
) -> Vec<Outcome> {
    let mut out: Vec<Option<Outcome>> = vec![None; changes.len()];
    let mut files: BTreeMap<String, Found> = BTreeMap::new();
    // each file as the call found it, read once for all its handles
    let found_texts: &BTreeMap<String, String> = texts;
    let mut indexes: BTreeMap<&str, Index> = BTreeMap::new();
    let mut created: BTreeMap<String, (usize, String)> = BTreeMap::new();
    for (i, ch) in changes.iter().enumerate() {
        let path = match &ch.at {
            Target::Handle(h)
            | Target::Within { held: h, .. }
            | Target::WithinAfter { held: h, .. } => h.path.as_str(),
            Target::Range { path, .. }
            | Target::Bare { path, .. }
            | Target::Insert { path, .. }
            | Target::NewFile { path } => path.as_str(),
        };
        if outside(path) {
            out[i] = Some(refused(RefuseWhy::PathOutsideWorktree));
            continue;
        }
        if let Target::NewFile { .. } = &ch.at {
            if found_texts.contains_key(path) || created.contains_key(path) {
                out[i] = Some(refused(RefuseWhy::FileExists));
            } else {
                created.insert(path.to_owned(), (i, ch.new.clone()));
            }
            continue;
        }
        if !files.contains_key(path) {
            let Some((name, text)) = found_texts.get_key_value(path) else {
                out[i] = Some(refused(RefuseWhy::NoSuchFile));
                continue;
            };
            indexes.insert(name.as_str(), Index::new(text));
            files.insert(
                path.to_owned(),
                Found {
                    lines: split(text),
                    edits: Vec::new(),
                },
            );
        }
        let (Some(file), Some(index)) = (files.get_mut(path), indexes.get(path)) else {
            continue;
        };
        let n = file.lines.len();
        let mut held = None;
        let mut moved = None;
        let (s, e) = match &ch.at {
            Target::Handle(h) => match held_by(index, path, h, seen) {
                Ok((s, e, to)) => {
                    moved = to;
                    (s, e)
                }
                Err(refusal) => {
                    out[i] = Some(*refusal);
                    continue;
                }
            },
            Target::Within {
                held: h,
                start,
                end,
            } => match held_by(index, path, h, seen) {
                Ok((_, _, Some(to))) => {
                    out[i] = Some(part_moved(index, path, h, to));
                    continue;
                }
                Ok((s, e, None)) => {
                    if *start < h.start || *end > h.end || end < start {
                        out[i] = Some(refused(RefuseWhy::OutsideHandle(h.start, h.end)));
                        continue;
                    }
                    held = Some((s, e));
                    (*start as usize - 1, *end as usize)
                }
                Err(refusal) => {
                    out[i] = Some(*refusal);
                    continue;
                }
            },
            Target::WithinAfter { held: h, after } => match held_by(index, path, h, seen) {
                Ok((_, _, Some(to))) => {
                    out[i] = Some(part_moved(index, path, h, to));
                    continue;
                }
                Ok((s, e, None)) => {
                    if *after < h.start || *after > h.end {
                        out[i] = Some(refused(RefuseWhy::OutsideHandle(h.start, h.end)));
                        continue;
                    }
                    held = Some((s, e));
                    (*after as usize, *after as usize)
                }
                Err(refusal) => {
                    out[i] = Some(*refusal);
                    continue;
                }
            },
            Target::Bare { start, end, .. } => {
                if *start < 1 || end < start || *end as usize > n {
                    out[i] = Some(refused(RefuseWhy::PastEnd));
                    continue;
                }
                let (current, shown) = current_of(index, path, None, (*start, *end), *start);
                out[i] = Some(Outcome::Refused {
                    why: RefuseWhy::NoHash,
                    current: Some(current),
                    diff: Some(shown),
                });
                continue;
            }
            Target::Range { start, end, .. } => {
                if *start < 1 || end < start || *end as usize > n {
                    out[i] = Some(refused(RefuseWhy::PastEnd));
                    continue;
                }
                (*start as usize - 1, *end as usize)
            }
            Target::Insert { after, .. } => {
                if *after as usize > n {
                    out[i] = Some(refused(RefuseWhy::PastEnd));
                    continue;
                }
                (*after as usize, *after as usize)
            }
            Target::NewFile { .. } => continue,
        };
        if let Some(prev) = file.edits.iter().find(|p| meets(s, e, p)) {
            out[i] = Some(refused(RefuseWhy::RangeRemovedBy(prev.change)));
            continue;
        }
        let mut new = new_lines(&ch.new);
        // a file with no line end at its end keeps that when its end changes, unless the new text has one
        if e == n
            && !ch.new.ends_with('\n')
            && file.lines.last().is_some_and(|l| !l.ends_with('\n'))
            && let Some(last) = new.last_mut()
        {
            last.pop();
        }
        // a place that moved, or whose text stands elsewhere too, is shown as it was: the agent sees what it replaced
        let by_handle = matches!(
            ch.at,
            Target::Handle(_) | Target::Within { .. } | Target::WithinAfter { .. }
        );
        let (from, to) = held.unwrap_or((s, e));
        let replaced =
            (handles && by_handle && e > s && (moved.is_some() || !index.alone(from, to - from)))
                .then(|| place_of(&file.lines[s..e].concat(), s as u32 + 1));
        file.edits.push(Edit {
            change: i,
            start: s,
            end: e,
            new,
            held,
            moved,
            replaced,
        });
    }
    drop(indexes);
    let mut made: Vec<(String, String)> = Vec::new();
    for (path, mut file) in files {
        if file.edits.is_empty() {
            continue;
        }
        file.edits.sort_by_key(|e| (e.start, e.change));
        let mut result: Vec<String> = Vec::new();
        let mut cursor = 0;
        // of each edit: its lines of the file as it was (start, end) and of the result (from, to)
        let mut placed: Vec<(usize, usize, usize, usize)> = Vec::new();
        // of each edit: its change and the lines of its new text, for the handle that the whole result gives
        let mut placed_as: Vec<(&Edit, u32, u32)> = Vec::new();
        for edit in &file.edits {
            result.extend_from_slice(&file.lines[cursor.min(edit.start)..edit.start]);
            // lines put after a last line with no line end do not join it
            if edit.start == edit.end
                && !edit.new.is_empty()
                && let Some(last) = result.last_mut()
                && !last.ends_with('\n')
            {
                last.push('\n');
            }
            let first = result.len() as u32 + 1;
            let last = result.len() as u32 + edit.new.len() as u32;
            let from = result.len();
            result.extend(edit.new.iter().cloned());
            placed.push((edit.start, edit.end, from, result.len()));
            cursor = cursor.max(edit.end);
            placed_as.push((edit, first, last));
        }
        result.extend_from_slice(&file.lines[cursor.min(file.lines.len())..]);
        let whole = result.concat();
        let index = Index::new(&whole);
        let handle_of = |first: u32, last: u32| {
            if handles {
                index.handle(&path, None, first, last)
            } else {
                Handle::of(&path, None, &index.text(first, last), first, last)
            }
        };
        for (edit, first, last) in placed_as {
            out[edit.change] = Some(Outcome::In {
                handle: handle_of(first, last),
                moved: edit.moved,
                place: edit
                    .moved
                    .map(|_| place_of(&index.text(first, last), first)),
                replaced: edit.replaced.clone(),
            });
        }
        // a part of a handle's range answers with the whole range, which the next change can name
        for edit in &file.edits {
            let Some((s, e)) = edit.held else {
                continue;
            };
            let (from, to) = (moved(&placed, s, false), moved(&placed, e, true));
            out[edit.change] = Some(Outcome::In {
                handle: handle_of(from as u32 + 1, to as u32),
                moved: None,
                place: None,
                replaced: edit.replaced.clone(),
            });
        }
        made.push((path, whole));
    }
    for (path, (i, new)) in created {
        let lines = new_lines(&new);
        let text: String = lines.concat();
        let last = lines.len() as u32;
        out[i] = Some(Outcome::In {
            handle: if handles {
                Handle::in_file(&path, None, &text, 1, last)
            } else {
                Handle::of(&path, None, &text, 1, last)
            },
            moved: None,
            place: None,
            replaced: None,
        });
        made.push((path, text));
    }
    texts.extend(made);
    out.into_iter()
        .map(|o| o.unwrap_or_else(|| refused(RefuseWhy::NoSuchFile)))
        .collect()
}

/// The file a part of a patch names, and its lines.
enum Part {
    Update(String, Vec<Vec<String>>),
    Add(String, Vec<String>),
}

/// A patch, read once. The files it names ([`Patch::paths`]) and the changes it makes ([`Patch::changes`]) come from the
/// same parts, so that no change is made to a file that the list does not name.
pub struct Patch(Vec<Part>);

impl Patch {
    /// The parts of PATCH, in the form of git (`--- a/PATH`, `+++ b/PATH`) or with `*** Begin Patch`, `*** Update File: PATH`
    /// or `*** Add File: PATH`; then hunks that start with `@@`, lines that start with a space, `-` or `+`. No file is read.
    pub fn read(patch: &str) -> villa::Result<Patch> {
        let invalid = |m: String| Err(villa::Error::invalid(m));
        let mut parts: Vec<Part> = Vec::new();
        // the last part takes lines; it came in the form of git
        let (mut open, mut git) = (false, false);
        // the old and new lines that the counts of the last `@@` still owe: while it owes, a line is the hunk's
        let mut left = (0usize, 0usize);
        // the header of a new file of which no `---` line came yet
        let mut owed: Option<&str> = None;
        let empty = "a patch that makes an empty file is not supported: make it with `change op=edit` and `create`";
        let mut rest = patch.lines().peekable();
        while let Some(line) = rest.next() {
            if line == "*** Begin Patch" {
                continue;
            }
            if line == "*** End Patch" {
                open = false;
                continue;
            }
            if let Some(path) = line.strip_prefix("*** Update File: ") {
                parts.push(Part::Update(path.trim().to_owned(), Vec::new()));
                (open, git) = (true, false);
                continue;
            }
            if let Some(path) = line.strip_prefix("*** Add File: ") {
                parts.push(Part::Add(path.trim().to_owned(), Vec::new()));
                (open, git) = (true, false);
                continue;
            }
            if line.starts_with("*** ") {
                return invalid(format!("a patch line that is not supported: {line}"));
            }
            // in a hunk a removed `-- x` and an added `++ y` are no header
            if (git || !open)
                && left == (0, 0)
                && let Some(from) = line.strip_prefix("--- ")
                && let Some(to) = rest.next_if(|l| l.starts_with("+++ "))
            {
                parts.push(git_part(from, &to["+++ ".len()..])?);
                (open, git, owed) = (true, true, None);
                continue;
            }
            if (git || !open) && line.starts_with("diff --git ") {
                if let Some(line) = owed {
                    return invalid(format!("{empty}: {line}"));
                }
                (open, git, left) = (false, true, (0, 0));
                continue;
            }
            if git && !open {
                // the lines between `diff --git` and `---`: only what says nothing of the change is passed over
                if line.starts_with("new file mode ") {
                    owed = Some(line);
                } else if !line.starts_with("index ") {
                    return invalid(format!("a patch line that is not supported: {line}"));
                }
                continue;
            }
            // git's words about the end of the file, no line of it
            if git && line.starts_with('\\') {
                continue;
            }
            match parts.last_mut().filter(|_| open) {
                Some(Part::Update(_, hunks)) => {
                    if line.starts_with("@@") {
                        hunks.push(Vec::new());
                        left = counted(line);
                    } else {
                        if hunks.is_empty() {
                            hunks.push(Vec::new());
                        }
                        if let Some(h) = hunks.last_mut() {
                            h.push(line.to_owned());
                        }
                        let (old, new) = match line.chars().next() {
                            Some('-') => (1, 0),
                            Some('+') => (0, 1),
                            _ => (1, 1),
                        };
                        left = (left.0.saturating_sub(old), left.1.saturating_sub(new));
                    }
                }
                Some(Part::Add(..)) if git && line.starts_with("@@") => {}
                Some(Part::Add(path, lines)) => match line.strip_prefix('+') {
                    Some(text) => lines.push(text.to_owned()),
                    None => {
                        return invalid(format!("{path}: a line of an added file starts with `+`"));
                    }
                },
                None => {
                    return invalid(format!(
                        "a patch line before any file: {line}. A file begins with `--- a/PATH` and `+++ b/PATH`, or with \
                         `*** Update File: PATH`"
                    ));
                }
            }
        }
        match owed {
            Some(line) => invalid(format!("{empty}: {line}")),
            None => Ok(Patch(parts)),
        }
    }

    /// Each file that the patch updates or adds.
    pub fn paths(&self) -> Vec<String> {
        self.0
            .iter()
            .map(|p| match p {
                Part::Update(path, _) | Part::Add(path, _) => path.clone(),
            })
            .collect()
    }

    /// The changes against TEXTS. A hunk has context and no line numbers: one that matches no place, or more than one, is
    /// an error that names it.
    pub fn changes(&self, texts: &BTreeMap<String, String>) -> villa::Result<Vec<Change>> {
        let mut out = Vec::new();
        for part in &self.0 {
            match part {
                Part::Add(path, lines) => out.push(Change {
                    at: Target::NewFile { path: path.clone() },
                    new: lines.iter().map(|l| format!("{l}\n")).collect(),
                }),
                Part::Update(path, hunks) => {
                    for (n, hunk) in hunks.iter().enumerate() {
                        out.push(hunk_to_change(texts, path, n + 1, hunk)?);
                    }
                }
            }
        }
        if out.is_empty() {
            return Err(villa::Error::invalid("the patch changes no file"));
        }
        Ok(out)
    }
}

/// The old and new lines that a hunk's `@@ -L,OLD +L,NEW @@` owes; (0, 0) when it has no counts.
fn counted(line: &str) -> (usize, usize) {
    let count = |range: Option<&str>, sign: char| {
        let range = range?.strip_prefix(sign)?;
        match range.split_once(',') {
            Some((_, n)) => n.parse::<usize>().ok(),
            None => range.parse::<usize>().ok().map(|_| 1),
        }
    };
    let mut words = line.split_whitespace().skip(1);
    let (old, new) = (count(words.next(), '-'), count(words.next(), '+'));
    old.zip(new).unwrap_or((0, 0))
}

/// The part that the names after `---` (FROM) and `+++` (TO) of a patch in the form of git begin.
fn git_part(from: &str, to: &str) -> villa::Result<Part> {
    const NONE: &str = "/dev/null";
    // a time can stand after a tab
    let name = |s: &str| s.split('\t').next().unwrap_or(s).trim_end().to_owned();
    let (from, to) = (name(from), name(to));
    // git's own `a/` and `b/`, when both names have them; a folder can have such a name
    let marked = (from == NONE || from.starts_with("a/")) && (to == NONE || to.starts_with("b/"));
    let bare = |s: &str| {
        if marked {
            s[2..].to_owned()
        } else {
            s.to_owned()
        }
    };
    if to == NONE {
        return Err(villa::Error::invalid(format!(
            "{}: a patch that removes a file is not supported",
            bare(&from)
        )));
    }
    if from == NONE {
        return Ok(Part::Add(bare(&to), Vec::new()));
    }
    if bare(&from) != bare(&to) {
        return Err(villa::Error::invalid(format!(
            "a patch that gives a file another name is not supported: {from} to {to}"
        )));
    }
    Ok(Part::Update(bare(&to), Vec::new()))
}

/// [`Patch::read`] and [`Patch::changes`] of PATCH.
pub fn patch_to_changes(
    texts: &BTreeMap<String, String>,
    patch: &str,
) -> villa::Result<Vec<Change>> {
    Patch::read(patch)?.changes(texts)
}

/// The change of the hunk N (from 1) of PATH: its context finds the place, only the lines that differ are the change.
fn hunk_to_change(
    texts: &BTreeMap<String, String>,
    path: &str,
    n: usize,
    hunk: &[String],
) -> villa::Result<Change> {
    let Some(text) = texts.get(path) else {
        return Err(villa::Error::invalid(format!("{path}: no such file")));
    };
    let mut ops: Vec<(char, &str)> = Vec::new();
    for line in hunk {
        let mut chars = line.chars();
        match chars.next() {
            None => ops.push((' ', "")),
            Some(c @ (' ' | '-' | '+')) => ops.push((c, chars.as_str())),
            Some(_) => {
                return Err(villa::Error::invalid(format!(
                    "{path}: hunk {n}: a line starts with a space, `-` or `+`: {line}"
                )));
            }
        }
    }
    let old: Vec<&str> = ops
        .iter()
        .filter(|(c, _)| *c != '+')
        .map(|(_, t)| *t)
        .collect();
    let (Some(first), Some(last)) = (
        ops.iter().position(|(c, _)| *c != ' '),
        ops.iter().rposition(|(c, _)| *c != ' '),
    ) else {
        return Err(villa::Error::invalid(format!(
            "{path}: hunk {n} changes nothing"
        )));
    };
    if old.is_empty() {
        return Err(villa::Error::invalid(format!(
            "{path}: hunk {n} has no context or removed line to find its place"
        )));
    }
    let file: Vec<&str> = text.lines().collect();
    let places: Vec<usize> = (0..file.len().saturating_sub(old.len() - 1))
        .filter(|&p| file[p..p + old.len()] == old[..])
        .collect();
    let place = match places.as_slice() {
        [] => {
            return Err(villa::Error::invalid(format!(
                "{path}: hunk {n} matches no place"
            )));
        }
        [p] => *p,
        _ => {
            return Err(villa::Error::invalid(format!(
                "{path}: hunk {n} matches more than one place"
            )));
        }
    };
    let span = &ops[first..=last];
    let side = |not: char| -> Vec<&str> {
        span.iter()
            .filter(|(c, _)| *c != not)
            .map(|(_, t)| *t)
            .collect()
    };
    // git's mark of a missing final newline is passed over, so such a change shows as no change here
    if side('+') == side('-') {
        return Err(villa::Error::invalid(format!(
            "{path}: hunk {n} changes no line: a change of only the final newline is not supported"
        )));
    }
    let old_len = span.iter().filter(|(c, _)| *c != '+').count();
    let new: String = span
        .iter()
        .filter(|(c, _)| *c != '-')
        .map(|(_, t)| format!("{t}\n"))
        .collect();
    let before = place + first;
    let path = path.to_owned();
    let at = if old_len == 0 {
        Target::Insert {
            path,
            after: before as u32,
        }
    } else {
        Target::Range {
            path,
            start: before as u32 + 1,
            end: (before + old_len) as u32,
        }
    };
    Ok(Change { at, new })
}

/// The schema of the `args` of `change op=edit`: the changes, each with its place and its new text. It has no key for the old
/// text.
pub fn edit_args_schema() -> serde_json::Value {
    serde_json::json!({
        "type": "object",
        "properties": {
            "changes": {
                "type": "array",
                "description": "applied in this order; a later handle moves by the earlier changes of the call",
                "items": {
                    "type": "object",
                    "properties": {
                        "handle": {"type": "string", "description": "the handle of a code answer: the proof that you saw its lines. Alone, its whole range is replaced"},
                        "lines": {"type": "string", "description": "with handle: START-END, the part of the handle's range to replace, in the file's line numbers"},
                        "after": {"type": "integer", "description": "with handle: new lines go after this line of its range, in the file's line numbers; with path: 0 only, at the start"},
                        "path": {"type": "string", "description": "with create or after 0: the file"},
                        "create": {"type": "boolean", "description": "a new file"},
                        "new": {"type": "string", "description": "the new text; empty deletes the lines"}
                    },
                    "required": ["new"],
                    "additionalProperties": false
                }
            }
        },
        "required": ["changes"],
        "additionalProperties": false
    })
}

/// A correct call of `change op=edit`, for a refusal of one that has another form.
const EDIT_CALL: &str =
    r#"change op=edit args={"changes":[{"handle":"H:…","lines":"10-12","new":"the new lines\n"}]}"#;

/// Why H, the `handle` of change N, is none, and the call that gives one.
fn not_a_handle(n: usize, h: &str) -> String {
    use crate::handle::{is_proven, untagged};
    let (plain, _) = untagged(h);
    let place = plain.strip_prefix("H:").unwrap_or(plain);
    let shown = place
        .rsplit_once('@')
        .and_then(|(place, _)| place.rsplit_once(':'))
        .filter(|_| is_proven(plain));
    match shown {
        Some((path, lines)) => {
            let lines = match lines.contains('-') {
                true => lines.to_owned(),
                false => format!("{lines}-{lines}"),
            };
            let args = serde_json::json!({"path": path, "lines": lines});
            format!(
                "change {n}: `{h}` is the place of a line that a search shows, not a handle. The answer of `code op=read \
                 args={args}` (with the same `worktree`) ends in the handle for an edit"
            )
        }
        None => format!(
            "change {n}: `{h}` is not a handle. The answer of `code op=read args={{\"path\":…,\"lines\":\"A-B\"}}` ends in the \
             handle for an edit"
        ),
    }
}

/// The changes that the `args` of `change op=edit` name, in the order given. A change names exactly one place (`handle`
/// alone or with `lines` or `after` for a part of it, or `path` with `lines`, `after` or `create`) and has its `new`
/// text; any other key is an error that names it.
pub fn changes_from_args(args: &serde_json::Value) -> villa::Result<Vec<Change>> {
    use serde_json::Value;
    let bad = |m: String| villa::Error::invalid(m);
    // a call of another form: the answer shows a correct one
    let form = |m: String| bad(format!("{m}. A correct call: {EDIT_CALL}"));
    let Some(obj) = args.as_object() else {
        return Err(form("args: an object with `changes`".into()));
    };
    if let Some(k) = obj.keys().find(|k| *k != "changes") {
        return Err(form(format!("args: unknown key `{k}`")));
    }
    let Some(list) = obj.get("changes").and_then(Value::as_array) else {
        return Err(form("args: `changes` is a list".into()));
    };
    if list.is_empty() {
        return Err(form("args: `changes` is empty".into()));
    }
    let mut out = Vec::new();
    for (i, c) in list.iter().enumerate() {
        let n = i + 1;
        let Some(c) = c.as_object() else {
            return Err(form(format!("change {n}: an object")));
        };
        if let Some(k) = c
            .keys()
            .find(|k| !["handle", "path", "lines", "after", "create", "new"].contains(&k.as_str()))
        {
            return Err(form(format!(
                "change {n}: unknown key `{k}` (the request has no old text: the handle is the proof)"
            )));
        }
        let Some(new) = c.get("new").and_then(Value::as_str) else {
            return Err(form(format!("change {n}: `new` is a string")));
        };
        let text = |k: &str| c.get(k).and_then(Value::as_str);
        let path = text("path").map(str::to_owned);
        let places = ["handle", "lines", "after", "create"]
            .iter()
            .filter(|k| c.contains_key(**k))
            .count();
        let part = c.contains_key("handle") && c.contains_key("lines") != c.contains_key("after");
        if places != 1 + usize::from(part) || (part && c.contains_key("create")) {
            return Err(form(format!(
                "change {n}: name one place: `handle` (with `lines` or `after` for a part of it), or `path` with `create` or `after`"
            )));
        }
        let range = |l: &str| {
            let (a, b) = l.split_once('-').unwrap_or((l, l));
            match (a.trim().parse::<u32>(), b.trim().parse::<u32>()) {
                (Ok(start), Ok(end)) => Ok((start, end)),
                _ => Err(bad(format!("change {n}: `lines` is START-END"))),
            }
        };
        let at = if let Some(h) = text("handle") {
            if path.is_some() {
                return Err(bad(format!("change {n}: a handle has its own path")));
            }
            let Some(held) = Handle::parse(h) else {
                return Err(bad(not_a_handle(n, h)));
            };
            if let Some(l) = c.get("lines") {
                let (start, end) = range(l.as_str().unwrap_or_default())?;
                Target::Within { held, start, end }
            } else if let Some(after) = c.get("after") {
                let Some(after) = after.as_u64() else {
                    return Err(bad(format!("change {n}: `after` is a line number")));
                };
                Target::WithinAfter {
                    held,
                    after: after as u32,
                }
            } else {
                Target::Handle(held)
            }
        } else {
            let Some(path) = path else {
                return Err(bad(format!("change {n}: `path` is needed")));
            };
            if let Some(l) = text("lines") {
                let (start, end) = range(l)?;
                Target::Range { path, start, end }
            } else if let Some(after) = c.get("after").and_then(Value::as_u64) {
                Target::Insert {
                    path,
                    after: after as u32,
                }
            } else if c.get("create").and_then(Value::as_bool) == Some(true) {
                Target::NewFile { path }
            } else {
                return Err(bad(format!("change {n}: name one place")));
            }
        };
        out.push(Change {
            at,
            new: new.to_owned(),
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests;
