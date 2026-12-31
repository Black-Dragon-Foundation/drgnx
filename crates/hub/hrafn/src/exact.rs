//! The exact engine: text and regular expressions over a snapshot's files (one-engine design §3a.3).
//!
//! - **What it reads.** Every file of the [`Snapshot`] the one admission lets the caller see ([`visible_name`]), parsed
//!   or not (a file over the parse cap, or one `.gitattributes` marks generated, is still searched here). Never a file
//!   the snapshot does not name, so an answer is the snapshot's and its `epoch` says which.
//! - **Which bytes.** A file's bytes on disk count only when their git blob id (sha1 of `blob <len>\0` and the bytes)
//!   is the snapshot's blob. Otherwise the door is asked once for the working tree's blob of the files that differ
//!   (`TreeGit::blobs`, which applies the conversions git does): the same blob means a conversion, and the disk bytes
//!   count. Any other is a file that changed after the snapshot: it is reported `moved`, never searched in its newer
//!   state, so no hit points into text the snapshot does not hold.
//! - **The matcher** is `grep-regex` (the regex crate's linear-time engine, as `rg` uses) and the search
//!   `grep-searcher`: line by line, or across lines when the pattern asks; CRLF lines, a UTF-8 BOM and bytes that are
//!   not UTF-8 are searched as they are. A NUL in the first 8 KiB makes the file binary: it is skipped, and said.
//! - **Complete** is true only when every visible file was searched to its end and no limit cut the hits.
//! - **Size.** A hit keeps at most [`LINE_WINDOW`] bytes of its line, around the match, and all hits of one answer at
//!   most [`TEXTS_MOST`] bytes of texts and captures: a file of one long line costs no more than any other.
//!
//! The edit set (§3a.6) is built here too: each hit as `(path, blob, range, captures, new text)`, and [`check`] lists
//! the hits a newer snapshot no longer holds. The writer that applies it lands with B2a.

use crate::aside::{Asides, Body};
use crate::door::TreeGit;
use crate::files::{BINARY_PROBE, Caller, visible_flags, visible_name};
use crate::ngram::Candidates;
use crate::snapshot::Snapshot;
use grep_matcher::{Captures, Matcher};
use grep_regex::{RegexMatcher, RegexMatcherBuilder};
use grep_searcher::{BinaryDetection, Searcher, SearcherBuilder, Sink, SinkMatch};
use std::collections::BTreeMap;
use std::fmt;
use std::ops::Range;
use std::os::fd::AsFd;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

/// How case counts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Case {
    /// Exactly as typed.
    Sensitive,
    /// Unicode simple case folding.
    Insensitive,
    /// Insensitive unless the pattern has an upper-case letter.
    #[default]
    Smart,
}

/// One exact query.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExactQuery {
    pub pattern: String,
    /// A regular expression; else the text is literal.
    pub regex: bool,
    pub case: Case,
    /// Whole words only.
    pub word: bool,
    /// A match may span lines (`\n` in the pattern); else lines are searched one by one.
    pub multiline: bool,
    /// Ignored files too: dot paths always, secret-looking names only for the user ([`visible_name`]).
    pub include_ignored: bool,
    pub caller: Caller,
    /// At most this many hits; a query cut here is not complete.
    pub limit: usize,
    /// Only the files these globs (and file set) keep; none: every file the caller may see.
    pub paths: Option<std::sync::Arc<crate::files::PathGlobs>>,
    /// At most this many files that changed since the snapshot are searched in their newer bytes; the rest are `moved`
    /// (not searched, and named). The bytes are read already: the bound is on what a hit's blob and an edit set vouch for
    /// (the cost of the door's question for each), never on a silent skip.
    pub newer_max: usize,
}

/// The files that changed since the snapshot and are searched in their newer bytes, at most, by default.
pub const NEWER_MAX: usize = 64;

impl Default for ExactQuery {
    fn default() -> Self {
        ExactQuery {
            pattern: String::new(),
            regex: false,
            case: Case::default(),
            word: false,
            multiline: false,
            include_ignored: false,
            caller: Caller::default(),
            limit: 10_000,
            paths: None,
            newer_max: NEWER_MAX,
        }
    }
}

/// At most this many bytes of a hit's line are kept: a longer line is cut around the match.
pub const LINE_WINDOW: usize = 400;

/// At most this many bytes of texts and captures in all the hits of one answer.
pub const TEXTS_MOST: usize = 8 << 20;

