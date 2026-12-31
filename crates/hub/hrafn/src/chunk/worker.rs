//! The `hrafn-parse` worker (language packs Task 6b): a fetched pack's grammar is a native library somebody else wrote, so
//! the hub never loads it. A worker process (the hub's own binary, `ratatoskr hrafn-parse`, started under Gleipnir by the
//! hub's launcher) loads it, parses the files the hub sends and answers with the chunks, symbols and references; the tree
//! never leaves the process. A crash, a loop or a bad answer costs the worker, never the hub: the file reads as text.
//!
//! The protocol is length-prefixed JSON frames on the worker's stdin and stdout (nothing else: no files beyond the
//! library, no network, no other descriptor): `u32` big-endian length, then the body. The frame reader refuses a length
//! over its cap before it allocates, and a body that ends early is an error, never a short read.
//!
//! Hub to worker: one [`Init`] (the pack's `chunks.scm`, `tags.scm` and doc rules), then [`Request`]s. Worker to hub:
//! [`Reply::Ready`] once the library loaded and the queries built, then one reply per request.
//!
//! The hub side is [`Worker`] (one process, restarted after a failure; three failures in a row, with no answer between,
//! and the pack reads as text until its set is replaced) and the fetched packs of a parser set ([`FetchedPack`]). Starting the process is the
//! [`Launch`] trait's: the hub gives its set a sandboxed one; there is none by default, so without one a fetched pack's
//! files read as text.

use super::{Chunk, Symbol, refs, refs::Ref, registry, ts};
use serde::{Deserialize, Serialize};
use sha2::Digest as _;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// The most texts a worker remembers as the ones that ended it.
const KILLED_MOST: usize = 4096;
/// The longest frame either side accepts.
pub const MAX_FRAME: usize = 32 << 20;
/// The longest file text the hub sends (a larger file reads as text).
pub const MAX_TEXT: usize = 4 << 20;
/// How long the worker may take to answer one request (its loop of a scanner is cut by the hub, not by itself).
pub const REQUEST_DEADLINE: Duration = Duration::from_secs(20);
/// How long the worker may take to start: load the library, build the queries.
pub const START_DEADLINE: Duration = Duration::from_secs(20);

/// Why a frame could not be read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FrameError {
    /// The announced length is over the cap (nothing was allocated for it).
    Oversized {
        len: usize,
        max: usize,
    },
    /// The stream ended inside a frame.
    Truncated,
    Io(String),
}

impl std::fmt::Display for FrameError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FrameError::Oversized { len, max } => {
                write!(f, "a frame of {len} bytes, over the cap of {max}")
            }
            FrameError::Truncated => write!(f, "the stream ended inside a frame"),
            FrameError::Io(e) => write!(f, "{e}"),
        }
    }
}

/// BODY as one frame.
pub fn write_frame(w: &mut (impl Write + ?Sized), body: &[u8]) -> io::Result<()> {
    if body.len() > MAX_FRAME {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("a frame of {} bytes, over the cap", body.len()),
        ));
    }
    w.write_all(&(body.len() as u32).to_be_bytes())?;
    w.write_all(body)?;
    w.flush()
}

/// The next frame of R, at most MAX bytes: none at a clean end of stream (before the first byte of a frame). The cap is
/// checked on the announced length, so a hostile length never allocates; the body is read in pieces, so a short stream
/// costs what it sent, not what it announced.
pub fn read_frame(r: &mut (impl Read + ?Sized), max: usize) -> Result<Option<Vec<u8>>, FrameError> {
    let mut head = [0u8; 4];
    let mut got = 0;
    while got < head.len() {
        match r.read(&mut head[got..]) {
            Ok(0) if got == 0 => return Ok(None),
            Ok(0) => return Err(FrameError::Truncated),
            Ok(n) => got += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(FrameError::Io(e.to_string())),
        }
    }
    let len = u32::from_be_bytes(head) as usize;
    if len > max {
        return Err(FrameError::Oversized { len, max });
    }
    let mut body = Vec::with_capacity(len.min(64 << 10));
    let mut piece = [0u8; 16 << 10];
    while body.len() < len {
        let want = (len - body.len()).min(piece.len());
        match r.read(&mut piece[..want]) {
            Ok(0) => return Err(FrameError::Truncated),
            Ok(n) => body.extend_from_slice(&piece[..n]),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(FrameError::Io(e.to_string())),
        }
    }
    Ok(Some(body))
}

/// What the worker needs of the pack besides its library: sent once, first.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Init {
    pub chunks_scm: String,
    #[serde(default)]
    pub tags_scm: Option<String>,
    #[serde(default)]
    pub docs: skald::manifest::Docs,
    /// The pack's `:inline` node kinds: inline values' tree walk ([`Request::Scan`]).
    #[serde(default)]
    pub inline: Option<crate::inline_scan::Lists>,
    /// The pack's metavariable sigil (`:hrafn :sigil`; `$` when it has none): structural search ([`Request::Find`]).
    #[serde(default)]
    pub sigil: Option<char>,
    /// The pack's `queries/folds.scm`, when it has one: fold ranges ([`Request::Folds`]; without it, its `tags.scm`'s
    /// definitions).
    #[serde(default)]
    pub folds_scm: Option<String>,
    /// A built-in pack's language (its name); none for a fetched pack. Its cut helpers are code of the worker, not data
    /// of the pack.
    #[serde(default)]
    pub builtin: Option<String>,
}

impl Init {
    /// The init of a pack with manifest M and the text of its `chunks.scm` and `tags.scm`: the docs rules, the `:inline`
    /// kinds and the `:sigil` are the manifest's.
    pub fn from_manifest(
        m: &skald::Manifest,
        chunks_scm: String,
        tags_scm: Option<String>,
    ) -> Init {
        let h = m.hrafn.as_ref();
        Init {
            chunks_scm,
            tags_scm,
            docs: h.and_then(|h| h.docs.clone()).unwrap_or_default(),
            inline: m.inline.as_ref().map(|i| crate::inline_scan::Lists {
                functions: i.functions.clone(),
                loops: i.loops.clone(),
                names: i.names.clone(),
            }),
            sigil: h
                .and_then(|h| h.sigil.as_deref())
                .and_then(|s| s.chars().next()),
            folds_scm: None,
            builtin: None,
        }
    }
}

/// Hub to worker, after [`Init`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "kebab-case")]
pub enum Request {
    Chunk {
        id: u64,
        path: String,
        generated: bool,
        text: String,
        budget: usize,
    },
    /// The matches of a structural PATTERN (ast-grep's syntax) in TEXT.
    Find {
        id: u64,
        pattern: String,
        text: String,
    },
    /// The names inline values show at ROW (from 0) of TEXT.
    Scan { id: u64, text: String, row: usize },
    /// The fold ranges of TEXT.
    Folds { id: u64, text: String },
}

impl Request {
    /// The file's text.
    fn text(&self) -> &str {
        match self {
            Request::Chunk { text, .. }
            | Request::Find { text, .. }
            | Request::Scan { text, .. }
            | Request::Folds { text, .. } => text,
        }
    }

    fn id(&self) -> u64 {
        match self {
            Request::Chunk { id, .. }
            | Request::Find { id, .. }
            | Request::Scan { id, .. }
            | Request::Folds { id, .. } => *id,
        }
    }
}

/// Worker to hub.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "kebab-case")]
pub enum Reply {
    Ready {
        abi: usize,
    },
    Chunked {
        id: u64,
        chunks: Vec<Chunk>,
        symbols: Vec<Symbol>,
        refs: Vec<Ref>,
    },
    Found {
        id: u64,
        matches: Vec<crate::structural::Match>,
    },
    Scanned {
        id: u64,
        found: Vec<(usize, usize, String)>,
    },
    Folded {
        id: u64,
        folds: Vec<super::folds::Fold>,
    },
    /// The pattern is not valid in the grammar (the file and the worker are fine).
    BadPattern {
        id: u64,
        error: String,
    },
    Failed {
        id: u64,
        error: String,
    },
}

impl Reply {
    fn id(&self) -> Option<u64> {
        match self {
            Reply::Ready { .. } => None,
            Reply::Chunked { id, .. }
            | Reply::Found { id, .. }
            | Reply::Scanned { id, .. }
            | Reply::Folded { id, .. }
            | Reply::BadPattern { id, .. }
            | Reply::Failed { id, .. } => Some(*id),
        }
    }
}

fn send<T: Serialize>(w: &mut (impl Write + ?Sized), v: &T) -> io::Result<()> {
    let body = serde_json::to_vec(v).map_err(|e| io::Error::other(e.to_string()))?;
    write_frame(w, &body)
}

/// The worker's side: loads the library at LIB (its hash must be SHA256) as the grammar GRAMMAR, reads [`Init`] from R,
/// builds the queries, says [`Reply::Ready`] on W and answers requests until R ends. Returns the process's exit code
/// (0: the hub closed the stream; 2: the library, the init or a frame was refused; the reason is on stderr).
pub fn serve(
    b: &saman::Blocking,
    lib: &Path,
    grammar: &str,
    sha256: &str,
    r: &mut impl Read,
    w: &mut impl Write,
) -> i32 {
    serve_with(b, lib, grammar, sha256, r, w, &|| {})
}

/// [`serve`], with BETWEEN called after the library's hash is checked and before it is loaded (a test replaces the file
/// there: what was hashed must be what is loaded).
pub fn serve_with(
    b: &saman::Blocking,
    lib: &Path,
    grammar: &str,
    sha256: &str,
    r: &mut impl Read,
    w: &mut impl Write,
    between: &dyn Fn(),
) -> i32 {
    match serve_inner(b, lib, grammar, sha256, r, w, between) {
        Ok(()) => 0,
        Err(e) => {
            drop(annall::cli_err(&format!("hrafn-parse: {e}")));
            2
        }
    }
}

fn serve_inner(
    b2: &saman::Blocking,
    lib: &Path,
    grammar: &str,
    sha256: &str,
    r: &mut impl Read,
    w: &mut impl Write,
    between: &dyn Fn(),
) -> Result<(), String> {
    // opened once: what is hashed is what is loaded, whatever happens to the path in between
    let mut file = eitri::fs::open(b2, lib).map_err(|e| format!("{}: {e}", lib.display()))?;
    let got = {
        use sha2::{Digest, Sha256};
        let mut h = Sha256::new();
        let mut buf = vec![0u8; 64 << 10];
        loop {
            let n = file
                .read(&mut buf)
                .map_err(|e| format!("{}: {e}", lib.display()))?;
            if n == 0 {
                break;
            }
            h.update(&buf[..n]);
        }
        h.finalize()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    };
    if got != sha256 {
        return Err(format!("the library's hash is {got}, not {sha256}"));
    }
    between();
    // the descriptor, where there is a /proc to name it by (Linux); elsewhere the path (macOS has no replaced-file race
    // the sandbox's read-only grant of the one file leaves open)
    #[cfg(target_os = "linux")]
    let load_path = PathBuf::from(format!(
        "/proc/self/fd/{}",
        std::os::fd::AsRawFd::as_raw_fd(&file)
    ));
    #[cfg(not(target_os = "linux"))]
    let load_path = lib.to_path_buf();
    // the library stays loaded for the life of the process: the language, the queries and every tree point into it
    let (_library, language) =
        skald::job::load_for_worker(&load_path, grammar).map_err(|e| e.to_string())?;
    let _keep = file;
    let abi = language.abi_version();
    if abi < skald::registry::MIN_ABI {
        return Err(format!(
            "the grammar's ABI is {abi}, below {}",
            skald::registry::MIN_ABI
        ));
    }
    let init: Init = match read_frame(r, MAX_FRAME).map_err(|e| e.to_string())? {
        Some(b) => serde_json::from_slice(&b).map_err(|e| format!("the init: {e}"))?,
        None => return Ok(()),
    };
    let spec = registry::spec_from(&language, &init.chunks_scm, &init.docs)
        .map_err(|e| format!("chunks.scm: {e}"))?;
    let tags = match &init.tags_scm {
        Some(t) => match refs::compile_tags(&language, t) {
            Some(q) => Some(q),
            // a built-in pack's references are lost, never its chunks (as in the hub's own parse)
            None if init.builtin.is_some() => None,
            None => return Err("tags.scm does not build".to_owned()),
        },
        None => None,
    };
    let helpers = init
        .builtin
        .as_deref()
        .map_or(&[][..], |l| registry::helpers(crate::files::Lang::parse(l)));
    // a fold query that does not build costs the folds only (the editor folds by indentation), never the worker
    let folds = match (&init.folds_scm, &init.tags_scm) {
        (Some(f), _) => {
            super::folds::FoldQuery::folds(&language, f).map_err(|e| format!("folds.scm: {e}"))
        }
        (None, Some(t)) => {
            super::folds::FoldQuery::from_tags(&language, t).map_err(|e| format!("tags.scm: {e}"))
        }
        (None, None) => Err("the pack has no folds.scm and no tags.scm".to_owned()),
    };
    send(w, &Reply::Ready { abi }).map_err(|e| e.to_string())?;
    let grammar_for_find = crate::structural::Grammar::from_parts(
        language.clone(),
        init.sigil.unwrap_or('$'),
        "for this pack's grammar",
    );
    let lists = init.inline.clone().unwrap_or_default();
    let mut patterns: Vec<(String, Result<crate::structural::Pattern, String>)> = Vec::new();
    while let Some(body) = read_frame(r, MAX_FRAME).map_err(|e| e.to_string())? {
        let request: Request =
            serde_json::from_slice(&body).map_err(|e| format!("a request: {e}"))?;
        let id = request.id();
        let reply = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            answer(
                request,
                &spec,
                &language,
                tags.as_ref(),
                &grammar_for_find,
                &lists,
                &mut patterns,
                &folds,
                helpers,
            )
        }))
        .unwrap_or_else(|_| Reply::Failed {
            id,
            error: "the worker panicked".into(),
        });
        match send(w, &reply) {
            Ok(()) => {}
            // an answer over the frame cap is this file's failure, not the stream's
            Err(e) if e.kind() == io::ErrorKind::InvalidInput => send(
                w,
                &Reply::Failed {
                    id,
                    error: "the answer is over the frame cap".into(),
                },
            )
            .map_err(|e| e.to_string())?,
            Err(e) => return Err(e.to_string()),
        }
    }
    Ok(())
}

