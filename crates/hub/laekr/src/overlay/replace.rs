//! `change replace`: one matcher over the places that a list names, as changes of the overlay.
//!
//! The list is the answer of a search, so the agent names the places with no text of them. An entry is a handle, whose hash
//! proves its lines; `PATH:LINE@HASH`, a line as a search showed it, whose hash proves that line; `PATH:LINE` or
//! `PATH:A-B` (at most [`PLACE_LINES`] lines), which the matcher alone proves; `PATH:all`, the whole file; or `GLOB:all`
//! (a path with `*`), each file of the worktree that the glob matches and that an agent may read. A file of a glob with no
//! match is not an error. The matcher is a literal text (`old` and `new`) or a structural pattern with `$A` holes
//! (`pattern` and `rewrite`), parsed in the language of each file; only a match that begins in a named line changes.
//!
//! Every place is resolved on the text before the call, so a change never moves the next one. It is all or nothing: a
//! hash that the text does not agree with, a place that the session read with other text, two places that share
//! a line, a place outside its file, a language with no grammar, or a place with no match (unless `partial`) changes
//! nothing. The answer shows each changed line before and after, so that a place that moved is seen.

use hefill::handle::Checkout;
use std::collections::{BTreeMap, BTreeSet};

use hefill::apply::{Change, Target};
use hefill::handle::Handle;
use hefill::ledger::Sent;
use hrafn::chunk::ParserSet;
use hrafn::files::PathGlobs;
use hrafn::structural::Pattern;
use serde_json::Value;

/// The most lines that a place with no hash names.
pub const PLACE_LINES: u32 = 50;

/// What to find in the places, and what to put there.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Matcher {
    /// The literal text OLD becomes NEW; with WORD, only where OLD is not a part of a longer name.
    Text {
        old: String,
        new: String,
        word: bool,
    },
    /// Each match of the structural PATTERN becomes REWRITE.
    Pattern { pattern: String, rewrite: String },
}

/// The lines of one file that an entry names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Lines {
    /// The whole file.
    All,
    /// The lines START to END (1-based, both in).
    Range { start: u32, end: u32, proof: Proof },
}

/// What a place says about the text that its lines had.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Proof {
    /// Nothing: only the read ledger and the matcher can speak against the place.
    None,
    /// Nothing, from a caller whose reads are no proof ([`hefill::ledger::may_serve_many`]): refused, and the answer
    /// gives the form that goes in.
    Needed,
    /// The hash of a handle: of all its lines.
    Handle(String),
    /// The hash of one line as a search showed it (`PATH:LINE@HASH`).
    Shown(String),
}

/// One entry of the list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Place {
    pub path: String,
    pub lines: Lines,
}

impl Place {
    /// Whether the entry names the files that a glob matches.
    pub(super) fn is_glob(&self) -> bool {
        self.lines == Lines::All && self.path.contains('*')
    }

    /// The place that S names: a handle, `PATH:LINE`, `PATH:A-B` or `PATH:all`.
    pub(super) fn parse(s: &str) -> Result<Place, String> {
        let bad = || {
            format!(
                "not a handle or a place (path:line@hash or path:all; the editor also takes path:line and path:A-B): {s:?}"
            )
        };
        if let Some(h) = Handle::parse(s) {
            return Ok(Place {
                path: h.path,
                lines: Lines::Range {
                    start: h.start,
                    end: h.end,
                    proof: Proof::Handle(h.hash),
                },
            });
        }
        if s.starts_with("H:") {
            return Err(bad());
        }
        let (path, lines) = s.rsplit_once(':').ok_or_else(bad)?;
        if path.is_empty() {
            return Err(bad());
        }
        if lines == "all" {
            return Ok(Place {
                path: path.to_owned(),
                lines: Lines::All,
            });
        }
        if path.contains('*') {
            return Err(format!("{s}: a glob names whole files: write {path}:all"));
        }
        let (lines, proof) = match lines.split_once('@') {
            Some((line, hash)) if is_line_hash(hash) && !line.contains('-') => {
                (line, Proof::Shown(hash.to_owned()))
            }
            Some(_) => return Err(bad()),
            None => (lines, Proof::None),
        };
        let (start, end) = lines.split_once('-').unwrap_or((lines, lines));
        let (start, end) = match (start.parse::<u32>(), end.parse::<u32>()) {
            (Ok(s), Ok(e)) if s > 0 && e >= s => (s, e),
            _ => return Err(bad()),
        };
        if end - start >= PLACE_LINES {
            return Err(format!(
                "{s}: a place names at most {PLACE_LINES} lines; write {path}:all for the whole file"
            ));
        }
        Ok(Place {
            path: path.to_owned(),
            lines: Lines::Range { start, end, proof },
        })
    }
}