/// One match.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExactHit {
    pub path: String,
    /// The snapshot's blob of the file the hit is in.
    pub blob: String,
    /// The match's first line, 1-based.
    pub line: u32,
    /// The match's bytes in the file.
    pub range: Range<usize>,
    /// The match's first line's text (lossy where it is not UTF-8), without its line end; of a line longer than
    /// [`LINE_WINDOW`], that much of it around the match.
    pub text: String,
    /// The byte of `text` where the match starts.
    pub col: u32,
    /// `text` is not the whole line.
    pub cut: bool,
    /// The regular expression's groups, by number (0 is the whole match); `None` for a group that took no part. They
    /// are never cut: a replace is built from them.
    pub captures: Vec<Option<String>>,
}

impl ExactHit {
    /// The bytes of this hit that count against [`TEXTS_MOST`].
    pub fn weight(&self) -> usize {
        let captures: usize = self.captures.iter().flatten().map(String::len).sum();
        self.text.len() + captures
    }
}

/// HITS cut to at most LIMIT of them and to [`TEXTS_MOST`] bytes, in their order. Whether any went.
pub fn cut_to(hits: &mut Vec<ExactHit>, limit: usize) -> bool {
    let mut bytes = 0;
    let keep = hits
        .iter()
        .take(limit)
        .take_while(|h| {
            bytes += h.weight();
            bytes <= TEXTS_MOST
        })
        .count();
    let cut = keep < hits.len();
    hits.truncate(keep);
    cut
}

/// Why a visible file was not searched.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Skip {
    /// A NUL in its first 8000 bytes.
    Binary,
    /// It could not be read (gone, a link, or no permission).
    Unreadable,
    /// A structural pattern's search could not parse it (not UTF-8, or too large for the parser).
    NotParsed,
    /// A structural pattern's search ran past one file's time.
    Slow,
}

/// The answer, at the snapshot's epoch.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ExactAnswer {
    pub epoch: u64,
    pub hits: Vec<ExactHit>,
    /// Every visible file was searched to its end and the limit did not cut the hits.
    pub complete: bool,
    /// The files whose bytes now are not the snapshot's, past [`ExactQuery::newer_max`]: not searched.
    pub moved: Vec<String>,
    /// The files whose bytes now are not the snapshot's, searched in those newer bytes: each hit carries the blob of the
    /// bytes it was found in, so [`check`] still finds a conflict when the file moves again.
    pub newer: Vec<String>,
    pub skipped: Vec<(String, Skip)>,
    /// What the scan did to give it (not part of the answer: two answers are equal whatever they cost).
    pub cost: Cost,
}

/// What a scan did.
#[derive(Clone, Copy, Debug, Default)]
pub struct Cost {
    /// Files opened and read.
    pub files_read: usize,
    /// Files whose bytes were hashed (their status did not vouch for them).
    pub hashed: usize,
}

impl PartialEq for Cost {
    fn eq(&self, _: &Cost) -> bool {
        true
    }
}

impl Eq for Cost {}

/// The files one worker takes at a time (a run of consecutive candidates in path order).
pub const RUN: usize = 16;

#[derive(Debug)]
pub enum ExactError {
    /// The pattern does not compile.
    Pattern(grep_regex::Error),
    Io(std::io::Error),
}

impl fmt::Display for ExactError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ExactError::Pattern(e) => write!(f, "pattern: {e}"),
            ExactError::Io(e) => write!(f, "exact search: {e}"),
        }
    }
}

impl std::error::Error for ExactError {}

/// Q's matcher: the pattern as a regular expression (escaped when literal), with Q's case and word rules. It has no
/// line terminator, so a line search tries each line alone (a `\n` in the pattern matches nothing there) and a
/// multi-line search may cross lines.
fn matcher(q: &ExactQuery) -> Result<RegexMatcher, ExactError> {
    let pattern = if q.regex {
        q.pattern.clone()
    } else {
        regex::escape(&q.pattern)
    };
    let mut b = RegexMatcherBuilder::new();
    match q.case {
        Case::Sensitive => {}
        Case::Insensitive => {
            b.case_insensitive(true);
        }
        Case::Smart => {
            b.case_smart(true);
        }
    }
    b.word(q.word).multi_line(q.multiline);
    b.build(&pattern).map_err(ExactError::Pattern)
}