/// Patterns the worker keeps compiled.
const PATTERNS: usize = 16;
/// The longest pattern a request may carry.
const MAX_PATTERN: usize = 4096;

/// The reply to REQUEST.
#[allow(clippy::too_many_arguments)]
fn answer(
    request: Request,
    spec: &super::engine::Spec,
    language: &tree_sitter::Language,
    tags: Option<&tree_sitter::Query>,
    grammar: &crate::structural::Grammar,
    lists: &crate::inline_scan::Lists,
    patterns: &mut Vec<(String, Result<crate::structural::Pattern, String>)>,
    folds: &Result<super::folds::FoldQuery, String>,
    helpers: &[skald::manifest::Helper],
) -> Reply {
    let too_big = |id: u64, text: &str| {
        (text.len() > MAX_TEXT).then(|| Reply::Failed {
            id,
            error: format!("a file of {} bytes, over {MAX_TEXT}", text.len()),
        })
    };
    match request {
        Request::Chunk {
            id,
            path,
            generated,
            text,
            budget,
        } => {
            if let Some(r) = too_big(id, &text) {
                return r;
            }
            match ts::chunk_with(
                helpers, spec, language, tags, &path, generated, &text, budget,
            ) {
                Ok((chunks, symbols, refs)) => Reply::Chunked {
                    id,
                    chunks,
                    symbols,
                    refs,
                },
                Err(why) => Reply::Failed {
                    id,
                    error: why.to_string(),
                },
            }
        }
        Request::Find { id, pattern, text } => {
            if let Some(r) = too_big(id, &text) {
                return r;
            }
            if pattern.len() > MAX_PATTERN {
                return Reply::BadPattern {
                    id,
                    error: format!("a pattern of {} bytes, over {MAX_PATTERN}", pattern.len()),
                };
            }
            let at = match patterns.iter().position(|(p, _)| *p == pattern) {
                Some(i) => i,
                None => {
                    let built =
                        crate::structural::Pattern::in_grammar(grammar.clone(), &pattern, None)
                            .map_err(|e| e.to_string());
                    if patterns.len() >= PATTERNS {
                        drop(patterns.remove(0));
                    }
                    patterns.push((pattern, built));
                    patterns.len() - 1
                }
            };
            match &patterns[at].1 {
                Err(error) => Reply::BadPattern {
                    id,
                    error: error.clone(),
                },
                Ok(p) => match p.find(text.as_bytes()) {
                    Ok(matches) => Reply::Found { id, matches },
                    Err(skip) => Reply::Failed {
                        id,
                        error: skip.reason().into(),
                    },
                },
            }
        }
        Request::Scan { id, text, row } => {
            if let Some(r) = too_big(id, &text) {
                return r;
            }
            let mut parser = tree_sitter::Parser::new();
            if parser.set_language(language).is_err() {
                return Reply::Failed {
                    id,
                    error: "the grammar does not load into a parser".into(),
                };
            }
            match parser.parse(&text, None) {
                Some(tree) => Reply::Scanned {
                    id,
                    found: crate::inline_scan::scan(&tree, &text, row, lists),
                },
                None => Reply::Failed {
                    id,
                    error: "the file did not parse".into(),
                },
            }
        }
        Request::Folds { id, text } => {
            if let Some(r) = too_big(id, &text) {
                return r;
            }
            let q = match folds {
                Ok(q) => q,
                Err(error) => {
                    return Reply::Failed {
                        id,
                        error: error.clone(),
                    };
                }
            };
            let mut parser = tree_sitter::Parser::new();
            if parser.set_language(language).is_err() {
                return Reply::Failed {
                    id,
                    error: "the grammar does not load into a parser".into(),
                };
            }
            match parser.parse(&text, None) {
                Some(tree) => Reply::Folded {
                    id,
                    folds: q.ranges(&tree, &text),
                },
                None => Reply::Failed {
                    id,
                    error: "the file did not parse".into(),
                },
            }
        }
    }
}

/// What the hub gives a launcher to start one worker.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkerSpec {
    pub pack: String,
    pub lib: PathBuf,
    pub grammar: String,
    pub sha256: String,
}

/// A started worker's ends. `kill` ends the process and everything it started; it may be called twice.
pub struct Started {
    pub stdin: Box<dyn Write + Send>,
    pub stdout: Box<dyn Read + Send>,
    pub kill: Box<dyn FnMut() + Send>,
    /// The end of what the process wrote to stderr (a refusal or a fault says why there): added to a failure's reason.
    pub stderr: Box<dyn Fn() -> String + Send>,
}

/// Starts workers. The hub's implementation puts the process under Gleipnir; there is no default.
pub trait Launch: Send + Sync {
    fn start(&self, b: &saman::Blocking, spec: &WorkerSpec) -> Result<Started, String>;

    /// The most workers of the built-in grammars that may be at once, asked each time, so a setting's change holds
    /// from the next file: half the machine's cores.
    fn at_once(&self) -> usize {
        std::thread::available_parallelism().map_or(1, |n| (n.get() / 2).max(1))
    }
}

/// The SHA-256 of each text that ended a worker, shared by the workers of one pool.
pub(super) type Killed = Arc<Mutex<std::collections::BTreeSet<[u8; 32]>>>;

/// A file's chunks, symbols and references.
pub type Chunked = (Vec<Chunk>, Vec<Symbol>, Vec<Ref>);

/// Why a file was not chunked by the worker.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WorkerError {
    /// The pack reads as text (until the hub restarts): the reason, said once.
    Dead(String),
    /// This file only: it reads as text.
    File(String),
    /// The pattern is not valid in the pack's grammar: the worker and the file are fine.
    Pattern(String),
}

impl std::fmt::Display for WorkerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            WorkerError::Dead(e) | WorkerError::File(e) | WorkerError::Pattern(e) => {
                write!(f, "{e}")
            }
        }
    }
}

struct Live {
    /// Frames for the worker's stdin: a thread of its own writes them, so a worker that does not read costs a deadline,
    /// never the caller (a pipe's buffer is 64 KiB; an init or a file is more).
    to_worker: mpsc::SyncSender<Vec<u8>>,
    written: mpsc::Receiver<io::Result<()>>,
    /// What the worker wrote, one frame at a time: the reader holds one more, so a worker that writes without being asked
    /// leaves at most two frames in the hub's memory and stalls on a full pipe after them.
    replies: mpsc::Receiver<Result<Vec<u8>, FrameError>>,
    kill: Box<dyn FnMut() + Send>,
    stderr: Box<dyn Fn() -> String + Send>,
}

impl Live {
    fn end(&mut self) {
        (self.kill)();
    }

    /// BODY as a frame to the worker, written within WITHIN.
    fn send(&self, b: &saman::Blocking, body: Vec<u8>, within: Duration) -> Result<(), String> {
        self.to_worker
            .send(body)
            .map_err(|_| "the worker's input is closed".to_owned())?;
        match saman::recv_timeout(b, &self.written, within) {
            Ok(Ok(())) => Ok(()),
            Ok(Err(e)) => Err(format!("the worker did not take its input: {e}")),
            Err(_) => Err(format!(
                "the worker did not read its input within {} s",
                within.as_secs().max(1)
            )),
        }
    }

    /// Whether the worker wrote a frame nobody asked for (an answer is read only when a request waits for it).
    fn unsolicited(&self) -> bool {
        self.replies.try_recv().is_ok()
    }

    /// The last lines of the process's stderr, when it said any.
    fn said(&self) -> String {
        let tail = (self.stderr)();
        let lines: Vec<&str> = tail.lines().filter(|l| !l.trim().is_empty()).collect();
        let last = lines[lines.len().saturating_sub(3)..].join(" / ");
        last.chars().take(400).collect()
    }

    /// WHY with what the process said.
    fn failure(&self, why: FailWhy) -> Failure {
        Failure {
            why,
            said: self.said(),
        }
    }
}

/// Why one run of the worker failed. Typed: the doctor and the tests read the kind, [`Failure`] adds what the process said.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FailWhy {
    /// A frame the hub wrote was not taken (the pipe closed, broke or was not read in time).
    Input(String),
    /// No `Ready` within the start deadline.
    StartTimeout { secs: u64 },
    /// The worker's stream broke before it said `Ready`.
    StartFrame(FrameError),
    /// Its first word was not `Ready`, or did not read.
    StartWord(String),
    /// No answer within the request deadline.
    RequestTimeout { secs: u64 },
    /// The worker's stream broke while a request waited.
    Frame(FrameError),
    /// A frame nobody asked for.
    Unasked,
    /// An answer that does not read.
    Unreadable(String),
    /// An answer for another request, or one that is not an answer.
    OutOfTurn(String),
    /// An answer of the wrong kind for the request.
    WrongKind(String),
    /// An answer the hub's checks refuse (offsets outside the file, and the like).
    Refused(String),
    /// More than one answer for one request.
    Extra,
}

impl std::fmt::Display for FailWhy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FailWhy::Input(e) | FailWhy::Refused(e) => write!(f, "{e}"),
            FailWhy::StartTimeout { secs } => {
                write!(f, "the worker did not start within {secs} s")
            }
            FailWhy::StartFrame(e) => write!(f, "the worker did not start: {e}"),
            FailWhy::StartWord(e) => write!(f, "{e}"),
            FailWhy::RequestTimeout { secs } => {
                write!(f, "no answer within {secs} s: the worker was killed")
            }
            FailWhy::Frame(e) => write!(f, "the worker's stream: {e}"),
            FailWhy::Unasked => write!(f, "the worker wrote a frame nobody asked for"),
            FailWhy::Unreadable(e) => write!(f, "an answer that does not read: {e}"),
            FailWhy::OutOfTurn(o) => write!(f, "an answer out of turn: {o}"),
            FailWhy::WrongKind(o) => write!(f, "an answer of the wrong kind: {o}"),
            FailWhy::Extra => write!(f, "the worker wrote more than one answer"),
        }
    }
}

/// A failed run: why, and the last lines the process wrote to stderr (empty when it said none).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Failure {
    pub why: FailWhy,
    pub said: String,
}

impl Failure {
    fn of(why: FailWhy) -> Failure {
        Failure {
            why,
            said: String::new(),
        }
    }
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.said.is_empty() {
            write!(f, "{}", self.why)
        } else {
            write!(f, "{} (it said: {})", self.why, self.said)
        }
    }
}

/// Why a worker is idle.
#[derive(Debug, PartialEq, Eq)]
pub enum IdleWhy {
    /// No process was started yet (a new worker, or a hub restart).
    NotStarted,
    /// The last run failed; the next request starts another.
    Failed(Failure),
}

