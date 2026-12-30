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

use crate::handle::{Checkout, Found as Place, Handle, Index, MAX_K};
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
    /// A part of the range of HELD that its text names (`at`).
    Text { held: Handle, find: Find },
    /// The one place of the whole file where the text OLD stands, with no proof.
    PathText { path: String, old: String },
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
    /// No line of the range (these two lines) is what this argument names.
    NotFound(&'static str, u32, u32),
    /// What this argument names stands at each of these lines.
    Many(&'static str, Vec<u32>),
    /// `from` alone names the head of a body, and `new` brings a body.
    HeadAlone,
    /// The `old` of a [`Target::PathText`] is nowhere in the file.
    NotInFile,
    /// It stands at these lines: more than one place.
    ManyInFile(Vec<u32>),
    /// It has more than [`OLD_LINES`] lines.
    OldTooLong,
    /// It is empty.
    OldEmpty,
    /// The editor holds text of the file that is not saved.
    UnsavedFile,
}

/// The most lines of the `old` of a change with no proof.
pub const OLD_LINES: usize = 40;

/// What names a place in the range of a [`Target::Text`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Find {
    /// The whole range.
    All,
    /// The lines from FROM to TO (TO none: the lines of FROM), whole lines as the file has them.
    Lines { from: String, to: Option<String> },
    /// New lines after these lines.
    After(String),
    /// A text that stands once in the range: the new text takes its place.
    Old(String),
    /// The lines START to END of the file.
    Numbers { start: u32, end: u32 },
    /// New lines after this line of the file.
    AfterLine(u32),
}

/// Names the refusal of a handle that is of UNSAVED text: of the outcomes of CHANGES that say the hash differs, those whose
/// handle is of the editor's lines of the file.
pub fn name_unsaved(changes: &[Change], out: &mut [Outcome], unsaved: &[(String, Arc<[u8]>)]) {
    for (ch, o) in changes.iter().zip(out) {
        let h = match &ch.at {
            Target::Handle(h)
            | Target::Within { held: h, .. }
            | Target::WithinAfter { held: h, .. }
            | Target::Text { held: h, .. } => h,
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
            && h.holds(&these.concat())
        {
            *why = RefuseWhy::Unsaved;
        }
    }
}

/// Why a change of `old` with no proof of CHANGES cannot be made while the editor holds the UNSAVED text of its file,
/// which counts as the text of that file: the place of the change (from 0) and the words. None when no such file is
/// unsaved.
pub fn on_unsaved(changes: &[Change], unsaved: &[(String, Arc<[u8]>)]) -> Option<(usize, String)> {
    changes.iter().enumerate().find_map(|(i, ch)| {
        let Target::PathText { path, old } = &ch.at else {
            return None;
        };
        let (_, typed) = unsaved.iter().find(|(p, _)| p == path)?;
        let lines = split(&String::from_utf8_lossy(typed));
        let why = match find_once(&lines, old, &ch.new) {
            Ok(_) => RefuseWhy::UnsavedFile,
            Err(why) => why,
        };
        Some((
            i,
            format!("{path}, as the editor holds it: {}", why.words()),
        ))
    })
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
        /// Of a place that its text named: its lines before and after. HANDLE is then the range of the proof as the
        /// call leaves it.
        places: Option<Placed>,
        /// The number of the text of HANDLE's lines for a short proof; none when they do not stand once.
        short: Option<u64>,
        /// The first and last line that the change replaced, when their count is not the count of the new lines: an
        /// answer says it, so that more lines than meant are seen at once.
        was: Option<(u32, u32)>,
        /// The `old` of the change began or ended inside a longer name.
        inside: bool,
    },
    /// The change did not go in. CURRENT is the handle of the lines now (for a stale handle), DIFF what changed since the
    /// text the agent was sent (when the hub still has it); for a place with no hash, the lines as they are.
    Refused {
        why: RefuseWhy,
        current: Option<Handle>,
        diff: Option<String>,
    },
}