/// The git blob id of BYTES: the sha1 of `blob <len>\0` and the bytes, in hex.
pub(crate) fn blob_id(bytes: &[u8]) -> String {
    use sha1::Digest;
    let mut h = sha1::Sha1::new();
    h.update(format!("blob {}\0", bytes.len()).as_bytes());
    h.update(bytes);
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

/// Search Q over SNAP's files under ROOT (the view's checkout), asking DOOR for the blobs of files whose bytes differ,
/// and, when Q includes ignored files, for the files git ignores that the one admission lets in (ALLOW is the hub's
/// deny-list, as the listing takes it). The hits are in path order, each file's in file order.
pub fn scan(
    b: &saman::Blocking,
    snap: &Snapshot,
    root: &Path,
    door: &dyn TreeGit,
    allow: &crate::rules::Allow<'_>,
    q: &ExactQuery,
) -> Result<ExactAnswer, ExactError> {
    scan_with(b, snap, root, door, allow, q, None)
}

/// What a file must hold to be a match of Q: the input of [`crate::CodeStore::snapshot_narrowed`]. Smart case reads as
/// case-insensitive (the narrower reading would have to look at the pattern's letters, and the wider one only reads a
/// few more files).
pub fn need(q: &ExactQuery) -> crate::ngram::Need {
    crate::ngram::need_of_text(&q.pattern, q.regex, q.case != Case::Sensitive)
}

/// [`scan`] reading only the files NARROW admits (the index's candidates for [`need`]`(q)`; none: every file). The
/// answer is the one a scan of every file gives: the index only decides which files are not worth reading.
pub fn scan_with(
    b: &saman::Blocking,
    snap: &Snapshot,
    root: &Path,
    door: &dyn TreeGit,
    allow: &crate::rules::Allow<'_>,
    q: &ExactQuery,
    narrow: Option<&Candidates>,
) -> Result<ExactAnswer, ExactError> {
    let m = matcher(q)?;
    over(
        b,
        &Reads {
            snap,
            root,
            door,
            allow,
            narrow,
        },
        q,
        &|_, _| true,
        &|_, path, blob, bytes, room| {
            // a searcher per file: the workers share nothing mutable
            let mut searcher = SearcherBuilder::new()
                .line_number(true)
                .multi_line(q.multiline)
                .binary_detection(BinaryDetection::none())
                .bom_sniffing(false)
                .encoding(None)
                .build();
            let mut sink = Hits {
                m: &m,
                path,
                blob,
                room,
                hits: Vec::new(),
                bytes: 0,
            };
            searcher
                .search_slice(&m, bytes, &mut sink)
                .map_err(ExactError::Io)?;
            Ok(Ok(sink.hits))
        },
    )
}

/// The structural PATTERN's matches (`hrafn::structural`) over the files of its language that READS names, read as
/// [`scan`] reads them; Q gives the visibility and the limit (its pattern and matcher fields are not read). Each hit's
/// Q's hits in ASIDES, the texts that are not on disk (a deleted path has no hit), in path order, at most `q.limit` in all. The files are visible to Q's caller as the scan's are; each hit's blob is
/// the git blob id of that text, so a hit never points into bytes the snapshot holds. A text with a NUL in its first
/// 8 KiB is binary and has no hit.
pub fn scan_texts(q: &ExactQuery, asides: &Asides) -> Result<Vec<ExactHit>, ExactError> {
    let m = matcher(q)?;
    let mut out: Vec<ExactHit> = Vec::new();
    for aside in asides.iter() {
        let Body::Text(bytes) = &aside.body else {
            continue;
        };
        let path = &aside.path;
        let room = q.limit.saturating_sub(out.len());
        if room == 0 {
            break;
        }
        if !visible_name(path, q.include_ignored, q.caller) {
            continue;
        }
        if q.paths.as_ref().is_some_and(|g| !g.allows(path)) {
            continue;
        }
        if bytes[..bytes.len().min(BINARY_PROBE)].contains(&0) {
            continue;
        }
        let blob = blob_id(bytes);
        let mut searcher = SearcherBuilder::new()
            .line_number(true)
            .multi_line(q.multiline)
            .binary_detection(BinaryDetection::none())
            .bom_sniffing(false)
            .encoding(None)
            .build();
        let mut sink = Hits {
            m: &m,
            path,
            blob: &blob,
            room,
            hits: Vec::new(),
            bytes: out.iter().map(ExactHit::weight).sum(),
        };
        searcher
            .search_slice(&m, bytes, &mut sink)
            .map_err(ExactError::Io)?;
        out.extend(sink.hits);
        if out.iter().map(ExactHit::weight).sum::<usize>() > TEXTS_MOST {
            break;
        }
    }
    Ok(out)
}

/// The structural PATTERN's matches in ASIDES, as [`scan_texts`] reads them: parsed
/// at read time, only the files of the pattern's language, at most `q.limit` hits. A text that does not parse has no hit.
pub fn scan_pattern_texts(
    b: &saman::Blocking,
    pattern: &crate::structural::Pattern,
    q: &ExactQuery,
    asides: &Asides,
) -> Vec<ExactHit> {
    let lang = pattern.lang();
    let mut out: Vec<ExactHit> = Vec::new();
    for aside in asides.iter() {
        let Body::Text(bytes) = &aside.body else {
            continue;
        };
        let path = &aside.path;
        if out.len() >= q.limit {
            break;
        }
        if !visible_name(path, q.include_ignored, q.caller)
            || q.paths.as_ref().is_some_and(|g| !g.allows(path))
            || crate::files::classify(path, b"").0 != lang
        {
            continue;
        }
        let blob = blob_id(bytes);
        let Ok(found) = pattern.find_isolated(b, bytes) else {
            continue;
        };
        let room = q.limit - out.len();
        let held = out.iter().map(ExactHit::weight).sum();
        out.extend(structural_hits(path, &blob, bytes, &found, room, held));
        if out.iter().map(ExactHit::weight).sum::<usize>() > TEXTS_MOST {
            break;
        }
    }
    out
}

/// The hits of FOUND in BYTES, at most ROOM of them, stopped by the first one that takes the texts, with the HELD bytes
/// of the hits before them, past [`TEXTS_MOST`].
fn structural_hits(
    path: &str,
    blob: &str,
    bytes: &[u8],
    found: &[crate::structural::Match],
    room: usize,
    mut held: usize,
) -> Vec<ExactHit> {
    let mut out = Vec::new();
    let mut last = None;
    for m in found.iter().take(room) {
        if held > TEXTS_MOST {
            break;
        }
        let (start, line) = line_of(&mut last, bytes, m.start);
        let (text, col, cut) = window(line, m.start - start);
        let hit = ExactHit {
            path: path.to_string(),
            blob: blob.to_string(),
            line: m.line,
            text,
            col,
            cut,
            captures: vec![Some(
                String::from_utf8_lossy(&bytes[m.start..m.end]).into_owned(),
            )],
            range: m.start..m.end,
        };
        held += hit.weight();
        out.push(hit);
    }
    out
}

/// one capture is the whole match.
pub fn scan_pattern(
    b: &saman::Blocking,
    reads: &Reads<'_>,
    pattern: &crate::structural::Pattern,
    q: &ExactQuery,
) -> Result<ExactAnswer, ExactError> {
    let lang = pattern.lang();
    let of_lang = |path: &str, e: Option<&crate::snapshot::Entry>| match e {
        Some(e) => e.lang == lang.as_str(),
        None => crate::files::classify(path, b"").0 == lang,
    };
    let answer = over(b, reads, q, &of_lang, &|b, path, blob, bytes, room| {
        let found = match pattern.find_isolated(b, bytes) {
            Ok(f) => f,
            Err(crate::structural::Skip::Slow) => return Ok(Err(Skip::Slow)),
            Err(_) => return Ok(Err(Skip::NotParsed)),
        };
        Ok(Ok(structural_hits(path, blob, bytes, &found, room, 0)))
    });
    pattern.rest();
    answer
}

/// The line of BYTES holding byte AT: where it starts, and its bytes without the line end. LAST is the line found
/// before (its start and its `\n`): a long line with many places is looked for once.
fn line_of<'a>(last: &mut Option<(usize, usize)>, bytes: &'a [u8], at: usize) -> (usize, &'a [u8]) {
    let (start, end) = match *last {
        Some((s, e)) if s <= at && at <= e => (s, e),
        _ => {
            let start = bytes[..at]
                .iter()
                .rposition(|b| *b == b'\n')
                .map_or(0, |i| i + 1);
            let end = bytes[at..]
                .iter()
                .position(|b| *b == b'\n')
                .map_or(bytes.len(), |i| at + i);
            *last = Some((start, end));
            (start, end)
        }
    };
    let line = &bytes[start..end];
    (start, line.strip_suffix(b"\r").unwrap_or(line))
}

