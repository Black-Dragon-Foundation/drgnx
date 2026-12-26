//! `change edit` and `change patch` (spec §5.3, plan Task 10): ordered changes to the text of files, by handle. Pure: the
//! overlay's texts and the changes in, the new texts and one outcome for each change out.
//!
//! The changes of one call go in the order given, and every one of them is judged against the texts as the call found them:
//! its handle (or its lines) names lines of those texts. A later change needs no new read, because the lines of an earlier
//! change in the same call move it (this module knows them). A change whose range an earlier change of the call removed,
//! replaced or cut is refused (`RangeRemovedBy`); the rest go in.
//!
//! The request has no field for the old text: the hash of a handle is the proof that the agent saw the lines.

use std::collections::BTreeMap;
use std::sync::Arc;

use crate::handle::{Handle, hash_of};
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
            && hash_of(&these.concat()) == h.hash
        {
            *why = RefuseWhy::Unsaved;
        }
    }
}

/// What became of one change.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// The change went in; HANDLE names its new lines as the call leaves them (a deletion names an empty range at its place).
    In { handle: Handle },
    /// The change did not go in. CURRENT is the handle of the lines now (for a stale handle), DIFF what changed since the
    /// text the agent was sent (when the hub still has it); for a place with no hash, the lines as they are.
    Refused {
        why: RefuseWhy,
        current: Option<Handle>,
        diff: Option<String>,
    },
}

impl RefuseWhy {
    /// The reason in words, as the one line of an outcome says it.
    fn words(&self) -> String {
        match self {
            RefuseWhy::HashDiffers => "hash differs".to_owned(),
            RefuseWhy::RangeRemovedBy(n) => format!("range removed by change {}", n + 1),
            RefuseWhy::PathOutsideWorktree => "path outside the worktree".to_owned(),
            RefuseWhy::NoSuchFile => "no such file".to_owned(),
            RefuseWhy::FileExists => "file exists".to_owned(),
            RefuseWhy::Unsaved => "the handle is of unsaved editor text: save it first".to_owned(),
            RefuseWhy::PastEnd => "past the end of the file".to_owned(),
            RefuseWhy::NoHash => {
                "no hash: give the handle, with `lines` or `after` for a part of it".to_owned()
            }
            RefuseWhy::OutsideHandle(a, b) => format!("outside the handle's range {a}-{b}"),
        }
    }
}