/// One replacement: the places, the matcher, and whether places with no match are allowed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Replace {
    pub places: Vec<Place>,
    pub matcher: Matcher,
    pub partial: bool,
    /// The paths that only a glob names ([`expand`]): one with no match is not named as unmatched.
    pub globbed: BTreeSet<String>,
}

/// The most files that the globs of one call name.
pub const GLOB_FILES: usize = 500;

/// REPLACE with each glob place made into one place for each of FILES that the glob matches. A file that the list also
/// names by its path keeps only that entry.
pub(super) fn expand(mut replace: Replace, files: &[String]) -> villa::Result<Replace> {
    let refuse = |m: String| Err(villa::Error::invalid(format!("{m}. Nothing is changed")));
    let (globs, mut places): (Vec<Place>, Vec<Place>) = std::mem::take(&mut replace.places)
        .into_iter()
        .partition(Place::is_glob);
    let named: BTreeSet<String> = places.iter().map(|p| p.path.clone()).collect();
    for glob in &globs {
        let matcher = PathGlobs::new(std::slice::from_ref(&glob.path), &[]);
        let mut found = files.iter().filter(|f| matcher.allows(f)).peekable();
        if found.peek().is_none() {
            return refuse(format!("{}: no file matches", glob.path));
        }
        replace
            .globbed
            .extend(found.filter(|f| !named.contains(*f)).cloned());
    }
    if replace.globbed.len() > GLOB_FILES {
        return refuse(format!(
            "the globs match {} files, over {GLOB_FILES}: make them narrower",
            replace.globbed.len()
        ));
    }
    places.extend(replace.globbed.iter().map(|path| Place {
        path: path.clone(),
        lines: Lines::All,
    }));
    replace.places = places;
    Ok(replace)
}

/// One changed block: where it begins, and its lines before and after.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Shown {
    pub path: String,
    pub line: u32,
    pub before: String,
    pub after: String,
}

/// What a replacement did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Replaced {
    /// The matches of each file that changed.
    pub files: BTreeMap<String, usize>,
    /// The changed blocks, in file order.
    pub shown: Vec<Shown>,
    /// The places that had no match (only with `partial`).
    pub unmatched: Vec<String>,
    /// The files that hold, at other lines, another text than the session last read there.
    pub changed_since_read: BTreeSet<String>,
    /// Each place whose text was not at its numbers: where it was found.
    pub moved: Vec<String>,
    /// The places, `PATH:LINE`, of the files named where the old text still stands as a whole word.
    pub left: Vec<String>,
    /// The place, `PATH:LINE`, of each match that was a part of a longer name.
    pub inside: Vec<String>,
}

/// The most changed blocks, and the most places with no match, that an answer names.
const BLOCKS_SHOWN: usize = 30;
/// The most characters of a line that an answer shows.
const LINE_SHOWN: usize = 72;

impl Replaced {
    /// The answer with each changed line before and after.
    pub fn text(&self) -> String {
        let matches: usize = self.files.values().sum();
        let mut out = format!(
            "replaced {matches} matches in {} files (in your overlay)",
            self.files.len()
        );
        // a place that was followed is in the first line: a wrong one must be seen at once
        if !self.moved.is_empty() {
            out.push_str("; ");
            out.push_str(&self.moved.join("; "));
        }
        out.push('\n');
        changed_lines(&self.shown, &mut out);
        self.notes(&mut out);
        out
    }

    /// The answer with the count of each file in place of the lines.
    pub fn counts_text(&self) -> String {
        let matches: usize = self.files.values().sum();
        let mut out = format!(
            "replaced {matches} matches in {} files (in your overlay): {}",
            self.files.len(),
            self.counts()
        );
        if !self.moved.is_empty() {
            out.push_str("; ");
            out.push_str(&self.moved.join("; "));
        }
        out.push('\n');
        self.notes(&mut out);
        out
    }