/// The text of LINE (lossy where it is not UTF-8) around its byte AT, the byte of that text where AT stands, and whether
/// the text is not the whole line: at most [`LINE_WINDOW`] bytes, cut between characters, a quarter of them before AT.
pub fn window(line: &[u8], at: usize) -> (String, u32, bool) {
    if line.len() <= LINE_WINDOW {
        return (String::from_utf8_lossy(line).into_owned(), at as u32, false);
    }
    let at = at.min(line.len());
    let inside = |i: usize| line.get(i).is_some_and(|b| b & 0xc0 == 0x80);
    let mut start = at
        .saturating_sub(LINE_WINDOW / 4)
        .min(line.len() - LINE_WINDOW);
    while start < at && inside(start) {
        start += 1;
    }
    let mut end = (start + LINE_WINDOW).min(line.len());
    while end > start && inside(end) {
        end -= 1;
    }
    let text = String::from_utf8_lossy(&line[start..end]).into_owned();
    (text, (at - start) as u32, true)
}

/// What a search of one file gave: its hits, or why it could not be searched.
type FileHits = Result<Result<Vec<ExactHit>, Skip>, ExactError>;

/// The search of one file: its path, its blob, its bytes and how many hits it may still add.
type SearchFile<'a> = dyn Fn(&saman::Blocking, &str, &str, &[u8], usize) -> FileHits + Sync + 'a;