/// The lines of a place before the call and of its new text after it (1-based, both in; a last line below the first is
/// none).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Placed {
    pub was: (u32, u32),
    pub now: (u32, u32),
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
            RefuseWhy::NotFound(arg, a, b) => format!(
                "`{arg}` is nowhere in lines {a}-{b}: it is the text of whole lines as the file has them (`old`: a part)"
            ),
            RefuseWhy::Many(arg, at) => {
                let shown: Vec<String> = at.iter().take(10).map(u32::to_string).collect();
                let rest = match at.len() {
                    n @ 11.. => format!(" and {} more", n - 10),
                    _ => String::new(),
                };
                format!(
                    "`{arg}` stands at lines {}{rest}: give more lines of it (two lines may name a place), or `lines`",
                    shown.join(", ")
                )
            }
            RefuseWhy::HeadAlone => "`from` alone is the first line of a body and `new` brings a body, so the old body \
                 would stay below it: give `to` (the last line of the body), or `old` to change only the line"
                 .to_owned(),
            RefuseWhy::NotInFile => "`old` is nowhere in the file: it is the text as the file has it, with its spaces".to_owned(),
            RefuseWhy::ManyInFile(at) => {
                let shown: Vec<String> = at.iter().take(10).map(u32::to_string).collect();
                let rest = match at.len() {
                    n @ 11.. => format!(" and {} more", n - 10),
                    _ => String::new(),
                };
                format!(
                    "`old` stands at lines {}{rest}: it must stand once, so give more of the text around it",
                    shown.join(", ")
                )
            }
            RefuseWhy::OldTooLong => format!(
                "`old` is more than {OLD_LINES} lines: this form is for a small change; read the lines and send their proof \
                 (`at`)"
            ),
            RefuseWhy::OldEmpty => "`old` is empty".to_owned(),
            RefuseWhy::UnsavedFile => "it holds text of this file that is not saved: save or drop it first".to_owned(),
        }
    }
}