/// Why a worker is dead: final for its set.
#[derive(Debug, PartialEq, Eq)]
pub enum DeadWhy {
    /// The launcher cannot start a worker (the reduced tier, no sandbox): nothing here runs unconfined.
    Launcher(String),
    /// The supervisor ([`saman::supervise`]) put the worker down: it crashed again after its restarts in the window,
    /// answers between them or not. The window is the one count of crashes; the text is the supervisor's.
    Down(String),
}

impl std::fmt::Display for DeadWhy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DeadWhy::Launcher(e) | DeadWhy::Down(e) => write!(f, "{e}"),
        }
    }
}

/// Why a worker was stopped: final.
#[derive(Debug, PartialEq, Eq)]
pub enum StopWhy {
    /// [`Worker::stop`]: the hub is going away, or the pack was removed.
    Asked,
    /// The worker was dropped (its set was replaced).
    Dropped,
}

/// The one state of a pack's worker. Nothing is persisted: a hub restart makes every worker `Idle { NotStarted }`, and
/// `Dead` and `Stopped` end with their set.
enum WorkerState {
    Idle { why: IdleWhy },
    Live { live: Live },
    Dead { why: DeadWhy },
    Stopped { why: StopWhy },
}

/// What happens to a worker: the only inputs of [`Worker::transition`].
enum Event {
    /// A process said `Ready`.
    Ready(Live),
    /// The launcher cannot start a worker.
    Refused(String),
    /// A run failed.
    Failed(Failure),
    /// Ends the process, for good.
    Stop(StopWhy),
    /// A process is about to be started (the supervisor's child starts).
    Launching,
}

/// What a transition tells its caller.
#[derive(Debug, PartialEq, Eq)]
enum Step {
    /// The state moved; nothing to report.
    Moved,
    /// The failed run's error: this file reads as text, or the pack does.
    Error(WorkerError),
}

/// One pack's worker: started on first use, restarted after a failure. Its state is [`WorkerState`], moved only by
/// [`Worker::transition`].
pub struct Worker {
    spec: WorkerSpec,
    init: Init,
    launch: Arc<dyn Launch>,
    state: WorkerState,
    /// The process under the supervisor (transient). Written by [`Worker::transition`] alone, in the same step that moves
    /// `state`; its window of restarts is the one count of this worker's crashes.
    sup: saman::supervise::Supervised,
    next_id: u64,
    /// A failed request is the file's alone, never counted against the pack (a built-in pack: one file must not take
    /// the language from every other file). A start that fails still counts.
    /// Some: a failed request is the file's alone, and these are the SHA-256 of each text that ended a run. It is not
    /// tried again until it changes. All workers of a pool share them.
    killed: Option<Killed>,
    pub request_deadline: Duration,
    pub start_deadline: Duration,
}

impl Worker {
    pub fn new(spec: WorkerSpec, init: Init, launch: Arc<dyn Launch>) -> Worker {
        Worker {
            spec,
            init,
            launch,
            sup: Self::supervised(),
            state: WorkerState::Idle {
                why: IdleWhy::NotStarted,
            },
            next_id: 1,
            killed: None,
            request_deadline: REQUEST_DEADLINE,
            start_deadline: START_DEADLINE,
        }
    }

    fn supervised() -> saman::supervise::Supervised {
        saman::supervise::Supervised::new(
            "hrafn-parse",
            saman::supervise::Policy::on_spawn(saman::supervise::Restart::Transient),
        )
    }

    #[cfg(test)]
    fn set_init_for_test(&mut self, init: Init) {
        self.init = init;
    }

    /// Why the pack reads as text, once it does.
    pub fn dead(&self) -> Option<String> {
        match &self.state {
            WorkerState::Dead { why } => Some(why.to_string()),
            _ => None,
        }
    }

    /// The failure that ended the last run, while the worker waits for its next request to start another.
    pub fn last_failure(&self) -> Option<&Failure> {
        match &self.state {
            WorkerState::Idle {
                why: IdleWhy::Failed(f),
                ..
            } => Some(f),
            _ => None,
        }
    }

    /// The worker's place under the supervisor (`saman::supervise`).
    pub fn child_state(&self) -> saman::supervise::ChildState {
        self.sup.state()
    }

    /// Why the worker was stopped, once it was.
    pub fn stopped(&self) -> Option<&StopWhy> {
        match &self.state {
            WorkerState::Stopped { why } => Some(why),
            _ => None,
        }
    }

    /// Whether a process is running.
    pub fn running(&self) -> bool {
        matches!(self.state, WorkerState::Live { .. })
    }

    /// The one writer of the state: EV moves it, and what it means for the call that raised it comes back.
    ///
    /// - `Ready` makes a process live (from `Idle` only); `Refused` is final (`Dead`).
    /// - `Failed` ends the process when there is one and is a crash for the supervisor, whose window is the one count: it
    ///   is `Idle { Failed }`, or `Dead { Down }` once the supervisor put the worker down. The error is this file's, or
    ///   the pack's once dead.
    /// - `Stop` ends the process and is final, except that `Dead` keeps its reason (what the doctor prints).
    ///
    /// Plain: nothing here waits, reads or writes a pipe.
    fn transition(&mut self, ev: Event) -> Step {
        let ended = matches!(
            self.state,
            WorkerState::Dead { .. } | WorkerState::Stopped { .. }
        );
        // the supervisor's child: a start begins a run; a failed run is a crash, counted; the end on purpose is not
        match &ev {
            Event::Launching => {
                if !ended {
                    self.sup.started();
                }
                return Step::Moved;
            }
            Event::Stop(_) | Event::Refused(_) => self.sup.stop(),
            Event::Failed(_) if !ended => {
                if self.killed.is_some() && matches!(self.state, WorkerState::Live { .. }) {
                    self.sup = Self::supervised();
                } else {
                    self.sup.ended(false);
                }
            }
            _ => {}
        }
        let was = std::mem::replace(
            &mut self.state,
            WorkerState::Idle {
                why: IdleWhy::NotStarted,
            },
        );
        let (next, step) = match (was, ev) {
            (WorkerState::Idle { .. }, Event::Ready(live)) => {
                (WorkerState::Live { live }, Step::Moved)
            }
            (WorkerState::Idle { .. }, Event::Refused(e)) => (
                WorkerState::Dead {
                    why: DeadWhy::Launcher(e.clone()),
                },
                Step::Error(WorkerError::Dead(e)),
            ),
            (WorkerState::Live { mut live }, Event::Failed(mut f)) => {
                if f.said.is_empty() {
                    f.said = live.said();
                }
                live.end();
                Self::failed(f)
            }
            (WorkerState::Idle { .. }, Event::Failed(f)) => Self::failed(f),
            (WorkerState::Live { mut live, .. }, Event::Stop(why)) => {
                live.end();
                (WorkerState::Stopped { why }, Step::Moved)
            }
            (WorkerState::Idle { .. }, Event::Stop(why)) => {
                (WorkerState::Stopped { why }, Step::Moved)
            }
            // a worker that is final stays so: the pack's reason, or the stop, stands
            (done @ (WorkerState::Dead { .. } | WorkerState::Stopped { .. }), _) => {
                (done, Step::Moved)
            }
            // an event the state cannot take (a `Ready` while live, an answer while idle) changes nothing
            (other, _) => (other, Step::Moved),
        };
        // a worker the supervisor put down (a crash past its restarts in the window) is dead for its set: the pack reads
        // as text
        let (next, step) = match self.sup.refusal() {
            Some(why) if matches!(next, WorkerState::Idle { .. }) => (
                WorkerState::Dead {
                    why: DeadWhy::Down(why.clone()),
                },
                Step::Error(WorkerError::Dead(why)),
            ),
            _ => (next, step),
        };
        self.state = next;
        step
    }

    /// A failed run F: the worker waits for its next request to start another, and this file reads as text.
    fn failed(f: Failure) -> (WorkerState, Step) {
        let e = WorkerError::File(f.to_string());
        (
            WorkerState::Idle {
                why: IdleWhy::Failed(f),
            },
            Step::Error(e),
        )
    }

    /// The error of a failed run: this file's, or the pack's when it was the last strike.
    fn fail(&mut self, f: Failure) -> WorkerError {
        match self.transition(Event::Failed(f)) {
            Step::Error(e) => e,
            Step::Moved => unreachable!("a failure always has an error"),
        }
    }

    /// The error of a call on a worker that is final.
    fn final_error(&self) -> Option<WorkerError> {
        match &self.state {
            WorkerState::Dead { why } => Some(WorkerError::Dead(why.to_string())),
            WorkerState::Stopped { .. } => {
                Some(WorkerError::Dead("the worker was stopped".to_owned()))
            }
            _ => None,
        }
    }

    fn live(&mut self) -> &mut Live {
        match &mut self.state {
            WorkerState::Live { live, .. } => live,
            _ => unreachable!("a request runs on a live worker"),
        }
    }

    fn ensure(&mut self, b2: &saman::Blocking) -> Result<(), WorkerError> {
        if let Some(e) = self.final_error() {
            return Err(e);
        }
        if self.running() {
            return Ok(());
        }
        self.transition(Event::Launching);
        let started = match self.launch.start(b2, &self.spec) {
            Ok(s) => s,
            // a launcher that cannot start (the reduced tier, no sandbox) is final: nothing here runs unconfined
            Err(e) => {
                return match self.transition(Event::Refused(e)) {
                    Step::Error(e) => Err(e),
                    Step::Moved => unreachable!("a refusal always has an error"),
                };
            }
        };
        let (tx, rx) = mpsc::sync_channel(1);
        let mut stdout = started.stdout;
        saman::spawn_thread("hrafn-parse-reader", move |_b| {
            loop {
                match read_frame(&mut stdout, MAX_FRAME) {
                    Ok(Some(b)) => {
                        if tx.send(Ok(b)).is_err() {
                            return;
                        }
                    }
                    Ok(None) => {
                        saman::delivered(tx.send(Err(FrameError::Truncated)), "parse worker reply");
                        return;
                    }
                    Err(e) => {
                        saman::delivered(tx.send(Err(e)), "parse worker reply");
                        return;
                    }
                }
            }
        })
        .map_err(|e| WorkerError::File(e.to_string()))?;
        let (to_worker, jobs) = mpsc::sync_channel::<Vec<u8>>(1);
        let (done, written) = mpsc::channel();
        let mut stdin = started.stdin;
        saman::spawn_thread("hrafn-parse-writer", move |_b| {
            for body in jobs {
                let r = write_frame(&mut stdin, &body);
                let failed = r.is_err();
                if done.send(r).is_err() || failed {
                    return;
                }
            }
        })
        .map_err(|e| WorkerError::File(e.to_string()))?;
        let live = Live {
            to_worker,
            written,
            replies: rx,
            kill: started.kill,
            stderr: started.stderr,
        };
        let init = serde_json::to_vec(&self.init).map_err(|e| WorkerError::File(e.to_string()))?;
        if let Err(e) = live.send(b2, init, self.start_deadline) {
            return Err(self.abandon(live, FailWhy::Input(e)));
        }
        match saman::recv_timeout(b2, &live.replies, self.start_deadline) {
            Ok(Ok(b)) => match serde_json::from_slice::<Reply>(&b) {
                Ok(Reply::Ready { .. }) => match self.transition(Event::Ready(live)) {
                    Step::Moved => Ok(()),
                    Step::Error(e) => Err(e),
                },
                Ok(other) => Err(self.abandon(
                    live,
                    FailWhy::StartWord(format!("the worker's first word was {other:?}")),
                )),
                Err(e) => Err(self.abandon(
                    live,
                    FailWhy::StartWord(format!("the worker's first word did not read: {e}")),
                )),
            },
            Ok(Err(e)) => Err(self.abandon(live, FailWhy::StartFrame(e))),
            Err(_) => {
                let secs = self.start_deadline.as_secs();
                Err(self.abandon(live, FailWhy::StartTimeout { secs }))
            }
        }
    }

    /// A process that never became the state's (it failed before `Ready`): ended, and the run counted.
    fn abandon(&mut self, mut live: Live, why: FailWhy) -> WorkerError {
        let f = live.failure(why);
        live.end();
        self.fail(f)
    }