/// What a scan reads: the snapshot, the checkout its files are read under, the door for the blobs of files that differ,
/// the hub's deny-list and the index's candidates (none: every file).
#[derive(Clone, Copy)]
pub struct Reads<'a> {
    pub snap: &'a Snapshot,
    pub root: &'a Path,
    pub door: &'a dyn TreeGit,
    pub allow: &'a crate::rules::Allow<'a>,
    pub narrow: Option<&'a Candidates>,
}

/// The scan's core: the files of SNAP that Q lets its caller see and WANT keeps (by path, and the snapshot's entry;
/// none for an ignored file), and with `include_ignored` the files git ignores that the one admission lets in (ALLOW,
/// the deny-list: [`crate::files::ignored_admitted`]), each read once under ROOT and handed
/// to SEARCH (path, blob, bytes, the hits it may still add) only when its bytes are the snapshot's blob. A file whose
/// bytes differ waits, holding its bytes, for one question to DOOR at the end; the others are not held. The scan stops
/// once more than Q's limit is found, and the answer is the first `limit` hits in path order.
fn over(
    b: &saman::Blocking,
    reads: &Reads<'_>,
    q: &ExactQuery,
    want: &dyn Fn(&str, Option<&crate::snapshot::Entry>) -> bool,
    search: &SearchFile<'_>,
) -> Result<ExactAnswer, ExactError> {
    let Reads {
        snap,
        root,
        door,
        allow,
        narrow,
    } = *reads;
    let root_fd = eitri::open_path(b, root, eitri::Kind::Dir)
        .map_err(|e| ExactError::Io(std::io::Error::other(format!("search root: {e}"))))?;
    let kept = |p: &str| q.paths.as_ref().is_none_or(|g| g.allows(p));
    let mut items: Vec<Item<'_>> = snap
        .targets(narrow)
        .into_iter()
        .filter(|t| {
            visible_flags(t.flags, q.include_ignored, q.caller)
                && kept(t.path)
                && want(t.path, Some(t.entry))
        })
        .map(|t| Item {
            path: t.path,
            blob: Some(t.entry.blob.as_str()),
            stat: t.entry.stat,
        })
        .collect();
    let ignored: Vec<String> = if q.include_ignored {
        crate::files::ignored_admitted(b, root, door.as_git(), allow)
            .map_err(ExactError::Io)?
            .into_iter()
            .filter(|p| {
                visible_name(p, true, q.caller) && snap.get(p).is_none() && kept(p) && want(p, None)
            })
            .collect()
    } else {
        Vec::new()
    };
    if !ignored.is_empty() {
        items.extend(ignored.iter().map(|p| Item {
            path: p.as_str(),
            blob: None,
            stat: None,
        }));
        items.sort_by(|a, b| a.path.cmp(b.path));
    }
    let room = q.limit + 1;
    let (next, stop, found, held) = (
        AtomicUsize::new(0),
        AtomicBool::new(false),
        AtomicUsize::new(0),
        AtomicUsize::new(0),
    );
    // each worker takes runs of RUN consecutive files from one cursor, and finishes the run it took: the runs taken are a
    // prefix of the files, so once more than the limit of hits is found (or of their bytes) the first of them are the
    // answer's. A run that is past a limit by itself leaves its later files: none of their hits could be in the answer
    let work = |b: &saman::Blocking| -> Vec<(usize, Filed)> {
        let mut mine = Vec::new();
        loop {
            let from = next.fetch_add(RUN, Ordering::SeqCst);
            if from >= items.len() || stop.load(Ordering::SeqCst) {
                break;
            }
            let (mut own, mut own_bytes) = (0, 0);
            for (i, item) in items.iter().enumerate().skip(from).take(RUN) {
                let f = read_one(b, &root_fd, item, search, room);
                if let Done::Searched(Ok(h)) = &f.done {
                    let bytes: usize = h.iter().map(ExactHit::weight).sum();
                    own += h.len();
                    own_bytes += bytes;
                    if found.fetch_add(h.len(), Ordering::SeqCst) + h.len() > q.limit
                        || held.fetch_add(bytes, Ordering::SeqCst) + bytes > TEXTS_MOST
                    {
                        stop.store(true, Ordering::SeqCst);
                    }
                }
                mine.push((i, f));
                if own > q.limit || own_bytes > TEXTS_MOST {
                    break;
                }
            }
        }
        mine
    };
    let workers = std::thread::available_parallelism()
        .map_or(1, usize::from)
        .min(MAX_WORKERS)
        .min(items.len().div_ceil(RUN))
        .max(1);
    let mut done: Vec<(usize, Filed)> = if workers == 1 {
        work(b)
    } else {
        let shared = &work;
        std::thread::scope(|s| {
            // each scoped thread is a plain thread that no runtime owns: it takes its own token
            let handles: Vec<_> = (0..workers)
                .map(|_| s.spawn(move || saman::entry(shared)))
                .collect();
            handles
                .into_iter()
                .flat_map(|h| match h.join() {
                    Ok(Ok(v)) => v,
                    Ok(Err(e)) => panic!("a scan thread got no blocking token: {e}"),
                    Err(p) => std::panic::resume_unwind(p),
                })
                .collect()
        })
    };
    done.sort_by_key(|(i, _)| *i);
    let mut out = ExactAnswer {
        epoch: snap.epoch,
        complete: true,
        ..ExactAnswer::default()
    };
    let mut by_file: BTreeMap<&str, Vec<ExactHit>> = BTreeMap::new();
    let mut differ: Vec<(usize, Vec<u8>)> = Vec::new();
    let settle = |path: &'_ str,
                  done: Done,
                  out: &mut ExactAnswer,
                  differ: &mut Vec<(usize, Vec<u8>)>,
                  i: usize|
     -> Result<Option<Vec<ExactHit>>, ExactError> {
        match done {
            Done::Searched(Ok(hits)) => return Ok(Some(hits)),
            Done::Searched(Err(Skip::Binary)) => out.skipped.push((path.to_string(), Skip::Binary)),
            Done::Searched(Err(why)) => {
                out.skipped.push((path.to_string(), why));
                out.complete = false;
            }
            Done::Differ(bytes) => differ.push((i, bytes)),
            Done::Unreadable => {
                out.skipped.push((path.to_string(), Skip::Unreadable));
                out.complete = false;
            }
            Done::Failed(e) => return Err(e),
        }
        Ok(None)
    };
    for (i, f) in done {
        out.cost.files_read += usize::from(f.read);
        out.cost.hashed += usize::from(f.hashed);
        let path = items[i].path;
        if let Some(hits) = settle(path, f.done, &mut out, &mut differ, i)? {
            by_file.insert(path, hits);
        }
    }
    if !differ.is_empty() {
        let paths: Vec<String> = differ
            .iter()
            .map(|(i, _)| items[*i].path.to_string())
            .collect();
        let now = door.blobs(b, root, &paths).map_err(ExactError::Io)?;
        for (n, ((i, bytes), blob)) in differ.into_iter().zip(now).enumerate() {
            let path = items[i].path;
            if n >= q.newer_max {
                // past the read budget: named, not searched, and the answer is not complete
                out.moved.push(path.to_string());
                out.complete = false;
                continue;
            }
            // a file that changed after the snapshot is searched in the bytes read now, and its hits carry the blob of
            // those bytes (the door's blob applies git's conversions): a later check finds the file moved again
            out.newer.push(path.to_string());
            let f = search_bytes(b, search, path, &blob.id, &bytes, room);
            let mut again = Vec::new();
            if let Some(hits) = settle(path, f, &mut out, &mut again, i)? {
                by_file.insert(path, hits);
            }
        }
    }
    out.hits = by_file.into_values().flatten().collect();
    if cut_to(&mut out.hits, q.limit) {
        out.complete = false;
    }
    out.moved.sort();
    out.newer.sort();
    out.skipped.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(out)
}