    /// `PATH N` for each file that changed.
    pub fn counts(&self) -> String {
        let each: Vec<String> = self
            .files
            .iter()
            .map(|(path, n)| format!("{path} {n}"))
            .collect();
        each.join(", ")
    }

    /// What the agent must know beside what changed.
    pub fn notes(&self, out: &mut String) {
        if !self.inside.is_empty() {
            out.push_str(&format!(
                "{} of them inside a longer name: {}\n",
                self.inside.len(),
                some_of(&self.inside)
            ));
        }
        if !self.left.is_empty() {
            out.push_str(&format!(
                "the old text still stands, not changed: {}\n",
                some_of(&self.left)
            ));
        }
        if !self.unmatched.is_empty() {
            out.push_str(&format!(
                "places with no match: {}\n",
                self.unmatched.join(", ")
            ));
        }
        for path in &self.changed_since_read {
            out.push_str(&format!("{path} changed since you read it\n"));
        }
    }
}

/// The first [`BLOCKS_SHOWN`] of PLACES, and how many more there are.
fn some_of(places: &[String]) -> String {
    let shown: Vec<&str> = places
        .iter()
        .take(BLOCKS_SHOWN)
        .map(String::as_str)
        .collect();
    let rest = match places.len().checked_sub(BLOCKS_SHOWN) {
        Some(n @ 1..) => format!(" and {n} more"),
        _ => String::new(),
    };
    format!("{}{rest}", shown.join(", "))
}