    /// One request and its answer: the worker started if need be, nothing sent while it has said something unasked, the
    /// request written and the answer read under the deadlines, a wrong id or an answer after the answer ending it.
    fn call(
        &mut self,
        b2: &saman::Blocking,
        make: impl FnOnce(u64) -> Request,
    ) -> Result<Reply, WorkerError> {
        let request = make(self.next_id);
        let text = <[u8; 32]>::from(sha2::Sha256::digest(request.text().as_bytes()));
        if self
            .killed
            .as_ref()
            .is_some_and(|k| saman::lock(k).contains(&text))
        {
            return Err(WorkerError::File(
                "the parse worker ended on this text before: it is not tried again until it changes"
                    .to_owned(),
            ));
        }
        self.ensure(b2)?;
        let id = self.next_id;
        self.next_id += 1;
        let body = serde_json::to_vec(&request).map_err(|e| WorkerError::File(e.to_string()))?;
        let out = self.exchange(b2, id, body);
        // a run that ended on this request: the process is not live any more
        if out.is_err()
            && !self.running()
            && let Some(killed) = &self.killed
        {
            let mut killed = saman::lock(killed);
            if killed.len() < KILLED_MOST {
                killed.insert(text);
            }
        }
        out
    }

    /// The request BODY of number ID on the live worker, and its answer.
    fn exchange(
        &mut self,
        b2: &saman::Blocking,
        id: u64,
        body: Vec<u8>,
    ) -> Result<Reply, WorkerError> {
        let (request_deadline, live) = (self.request_deadline, self.live());
        // a frame nobody asked for, from a worker that wrote while idle: it is not served
        if live.unsolicited() {
            return Err(self.fail_with(FailWhy::Unasked));
        }
        if let Err(e) = live.send(b2, body, request_deadline) {
            return Err(self.fail_with(FailWhy::Input(e)));
        }
        let got = match saman::recv_timeout(b2, &self.live().replies, request_deadline) {
            Ok(Ok(b)) => match serde_json::from_slice::<Reply>(&b) {
                Ok(r) => r,
                Err(e) => return Err(self.fail_with(FailWhy::Unreadable(e.to_string()))),
            },
            Ok(Err(e)) => return Err(self.fail_with(FailWhy::Frame(e))),
            Err(_) => {
                let secs = request_deadline.as_secs();
                return Err(self.fail_with(FailWhy::RequestTimeout { secs }));
            }
        };
        match got {
            // this file failed, the worker is fine
            Reply::Failed { id: g, error } if g == id => Err(WorkerError::File(error)),
            Reply::BadPattern { id: g, error } if g == id => Err(WorkerError::Pattern(error)),
            r if r.id() == Some(id) => {
                // one answer for one request: more is a worker that is not doing what it was asked
                if self.live().unsolicited() {
                    // recorded as a failure (the worker is ended); this answer is still the one asked for
                    drop(self.fail_with(FailWhy::Extra));
                }
                Ok(r)
            }
            other => Err(self.fail_with(FailWhy::OutOfTurn(format!("{other:?}")))),
        }
    }

    /// A failed run of the live process, WHY said by it.
    fn fail_with(&mut self, why: FailWhy) -> WorkerError {
        self.fail(Failure::of(why))
    }

    /// TEXT of PATH chunked by the pack's grammar in the worker.
    pub fn chunk(
        &mut self,
        b: &saman::Blocking,
        path: &str,
        generated: bool,
        text: &str,
        budget: usize,
    ) -> Result<Chunked, WorkerError> {
        too_big(text)?;
        let r = self.call(b, |id| Request::Chunk {
            id,
            path: path.to_owned(),
            generated,
            text: text.to_owned(),
            budget,
        })?;
        match r {
            Reply::Chunked {
                chunks,
                symbols,
                refs,
                ..
            } => {
                check(text, &chunks, &symbols, &refs)
                    .map_err(|e| self.fail_with(FailWhy::Refused(e)))?;
                Ok((chunks, symbols, refs))
            }
            other => Err(self.wrong_kind(&other)),
        }
    }

    /// The matches of the structural PATTERN in TEXT, by the pack's grammar in the worker.
    pub fn find(
        &mut self,
        b: &saman::Blocking,
        pattern: &str,
        text: &str,
    ) -> Result<Vec<crate::structural::Match>, WorkerError> {
        too_big(text)?;
        let r = self.call(b, |id| Request::Find {
            id,
            pattern: pattern.to_owned(),
            text: text.to_owned(),
        })?;
        match r {
            Reply::Found { matches, .. } => {
                check_matches(text, &matches).map_err(|e| self.fail_with(FailWhy::Refused(e)))?;
                Ok(matches)
            }
            other => Err(self.wrong_kind(&other)),
        }
    }

    /// The fold ranges of TEXT, by the pack's grammar; each within TEXT's lines.
    pub fn folds(
        &mut self,
        b: &saman::Blocking,
        text: &str,
    ) -> Result<Vec<super::folds::Fold>, WorkerError> {
        too_big(text)?;
        let r = self.call(b, |id| Request::Folds {
            id,
            text: text.to_owned(),
        })?;
        match r {
            Reply::Folded { folds, .. } => {
                let lines = text.lines().count().max(1) as u32;
                if let Some(f) = folds.iter().find(|f| {
                    f.first >= f.last
                        || f.last >= lines
                        || usize::from(f.kind) >= super::folds::KINDS.len()
                }) {
                    return Err(self.fail_with(FailWhy::Refused(format!(
                        "a fold range outside the text: {f:?}"
                    ))));
                }
                Ok(folds)
            }
            other => Err(self.wrong_kind(&other)),
        }
    }

    /// The names (row, column, text) inline values show for a stop at ROW (from 0) of TEXT, by the pack's grammar.
    pub fn scan(
        &mut self,
        b: &saman::Blocking,
        text: &str,
        row: usize,
    ) -> Result<Vec<(usize, usize, String)>, WorkerError> {
        too_big(text)?;
        let r = self.call(b, |id| Request::Scan {
            id,
            text: text.to_owned(),
            row,
        })?;
        match r {
            Reply::Scanned { found, .. } => {
                check_names(text, &found).map_err(|e| self.fail_with(FailWhy::Refused(e)))?;
                Ok(found)
            }
            other => Err(self.wrong_kind(&other)),
        }
    }

    /// A reply of the wrong kind for its request.
    fn wrong_kind(&mut self, other: &Reply) -> WorkerError {
        self.fail_with(FailWhy::WrongKind(format!("{other:?}")))
    }

    /// Ends the process, for good (the hub is going away, or the pack was removed).
    pub fn stop(&mut self) {
        self.transition(Event::Stop(StopWhy::Asked));
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.transition(Event::Stop(StopWhy::Dropped));
    }
}

/// What the hub does not take on trust from a worker: the chunks lie inside the text, on character boundaries, in order,
/// and the symbols and references too: a symbol starts inside its chunk and ends inside the file, on boundaries, and every
/// line number is one of the file's. The index stores these numbers and slices the file with them.
fn check(text: &str, chunks: &[Chunk], symbols: &[Symbol], refs: &[Ref]) -> Result<(), String> {
    if chunks.len() > text.len().max(1) {
        return Err("more chunks than bytes".into());
    }
    // lines run from 1 to the last line (a final newline starts one more, empty)
    let lines = u32::try_from(text.matches('\n').count() + 1).unwrap_or(u32::MAX);
    let line_ok = |a: u32, b: u32| a >= 1 && a <= b && b <= lines;
    let mut at = 0usize;
    for c in chunks {
        let (s, e) = (c.start as usize, c.end as usize);
        if s < at
            || s > e
            || e > text.len()
            || !text.is_char_boundary(s)
            || !text.is_char_boundary(e)
        {
            return Err(format!("a chunk {s}..{e} outside the file or out of order"));
        }
        if !line_ok(c.line_start, c.line_end) {
            return Err(format!(
                "a chunk's lines {}..{} are not the file's",
                c.line_start, c.line_end
            ));
        }
        at = e;
    }
    for s in symbols {
        let Some(c) = chunks.get(s.chunk as usize) else {
            return Err("a symbol of a chunk that does not exist".into());
        };
        let (a, b) = (s.start as usize, s.end as usize);
        if a > b
            || b > text.len()
            || !text.is_char_boundary(a)
            || !text.is_char_boundary(b)
            || a < c.start as usize
            || a >= (c.end as usize).max(c.start as usize + 1)
        {
            return Err(format!(
                "a symbol {a}..{b} outside the file or outside its chunk"
            ));
        }
        if !line_ok(s.line_start, s.line_end) {
            return Err(format!(
                "a symbol's lines {}..{} are not the file's",
                s.line_start, s.line_end
            ));
        }
    }
    for r in refs {
        if r.n == 0
            || r.lines.len() > super::refs::LINES
            || r.lines.iter().any(|l| *l < 1 || *l > lines)
        {
            return Err(format!(
                "the lines of a reference ({}) are not the file's",
                r.name
            ));
        }
    }
    Ok(())
}

fn too_big(text: &str) -> Result<(), WorkerError> {
    if text.len() > MAX_TEXT {
        return Err(WorkerError::File(format!(
            "a file of {} bytes, over {MAX_TEXT}",
            text.len()
        )));
    }
    Ok(())
}

/// What a search takes from a worker's matches: spans inside the text on character boundaries, lines and columns that
/// are the text's, a bounded number of bounded captures.
fn check_matches(text: &str, matches: &[crate::structural::Match]) -> Result<(), String> {
    let lines = u32::try_from(text.matches('\n').count() + 1).unwrap_or(u32::MAX);
    if matches.len() > text.len().max(1) {
        return Err("more matches than bytes".into());
    }
    for m in matches {
        if m.start > m.end
            || m.end > text.len()
            || !text.is_char_boundary(m.start)
            || !text.is_char_boundary(m.end)
        {
            return Err(format!("a match {}..{} outside the file", m.start, m.end));
        }
        if m.line < 1 || m.line > m.end_line || m.end_line > lines {
            return Err(format!(
                "a match's lines {}..{} are not the file's",
                m.line, m.end_line
            ));
        }
        if m.captures.len() > 64
            || m.captures
                .iter()
                .any(|(k, v)| k.len() > 256 || v.len() > text.len())
            || m.replacement.as_ref().is_some_and(|r| r.len() > MAX_TEXT)
        {
            return Err("a match with too many or too large captures".into());
        }
    }
    Ok(())
}

/// What inline values take from a worker's names: rows of the text, a bounded number of bounded names.
fn check_names(text: &str, found: &[(usize, usize, String)]) -> Result<(), String> {
    let rows = text.matches('\n').count() + 1;
    if found.len() > text.len().max(1) {
        return Err("more names than bytes".into());
    }
    if found
        .iter()
        .any(|(r, _, n)| *r >= rows || n.len() > text.len().min(4096))
    {
        return Err("a name outside the file".into());
    }
    Ok(())
}

/// A fetched pack the hub chunks through a worker.
#[derive(Clone)]
pub struct Fetched {
    pub spec: WorkerSpec,
    pub init: Init,
    /// Extensions (no dot) its files have.
    pub extensions: Vec<String>,
}

/// A fetched pack of a [`super::ParserSet`]: its extensions, what its results depend on, and its worker (started on first
/// use). The set holds it; its worker ends when the set drops.
pub struct FetchedPack {
    pack: String,
    extensions: Vec<String>,
    /// What the pack's results depend on: its library's hash, extensions and queries.
    digest: String,
    /// The turn on the worker: its process serves one request at a time, so every user of `worker` takes it first.
    turn: saman::Serial,
    /// The worker, between turns. A turn takes it out with a short lock, runs the request with no lock held, and puts it
    /// back with a short lock, on the error path too. It is `None` only inside a turn, or after a request panicked.
    worker: Mutex<Option<Worker>>,
}

impl FetchedPack {
    /// The pack's worker takes a failed request as the file's alone ([`Worker`]): for a built-in pack.
    pub(super) fn per_file(self, killed: Killed) -> FetchedPack {
        if let Some(w) = saman::lock(&self.worker).as_mut() {
            w.killed = Some(killed);
        }
        self
    }

    /// The pack F, its worker started by LAUNCH on first use.
    pub fn new(f: Fetched, launch: Arc<dyn Launch>) -> FetchedPack {
        use sha2::{Digest, Sha256};
        let mut h = Sha256::new();
        for part in [
            f.spec.pack.as_str(),
            f.spec.sha256.as_str(),
            &f.extensions.join(","),
            &f.init.chunks_scm,
            f.init.tags_scm.as_deref().unwrap_or(""),
            &serde_json::to_string(&f.init.docs).unwrap_or_default(),
        ] {
            h.update(part.as_bytes());
            h.update([0]);
        }
        let digest = h.finalize().iter().map(|b| format!("{b:02x}")).collect();
        FetchedPack {
            pack: f.spec.pack.clone(),
            extensions: f.extensions,
            digest,
            turn: saman::Serial::new(),
            worker: Mutex::new(Some(Worker::new(f.spec, f.init, launch))),
        }
    }