/// The most threads one scan reads with.
const MAX_WORKERS: usize = 8;

/// One file the scan reads: its path, the blob its bytes must be (none: an ignored file, outside the snapshot) and the
/// status its row was written with.
struct Item<'a> {
    path: &'a str,
    blob: Option<&'a str>,
    stat: Option<crate::snapshot::Stat>,
}

/// What a worker made of one file.
enum Done {
    /// Searched (its hits), or why it could not be.
    Searched(Result<Vec<ExactHit>, Skip>),
    /// Its bytes are not the snapshot's blob: they wait, held, for the door's question.
    Differ(Vec<u8>),
    Unreadable,
    Failed(ExactError),
}

/// A file's [`Done`], and what it cost.
struct Filed {
    done: Done,
    read: bool,
    hashed: bool,
}

/// BYTES of PATH (taken to be BLOB) searched, or skipped when they are binary.
fn search_bytes(
    b: &saman::Blocking,
    search: &SearchFile<'_>,
    path: &str,
    blob: &str,
    bytes: &[u8],
    room: usize,
) -> Done {
    if bytes[..bytes.len().min(BINARY_PROBE)].contains(&0) {
        return Done::Searched(Err(Skip::Binary));
    }
    match search(b, path, blob, bytes, room) {
        Ok(r) => Done::Searched(r),
        Err(e) => Done::Failed(e),
    }
}