fn of_name(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// The numbers of the lines of TEXT where WORD stands as a whole word at a byte that no hit of HITS covers.
fn left_in(text: &str, word: &str, hits: &[Hit]) -> Vec<usize> {
    let mut lines: Vec<usize> = text
        .match_indices(word)
        .filter(|(at, _)| !hits.iter().any(|h| h.from < at + word.len() && *at < h.to))
        .filter(|(at, _)| {
            !text[..*at].chars().next_back().is_some_and(of_name)
                && !text[at + word.len()..].chars().next().is_some_and(of_name)
        })
        .map(|(at, _)| text[..at].matches('\n').count() + 1)
        .collect();
    lines.dedup();
    lines
}

/// The line of each hit of HITS that cuts a name in TEXT: the name goes on before it or after it.
fn inside_of(text: &str, hits: &[Hit]) -> Vec<usize> {
    let cuts = |at: usize| {
        text[..at].chars().next_back().is_some_and(of_name)
            && text[at..].chars().next().is_some_and(of_name)
    };
    hits.iter()
        .filter(|h| cuts(h.from) || cuts(h.to))
        .map(|h| text[..h.from].matches('\n').count() + 1)
        .collect()
}

/// BLOCK on one line, cut at [`LINE_SHOWN`] characters.
pub(super) fn short(block: &str) -> String {
    let one = block.lines().map(str::trim).collect::<Vec<_>>().join(" ");
    match one.char_indices().nth(LINE_SHOWN) {
        Some((at, _)) => format!("{}…", &one[..at]),
        None => one,
    }
}

/// Each changed block of SHOWN into OUT, before and after, at most [`BLOCKS_SHOWN`].
pub(super) fn changed_lines(shown: &[Shown], out: &mut String) {
    for s in shown.iter().take(BLOCKS_SHOWN) {
        out.push_str(&format!(
            "{}:{} -{} +{}\n",
            s.path,
            s.line,
            short(&s.before),
            short(&s.after)
        ));
    }
    if shown.len() > BLOCKS_SHOWN {
        out.push_str(&format!("and {} more\n", shown.len() - BLOCKS_SHOWN));
    }
}

/// Whether S has the form of the proof of a line as a search shows it: [`hefill::handle::line_hash`], with the window
/// that [`hefill::handle::proof_of`] adds.
fn is_line_hash(s: &str) -> bool {
    hefill::handle::is_proof(s, hefill::handle::LINE_HASH_HEX)
}

/// The replacement that ARGS ask for: `handles`; `old` with `new` (and `word`), or `pattern` with `rewrite`; and
/// `partial`.
pub fn from_args(args: &Value) -> villa::Result<Replace> {
    let bad = |m: String| villa::Error::invalid(m);
    let Some(obj) = args.as_object() else {
        return Err(bad("args: an object with `handles`".into()));
    };
    let known = [
        "handles", "old", "new", "word", "pattern", "rewrite", "partial",
    ];
    if let Some(k) = obj.keys().find(|k| !known.contains(&k.as_str())) {
        return Err(bad(format!("args: unknown key `{k}`")));
    }
    let Some(list) = obj.get("handles").and_then(Value::as_array) else {
        return Err(bad("args: `handles` is a list of handles or places".into()));
    };
    if list.is_empty() {
        return Err(bad("args: `handles` is empty".into()));
    }
    let mut places = Vec::with_capacity(list.len());
    for h in list {
        let place = Place::parse(h.as_str().unwrap_or_default());
        places.push(place.map_err(|why| bad(format!("args: {why}")))?);
    }
    let text = |k: &str| match obj.get(k) {
        None => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        Some(_) => Err(bad(format!("args: `{k}` is a text"))),
    };
    let flag = |k: &str| match obj.get(k) {
        None => Ok(false),
        Some(Value::Bool(v)) => Ok(*v),
        Some(_) => Err(bad(format!("args: `{k}` is true or false"))),
    };
    let (word, partial) = (flag("word")?, flag("partial")?);
    let matcher = match (
        text("old")?,
        text("new")?,
        text("pattern")?,
        text("rewrite")?,
    ) {
        (Some(old), Some(new), None, None) => {
            if old.is_empty() {
                return Err(bad("args: `old` is empty".into()));
            }
            Matcher::Text { old, new, word }
        }
        (None, None, Some(pattern), Some(rewrite)) if !word => {
            Matcher::Pattern { pattern, rewrite }
        }
        _ => {
            return Err(bad(
                "args: `old` with `new` (and `word`), or `pattern` with `rewrite`".into(),
            ));
        }
    };
    Ok(Replace {
        places,
        matcher,
        partial,
        globbed: BTreeSet::new(),
    })
}

/// The changes that make REPLACE over TEXTS (the overlay's text of a path, else the disk's), and what they do. SEEN is
/// what the session was sent by its reads.
pub(super) fn plan(
    b: &saman::Blocking,
    texts: &BTreeMap<String, String>,
    replace: &Replace,
    set: &ParserSet,
    seen: &[Sent],
    checkout: &Checkout,
) -> villa::Result<(Vec<Change>, Replaced)> {
    let mut by_path: BTreeMap<&str, Vec<&Lines>> = BTreeMap::new();
    for place in &replace.places {
        by_path.entry(&place.path).or_default().push(&place.lines);
    }
    // every place that needs a hash at once, so that one more call is enough
    let need: Vec<String> = by_path
        .iter()
        .filter_map(|(path, places)| Some((File::new(path, texts.get(*path)?, checkout), places)))
        .flat_map(|(file, places)| {
            places
                .iter()
                .filter_map(|l| file.needs_hash(l))
                .collect::<Vec<_>>()
        })
        .collect();
    if !need.is_empty() {
        return Err(villa::Error::invalid(format!(
            "{}\nNothing is changed",
            need.join("\n")
        )));
    }
    let mut changes = Vec::new();
    let mut done = Replaced::default();
    for (path, places) in by_path {
        let Some(text) = texts.get(path) else {
            return Err(villa::Error::invalid(format!(
                "{path}: no such file; nothing is changed"
            )));
        };
        let file = File::new(path, text, checkout);
        let resolved = file.resolve(&places, seen)?;
        done.moved
            .extend(resolved.moved.iter().map(|m| m.said(path)));
        let ranges = resolved.ranges;
        let mut silent = Vec::new();
        let unmatched = if replace.globbed.contains(path) {
            &mut silent
        } else {
            &mut done.unmatched
        };
        let edits = file.matches(b, &ranges, &replace.matcher, set, unmatched)?;
        if edits.is_empty() {
            continue;
        }
        if let Matcher::Text { old, new, .. } = &replace.matcher
            && !old.is_empty()
            && old != new
        {
            let left = left_in(text, old, &edits);
            done.left.extend(left.iter().map(|n| format!("{path}:{n}")));
            let inside = inside_of(text, &edits);
            done.inside
                .extend(inside.iter().map(|n| format!("{path}:{n}")));
        }
        if file.read_as_other(seen) {
            done.changed_since_read.insert(path.to_owned());
        }
        done.files.insert(path.to_owned(), edits.len());
        file.blocks(&edits, &mut changes, &mut done.shown);
    }
    if !done.unmatched.is_empty() && !replace.partial {
        return Err(villa::Error::invalid(format!(
            "no match in: {}. Nothing is changed; give `partial` to change the other places",
            done.unmatched.join(", ")
        )));
    }
    if done.files.is_empty() {
        return Err(villa::Error::invalid("no match at all: nothing is changed"));
    }
    Ok((changes, done))
}

/// The name of the lines START to END of PATH in an answer.
fn label(path: &str, start: usize, end: usize) -> String {
    if start == end {
        format!("{path}:{start}")
    } else {
        format!("{path}:{start}-{end}")
    }
}

/// The line ranges of the places of one file, and each of them whose text was not at its numbers.
pub(super) struct Resolved {
    pub(super) ranges: Vec<(usize, usize)>,
    pub(super) moved: Vec<Moved>,
}

/// The numbers that a place named and the lines where its text was found.
pub(super) struct Moved {
    pub(super) was: (usize, usize),
    pub(super) now: (usize, usize),
}

impl Moved {
    pub(super) fn said(&self, path: &str) -> String {
        format!(
            "moved: {} is now {}",
            label(path, self.was.0, self.was.1),
            label(path, self.now.0, self.now.1)
        )
    }
}

/// One replacement in a file: the bytes `from..to` become `new`.
pub(super) struct Hit {
    pub(super) from: usize,
    pub(super) to: usize,
    pub(super) new: String,
}

/// A file as the call found it.
pub(super) struct File<'a> {
    path: &'a str,
    text: &'a str,
    /// Where each line begins, and the end of the text.
    at: Vec<usize>,
    /// The checkout that the places of a refusal are for.
    checkout: &'a Checkout,
}