    /// STEP run on the worker in this caller's turn: the worker is taken out of the lock for the step and put back after
    /// it, whatever the step returned.
    fn in_turn<T>(
        &self,
        b: &saman::Blocking,
        step: impl FnOnce(&mut Worker) -> Result<T, WorkerError>,
    ) -> Result<T, WorkerError> {
        let _turn = self.turn.enter(b);
        let taken = saman::lock(&self.worker).take();
        let Some(mut worker) = taken else {
            return Err(WorkerError::Dead(self.lost()));
        };
        let out = step(&mut worker);
        *saman::lock(&self.worker) = Some(worker);
        out
    }

    pub fn pack(&self) -> &str {
        &self.pack
    }

    /// What the pack's results depend on.
    pub fn digest(&self) -> &str {
        &self.digest
    }

    /// Whether the pack's files have the extension EXT (no dot).
    pub fn has_extension(&self, ext: &str) -> bool {
        self.extensions.iter().any(|x| x == ext)
    }

    /// PATH's file chunked by the pack's worker; the reason when the pack reads as text or the file did not chunk.
    pub fn chunk(
        &self,
        b: &saman::Blocking,
        path: &str,
        generated: bool,
        text: &str,
        budget: usize,
    ) -> Result<Chunked, WorkerError> {
        self.in_turn(b, |w| w.chunk(b, path, generated, text, budget))
    }

    /// The matches of the structural PATTERN in TEXT by the pack's worker.
    pub fn find(
        &self,
        b: &saman::Blocking,
        pattern: &str,
        text: &str,
    ) -> Result<Vec<crate::structural::Match>, WorkerError> {
        self.in_turn(b, |w| w.find(b, pattern, text))
    }

    /// The fold ranges of TEXT by the pack's worker.
    pub fn folds(
        &self,
        b: &saman::Blocking,
        text: &str,
    ) -> Result<Vec<super::folds::Fold>, WorkerError> {
        self.in_turn(b, |w| w.folds(b, text))
    }

    /// The names inline values show for a stop at ROW (from 0) of TEXT, by the pack's worker.
    pub fn scan(
        &self,
        b: &saman::Blocking,
        text: &str,
        row: usize,
    ) -> Result<Vec<(usize, usize, String)>, WorkerError> {
        self.in_turn(b, |w| w.scan(b, text, row))
    }

    /// Why the pack reads as text now, when it does: what the doctor prints. It waits for the turn, so it reads the
    /// worker between requests, never the empty slot of a request in flight.
    pub fn dead(&self, b: &saman::Blocking) -> Option<String> {
        let _turn = self.turn.enter(b);
        let guard = saman::lock(&self.worker);
        match guard.as_ref() {
            Some(w) => w.dead(),
            None => Some(self.lost()),
        }
    }