/// ITEM read once under ROOT_FD and, when its bytes are its blob, searched. The bytes are its blob when its status
/// (before and after the read) is the status its row was written with (git's racy-clean rule: the row's status is kept
/// only when the file's time was clear of the write's); else they are hashed.
fn read_one(
    b2: &saman::Blocking,
    root_fd: &eitri::Pinned,
    item: &Item<'_>,
    search: &SearchFile<'_>,
    room: usize,
) -> Filed {
    let Ok((bytes, before, after)) =
        eitri::read_regular_meta(b2, root_fd.fd.as_fd(), Path::new(item.path), u64::MAX)
    else {
        return Filed {
            done: Done::Unreadable,
            read: false,
            hashed: false,
        };
    };
    let trusted = item.stat.is_some_and(|s| s.is(&before) && s.is(&after));
    let (blob, hashed) = match item.blob {
        Some(b) if trusted => (b.to_string(), false),
        Some(b) if blob_id(&bytes) == b => (b.to_string(), true),
        Some(_) => {
            return Filed {
                done: Done::Differ(bytes),
                read: true,
                hashed: true,
            };
        }
        None => (blob_id(&bytes), true),
    };
    Filed {
        done: search_bytes(b2, search, item.path, &blob, &bytes, room),
        read: true,
        hashed,
    }
}

/// The hits of one file, as the searcher hands over its matching lines.
struct Hits<'a> {
    m: &'a RegexMatcher,
    path: &'a str,
    blob: &'a str,
    /// Hits this file may still add: the search of it stops there.
    room: usize,
    hits: Vec<ExactHit>,
    /// The weights of the hits, with those of the files before: past [`TEXTS_MOST`] the search stops.
    bytes: usize,
}

impl Sink for Hits<'_> {
    type Error = std::io::Error;

    fn matched(&mut self, s: &Searcher, mat: &SinkMatch<'_>) -> Result<bool, Self::Error> {
        let lines = mat.bytes();
        // The matches are found again in the text the searcher matched: a line search tries each line without its `\n`,
        // so `$` and `^$` hold only there.
        let hay = if s.multi_line_with_matcher(self.m) {
            lines
        } else {
            lines.strip_suffix(b"\n").unwrap_or(lines)
        };
        let base = mat.absolute_byte_offset() as usize;
        let first = mat.line_number().unwrap_or(1);
        let mut caps = self.m.new_captures().map_err(std::io::Error::other)?;
        // the matches come in rising order: the line and the line ends before it are counted on, not from the start
        let mut last = None;
        let (mut counted, mut before) = (0, 0u64);
        let mut full = false;
        let m = self.m;
        m.captures_iter(hay, &mut caps, |c| {
            let Some(whole) = c.get(0) else {
                return true;
            };
            // past the last line end of a block stands the next line, which is not in this block
            if whole.start() == lines.len() && (lines.is_empty() || lines.ends_with(b"\n")) {
                return true;
            }
            if self.hits.len() >= self.room || self.bytes > TEXTS_MOST {
                full = true;
                return false;
            }
            let r = whole.start()..whole.end();
            // the hit's first line: from the line start before the match to its end, without `\r\n`
            let (start, line) = line_of(&mut last, lines, r.start);
            if start > counted {
                before += lines[counted..start]
                    .iter()
                    .filter(|b| **b == b'\n')
                    .count() as u64;
                counted = start;
            }
            let (text, col, cut) = window(line, r.start - start);
            let captures = (0..c.len())
                .map(|i| {
                    c.get(i)
                        .map(|g| String::from_utf8_lossy(&lines[g.start()..g.end()]).into_owned())
                })
                .collect();
            let hit = ExactHit {
                path: self.path.to_string(),
                blob: self.blob.to_string(),
                line: (first + before) as u32,
                range: base + r.start..base + r.end,
                text,
                col,
                cut,
                captures,
            };
            self.bytes += hit.weight();
            self.hits.push(hit);
            true
        })
        .map_err(std::io::Error::other)?;
        Ok(!full)
    }
}