impl Outcome {
    /// The one line (or the line and the diff) that tells the agent what became of the change. A change of a place that
    /// its text named says where it was and where its new lines are; who answers adds the proof of the range once for
    /// each file.
    pub fn line(&self, at: &Checkout) -> String {
        match self {
            Outcome::In {
                places: Some(p),
                moved,
                replaced,
                ..
            } => {
                let lines = |(a, b): (u32, u32)| match b.cmp(&a) {
                    std::cmp::Ordering::Less => "nothing".to_owned(),
                    std::cmp::Ordering::Equal => a.to_string(),
                    std::cmp::Ordering::Greater => format!("{a}-{b}"),
                };
                let mut s = match p.was.1 < p.was.0 {
                    true => format!("after {} -> {}", p.was.1, lines(p.now)),
                    false => format!("{} -> {}", lines(p.was), lines(p.now)),
                };
                if let Some(Moved { was, now }) = moved {
                    s.push_str(&format!(
                        " (moved: lines {}-{} are now {}-{})",
                        was.0, was.1, now.0, now.1
                    ));
                }
                push_replaced(&mut s, replaced.as_deref());
                s
            }
            Outcome::In {
                handle,
                moved: None,
                replaced,
                was,
                inside,
                ..
            } => {
                let mut s = format!("in {}", handle.text(at));
                push_was(&mut s, *was);
                push_replaced(&mut s, replaced.as_deref());
                if *inside {
                    s.push_str(INSIDE);
                }
                s
            }
            Outcome::In {
                handle,
                moved: Some(Moved { was, now }),
                place,
                replaced,
                ..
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

/// ` (was A-B)`: the lines that a change replaced, when it did not put as many back.
pub fn push_was(s: &mut String, was: Option<(u32, u32)>) {
    match was {
        Some((a, b)) if a == b => s.push_str(&format!(" (was {a})")),
        Some((a, b)) => s.push_str(&format!(" (was {a}-{b})")),
        None => {}
    }
}

/// The lines `start..end` (0-based, `end` out) that ADDED new lines replaced, when the counts differ.
fn was_of(start: usize, end: usize, added: usize) -> Option<(u32, u32)> {
    (end > start && end - start != added).then(|| (start as u32 + 1, end as u32))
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
    /// A place that its text names ([`Target::Text`]).
    text: bool,
    /// [`Outcome::In`]'s `inside`.
    inside: bool,
}

/// What an answer says of a change whose `old` began or ended inside a longer name.
pub const INSIDE: &str = "; `old` was inside a longer name";

/// Whether C can be a part of a name.
fn of_name(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Where OLD stands in the whole of LINES, once: the lines that it covers (0-based, end out), their text with NEW in its
/// place, and whether the match begins or ends inside a longer name.
fn find_once(
    lines: &[String],
    old: &str,
    new: &str,
) -> Result<(usize, usize, String, bool), RefuseWhy> {
    let old = old.replace("\r\n", "\n");
    if old.is_empty() {
        return Err(RefuseWhy::OldEmpty);
    }
    if old.strip_suffix('\n').unwrap_or(&old).split('\n').count() > OLD_LINES {
        return Err(RefuseWhy::OldTooLong);
    }
    match place_in(lines, 0, lines.len(), &Find::Old(old.clone()), new) {
        Ok((s, e, Some(text))) => {
            let joined: String = lines.iter().map(|l| format!("{}\n", bare(l))).collect();
            let cuts = |at: usize| {
                joined[..at].chars().next_back().is_some_and(of_name)
                    && joined[at..].chars().next().is_some_and(of_name)
            };
            let inside = joined
                .find(&old)
                .is_some_and(|at| cuts(at) || cuts(at + old.len()));
            Ok((s, e, text, inside))
        }
        Ok(_) | Err(RefuseWhy::NotFound(..)) => Err(RefuseWhy::NotInFile),
        Err(RefuseWhy::Many(_, at)) => Err(RefuseWhy::ManyInFile(at)),
        Err(why) => Err(why),
    }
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
        Place::Several => match file.short_places(h.end + 1 - h.start, &h.hash) {
            at if at.is_empty() => RefuseWhy::Several,
            at => RefuseWhy::Many("the proof", at),
        },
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
            | Target::WithinAfter { held: h, .. }
            | Target::Text { held: h, .. } => h.path.as_str(),
            Target::Range { path, .. }
            | Target::Bare { path, .. }
            | Target::Insert { path, .. }
            | Target::NewFile { path }
            | Target::PathText { path, .. } => path.as_str(),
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
        let mut rewritten = None;
        let mut inside = false;
        let (s, e) = match &ch.at {
            Target::PathText { old, .. } => match find_once(&file.lines, old, &ch.new) {
                Ok((from, end, text, cut)) => {
                    (rewritten, inside) = (Some(text), cut);
                    (from, end)
                }
                Err(why) => {
                    out[i] = Some(refused(why));
                    continue;
                }
            },
            Target::Text { held: h, find } => match held_by(index, path, h, seen) {
                Ok((_, _, Some(to)))
                    if matches!(find, Find::Numbers { .. } | Find::AfterLine(_)) =>
                {
                    out[i] = Some(part_moved(index, path, h, to));
                    continue;
                }
                Ok((s, e, to)) => match place_in(&file.lines, s, e, find, &ch.new) {
                    Ok((from, end, new)) => {
                        (held, moved, rewritten) = (Some((s, e)), to, new);
                        (from, end)
                    }
                    Err(why) => {
                        out[i] = Some(refused(why));
                        continue;
                    }
                },
                Err(refusal) => {
                    out[i] = Some(*refusal);
                    continue;
                }
            },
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
        let text = matches!(ch.at, Target::Text { .. });
        // the new text of an `old` place is the lines around it with the change in them: it keeps what the lines had at
        // their end
        let ends_line = rewritten.is_none() && ch.new.ends_with('\n');
        let mut new = new_lines(rewritten.as_deref().unwrap_or(&ch.new));
        // new lines end as the lines that they replace (for an insert: as the line above): a file can have both ends,
        // and its last line can have none, which says nothing
        let ends = |i: usize| {
            let line = file.lines.get(i).filter(|l| l.ends_with('\n'));
            line.map(|l| l.ends_with("\r\n"))
        };
        let windows = match (s..e).filter_map(ends).reduce(|a, b| a && b) {
            Some(windows) => windows,
            None => ends(s.saturating_sub(1))
                .or_else(|| ends(0))
                .unwrap_or(false),
        };
        if windows {
            for line in &mut new {
                if line.ends_with('\n') && !line.ends_with("\r\n") {
                    line.pop();
                    line.push_str("\r\n");
                }
            }
        }
        // a file with no line end at its end keeps that when its end changes, unless the new text has one
        if e == n
            && !ends_line
            && file.lines.last().is_some_and(|l| !l.ends_with('\n'))
            && let Some(last) = new.last_mut()
        {
            while last.ends_with('\n') || last.ends_with('\r') {
                last.pop();
            }
        }
        // a place that moved, or whose text stands elsewhere too, is shown as it was: the agent sees what it replaced
        let by_handle = matches!(
            ch.at,
            Target::Handle(_) | Target::Within { .. } | Target::WithinAfter { .. }
        );
        // a place that its text names is shown only when the range moved: the agent named what it replaced
        let (from, to) = held.unwrap_or((s, e));
        let replaced = (handles
            && e > s
            && (by_handle && (moved.is_some() || !index.alone(from, to - from))
                || text && moved.is_some()))
        .then(|| place_of(&file.lines[s..e].concat(), s as u32 + 1));
        file.edits.push(Edit {
            change: i,
            start: s,
            end: e,
            new,
            held,
            moved,
            replaced,
            text,
            inside,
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
            // lines put after a last line with no line end do not join it; it gets the end of the line above
            if edit.start == edit.end && !edit.new.is_empty() {
                let above = result.iter().rev().find(|l| l.ends_with('\n'));
                let windows = above.is_some_and(|l| l.ends_with("\r\n"));
                if let Some(last) = result.last_mut()
                    && !last.ends_with('\n')
                {
                    last.push_str(if windows { "\r\n" } else { "\n" });
                }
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
                places: None,
                short: handles.then(|| index.short_key(first, last)).flatten(),
                was: was_of(edit.start, edit.end, edit.new.len()),
                inside: edit.inside,
            });
        }
        // a part of a handle's range answers with the whole range, which the next change can name
        for edit in &file.edits {
            let Some((s, e)) = edit.held else {
                continue;
            };
            let (from, to) = (moved(&placed, s, false), moved(&placed, e, true));
            let proof = handle_of(from as u32 + 1, to as u32);
            out[edit.change] = Some(Outcome::In {
                handle: proof,
                moved: edit.moved,
                place: None,
                replaced: edit.replaced.clone(),
                places: edit.text.then(|| {
                    placed
                        .iter()
                        .find(|p| (p.0, p.1) == (edit.start, edit.end))
                        .map_or_else(Placed::default, |p| Placed {
                            was: (p.0 as u32 + 1, p.1 as u32),
                            now: (p.2 as u32 + 1, p.3 as u32),
                        })
                }),
                short: handles
                    .then(|| index.short_key(from as u32 + 1, to as u32))
                    .flatten(),
                was: was_of(edit.start, edit.end, edit.new.len()),
                inside: edit.inside,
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
            places: None,
            short: handles
                .then(|| Index::new(&text).short_key(1, last))
                .flatten(),
            was: None,
            inside: false,
        });
        made.push((path, text));
    }
    texts.extend(made);
    out.into_iter()
        .map(|o| o.unwrap_or_else(|| refused(RefuseWhy::NoSuchFile)))
        .collect()
}

/// The lines of a place of a [`Target::Text`], as the file has them without their line ends.
fn want(text: &str) -> Vec<&str> {
    let text = text.strip_suffix('\n').unwrap_or(text);
    text.split('\n')
        .map(|l| l.strip_suffix('\r').unwrap_or(l))
        .collect()
}

/// LINE without its line end.
fn bare(line: &str) -> &str {
    let line = line.strip_suffix('\n').unwrap_or(line);
    line.strip_suffix('\r').unwrap_or(line)
}

/// Each place in `lines[s..e]` where the lines WANT stand, as the first line's place in LINES.
fn standing(lines: &[String], s: usize, e: usize, want: &[&str]) -> Vec<usize> {
    (s..e)
        .filter(|&i| {
            i + want.len() <= e && want.iter().zip(&lines[i..]).all(|(w, l)| *w == bare(l))
        })
        .collect()
}

/// The one of FOUND (places of the argument ARG in the range), or why there is not one.
fn one(found: Vec<usize>, arg: &'static str, range: (u32, u32)) -> Result<usize, RefuseWhy> {
    match found.as_slice() {
        [at] => Ok(*at),
        [] => Err(RefuseWhy::NotFound(arg, range.0, range.1)),
        many => Err(RefuseWhy::Many(
            arg,
            many.iter().map(|i| *i as u32 + 1).collect(),
        )),
    }
}

/// The opening brackets of S less its closing ones.
fn balance(s: &str) -> i64 {
    s.chars()
        .map(|c| match c {
            '{' | '(' | '[' => 1,
            '}' | ')' | ']' => -1,
            _ => 0,
        })
        .sum()
}

/// Whether the lines FROM (of the file) are the head of a body and NEW brings a body of its own: replacing the head alone
/// would leave the old body below the new one. A head opens more brackets than it closes, or ends in `:`; a body closes
/// them in NEW, or is indented under its first line.
fn head_alone(from: &[String], new: &str) -> bool {
    let new_lines: Vec<&str> = new.lines().collect();
    if new_lines.len() <= from.len() {
        return false;
    }
    let head = from.concat();
    if balance(&head) > 0 && balance(new) < balance(&head) {
        return true;
    }
    let indent = |l: &str| l.len() - l.trim_start().len();
    let first = new_lines.first().map_or(0, |l| indent(l));
    bare(from.last().map_or("", String::as_str))
        .trim_end()
        .ends_with(':')
        && new_lines
            .iter()
            .rev()
            .find(|l| !l.trim().is_empty())
            .is_some_and(|l| indent(l) > first)
}

/// Where FIND puts a change in the lines `s..e` of a file (the range that the proof names), and the new text there.
fn place_in(
    lines: &[String],
    s: usize,
    e: usize,
    find: &Find,
    new: &str,
) -> Result<(usize, usize, Option<String>), RefuseWhy> {
    let range = (s as u32 + 1, e as u32);
    match find {
        Find::All => Ok((s, e, None)),
        Find::Numbers { start, end } => {
            if *start <= s as u32 || *end > e as u32 || end < start {
                return Err(RefuseWhy::OutsideHandle(range.0, range.1));
            }
            Ok((*start as usize - 1, *end as usize, None))
        }
        Find::AfterLine(line) => {
            if *line <= s as u32 || *line > e as u32 {
                return Err(RefuseWhy::OutsideHandle(range.0, range.1));
            }
            Ok((*line as usize, *line as usize, None))
        }
        Find::Lines { from, to } => {
            let from = want(from);
            let first = one(standing(lines, s, e, &from), "from", range)?;
            match to {
                None => {
                    let end = first + from.len();
                    if head_alone(&lines[first..end], new) {
                        return Err(RefuseWhy::HeadAlone);
                    }
                    Ok((first, end, None))
                }
                Some(to) => {
                    let to = want(to);
                    let ends = standing(lines, s, e, &to)
                        .into_iter()
                        .filter(|&p| p >= first && p + to.len() >= first + from.len())
                        .collect();
                    let last = one(ends, "to", range)?;
                    Ok((first, last + to.len(), None))
                }
            }
        }
        Find::After(after) => {
            let after = want(after);
            let at = one(standing(lines, s, e, &after), "after", range)? + after.len();
            Ok((at, at, None))
        }
        Find::Old(old) => {
            let old = old.replace("\r\n", "\n");
            let joined: String = lines[s..e]
                .iter()
                .map(|l| format!("{}\n", bare(l)))
                .collect();
            // the number of the line of `joined` that holds byte AT
            let line_of = |at: usize| {
                joined.as_bytes()[..at]
                    .iter()
                    .filter(|b| **b == b'\n')
                    .count()
            };
            let found: Vec<usize> = joined
                .char_indices()
                .map(|(i, _)| i)
                .filter(|&i| joined[i..].starts_with(&old))
                .collect();
            let lines_found = found.iter().map(|&i| s + line_of(i)).collect::<Vec<_>>();
            let at = match found.as_slice() {
                [at] => *at,
                [] => return Err(RefuseWhy::NotFound("old", range.0, range.1)),
                _ => {
                    return Err(RefuseWhy::Many(
                        "old",
                        lines_found.iter().map(|i| *i as u32 + 1).collect(),
                    ));
                }
            };
            let (first, last) = (line_of(at), line_of(at + old.len() - 1));
            let start_of = |n: usize| {
                joined
                    .split_inclusive('\n')
                    .take(n)
                    .map(str::len)
                    .sum::<usize>()
            };
            let text = format!(
                "{}{new}{}",
                &joined[start_of(first)..at],
                &joined[at + old.len()..start_of(last + 1)]
            );
            Ok((s + first, s + last + 1, Some(text)))
        }
    }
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
                "description": "applied in this order; all are judged against the text before the call",
                "items": {
                    "type": "object",
                    "properties": {
                        "at": {"type": "string", "description": "PATH@A-B PROOF: the file and the last line of a read; alone, the whole range is replaced"},
                        "edits": {"type": "array", "description": "with at: several places of that range, each {from,to,after,old,lines,new}", "items": {"type": "object"}},
                        "from": {"type": "string", "description": "with at: the first line of the place, whole, with its spaces (more lines when it stands twice)"},
                        "to": {"type": "string", "description": "with from: the last line of the place"},
                        "old": {"type": "string", "description": "with path and no proof: a text that stands once in the whole file, of at most 40 lines, for a small change that you know; with at: once in the range. `new` replaces it"},
                        "handle": {"type": "string", "description": "a handle of a code answer (H:…), instead of at"},
                        "lines": {"type": "string", "description": "with at or handle: START-END, in the file's line numbers"},
                        "after": {"description": "with at: a line of the range, or its number: new lines go after it; with path: 0 only, at the start"},
                        "path": {"type": "string", "description": "with old, create or after 0: the file"},
                        "create": {"type": "boolean", "description": "a new file"},
                        "new": {"type": "string", "description": "the new text; empty deletes"}
                    },
                    "additionalProperties": false
                }
            }
        },
        "required": ["changes"],
        "additionalProperties": false
    })
}

/// A correct call of `change op=edit`, for a refusal of one that has another form.
const EDIT_CALL: &str = r#"change op=edit args={"changes":[{"at":"src/a.rs@10-20 …","from":"the first line","to":"the last line","new":"the new lines\n"}]}"#;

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
                 args={args}` (with the same `worktree`) ends in the proof for an edit"
            )
        }
        None => format!(
            "change {n}: `{h}` is not a proof. The answer of `code op=read args={{\"path\":…,\"lines\":\"A-B\"}}` ends in \
             `@A-B PROOF`: give `at` as the path and that line, `PATH@A-B PROOF`"
        ),
    }
}

/// `A-B` or `A` of a `lines` argument.
fn range_of(n: usize, l: &str) -> villa::Result<(u32, u32)> {
    let (a, b) = l.split_once('-').unwrap_or((l, l));
    match (a.trim().parse::<u32>(), b.trim().parse::<u32>()) {
        (Ok(start), Ok(end)) => Ok((start, end)),
        _ => Err(villa::Error::invalid(format!(
            "change {n}: `lines` is START-END"
        ))),
    }
}

/// The keys of one place inside an `at`.
const PLACE_KEYS: [&str; 6] = ["from", "to", "after", "old", "lines", "new"];

/// The change of one place C of the range that HELD proves (change N of the call).
fn at_change(
    n: usize,
    held: &Handle,
    c: &serde_json::Map<String, serde_json::Value>,
) -> villa::Result<Change> {
    let bad = |m: String| villa::Error::invalid(format!("change {n}: {m}"));
    let Some(new) = c.get("new").and_then(serde_json::Value::as_str) else {
        return Err(bad("`new` is a string".into()));
    };
    let text = |k: &str| -> villa::Result<Option<String>> {
        match c.get(k) {
            None => Ok(None),
            Some(v) => match v.as_str() {
                Some(s) if !s.is_empty() => Ok(Some(s.to_owned())),
                _ => Err(bad(format!("`{k}` is a text that is not empty"))),
            },
        }
    };
    let places: Vec<&str> = ["from", "after", "old", "lines"]
        .into_iter()
        .filter(|k| c.contains_key(*k))
        .collect();
    if places.len() > 1 || (c.contains_key("to") && places != ["from"]) {
        return Err(bad(
            "name one place: `from` (with `to`), `after`, `old` or `lines`".into(),
        ));
    }
    let find = match places.first() {
        None => Find::All,
        Some(&"from") => Find::Lines {
            from: text("from")?.unwrap_or_default(),
            to: text("to")?,
        },
        Some(&"old") => Find::Old(text("old")?.unwrap_or_default()),
        Some(&"after") => match c.get("after").and_then(serde_json::Value::as_u64) {
            Some(line) => Find::AfterLine(line as u32),
            None => Find::After(text("after")?.unwrap_or_default()),
        },
        Some(_) => {
            let (start, end) = range_of(n, &text("lines")?.unwrap_or_default())?;
            Find::Numbers { start, end }
        }
    };
    Ok(Change {
        at: Target::Text {
            held: held.clone(),
            find,
        },
        new: new.to_owned(),
    })
}

/// The changes of the entry C that has `at` (change N of the call): one, or one for each of its `edits`.
fn at_changes(
    n: usize,
    c: &serde_json::Map<String, serde_json::Value>,
) -> villa::Result<Vec<Change>> {
    let bad = |m: String| villa::Error::invalid(format!("change {n}: {m}"));
    let at = c
        .get("at")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default();
    let Some(held) = Handle::parse(at) else {
        return Err(villa::Error::invalid(not_a_handle(n, at)));
    };
    let allowed: &[&str] = if c.contains_key("edits") {
        &["at", "edits"]
    } else {
        &["at", "from", "to", "after", "old", "lines", "new"]
    };
    if let Some(k) = c.keys().find(|k| !allowed.contains(&k.as_str())) {
        return Err(bad(format!("unknown key `{k}` with `at`")));
    }
    let Some(edits) = c.get("edits") else {
        return Ok(vec![at_change(n, &held, c)?]);
    };
    let list = edits
        .as_array()
        .filter(|l| !l.is_empty())
        .ok_or_else(|| bad("`edits` is a list that is not empty".into()))?;
    list.iter()
        .map(|e| {
            let e = e
                .as_object()
                .ok_or_else(|| bad("each of `edits` is an object".into()))?;
            if let Some(k) = e.keys().find(|k| !PLACE_KEYS.contains(&k.as_str())) {
                return Err(bad(format!("unknown key `{k}` in `edits`")));
            }
            at_change(n, &held, e)
        })
        .collect()
}

/// The changes that the `args` of `change op=edit` name, in the order given. A change names exactly one place (`at` with
/// `from`, `after`, `old` or `lines` for a part of its range; `handle` alone or with `lines` or `after`; or `path` with
/// `lines`, `after` or `create`) and has its `new` text; any other key is an error that names it.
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
        if c.contains_key("at") {
            out.extend(at_changes(n, c)?);
            continue;
        }
        // a small change of a text that the caller knows: no proof, the text stands once in the file
        if c.contains_key("old") && c.contains_key("path") && !c.contains_key("handle") {
            let text = |k: &str| c.get(k).and_then(Value::as_str).map(str::to_owned);
            match (text("path"), text("old"), text("new"), c.len()) {
                (Some(path), Some(old), Some(new), 3) => out.push(Change {
                    at: Target::PathText { path, old },
                    new,
                }),
                _ => {
                    return Err(form(format!(
                        "change {n}: `old` with no `at` takes `path`, `old` and `new`, all texts, and nothing else"
                    )));
                }
            }
            continue;
        }
        if let Some(k) = c
            .keys()
            .find(|k| !["handle", "path", "lines", "after", "create", "new"].contains(&k.as_str()))
        {
            return Err(form(format!(
                "change {n}: unknown key `{k}` (`from`, `to` and `old` are places of an `at`)"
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
                "change {n}: name one place: `at`, `handle` (with `lines` or `after` for a part of it), or `path` with \
                 `create` or `after`"
            )));
        }
        let at = if let Some(h) = text("handle") {
            if path.is_some() {
                return Err(bad(format!("change {n}: a handle has its own path")));
            }
            let Some(held) = Handle::parse(h) else {
                return Err(bad(not_a_handle(n, h)));
            };
            if let Some(l) = c.get("lines") {
                let (start, end) = range_of(n, l.as_str().unwrap_or_default())?;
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
                let (start, end) = range_of(n, l)?;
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