    /// Why the pack reads as text when a request panicked and its worker was never put back.
    fn lost(&self) -> String {
        format!(
            "the worker of pack {} was lost: a request panicked",
            self.pack
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(body: &[u8]) -> Vec<u8> {
        let mut v = (body.len() as u32).to_be_bytes().to_vec();
        v.extend_from_slice(body);
        v
    }

    #[test]
    fn a_frame_round_trips_and_a_clean_end_is_none() {
        let mut bytes = frame(b"one");
        bytes.extend(frame(b""));
        let mut r = &bytes[..];
        assert_eq!(read_frame(&mut r, 100), Ok(Some(b"one".to_vec())));
        assert_eq!(read_frame(&mut r, 100), Ok(Some(Vec::new())));
        assert_eq!(read_frame(&mut r, 100), Ok(None));
    }

    #[test]
    fn a_length_over_the_cap_is_refused_before_anything_is_allocated() {
        // a hostile 4 GiB length with no body: refused on the length alone
        let mut r = &[0xff, 0xff, 0xff, 0xff][..];
        assert_eq!(
            read_frame(&mut r, MAX_FRAME),
            Err(FrameError::Oversized {
                len: u32::MAX as usize,
                max: MAX_FRAME
            })
        );
        let mut r = &frame(&[0u8; 11])[..];
        assert!(matches!(
            read_frame(&mut r, 10),
            Err(FrameError::Oversized { len: 11, max: 10 })
        ));
    }

    #[test]
    fn a_stream_that_ends_inside_a_frame_is_truncated_never_a_short_read() {
        for cut in [1, 2, 3, 5, 9] {
            let full = frame(b"0123456789");
            let mut r = &full[..cut];
            assert_eq!(read_frame(&mut r, 100), Err(FrameError::Truncated), "{cut}");
        }
    }

    /// A reader that gives one byte at a time (a pipe may).
    struct Trickle<'a>(&'a [u8]);
    impl Read for Trickle<'_> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            if self.0.is_empty() || buf.is_empty() {
                return Ok(0);
            }
            buf[0] = self.0[0];
            self.0 = &self.0[1..];
            Ok(1)
        }
    }

    #[test]
    fn a_frame_arriving_a_byte_at_a_time_reads_whole() {
        let bytes = frame(b"hello world");
        assert_eq!(
            read_frame(&mut Trickle(&bytes), 100),
            Ok(Some(b"hello world".to_vec()))
        );
    }

    /// Whatever the bytes, the reader returns (a frame, none or an error), never panics, and never keeps more than it
    /// was sent plus its piece buffer.
    #[test]
    fn fuzzed_streams_never_panic_or_over_allocate() {
        let mut state = 0x9e37_79b9_7f4a_7c15_u64;
        let mut next = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        for round in 0..4000 {
            let n = (next() % 64) as usize;
            let mut bytes: Vec<u8> = (0..n).map(|_| next() as u8).collect();
            // half the rounds start with a plausible small length so bodies get exercised
            if round % 2 == 0 && bytes.len() >= 4 {
                let len = (next() % 40) as u32;
                bytes[..4].copy_from_slice(&len.to_be_bytes());
            }
            let mut r = &bytes[..];
            let mut frames = 0;
            while let Ok(Some(f)) = read_frame(&mut r, 1 << 10) {
                assert!(f.len() <= bytes.len());
                frames += 1;
                assert!(frames <= bytes.len());
            }
        }
    }

    #[test]
    fn the_hub_does_not_take_a_workers_offsets_on_trust() {
        let text = "héllo";
        let chunk = |s: u32, e: u32| Chunk {
            start: s,
            end: e,
            line_start: 1,
            line_end: 1,
            symbol: None,
            header: String::new(),
            embed_text: String::new(),
            fts: super::super::FtsCols::default(),
            embed: false,
        };
        assert!(check(text, &[chunk(0, 6)], &[], &[]).is_ok());
        // past the end, inside a multi-byte character, backwards, overlapping
        assert!(check(text, &[chunk(0, 7)], &[], &[]).is_err());
        assert!(check(text, &[chunk(0, 2)], &[], &[]).is_err());
        assert!(check(text, &[chunk(3, 2)], &[], &[]).is_err());
        assert!(check(text, &[chunk(0, 3), chunk(2, 6)], &[], &[]).is_err());
    }

    // ---- the hub side against hostile or broken workers (no process: two pipes and a thread) ----

    use std::sync::atomic::{AtomicUsize, Ordering};

    type Script = dyn Fn(&mut dyn Read, &mut dyn Write) + Send + Sync;

    /// A launcher whose "worker" is SCRIPT on the far ends of two pipes; `kills` counts how often the hub ended it.
    struct Stub {
        script: Arc<Script>,
        starts: Arc<AtomicUsize>,
        kills: Arc<AtomicUsize>,
    }

    impl Launch for Stub {
        fn start(&self, _b2: &saman::Blocking, _: &WorkerSpec) -> Result<Started, String> {
            self.starts.fetch_add(1, Ordering::SeqCst);
            let (req_r, req_w) = io::pipe().map_err(|e| e.to_string())?;
            let (rep_r, rep_w) = io::pipe().map_err(|e| e.to_string())?;
            let script = self.script.clone();
            saman::spawn_thread("hrafn-parse-script", move |_b| {
                let (mut r, mut w) = (req_r, rep_w);
                script(&mut r, &mut w);
            })
            .map_err(|e| e.to_string())?;
            let kills = self.kills.clone();
            Ok(Started {
                stdin: Box::new(req_w),
                stdout: Box::new(rep_r),
                kill: Box::new(move || {
                    kills.fetch_add(1, Ordering::SeqCst);
                }),
                stderr: Box::new(String::new),
            })
        }
    }

    fn worker_with(
        script: impl Fn(&mut dyn Read, &mut dyn Write) + Send + Sync + 'static,
    ) -> (Worker, Arc<AtomicUsize>, Arc<AtomicUsize>) {
        let (starts, kills) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        let launch = Arc::new(Stub {
            script: Arc::new(script),
            starts: starts.clone(),
            kills: kills.clone(),
        });
        let mut w = Worker::new(fixture_spec(), Init::default(), launch);
        // a worker that never answers is cut at this deadline: short, so the test is (the only real wait here)
        w.request_deadline = Duration::from_millis(150);
        w.start_deadline = Duration::from_millis(150);
        (w, starts, kills)
    }

    /// The worker's part up to [`Reply::Ready`]: reads the init, says ready.
    fn ready(r: &mut dyn Read, w: &mut dyn Write) -> bool {
        if read_frame(r, MAX_FRAME).ok().flatten().is_none() {
            return false;
        }
        send(w, &Reply::Ready { abi: 15 }).is_ok()
    }

    fn id_of(r: &mut dyn Read) -> Option<u64> {
        let body = read_frame(r, MAX_FRAME).ok()??;
        Some(serde_json::from_slice::<Request>(&body).ok()?.id())
    }

    fn fixture_spec() -> WorkerSpec {
        WorkerSpec {
            pack: "fixture".into(),
            lib: "/nowhere.so".into(),
            grammar: "fixture".into(),
            sha256: "0".repeat(64),
        }
    }

    /// A fetched pack whose worker is SCRIPT (as [`worker_with`]); the count of workers started.
    fn pack_with(
        script: impl Fn(&mut dyn Read, &mut dyn Write) + Send + Sync + 'static,
    ) -> (FetchedPack, Arc<AtomicUsize>) {
        let starts = Arc::new(AtomicUsize::new(0));
        let launch = Arc::new(Stub {
            script: Arc::new(script),
            starts: starts.clone(),
            kills: Arc::new(AtomicUsize::new(0)),
        });
        let fetched = Fetched {
            spec: fixture_spec(),
            init: Init::default(),
            extensions: vec!["x".into()],
        };
        (FetchedPack::new(fetched, launch), starts)
    }

    /// A built-in pack's worker: each file that ends it is lost alone and not tried again until its text changes, and
    /// however many do, the next file is chunked. Catches a count of crashes that takes the language from every file,
    /// and a file that starts a worker again at each pass.
    #[test]
    fn a_file_that_ends_a_built_in_packs_worker_costs_that_file_alone() {
        saman::entry(|b| {
            let (pack, starts) = pack_with(|r, w| {
                if !ready(r, w) {
                    return;
                }
                while let Some(body) = read_frame(r, MAX_FRAME).ok().flatten() {
                    let Ok(Request::Chunk { id, text, .. }) = serde_json::from_slice(&body) else {
                        return;
                    };
                    if text.starts_with("die") {
                        return;
                    }
                    let reply = Reply::Chunked {
                        id,
                        chunks: whole(&text),
                        symbols: Vec::new(),
                        refs: Vec::new(),
                    };
                    if send(w, &reply).is_err() {
                        return;
                    }
                }
            });
            let pack = pack.per_file(Killed::default());
            for text in ["die 1", "die 2", "die 3", "die 4", "die 5"] {
                assert!(matches!(
                    pack.chunk(b, "a.x", false, text, 100),
                    Err(WorkerError::File(_))
                ));
            }
            assert_eq!(starts.load(Ordering::SeqCst), 5);
            assert!(matches!(
                pack.chunk(b, "a.x", false, "die 1", 100),
                Err(WorkerError::File(_))
            ));
            assert_eq!(
                starts.load(Ordering::SeqCst),
                5,
                "the same text started a worker"
            );
            assert!(pack.chunk(b, "b.x", false, "fine", 100).is_ok());
            assert!(pack.dead(b).is_none());
        })
        .unwrap();
    }

    /// The chunk a test worker answers for TEXT (one line): the whole text, so each caller can tell its own answer.
    fn whole(text: &str) -> Vec<Chunk> {
        vec![chunk_at(
            0,
            u32::try_from(text.len()).unwrap_or(u32::MAX),
            1,
            1,
        )]
    }

    /// Two threads chunk on one pack at once: the first request is held in the worker while the second caller comes,
    /// and each caller gets the answer to its own text. Catches a pack request that runs without the turn (the second
    /// caller finds the worker's slot empty, or the turn is free while a request is out), and a slot that is not filled
    /// again after the request (the second caller fails).
    #[test]
    fn two_callers_of_one_pack_take_turns_and_each_gets_its_own_answer() {
        saman::entry(|b| {
            let (got_tx, got_rx) = mpsc::channel::<()>();
            let (go_tx, go_rx) = mpsc::channel::<()>();
            let go_rx = Mutex::new(go_rx);
            let (pack, starts) = pack_with(move |r, wr| {
                if !ready(r, wr) {
                    return;
                }
                let mut first = true;
                while let Some(body) = read_frame(r, MAX_FRAME).ok().flatten() {
                    let Ok(Request::Chunk { id, text, .. }) = serde_json::from_slice(&body) else {
                        return;
                    };
                    if first {
                        // the first request stays here until the test lets it go
                        first = false;
                        saman::delivered(got_tx.send(()), "the first request came");
                        hold(&go_rx);
                    }
                    let reply = Reply::Chunked {
                        id,
                        chunks: whole(&text),
                        symbols: vec![],
                        refs: vec![],
                    };
                    if send(wr, &reply).is_err() {
                        return;
                    }
                }
            });
            let pack = Arc::new(pack);
            let call = |name: &'static str, text: &'static str| {
                let (tx, rx) = mpsc::channel();
                let p = pack.clone();
                let h = saman::spawn_thread(name, move |b| {
                    saman::delivered(tx.send(p.chunk(b, "a.x", false, text, 100)), name);
                })
                .expect("a thread for the caller");
                (h, rx)
            };
            let (first, first_rx) = call("hrafn-test-first", "aa");
            saman::recv_timeout(b, &got_rx, Duration::from_secs(10))
                .expect("the first request reached the worker");
            // the first request is out: its caller holds the turn
            assert!(pack.turn.try_enter().is_none());
            let (second, second_rx) = call("hrafn-test-second", "bbbbb");
            drop(go_tx);
            let answer = |rx: &mpsc::Receiver<Result<Chunked, WorkerError>>| {
                saman::recv_timeout(b, rx, Duration::from_secs(10))
                    .expect("the caller got an answer")
                    .map(|(chunks, _, _)| chunks)
            };
            assert_eq!(answer(&first_rx), Ok(whole("aa")));
            assert_eq!(answer(&second_rx), Ok(whole("bbbbb")));
            saman::join(b, first).expect("the first caller ended");
            saman::join(b, second).expect("the second caller ended");
            assert_eq!(starts.load(Ordering::SeqCst), 1);
            assert!(pack.dead(b).is_none());
        })
        .unwrap();
    }

    /// A request the worker fails puts the worker back: the next request is served by the same process. Catches a turn
    /// that puts the worker back only when its request succeeded (the next request finds the slot empty).
    #[test]
    fn a_failed_request_puts_the_worker_back_for_the_next() {
        saman::entry(|b| {
            let (pack, starts) = pack_with(|r, wr| {
                if !ready(r, wr) {
                    return;
                }
                while let Some(id) = id_of(r) {
                    let reply = if id == 1 {
                        Reply::Failed {
                            id,
                            error: "the file did not parse".into(),
                        }
                    } else {
                        empty_chunked(id)
                    };
                    if send(wr, &reply).is_err() {
                        return;
                    }
                }
            });
            assert_eq!(
                pack.chunk(b, "a.x", false, "text", 100),
                Err(WorkerError::File("the file did not parse".into()))
            );
            assert!(pack.chunk(b, "b.x", false, "", 100).is_ok());
            assert_eq!(starts.load(Ordering::SeqCst), 1);
            assert!(pack.dead(b).is_none());
        })
        .unwrap();
    }

    #[test]
    fn a_worker_that_answers_is_used_again_and_a_failed_file_costs_only_the_file() {
        saman::entry(|b| {
            let (mut w, starts, kills) = worker_with(|r, wr| {
                if !ready(r, wr) {
                    return;
                }
                while let Some(id) = id_of(r) {
                    let reply = if id == 1 {
                        Reply::Failed {
                            id,
                            error: "the file did not parse".into(),
                        }
                    } else {
                        Reply::Chunked {
                            id,
                            chunks: vec![],
                            symbols: vec![],
                            refs: vec![],
                        }
                    };
                    if send(wr, &reply).is_err() {
                        return;
                    }
                }
            });
            assert_eq!(
                w.chunk(b, "a.x", false, "text", 100),
                Err(WorkerError::File("the file did not parse".into()))
            );
            assert!(w.chunk(b, "b.x", false, "", 100).is_ok());
            assert!(w.chunk(b, "c.x", false, "", 100).is_ok());
            // one process served all three; nothing was killed; the pack is not dead
            assert_eq!(
                (starts.load(Ordering::SeqCst), kills.load(Ordering::SeqCst)),
                (1, 0)
            );
            assert!(w.dead().is_none());
        })
        .unwrap();
    }

    /// Each of these workers is broken in its own way on the first request: the hub reports this file as failed, ends the
    /// process, and the next file gets a fresh one. None may hang the caller.
    #[test]
    fn a_broken_worker_fails_the_file_ends_the_process_and_the_next_file_starts_another() {
        saman::entry(|b| {
            type Break = fn(&mut dyn Write);
            let breaks: Vec<(&str, Break)> = vec![
                ("an oversized frame", |w| {
                    drop(w.write_all(&[0xff, 0xff, 0xff, 0xff]));
                }),
                ("a frame that stops short", |w| {
                    drop(w.write_all(&[0, 0, 0, 100, b'x', b'y']));
                }),
                ("a frame that is not JSON", |w| {
                    drop(write_frame(w, b"not json at all"));
                }),
                ("an answer of another id", |w| {
                    drop(send(
                        w,
                        &Reply::Chunked {
                            id: 999,
                            chunks: vec![],
                            symbols: vec![],
                            refs: vec![],
                        },
                    ));
                }),
                ("a chunk outside the file", |w| {
                    drop(send(
                        w,
                        &Reply::Chunked {
                            id: 1,
                            chunks: vec![Chunk {
                                start: 0,
                                end: 9999,
                                line_start: 1,
                                line_end: 1,
                                symbol: None,
                                header: String::new(),
                                embed_text: String::new(),
                                fts: super::super::FtsCols::default(),
                                embed: false,
                            }],
                            symbols: vec![],
                            refs: vec![],
                        },
                    ));
                }),
                ("a reply that is the wrong kind", |w| {
                    drop(send(w, &Reply::Ready { abi: 15 }));
                }),
            ];
            for (what, brk) in breaks {
                let (mut w, starts, kills) = worker_with(move |r, wr| {
                    if !ready(r, wr) {
                        return;
                    }
                    if id_of(r).is_some() {
                        brk(wr);
                    }
                    // then it just stays up: only the hub's kill ends it (the pipe closes with the thread)
                });
                let e = w.chunk(b, "a.x", false, "text", 100).unwrap_err();
                assert!(matches!(e, WorkerError::File(_)), "{what}: {e:?}");
                assert_eq!(
                    kills.load(Ordering::SeqCst),
                    1,
                    "{what}: the process is ended"
                );
                assert!(!w.running(), "{what}");
                // the next file starts a new one (and fails the same way: this is about the restart)
                drop(w.chunk(b, "b.x", false, "text", 100));
                assert_eq!(starts.load(Ordering::SeqCst), 2, "{what}");
            }
        })
        .unwrap();
    }

    #[test]
    fn a_worker_that_never_answers_is_cut_at_the_deadline_never_waited_for() {
        saman::entry(|b| {
            let (mut w, _, kills) = worker_with(|r, wr| {
                if !ready(r, wr) {
                    return;
                }
                // reads its requests and says nothing, until the hub closes the pipe
                while read_frame(r, MAX_FRAME).ok().flatten().is_some() {}
            });
            let e = w.chunk(b, "a.x", false, "text", 100).unwrap_err();
            assert!(
                matches!(&e, WorkerError::File(m) if m.contains("no answer")),
                "{e:?}"
            );
            assert_eq!(kills.load(Ordering::SeqCst), 1);
        })
        .unwrap();
    }

    #[test]
    fn a_worker_that_never_says_ready_is_cut_at_the_start_deadline() {
        saman::entry(|b| {
            let (mut w, _, kills) =
                worker_with(
                    |r, _| {
                        while read_frame(r, MAX_FRAME).ok().flatten().is_some() {}
                    },
                );
            let e = w.chunk(b, "a.x", false, "text", 100).unwrap_err();
            assert!(
                matches!(&e, WorkerError::File(m) if m.contains("did not start")),
                "{e:?}"
            );
            assert_eq!(kills.load(Ordering::SeqCst), 1);
        })
        .unwrap();
    }

    /// The one count of crashes is the supervisor's window (3 restarts in 60 s): a worker the supervisor still allows is
    /// never the pack's, so that many failures in a row leave the pack parsed, and the next one is the pack's.
    #[test]
    fn the_supervisors_window_is_the_one_count_of_crashes() {
        saman::entry(|b| {
            use saman::supervise::INTENSITY;
            let (mut w, _, _) = worker_with(|r, wr| {
                if ready(r, wr) {
                    while read_frame(r, MAX_FRAME).ok().flatten().is_some() {}
                }
            });
            let strike = |w: &mut Worker| {
                w.ensure(b).expect("a worker that says ready starts");
                w.fail_with(FailWhy::Unasked)
            };
            for n in 1..=INTENSITY {
                assert!(
                    matches!(strike(&mut w), WorkerError::File(_)),
                    "crash {n} is inside the window: the file's error, the pack still parsed"
                );
            }
            assert!(
                matches!(strike(&mut w), WorkerError::Dead(_)),
                "the crash past the window puts the pack down"
            );
            assert!(
                w.dead().is_some_and(|why| why.contains("60 s")),
                "the supervisor's text says why"
            );
        })
        .unwrap();
    }

    #[test]
    fn four_crashes_in_the_window_make_the_pack_text_and_it_is_not_started_again() {
        saman::entry(|b| {
            let (mut w, starts, _) = worker_with(|r, _| {
                // exits at once: the hub's init write or its wait fails
                drop(read_frame(r, MAX_FRAME));
            });
            for _ in 0..3 {
                assert!(matches!(
                    w.chunk(b, "a.x", false, "text", 100),
                    Err(WorkerError::File(_))
                ));
            }
            assert!(matches!(
                w.chunk(b, "a.x", false, "text", 100),
                Err(WorkerError::Dead(_))
            ));
            assert!(w.dead().is_some());
            let n = starts.load(Ordering::SeqCst);
            // dead stays dead: no start, no wait
            for _ in 0..5 {
                assert!(matches!(
                    w.chunk(b, "a.x", false, "text", 100),
                    Err(WorkerError::Dead(_))
                ));
            }
            assert_eq!(starts.load(Ordering::SeqCst), n);
        })
        .unwrap();
    }

    #[test]
    fn a_launcher_that_cannot_start_a_worker_makes_the_pack_text_at_once() {
        saman::entry(|b2| {
            struct Refuses;
            impl Launch for Refuses {
                fn start(&self, _b: &saman::Blocking, _: &WorkerSpec) -> Result<Started, String> {
                    Err("the sandbox is on its reduced tier".into())
                }
            }
            let spec = WorkerSpec {
                pack: "fixture".into(),
                lib: "/x".into(),
                grammar: "g".into(),
                sha256: String::new(),
            };
            let init = Init::default();
            let mut w = Worker::new(spec, init, Arc::new(Refuses));
            let e = w.chunk(b2, "a.x", false, "t", 10).unwrap_err();
            assert_eq!(
                e,
                WorkerError::Dead("the sandbox is on its reduced tier".into())
            );
            assert!(w.dead().is_some());
        })
        .unwrap();
    }

    // under the supervisor: a worker that answers once and then crashes is a restart each time (an answer between
    // crashes does not end the count); the fourth crash inside 60 s puts the pack down
    #[test]
    fn the_parse_worker_runs_under_the_supervisor() {
        saman::entry(|b| {
            use saman::supervise::{ChildState, DownReason, INTENSITY, WINDOW};
            let (mut w, starts, _) = worker_with(|r, wr| {
                if !ready(r, wr) {
                    return;
                }
                if let Some(id) = id_of(r) {
                    drop(send(wr, &empty_chunked(id)));
                }
                // the second request is read, and the worker ends: a crash
                let _second = id_of(r);
            });
            let mut calls = 0;
            while w.dead().is_none() && calls < 16 {
                drop(w.chunk(b, "a.x", false, "t", 100));
                calls += 1;
            }
            assert_eq!(
                starts.load(Ordering::SeqCst),
                (INTENSITY + 1) as usize,
                "the first start and three restarts, after {calls} calls"
            );
            assert_eq!(
                w.child_state(),
                ChildState::Down {
                    reason: DownReason::Intensity {
                        restarts: INTENSITY,
                        within: WINDOW,
                        how: saman::supervise::How::Died,
                    }
                }
            );
            let why = w.dead().expect("the pack reads as text");
            assert!(why.contains("60 s"), "{why}");
            let n = starts.load(Ordering::SeqCst);
            assert!(matches!(
                w.chunk(b, "a.x", false, "t", 100),
                Err(WorkerError::Dead(_))
            ));
            assert_eq!(
                starts.load(Ordering::SeqCst),
                n,
                "a down worker starts nothing"
            );
        })
        .unwrap();
    }

    // a worker that the hub stops ends on purpose: down as stopped, no crash
    #[test]
    fn a_stopped_worker_is_down_as_stopped_and_counts_nothing() {
        use saman::supervise::{ChildState, DownReason};
        let (mut w, _, _) = worker_with(|r, wr| {
            if ready(r, wr) {
                while id_of(r).is_some() {}
            }
        });
        w.stop();
        assert_eq!(
            w.child_state(),
            ChildState::Down {
                reason: DownReason::Stopped
            }
        );
    }

    #[test]
    fn a_file_over_the_text_cap_never_reaches_the_worker() {
        saman::entry(|b| {
            let (mut w, starts, _) = worker_with(|r, wr| {
                ready(r, wr);
            });
            let big = "x".repeat(MAX_TEXT + 1);
            assert!(matches!(
                w.chunk(b, "a.x", false, &big, 100),
                Err(WorkerError::File(_))
            ));
            assert_eq!(starts.load(Ordering::SeqCst), 0);
        })
        .unwrap();
    }

    // ---- the review's findings: flooding, writes that block, offsets the hub must not trust ----

    /// Runs F on a thread, with that thread's own token, and fails the test, instead of hanging it, when F has not
    /// returned within SECS.
    fn within<T: Send + 'static>(
        b2: &saman::Blocking,
        secs: u64,
        f: impl FnOnce(&saman::Blocking) -> T + Send + 'static,
    ) -> T {
        let (tx, rx) = mpsc::channel();
        saman::spawn_thread("hrafn-within", move |b| {
            saman::delivered(tx.send(f(b)), "within");
        })
        .expect("a thread for the call");
        saman::recv_timeout(b2, &rx, Duration::from_secs(secs))
            .expect("the hub blocked: it waited on the worker past any deadline")
    }

    fn empty_chunked(id: u64) -> Reply {
        Reply::Chunked {
            id,
            chunks: vec![],
            symbols: vec![],
            refs: vec![],
        }
    }

    #[test]
    fn a_worker_that_floods_after_its_answer_is_killed_and_the_hub_queues_a_few_frames_at_most() {
        saman::entry(|b| {
            let written = Arc::new(AtomicUsize::new(0));
            let w2 = written.clone();
            let (mut w, _, kills) = worker_with(move |r, wr| {
                if !ready(r, wr) {
                    return;
                }
                let Some(id) = id_of(r) else { return };
                if send(wr, &empty_chunked(id)).is_err() {
                    return;
                }
                // then frames nobody asked for, 1 MiB each, as fast as the pipe takes them
                let big = "x".repeat(1 << 20);
                for _ in 0..300 {
                    let junk = Reply::Failed {
                        id: 999_999,
                        error: big.clone(),
                    };
                    if send(wr, &junk).is_err() {
                        return;
                    }
                    w2.fetch_add(1, Ordering::SeqCst);
                }
            });
            assert!(w.chunk(b, "a.x", false, "text", 100).is_ok());
            // between requests nobody reads: let the flood run until it stops by itself, either because the hub took all 300 MiB
            // or because the pipe is full and the hub's reader will not take more
            let (mut last, mut same) = (usize::MAX, 0);
            skuld::wait_until("the flood stops by itself", 60, || {
                let n = written.load(Ordering::SeqCst);
                if n == last {
                    same += 1;
                } else {
                    (last, same) = (n, 0);
                }
                (same >= 20).then_some(())
            });
            // a pipe's buffer, the frame the reader holds and the one in its channel: the rest of the flood stays in the worker
            assert!(
                written.load(Ordering::SeqCst) <= 4,
                "the hub took {} unsolicited frames of 1 MiB",
                written.load(Ordering::SeqCst)
            );
            // the next request finds a frame it did not ask for: the worker is killed
            let e = w.chunk(b, "b.x", false, "text", 100).unwrap_err();
            assert!(matches!(e, WorkerError::File(_)), "{e:?}");
            assert_eq!(kills.load(Ordering::SeqCst), 1);
        })
        .unwrap();
    }

    /// Waits on RX until its sender is dropped: the fake worker's own thread is no runtime's, so it takes its token.
    fn hold(rx: &Mutex<mpsc::Receiver<()>>) {
        saman::entry(|b| saman::recv(b, &saman::lock(rx)).unwrap_or_default())
            .expect("the fake worker's thread takes the token");
    }

    /// A worker that never reads its stdin: it is the init (bigger than a pipe's buffer) or a request that blocks the write.
    fn deaf(_b: &saman::Blocking, big_init: bool) -> (Worker, Arc<AtomicUsize>, mpsc::Sender<()>) {
        let (done_tx, done_rx) = mpsc::channel::<()>();
        let done_rx = Mutex::new(done_rx);
        let (mut w, _, kills) = worker_with(move |r, wr| {
            if big_init {
                // never reads: the init write fills the pipe and blocks
                // the test ends it by dropping the sender; the answer is never read
                hold(&done_rx);
                return;
            }
            if !ready(r, wr) {
                return;
            }
            // ready, then deaf: a request larger than the pipe's buffer blocks the write
            // the test ends it by dropping the sender; the answer is never read
            hold(&done_rx);
        });
        if big_init {
            w.set_init_for_test(Init {
                chunks_scm: "x".repeat(300_000),
                ..Init::default()
            });
        }
        (w, kills, done_tx)
    }

    #[test]
    fn an_init_written_to_a_worker_that_never_reads_is_cut_at_the_start_deadline() {
        saman::entry(|b2| {
            saman::entry(|_| {
                let (mut w, kills, done) = deaf(b2, true);
                let e = within(b2, 10, move |b| w.chunk(b, "a.x", false, "text", 100)).unwrap_err();
                assert!(matches!(e, WorkerError::File(_)), "{e:?}");
                assert_eq!(kills.load(Ordering::SeqCst), 1);
                drop(done);
            })
            .unwrap();
        })
        .unwrap();
    }

    #[test]
    fn a_request_written_to_a_worker_that_stops_reading_is_cut_at_the_request_deadline() {
        saman::entry(|b2| {
            saman::entry(|_| {
                let (mut w, kills, done) = deaf(b2, false);
                let text = "y".repeat(1 << 20);
                let e = within(b2, 10, move |b| w.chunk(b, "a.x", false, &text, 100)).unwrap_err();
                assert!(matches!(e, WorkerError::File(_)), "{e:?}");
                assert_eq!(kills.load(Ordering::SeqCst), 1);
                drop(done);
            })
            .unwrap();
        })
        .unwrap();
    }

    fn sym(name: &str, chunk: u32, start: u32, end: u32) -> Symbol {
        Symbol {
            name: name.into(),
            kind: "function".into(),
            start,
            end,
            chunk,
            definer: String::new(),
            doc1: None,
            line_start: 1,
            line_end: 1,
            sig: String::new(),
        }
    }

    fn chunk_at(start: u32, end: u32, line_start: u32, line_end: u32) -> Chunk {
        Chunk {
            start,
            end,
            line_start,
            line_end,
            symbol: None,
            header: String::new(),
            embed_text: String::new(),
            fts: super::super::FtsCols::default(),
            embed: false,
        }
    }

    #[test]
    fn symbols_lines_and_references_get_the_same_checks_as_chunks() {
        let text = "🦀 fn a() {}\nfn b() {}\n";
        let ok = [chunk_at(0, text.len() as u32, 1, 2)];
        let refs = |lines: Vec<u32>| {
            vec![Ref {
                name: "a".into(),
                n: 1,
                lines,
            }]
        };
        assert!(check(text, &ok, &[sym("a", 0, 5, 12)], &refs(vec![1])).is_ok());
        // a symbol cut inside the crab, past the file, backwards, outside its chunk
        for (what, s) in [
            ("inside a character", sym("a", 0, 1, 5)),
            ("past the file", sym("a", 0, 5, 9999)),
            ("backwards", sym("a", 0, 9, 5)),
        ] {
            assert!(check(text, &ok, &[s], &refs(vec![1])).is_err(), "{what}");
        }
        let two = [chunk_at(0, 12, 1, 1), chunk_at(12, text.len() as u32, 2, 2)];
        assert!(
            check(text, &two, &[sym("b", 0, 13, 20)], &refs(vec![1])).is_err(),
            "starts in another chunk"
        );
        // lines: zero, backwards, past the end; a reference's lines the same
        assert!(check(text, &[chunk_at(0, text.len() as u32, 0, 2)], &[], &[]).is_err());
        assert!(check(text, &[chunk_at(0, text.len() as u32, 2, 1)], &[], &[]).is_err());
        assert!(check(text, &[chunk_at(0, text.len() as u32, 1, 99)], &[], &[]).is_err());
        let mut late = sym("a", 0, 5, 12);
        late.line_end = 99;
        assert!(check(text, &ok, &[late], &[]).is_err());
        assert!(check(text, &ok, &[], &refs(vec![0])).is_err());
        assert!(check(text, &ok, &[], &refs(vec![99])).is_err());
    }

    // ---- 6b-2: structural search and inline values over the same channel ----

    fn a_match(start: usize, end: usize, line: u32, end_line: u32) -> crate::structural::Match {
        crate::structural::Match {
            start,
            end,
            line,
            col: 0,
            end_line,
            end_col: 0,
            captures: Default::default(),
            replacement: None,
        }
    }

    /// A worker that answers a find with MATCHES (or says the pattern is bad) and a scan with FOUND.
    fn answering(
        matches: Vec<crate::structural::Match>,
        found: Vec<(usize, usize, String)>,
    ) -> (Worker, Arc<AtomicUsize>) {
        let (w, _, kills) = worker_with(move |r, wr| {
            if !ready(r, wr) {
                return;
            }
            while let Some(body) = read_frame(r, MAX_FRAME).ok().flatten() {
                let Ok(req) = serde_json::from_slice::<Request>(&body) else {
                    return;
                };
                let reply = match req {
                    Request::Find { id, pattern, .. } if pattern == "bad" => Reply::BadPattern {
                        id,
                        error: "pattern is not valid C# at col 1".into(),
                    },
                    Request::Find { id, .. } => Reply::Found {
                        id,
                        matches: matches.clone(),
                    },
                    Request::Scan { id, .. } => Reply::Scanned {
                        id,
                        found: found.clone(),
                    },
                    Request::Chunk { id, .. } => empty_chunked(id),
                    // lines 0–1 a block; a text naming a range (first, last, kind) gets that one
                    Request::Folds { id, text } => Reply::Folded {
                        id,
                        folds: vec![match text.split_once("fold ").map(|(_, r)| {
                            r.lines()
                                .next()
                                .unwrap_or_default()
                                .split_whitespace()
                                .map(|n| n.parse().unwrap_or(0))
                                .collect::<Vec<u32>>()
                        }) {
                            Some(n) if n.len() == 3 => super::super::folds::Fold {
                                first: n[0],
                                last: n[1],
                                kind: n[2] as u8,
                            },
                            _ => super::super::folds::Fold {
                                first: 0,
                                last: 1,
                                kind: 0,
                            },
                        }],
                    },
                };
                if send(wr, &reply).is_err() {
                    return;
                }
            }
        });
        (w, kills)
    }

    #[test]
    fn find_and_scan_answers_come_back_and_a_bad_pattern_costs_nothing() {
        saman::entry(|b| {
            let text = "class A {}\nclass B {}\n";
            let (mut w, kills) = answering(
                vec![a_match(0, 10, 1, 1), a_match(11, 21, 2, 2)],
                vec![(0, 6, "A".into()), (1, 6, "B".into())],
            );
            assert_eq!(w.find(b, "class $N {}", text).unwrap().len(), 2);
            assert_eq!(w.scan(b, text, 1).unwrap().len(), 2);
            // a pattern the grammar refuses: its own error, the worker kept, the pack not struck
            let e = w.find(b, "bad", text).unwrap_err();
            assert_eq!(
                e,
                WorkerError::Pattern("pattern is not valid C# at col 1".into())
            );
            assert_eq!(kills.load(Ordering::SeqCst), 0);
            assert!(w.running() && w.dead().is_none());
            assert_eq!(w.find(b, "class $N {}", text).unwrap().len(), 2);
        })
        .unwrap();
    }

    #[test]
    fn a_workers_matches_and_names_outside_the_file_end_it() {
        saman::entry(|b| {
            let text = "héllo\nworld\n";
            // past the end, inside a character, backwards, lines not the file's
            for what in [
                a_match(0, 999, 1, 1),
                a_match(0, 2, 1, 1),
                a_match(4, 2, 1, 1),
                a_match(0, 3, 0, 1),
                a_match(0, 3, 1, 9),
            ] {
                let (mut w, kills) = answering(vec![what.clone()], vec![]);
                assert!(w.find(b, "x", text).is_err(), "{what:?}");
                assert_eq!(kills.load(Ordering::SeqCst), 1, "{what:?}");
            }
            // a fold backwards, of one line, past the text's lines, of no kind
            for range in ["2 1 0", "1 1 0", "0 9 0", "0 1 99"] {
                let (mut w, kills) = answering(vec![], vec![]);
                assert!(
                    w.folds(b, &format!("fold {range}\nb\nc\n")).is_err(),
                    "{range}"
                );
                assert_eq!(kills.load(Ordering::SeqCst), 1, "{range}");
            }
            let (mut w, _) = answering(vec![], vec![]);
            assert_eq!(w.folds(b, "a\nb\n").unwrap().len(), 1);
            for found in [vec![(9, 0, "x".into())], vec![(0, 0, "n".repeat(10_000))]] {
                let (mut w, kills) = answering(vec![], found.clone());
                assert!(w.scan(b, text, 0).is_err(), "{found:?}");
                assert_eq!(kills.load(Ordering::SeqCst), 1);
            }
        })
        .unwrap();
    }

    #[test]
    fn an_answer_of_the_wrong_kind_to_a_find_ends_the_worker() {
        saman::entry(|b| {
            // a worker that answers every request with a chunk answer
            let (mut w, _, kills) = worker_with(|r, wr| {
                if !ready(r, wr) {
                    return;
                }
                while let Some(id) = id_of(r) {
                    if send(wr, &empty_chunked(id)).is_err() {
                        return;
                    }
                }
            });
            assert!(w.find(b, "x", "text").is_err());
            assert_eq!(kills.load(Ordering::SeqCst), 1);
        })
        .unwrap();
    }

    // ---- the state: random runs of requests, stops and restarts against a model ----

    /// How one start of the stub worker behaves.
    #[derive(Clone, Copy, Debug)]
    enum Mode {
        /// Says ready and answers every request, rightly.
        Good,
        /// Reads its init and ends: no ready.
        NoReady,
        /// Says ready, then answers its first request with a frame that is not JSON.
        Garbage,
        /// Says ready, reads its first request and ends.
        Eof,
        /// The launcher refuses to start it.
        Refuse,
    }

    /// A launcher that takes the next [`Mode`] of its queue at each start (`Good` when it is empty).
    struct Modes {
        next: Arc<Mutex<std::collections::VecDeque<Mode>>>,
        starts: Arc<AtomicUsize>,
        kills: Arc<AtomicUsize>,
    }

    impl Launch for Modes {
        fn start(&self, _b2: &saman::Blocking, _: &WorkerSpec) -> Result<Started, String> {
            let mode = saman::lock(&self.next).pop_front().unwrap_or(Mode::Good);
            if matches!(mode, Mode::Refuse) {
                return Err("the sandbox is on its reduced tier".into());
            }
            self.starts.fetch_add(1, Ordering::SeqCst);
            let (req_r, req_w) = io::pipe().map_err(|e| e.to_string())?;
            let (rep_r, rep_w) = io::pipe().map_err(|e| e.to_string())?;
            saman::spawn_thread("hrafn-parse-script", move |_b| {
                let (mut r, mut w) = (req_r, rep_w);
                match mode {
                    Mode::NoReady | Mode::Refuse => drop(read_frame(&mut r, MAX_FRAME)),
                    Mode::Eof => {
                        if ready(&mut r, &mut w) {
                            drop(read_frame(&mut r, MAX_FRAME));
                        }
                    }
                    Mode::Garbage => {
                        if ready(&mut r, &mut w) && id_of(&mut r).is_some() {
                            drop(write_frame(&mut w, b"not json at all"));
                        }
                    }
                    Mode::Good => {
                        if !ready(&mut r, &mut w) {
                            return;
                        }
                        while let Some(body) = read_frame(&mut r, MAX_FRAME).ok().flatten() {
                            let Ok(req) = serde_json::from_slice::<Request>(&body) else {
                                return;
                            };
                            let reply = match req {
                                Request::Chunk { id, .. } => empty_chunked(id),
                                Request::Find { id, .. } => Reply::Found {
                                    id,
                                    matches: vec![],
                                },
                                Request::Folds { id, .. } => Reply::Folded { id, folds: vec![] },
                                Request::Scan { id, .. } => Reply::Scanned { id, found: vec![] },
                            };
                            if send(&mut w, &reply).is_err() {
                                return;
                            }
                        }
                    }
                }
            })
            .map_err(|e| e.to_string())?;
            let kills = self.kills.clone();
            Ok(Started {
                stdin: Box::new(req_w),
                stdout: Box::new(rep_r),
                kill: Box::new(move || {
                    kills.fetch_add(1, Ordering::SeqCst);
                }),
                stderr: Box::new(String::new),
            })
        }
    }

    #[derive(Clone, Copy, Debug)]
    enum Op {
        Chunk,
        Find,
        Folds,
        Scan,
        Stop,
        /// The hub restarts: a new worker for the same pack.
        Restart,
    }

    /// The state as the property reads it: the model's own alphabet.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Seen {
        Idle,
        Live,
        Dead,
        Stopped,
    }

    fn seen(w: &Worker) -> Seen {
        match &w.state {
            WorkerState::Idle { why } => {
                // an idle worker has a reason: not started yet, or the failure that ended its last run
                assert_eq!(
                    w.last_failure().is_some(),
                    matches!(why, IdleWhy::Failed(_))
                );
                Seen::Idle
            }
            WorkerState::Live { .. } => Seen::Live,
            WorkerState::Dead { why } => {
                assert!(!why.to_string().is_empty());
                Seen::Dead
            }
            WorkerState::Stopped { .. } => {
                assert!(w.stopped().is_some());
                Seen::Stopped
            }
        }
    }

    fn modes() -> impl proptest::strategy::Strategy<Value = Mode> {
        use proptest::prelude::*;
        prop_oneof![
            4 => Just(Mode::Good),
            2 => Just(Mode::NoReady),
            2 => Just(Mode::Garbage),
            2 => Just(Mode::Eof),
            1 => Just(Mode::Refuse),
        ]
    }

    fn ops() -> impl proptest::strategy::Strategy<Value = Op> {
        use proptest::prelude::*;
        prop_oneof![
            3 => Just(Op::Chunk),
            1 => Just(Op::Find),
            1 => Just(Op::Folds),
            1 => Just(Op::Scan),
            1 => Just(Op::Stop),
            1 => Just(Op::Restart),
        ]
    }

    proptest::proptest! {
        #![proptest_config(proptest::prelude::ProptestConfig::with_cases(24))]

        /// Random starts (good, silent, garbled, ended, refused) and random requests, stops and restarts against a model of
        /// the one state: the supervisor's window is the one count of crashes (an answer between them does not end it, the
        /// crash past `INTENSITY` is `Dead`), a stop is final, a restart is a fresh `Idle`, every process started is
        /// ended, and a call on a final worker starts nothing.
        #[test]
        fn worker_state_property(
            starts_as in proptest::collection::vec(modes(), 0..14),
            ops in proptest::collection::vec(ops(), 1..30),
        ) {
            saman::entry(|b| -> Result<(), proptest::test_runner::TestCaseError> {
            let (starts, kills) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
            let queue = Arc::new(Mutex::new(starts_as.iter().copied().collect::<std::collections::VecDeque<_>>()));
            let mut model_queue: std::collections::VecDeque<Mode> = starts_as.into_iter().collect();
            let make = || {
                let spec = WorkerSpec {
                    pack: "fixture".into(),
                    lib: "/nowhere.so".into(),
                    grammar: "fixture".into(),
                    sha256: "0".repeat(64),
                };
                let launch = Arc::new(Modes {
                    next: queue.clone(),
                    starts: starts.clone(),
                    kills: kills.clone(),
                });
                Worker::new(spec, Init::default(), launch)
            };
            let mut w = make();
            let mut model = Seen::Idle;
            // the crashes of this worker's life: the supervisor's window holds them all (the test's clock stands still)
            let mut crashes = 0u32;
            proptest::prop_assert_eq!(seen(&w), model);
            for op in ops {
                let before = starts.load(Ordering::SeqCst);
                match op {
                    Op::Stop => {
                        w.stop();
                        model = if model == Seen::Dead { Seen::Dead } else { Seen::Stopped };
                    }
                    Op::Restart => {
                        drop(std::mem::replace(&mut w, make()));
                        proptest::prop_assert_eq!(
                            kills.load(Ordering::SeqCst),
                            starts.load(Ordering::SeqCst),
                            "a worker that is dropped has ended its process"
                        );
                        model = Seen::Idle;
                        crashes = 0;
                    }
                    request => {
                        let got = match request {
                            Op::Chunk => w.chunk(b, "a.x", false, "t", 100).map(drop),
                            Op::Find => w.find(b, "p", "t").map(drop),
                            Op::Folds => w.folds(b, "t").map(drop),
                            _ => w.scan(b, "t", 0).map(drop),
                        };
                        match model {
                            Seen::Dead | Seen::Stopped => {
                                proptest::prop_assert!(matches!(got, Err(WorkerError::Dead(_))), "{got:?}");
                                proptest::prop_assert_eq!(starts.load(Ordering::SeqCst), before, "a final worker starts nothing");
                            }
                            Seen::Live => proptest::prop_assert_eq!(got, Ok(())),
                            Seen::Idle => match model_queue.pop_front().unwrap_or(Mode::Good) {
                                Mode::Good => {
                                    proptest::prop_assert_eq!(got, Ok(()));
                                    model = Seen::Live;
                                }
                                Mode::Refuse => {
                                    proptest::prop_assert!(matches!(got, Err(WorkerError::Dead(_))), "{got:?}");
                                    model = Seen::Dead;
                                }
                                _ if crashes >= saman::supervise::INTENSITY => {
                                    proptest::prop_assert!(matches!(got, Err(WorkerError::Dead(_))), "{got:?}");
                                    model = Seen::Dead;
                                }
                                _ => {
                                    proptest::prop_assert!(matches!(got, Err(WorkerError::File(_))), "{got:?}");
                                    crashes += 1;
                                    model = Seen::Idle;
                                }
                            },
                        }
                    }
                }
                proptest::prop_assert_eq!(seen(&w), model, "after {:?}", op);
            }
            drop(w);
            proptest::prop_assert_eq!(
                kills.load(Ordering::SeqCst),
                starts.load(Ordering::SeqCst),
                "every process started is ended"
            );
            Ok(())
            })
            .expect("the test thread takes the token")?;
        }
    }
}