/// One edit of an edit set: the hit's bytes in the blob it was found in, and what replaces them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Edit {
    pub path: String,
    pub blob: String,
    pub range: Range<usize>,
    pub captures: Vec<Option<String>>,
    pub new_text: String,
}

/// The edits a replace over an answer makes, at the answer's epoch.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EditSet {
    pub epoch: u64,
    pub edits: Vec<Edit>,
}

/// REPLACE over ANSWER's hits: `$1`, `${name}` and `$$` as the regex crate expands them, the literal text for a query
/// that is not a regular expression.
pub fn edit_set(
    q: &ExactQuery,
    answer: &ExactAnswer,
    replace: &str,
) -> Result<EditSet, ExactError> {
    // the matcher the hits were found by: its groups' names, to expand `${name}`
    let m = matcher(q)?;
    let names = |n: &str| m.capture_index(n);
    let edits = answer
        .hits
        .iter()
        .map(|h| Edit {
            path: h.path.clone(),
            blob: h.blob.clone(),
            range: h.range.clone(),
            captures: h.captures.clone(),
            new_text: if q.regex {
                expand(replace, &h.captures, &names)
            } else {
                replace.to_string()
            },
        })
        .collect();
    Ok(EditSet {
        epoch: answer.epoch,
        edits,
    })
}

/// TEMPLATE with its group references replaced as the regex crate's `Captures::expand` does: `$$` is `$`; `$N`,
/// `$name`, `${N}` and `${name}` are the group's text (empty when it took no part or does not exist); `$name` takes
/// the longest run of letters, digits and `_`.
fn expand(
    template: &str,
    caps: &[Option<String>],
    names: &dyn Fn(&str) -> Option<usize>,
) -> String {
    let group = |r: &str| -> &str {
        let i = match r.parse::<usize>() {
            Ok(i) => Some(i),
            Err(_) => names(r),
        };
        i.and_then(|i| caps.get(i))
            .and_then(|c| c.as_deref())
            .unwrap_or("")
    };
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(at) = rest.find('$') {
        out.push_str(&rest[..at]);
        rest = &rest[at + 1..];
        if let Some(r) = rest.strip_prefix('$') {
            out.push('$');
            rest = r;
        } else if let Some(r) = rest.strip_prefix('{')
            && let Some(close) = r.find('}')
        {
            out.push_str(group(&r[..close]));
            rest = &r[close + 1..];
        } else {
            let len = rest
                .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                .unwrap_or(rest.len());
            if len == 0 {
                out.push('$');
            } else {
                out.push_str(group(&rest[..len]));
            }
            rest = &rest[len..];
        }
    }
    out.push_str(rest);
    out
}

/// An edit a newer snapshot no longer holds the bytes of.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Conflict {
    /// The file's blob moved from WAS to NOW.
    Changed {
        path: String,
        was: String,
        now: String,
    },
    /// The file is gone from the view.
    Gone { path: String },
}

/// The edits of SET whose files NEWER holds at another blob, or not at all: each file once, in path order.
pub fn check(set: &EditSet, newer: &Snapshot) -> Vec<Conflict> {
    let files: BTreeMap<&str, &str> = set
        .edits
        .iter()
        .map(|e| (e.path.as_str(), e.blob.as_str()))
        .collect();
    files
        .into_iter()
        .filter_map(|(path, was)| match newer.get(path) {
            None => Some(Conflict::Gone { path: path.into() }),
            Some(e) if e.blob != was => Some(Conflict::Changed {
                path: path.into(),
                was: was.into(),
                now: e.blob.clone(),
            }),
            Some(_) => None,
        })
        .collect()
}