impl<'a> File<'a> {
    pub(super) fn new(path: &'a str, text: &'a str, checkout: &'a Checkout) -> File<'a> {
        let mut at = vec![0];
        for line in text.split_inclusive('\n') {
            at.push(at.last().copied().unwrap_or(0) + line.len());
        }
        File {
            path,
            text,
            at,
            checkout,
        }
    }

    fn count(&self) -> usize {
        self.at.len() - 1
    }

    /// The byte where line N (from 1) begins.
    pub(super) fn start_of(&self, n: usize) -> usize {
        self.at.get(n - 1).copied().unwrap_or(self.text.len())
    }

    /// Line N (from 1) with its end.
    fn line(&self, n: usize) -> &'a str {
        &self.text[self.at[n - 1]..self.at[n]]
    }

    /// The line (from 1) that byte B is in.
    fn line_of(&self, b: usize) -> usize {
        self.at.partition_point(|&a| a <= b).min(self.count())
    }

    /// The line N as the session was last sent it, when it was.
    fn as_read<'s>(&self, seen: &'s [Sent], n: usize) -> Option<&'s str> {
        let sent = seen
            .iter()
            .filter(|s| {
                s.handle.path == self.path
                    && s.handle.start as usize <= n
                    && n <= s.handle.end as usize
            })
            .max_by_key(|s| s.call)?;
        let text = sent.text.as_deref()?;
        text.split_inclusive('\n')
            .nth(n - sent.handle.start as usize)
    }

    /// Whether a line that the session was sent holds another text now.
    fn read_as_other(&self, seen: &[Sent]) -> bool {
        seen.iter()
            .filter(|s| s.handle.path == self.path)
            .flat_map(|s| s.handle.start as usize..=s.handle.end as usize)
            .any(|n| {
                self.as_read(seen, n)
                    .is_some_and(|was| n > self.count() || was != self.line(n))
            })
    }

    /// Why LINES cannot go in as named, when they are a place that needs a hash: the place as it goes in, and its text.
    fn needs_hash(&self, lines: &Lines) -> Option<String> {
        let Lines::Range {
            start,
            end,
            proof: Proof::Needed,
        } = lines
        else {
            return None;
        };
        let (start, end) = (*start as usize, *end as usize);
        if end > self.count() {
            return None;
        }
        let (form, shown) = if start == end {
            let hash = hefill::handle::line_hash(self.line(start));
            let proof = hefill::handle::proof_of(self.text, start as u32, start as u32, hash);
            let text = &self.text[self.at[start - 1]..self.at[end]];
            (
                self.checkout.place(self.path, start as u32, &proof),
                hefill::ledger::numbered(text, start as u32),
            )
        } else {
            let index = hefill::handle::Index::new(self.text);
            let range = (start as u32, end as u32);
            let (handle, shown) =
                hefill::apply::current_of(&index, self.path, None, range, range.0);
            (handle.text(self.checkout), shown)
        };
        Some(format!(
            "{}: a place with no hash: give {form}\n{shown}",
            label(self.path, start, end),
        ))
    }

    /// The line ranges that PLACES name, in order, each proved as far as it can be: no two share a line. A place with a
    /// proof is where the proof finds its text ([`hefill::handle::find`]).
    pub(super) fn resolve(&self, places: &[&Lines], seen: &[Sent]) -> villa::Result<Resolved> {
        let refuse = |m: String| Err(villa::Error::invalid(format!("{m}. Nothing is changed")));
        let lines: Vec<&str> = self.text.split_inclusive('\n').collect();
        let mut ranges = Vec::with_capacity(places.len());
        let mut moved = Vec::new();
        // one for all the places: each pass over the file is made once
        let index = hefill::handle::Index::of(lines);
        for place in places {
            let (start, end, proof) = match place {
                Lines::All if self.count() == 0 => continue,
                Lines::All => (1, self.count(), None),
                Lines::Range { start, end, proof } => (*start as usize, *end as usize, Some(proof)),
            };
            let name = label(self.path, start, end);
            let shown = match proof {
                Some(Proof::Handle(hash) | Proof::Shown(hash)) => Some(hash),
                _ => None,
            };
            if let Some(hash) = shown {
                use hefill::handle::Found;
                match index.find(start as u32, end as u32, hash) {
                    Found::Near(at) => {
                        let at = at as usize;
                        let last = at + (end - start);
                        let range = (at as u32, last as u32);
                        let (place, shown) =
                            hefill::apply::current_of(&index, self.path, None, range, range.0);
                        return Err(villa::Error::invalid(format!(
                            "{name}: the text of this place is at {} now, and that is not certain enough to follow: \
                             give {}. Nothing is changed\n{shown}",
                            label(self.path, at, last),
                            place.text(self.checkout)
                        )));
                    }
                    Found::At(at) => {
                        let at = at as usize;
                        let now = (at, at + (end - start));
                        if at != start {
                            moved.push(Moved {
                                was: (start, end),
                                now,
                            });
                        }
                        ranges.push(now);
                    }
                    Found::Repeats => {
                        return refuse(format!(
                            "{name}: these lines repeat too often to name a place: name a longer range"
                        ));
                    }
                    Found::Either(at) => {
                        return refuse(format!(
                            "{name}: the text is at these lines and the lines as shown stand at line {at} too: read \
                             them again"
                        ));
                    }
                    Found::Several => {
                        return refuse(format!(
                            "{name}: this text stands in more than one place: read it again"
                        ));
                    }
                    Found::Gone if matches!(proof, Some(Proof::Shown(_))) => {
                        return refuse(format!(
                            "{name}: not the line that the search showed: search again"
                        ));
                    }
                    Found::Gone => {
                        return refuse(format!(
                            "{name}: not the lines of its handle now: read them again"
                        ));
                    }
                }
                continue;
            }
            if end > self.count() {
                return refuse(format!(
                    "{name}: the file has {} lines: search again",
                    self.count()
                ));
            }
            match proof {
                Some(Proof::Needed) => {
                    if let Some(why) = self.needs_hash(place) {
                        return refuse(why);
                    }
                }
                Some(Proof::None) => {
                    let other = (start..=end)
                        .find(|&n| self.as_read(seen, n).is_some_and(|was| was != self.line(n)));
                    if let Some(n) = other {
                        return refuse(format!(
                            "{name}: you read other text at line {n}: read it again, or give a handle"
                        ));
                    }
                }
                // the whole file has no line number to be wrong, and a proof with a hash is judged above
                _ => {}
            }
            ranges.push((start, end));
        }
        ranges.sort_unstable();
        ranges.dedup();
        if let Some(w) = ranges.windows(2).find(|w| w[1].0 <= w[0].1) {
            return refuse(format!(
                "{} and {} share a line: name each line once",
                label(self.path, w[0].0, w[0].1),
                label(self.path, w[1].0, w[1].1)
            ));
        }
        Ok(Resolved { ranges, moved })
    }

    /// The line of the one place of the definition that an op is about: a place that moved is refused with where it is,
    /// because the op names the definition by its line.
    pub(super) fn definition(&self, place: &Lines, seen: &[Sent]) -> villa::Result<()> {
        let resolved = self.resolve(&[place], seen)?;
        match resolved.moved.first() {
            None => Ok(()),
            Some(m) => Err(villa::Error::invalid(format!(
                "{}: name it by that line. Nothing is changed",
                m.said(self.path)
            ))),
        }
    }

    /// The replacements of MATCHER that begin in RANGES, in order; a range with none goes into UNMATCHED.
    fn matches(
        &self,
        blocking: &saman::Blocking,
        ranges: &[(usize, usize)],
        matcher: &Matcher,
        set: &ParserSet,
        unmatched: &mut Vec<String>,
    ) -> villa::Result<Vec<Hit>> {
        let found: Vec<Hit> = match matcher {
            Matcher::Text { old, new, word } => self
                .text
                .match_indices(old.as_str())
                .map(|(from, _)| (from, from + old.len()))
                .filter(|&(from, to)| !word || self.is_word(from, to))
                .map(|(from, to)| Hit {
                    from,
                    to,
                    new: new.clone(),
                })
                .collect(),
            Matcher::Pattern { pattern, rewrite } => {
                let bad = |e: String| {
                    villa::Error::invalid(format!("{}: {e}. Nothing is changed", self.path))
                };
                let lang = hrafn::files::classify(self.path, b"").0;
                if !hrafn::structural::shaped(blocking, set, lang, self.text) {
                    return Err(bad("the file is not shaped like code".to_owned()));
                }
                Pattern::new_isolated(blocking, set, lang, pattern, Some(rewrite))
                    .map_err(|e| bad(e.to_string()))?
                    .find_isolated(blocking, self.text.as_bytes())
                    .map_err(|e| bad(e.reason().to_owned()))?
                    .into_iter()
                    .map(|m| Hit {
                        from: m.start,
                        to: m.end,
                        new: m.replacement.unwrap_or_default(),
                    })
                    .collect()
            }
        };
        let mut out = Vec::new();
        let mut found = found.into_iter().peekable();
        for &(start, end) in ranges {
            let (a, b) = (self.at[start - 1], self.at[end]);
            while found.next_if(|h| h.from < a).is_some() {}
            let before = out.len();
            while let Some(hit) = found.next_if(|h| h.from < b) {
                out.push(hit);
            }
            if out.len() == before {
                unmatched.push(label(self.path, start, end));
            }
        }
        Ok(out)
    }

    /// Whether the bytes `from..to` are not a part of a longer name.
    fn is_word(&self, from: usize, to: usize) -> bool {
        let name = |c: char| c.is_alphanumeric() || c == '_';
        let found = &self.text[from..to];
        let left = found.starts_with(name) && self.text[..from].ends_with(name);
        let right = found.ends_with(name) && self.text[to..].starts_with(name);
        !left && !right
    }

    /// HITS as changes of whole lines: hits that share a line are one change.
    pub(super) fn blocks(&self, hits: &[Hit], changes: &mut Vec<Change>, shown: &mut Vec<Shown>) {
        let last_line = |h: &Hit| self.line_of(h.to.max(h.from + 1) - 1);
        let mut i = 0;
        while i < hits.len() {
            let first = self.line_of(hits[i].from);
            let mut last = last_line(&hits[i]);
            let mut j = i + 1;
            while j < hits.len() && self.line_of(hits[j].from) <= last {
                last = last.max(last_line(&hits[j]));
                j += 1;
            }
            let (a, b) = (self.at[first - 1], self.at[last]);
            let mut new = String::new();
            let mut cursor = a;
            for hit in &hits[i..j] {
                new.push_str(&self.text[cursor..hit.from]);
                new.push_str(&hit.new);
                cursor = hit.to.max(cursor);
            }
            new.push_str(&self.text[cursor.min(b)..b]);
            shown.push(Shown {
                path: self.path.to_owned(),
                line: first as u32,
                before: self.text[a..b].to_owned(),
                after: new.clone(),
            });
            changes.push(Change {
                at: Target::Range {
                    path: self.path.to_owned(),
                    start: first as u32,
                    end: last as u32,
                },
                new,
            });
            i = j;
        }
    }
}

#[cfg(test)]
mod tests;