impl Outcome {
    /// The one line (or the line and the diff) that tells the agent what became of the change.
    pub fn line(&self) -> String {
        match self {
            Outcome::In { handle } => format!("in {}", handle.fmt()),
            Outcome::Refused { why, current, diff } => {
                let mut s = format!("refused ({})", why.words());
                if let Some(h) = current {
                    s.push_str(&format!(" current {}", h.fmt()));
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

fn refused(why: RefuseWhy) -> Outcome {
    Outcome::Refused {
        why,
        current: None,
        diff: None,
    }
}

/// A path that is empty, absolute or leaves the worktree.
fn outside(path: &str) -> bool {
    path.is_empty() || path.starts_with('/') || path.split('/').any(|c| c == "..")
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

/// The lines `start..end` of LINES that H names, when they are still what its hash says; else the refusal of the change.
fn held_by(
    lines: &[String],
    path: &str,
    h: &Handle,
    seen: &dyn Fn(&Handle) -> Option<String>,
) -> Result<(usize, usize), Outcome> {
    if h.end as usize > lines.len() || h.start == 0 {
        return Err(refused(RefuseWhy::PastEnd));
    }
    let (s, e) = (h.start as usize - 1, h.end as usize);
    let current: String = lines[s..e].concat();
    if hash_of(&current) != h.hash {
        return Err(Outcome::Refused {
            why: RefuseWhy::HashDiffers,
            current: Some(Handle::of(
                path,
                h.symbol.as_deref(),
                &current,
                h.start,
                h.end,
            )),
            diff: seen(h).map(|old| diff(&old, &current, h.start)),
        });
    }
    Ok((s, e))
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
    let mut out: Vec<Option<Outcome>> = vec![None; changes.len()];
    let mut files: BTreeMap<String, Found> = BTreeMap::new();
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
            if texts.contains_key(path) || created.contains_key(path) {
                out[i] = Some(refused(RefuseWhy::FileExists));
            } else {
                created.insert(path.to_owned(), (i, ch.new.clone()));
            }
            continue;
        }
        if !files.contains_key(path) {
            let Some(text) = texts.get(path) else {
                out[i] = Some(refused(RefuseWhy::NoSuchFile));
                continue;
            };
            files.insert(
                path.to_owned(),
                Found {
                    lines: split(text),
                    edits: Vec::new(),
                },
            );
        }
        let Some(file) = files.get_mut(path) else {
            continue;
        };
        let n = file.lines.len();
        let mut held = None;
        let (s, e) = match &ch.at {
            Target::Handle(h) => match held_by(&file.lines, path, h, seen) {
                Ok(range) => range,
                Err(refusal) => {
                    out[i] = Some(refusal);
                    continue;
                }
            },
            Target::Within {
                held: h,
                start,
                end,
            } => match held_by(&file.lines, path, h, seen) {
                Ok(range) => {
                    if *start < h.start || *end > h.end || end < start {
                        out[i] = Some(refused(RefuseWhy::OutsideHandle(h.start, h.end)));
                        continue;
                    }
                    held = Some(range);
                    (*start as usize - 1, *end as usize)
                }
                Err(refusal) => {
                    out[i] = Some(refusal);
                    continue;
                }
            },
            Target::WithinAfter { held: h, after } => match held_by(&file.lines, path, h, seen) {
                Ok(range) => {
                    if *after < h.start || *after > h.end {
                        out[i] = Some(refused(RefuseWhy::OutsideHandle(h.start, h.end)));
                        continue;
                    }
                    held = Some(range);
                    (*after as usize, *after as usize)
                }
                Err(refusal) => {
                    out[i] = Some(refusal);
                    continue;
                }
            },
            Target::Bare { start, end, .. } => {
                if *start < 1 || end < start || *end as usize > n {
                    out[i] = Some(refused(RefuseWhy::PastEnd));
                    continue;
                }
                let current = file.lines[*start as usize - 1..*end as usize].concat();
                out[i] = Some(Outcome::Refused {
                    why: RefuseWhy::NoHash,
                    current: Some(Handle::of(path, None, &current, *start, *end)),
                    diff: Some(numbered(&current, *start)),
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
        file.edits.push(Edit {
            change: i,
            start: s,
            end: e,
            new,
            held,
        });
    }
    for (path, mut file) in files {
        if file.edits.is_empty() {
            continue;
        }
        file.edits.sort_by_key(|e| (e.start, e.change));
        let mut result: Vec<String> = Vec::new();
        let mut cursor = 0;
        // of each edit: its lines of the file as it was (start, end) and of the result (from, to)
        let mut placed: Vec<(usize, usize, usize, usize)> = Vec::new();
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
            out[edit.change] = Some(Outcome::In {
                handle: Handle::of(&path, None, &edit.new.concat(), first, last),
            });
        }
        result.extend_from_slice(&file.lines[cursor.min(file.lines.len())..]);
        // a part of a handle's range answers with the whole range, which the next change can name
        for edit in &file.edits {
            let Some((s, e)) = edit.held else {
                continue;
            };
            let (from, to) = (moved(&placed, s, false), moved(&placed, e, true));
            let text = result[from..to].concat();
            out[edit.change] = Some(Outcome::In {
                handle: Handle::of(&path, None, &text, from as u32 + 1, to as u32),
            });
        }
        texts.insert(path, result.concat());
    }
    for (path, (i, new)) in created {
        let lines = new_lines(&new);
        let text: String = lines.concat();
        out[i] = Some(Outcome::In {
            handle: Handle::of(&path, None, &text, 1, lines.len() as u32),
        });
        texts.insert(path, text);
    }
    out.into_iter()
        .map(|o| o.unwrap_or_else(|| refused(RefuseWhy::NoSuchFile)))
        .collect()
}

/// The files that PATCH updates (`*** Update File: PATH`): the texts [`patch_to_changes`] needs.
pub fn patch_paths(patch: &str) -> Vec<String> {
    patch
        .lines()
        .filter_map(|l| l.strip_prefix("*** Update File: "))
        .map(|p| p.trim().to_owned())
        .collect()
}

/// The changes that PATCH names, against TEXTS: hunks with context and no line numbers (`*** Begin Patch`, `*** Update File:
/// PATH` or `*** Add File: PATH`, hunks that start with `@@`, lines that start with a space, `-` or `+`). A hunk that matches no
/// place, or more than one, is an error that names it.
pub fn patch_to_changes(
    texts: &BTreeMap<String, String>,
    patch: &str,
) -> villa::Result<Vec<Change>> {
    /// The file a patch part names, and its lines.
    enum Part {
        Update(String, Vec<Vec<String>>),
        Add(String, Vec<String>),
    }
    fn flush(
        part: Option<Part>,
        texts: &BTreeMap<String, String>,
        out: &mut Vec<Change>,
    ) -> villa::Result<()> {
        match part {
            None => {}
            Some(Part::Add(path, lines)) => out.push(Change {
                at: Target::NewFile { path },
                new: lines.iter().map(|l| format!("{l}\n")).collect(),
            }),
            Some(Part::Update(path, hunks)) => {
                for (n, hunk) in hunks.iter().enumerate() {
                    out.push(hunk_to_change(texts, &path, n + 1, hunk)?);
                }
            }
        }
        Ok(())
    }
    let mut out = Vec::new();
    let mut part: Option<Part> = None;
    for line in patch.lines() {
        if line == "*** Begin Patch" {
            continue;
        }
        if line == "*** End Patch" {
            flush(part.take(), texts, &mut out)?;
            continue;
        }
        if let Some(path) = line.strip_prefix("*** Update File: ") {
            flush(part.take(), texts, &mut out)?;
            part = Some(Part::Update(path.trim().to_owned(), Vec::new()));
            continue;
        }
        if let Some(path) = line.strip_prefix("*** Add File: ") {
            flush(part.take(), texts, &mut out)?;
            part = Some(Part::Add(path.trim().to_owned(), Vec::new()));
            continue;
        }
        if line.starts_with("*** ") {
            return Err(villa::Error::invalid(format!(
                "a patch line that is not supported: {line}"
            )));
        }
        match &mut part {
            Some(Part::Update(_, hunks)) => {
                if line.starts_with("@@") {
                    hunks.push(Vec::new());
                } else {
                    if hunks.is_empty() {
                        hunks.push(Vec::new());
                    }
                    if let Some(h) = hunks.last_mut() {
                        h.push(line.to_owned());
                    }
                }
            }
            Some(Part::Add(path, lines)) => match line.strip_prefix('+') {
                Some(text) => lines.push(text.to_owned()),
                None => {
                    return Err(villa::Error::invalid(format!(
                        "{path}: a line of an added file starts with `+`"
                    )));
                }
            },
            None => {
                return Err(villa::Error::invalid(format!(
                    "a patch line before any file: {line}"
                )));
            }
        }
    }
    flush(part.take(), texts, &mut out)?;
    if out.is_empty() {
        return Err(villa::Error::invalid("the patch changes no file"));
    }
    Ok(out)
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

/// The changes that the `args` of `change op=edit` name, in the order given. A change names exactly one place (`handle`
/// alone or with `lines` or `after` for a part of it, or `path` with `lines`, `after` or `create`) and has its `new`
/// text; any other key is an error that names it.
pub fn changes_from_args(args: &serde_json::Value) -> villa::Result<Vec<Change>> {
    use serde_json::Value;
    let bad = |m: String| villa::Error::invalid(m);
    let Some(obj) = args.as_object() else {
        return Err(bad("args: an object with `changes`".into()));
    };
    if let Some(k) = obj.keys().find(|k| *k != "changes") {
        return Err(bad(format!("args: unknown key `{k}`")));
    }
    let Some(list) = obj.get("changes").and_then(Value::as_array) else {
        return Err(bad("args: `changes` is a list".into()));
    };
    if list.is_empty() {
        return Err(bad("args: `changes` is empty".into()));
    }
    let mut out = Vec::new();
    for (i, c) in list.iter().enumerate() {
        let n = i + 1;
        let Some(c) = c.as_object() else {
            return Err(bad(format!("change {n}: an object")));
        };
        if let Some(k) = c
            .keys()
            .find(|k| !["handle", "path", "lines", "after", "create", "new"].contains(&k.as_str()))
        {
            return Err(bad(format!(
                "change {n}: unknown key `{k}` (the request has no old text: the handle is the proof)"
            )));
        }
        let Some(new) = c.get("new").and_then(Value::as_str) else {
            return Err(bad(format!("change {n}: `new` is a string")));
        };
        let text = |k: &str| c.get(k).and_then(Value::as_str);
        let path = text("path").map(str::to_owned);
        let places = ["handle", "lines", "after", "create"]
            .iter()
            .filter(|k| c.contains_key(**k))
            .count();
        let part = c.contains_key("handle") && c.contains_key("lines") != c.contains_key("after");
        if places != 1 + usize::from(part) || (part && c.contains_key("create")) {
            return Err(bad(format!(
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
                return Err(bad(format!("change {n}: `{h}` is not a handle")));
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
