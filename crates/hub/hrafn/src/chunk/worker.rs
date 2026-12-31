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

use super::{Chunk, Symbol, bounds, refs, refs::Ref, registry, ts};
use serde::{Deserialize, Serialize};
use sha2::Digest as _;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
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
    /// The cut helpers that a built-in pack asks for, of those that are code of the worker.
    #[serde(default)]
    pub helpers: Vec<skald::manifest::Helper>,
    /// A highlight query: with it the worker answers the colours of rows ([`colours`]), and nothing else of the above
    /// is used.
    #[serde(default)]
    pub colours: Option<String>,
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
            helpers: Vec::new(),
            colours: None,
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
        #[serde(default)]
        rewrite: Option<String>,
        text: String,
    },
    /// Whether the grammar reads TEXT in its time, and with SHAPE into a tree shaped like code (`chunk::bounds`): the
    /// hub parses a text of an action only after this answer.
    Probe { id: u64, text: String, shape: bool },
    /// The names inline values show at ROW (from 0) of TEXT.
    Scan { id: u64, text: String, row: usize },
    /// The fold ranges of TEXT.
    Folds { id: u64, text: String },
    /// The parameter or argument list of the name at byte AT of TEXT (`chunk::parts`).
    Part {
        id: u64,
        text: String,
        at: usize,
        want: super::parts::Want,
    },
}

impl Request {
    /// The file's text.
    fn text(&self) -> &str {
        match self {
            Request::Chunk { text, .. }
            | Request::Find { text, .. }
            | Request::Probe { text, .. }
            | Request::Scan { text, .. }
            | Request::Folds { text, .. }
            | Request::Part { text, .. } => text,
        }
    }

    fn id(&self) -> u64 {
        match self {
            Request::Chunk { id, .. }
            | Request::Find { id, .. }
            | Request::Probe { id, .. }
            | Request::Scan { id, .. }
            | Request::Folds { id, .. }
            | Request::Part { id, .. } => *id,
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
    Probed {
        id: u64,
    },
    Folded {
        id: u64,
        folds: Vec<super::folds::Fold>,
    },
    Listed {
        id: u64,
        looked: super::parts::Looked,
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
            | Reply::Probed { id }
            | Reply::Folded { id, .. }
            | Reply::Listed { id, .. }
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
    serve_with(b, lib, grammar, sha256, r, w, &|| Ok(()))
}

/// [`serve`], with BETWEEN called after the library's hash is checked and before it is loaded: the hub's binary confines
/// itself there, and a test replaces the file there (what was hashed must be what is loaded). When BETWEEN fails, the
/// library is not loaded and the worker ends with its reason.
pub fn serve_with(
    b: &saman::Blocking,
    lib: &Path,
    grammar: &str,
    sha256: &str,
    r: &mut impl Read,
    w: &mut impl Write,
    between: &dyn Fn() -> Result<(), String>,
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
    between: &dyn Fn() -> Result<(), String>,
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
    between()?;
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
    if let Some(query) = &init.colours {
        return colours::serve(&language, query, r, w);
    }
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
    let helpers = init.helpers.as_slice();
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
    let mut patterns: Compiled = Vec::new();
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
pub(crate) const MAX_PATTERN: usize = 4096;

/// Each compiled pattern with what was asked for: the pattern and its rewrite.
type Compiled = Vec<(
    (String, Option<String>),
    Result<crate::structural::Pattern, String>,
)>;

/// The reply to REQUEST.
#[allow(clippy::too_many_arguments)]
fn answer(
    request: Request,
    spec: &super::engine::Spec,
    language: &tree_sitter::Language,
    tags: Option<&tree_sitter::Query>,
    grammar: &crate::structural::Grammar,
    lists: &crate::inline_scan::Lists,
    patterns: &mut Compiled,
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
        Request::Find {
            id,
            pattern,
            rewrite,
            text,
        } => {
            if let Some(r) = too_big(id, &text) {
                return r;
            }
            if pattern.len() > MAX_PATTERN {
                return Reply::BadPattern {
                    id,
                    error: format!("a pattern of {} bytes, over {MAX_PATTERN}", pattern.len()),
                };
            }
            let asked = (pattern, rewrite);
            let at = match patterns.iter().position(|(p, _)| *p == asked) {
                Some(i) => i,
                None => {
                    let built = crate::structural::Pattern::in_grammar(
                        grammar.clone(),
                        &asked.0,
                        asked.1.as_deref(),
                    )
                    .map_err(|e| e.to_string());
                    if patterns.len() >= PATTERNS {
                        drop(patterns.remove(0));
                    }
                    patterns.push((asked, built));
                    patterns.len() - 1
                }
            };
            match &patterns[at].1 {
                Err(error) => Reply::BadPattern {
                    id,
                    error: error.clone(),
                },
                Ok(p) => match p.find_here(text.as_bytes()) {
                    Ok(matches) => Reply::Found { id, matches },
                    Err(skip) => Reply::Failed {
                        id,
                        error: skip.reason().into(),
                    },
                },
            }
        }
        Request::Probe { id, text, shape } => {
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
            let until = bounds::Until::start();
            let tree = if shape {
                bounds::parse(&mut parser, &text, until)
            } else {
                bounds::parse_deep(&mut parser, &text, until)
            };
            match tree {
                Ok(_) => Reply::Probed { id },
                Err(why) => Reply::Failed {
                    id,
                    error: why.to_string(),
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
        Request::Part { id, text, at, want } => {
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
                Some(tree) => Reply::Listed {
                    id,
                    looked: super::parts::of_tree(language, &tree, &text, at, want),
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
    /// With true the process stands still (no thread of it uses the processor) until it is called with false. A worker
    /// of a stranger's library (of colours, or of a fetched pack) stands still between two requests; for the others
    /// this does nothing.
    pub still: Still,
}

/// [`Started::still`].
pub type Still = Box<dyn FnMut(&saman::Blocking, bool) -> Result<(), String> + Send>;

/// Starts workers. The hub's implementation puts the process under Gleipnir; there is no default.
pub trait Launch: Send + Sync {
    fn start(&self, b: &saman::Blocking, spec: &WorkerSpec) -> Result<Started, String>;

    /// A worker of colours ([`colours`]): the hub's gives it less memory, keeps nothing of its stderr and can let it
    /// stand still.
    fn start_colours(&self, b: &saman::Blocking, spec: &WorkerSpec) -> Result<Started, String> {
        self.start(b, spec)
    }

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
    still: Still,
    /// Whether the process stands still now.
    stands: bool,
}

impl Live {
    /// The ends of a started worker, each with a thread of its own.
    fn over(started: Started) -> Result<Live, String> {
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
        .map_err(|e| e.to_string())?;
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
        .map_err(|e| e.to_string())?;
        Ok(Live {
            to_worker,
            written,
            replies: rx,
            kill: started.kill,
            stderr: started.stderr,
            still: started.still,
            stands: false,
        })
    }

    fn end(&mut self) {
        (self.kill)();
    }

    /// The one stop of a worker: STILL after an answer was read in full, not STILL before the next request is written.
    /// An end needs neither: its kill ends a stopped process too.
    fn stand(&mut self, b: &saman::Blocking, still: bool) -> Result<(), String> {
        if self.stands != still {
            (self.still)(b, still)?;
            self.stands = still;
        }
        Ok(())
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
        let live = Live::over(started).map_err(WorkerError::File)?;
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
        if let Err(e) = live.stand(b2, false) {
            return Err(self.fail_with(FailWhy::Input(e)));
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

    /// Lets the live process stand still until the next request.
    fn stand(&mut self, b: &saman::Blocking) {
        if let WorkerState::Live { live } = &mut self.state
            && let Err(e) = live.stand(b, true)
        {
            drop(self.fail_with(FailWhy::Input(e)));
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
        self.find_rewriting(b, pattern, None, text)
    }

    /// [`Worker::find`], each match with the expansion of the template REWRITE.
    pub(crate) fn find_rewriting(
        &mut self,
        b: &saman::Blocking,
        pattern: &str,
        rewrite: Option<&str>,
        text: &str,
    ) -> Result<Vec<crate::structural::Match>, WorkerError> {
        too_big(text)?;
        let r = self.call(b, |id| Request::Find {
            id,
            pattern: pattern.to_owned(),
            rewrite: rewrite.map(str::to_owned),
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

    /// Whether the grammar reads TEXT ([`Request::Probe`]).
    pub(crate) fn probe(
        &mut self,
        b: &saman::Blocking,
        text: &str,
        shape: bool,
    ) -> Result<(), WorkerError> {
        too_big(text)?;
        let r = self.call(b, |id| Request::Probe {
            id,
            text: text.to_owned(),
            shape,
        })?;
        match r {
            Reply::Probed { .. } => Ok(()),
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

    /// The list of the name at byte AT of TEXT ([`Request::Part`]); each of its ranges a range of TEXT.
    pub(crate) fn part(
        &mut self,
        b: &saman::Blocking,
        text: &str,
        at: usize,
        want: super::parts::Want,
    ) -> Result<super::parts::Looked, WorkerError> {
        too_big(text)?;
        let r = self.call(b, |id| Request::Part {
            id,
            text: text.to_owned(),
            at,
            want,
        })?;
        match r {
            Reply::Listed { looked, .. } => {
                let fits = |(from, to): (usize, usize)| {
                    from <= to && text.is_char_boundary(from) && text.is_char_boundary(to)
                };
                if looked.part.as_ref().is_some_and(|p| {
                    !fits((p.start, p.end))
                        || p.items
                            .iter()
                            .any(|&(a, z)| !fits((a, z)) || a < p.start || z > p.end)
                }) {
                    return Err(self.fail_with(FailWhy::Refused("a list outside the text".into())));
                }
                Ok(looked)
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
    /// The [`AtWork`] that live: with one, the worker does not stand still after a request.
    holds: AtomicUsize,
}

/// While this lives, the fetched packs' workers of a set run on between two requests: more requests come (a pass, a
/// search). When the last one of a pack drops, its worker stands still again, on a thread of its own.
pub struct AtWork(Vec<Arc<FetchedPack>>);

impl AtWork {
    pub(super) fn on(packs: &[Arc<FetchedPack>]) -> AtWork {
        for p in packs {
            p.holds.fetch_add(1, Ordering::SeqCst);
        }
        AtWork(packs.to_vec())
    }
}

impl Drop for AtWork {
    fn drop(&mut self) {
        let mut done = std::mem::take(&mut self.0);
        done.retain(|p| p.holds.fetch_sub(1, Ordering::SeqCst) == 1);
        if done.is_empty() {
            return;
        }
        // a turn that does nothing ends as each turn does, with the stop
        let stop = move |b: &saman::Blocking| {
            for p in done {
                annall::done(p.in_turn(b, |_| Ok(())), "a parse worker's stop");
            }
        };
        if let Err(e) = saman::spawn_thread("hrafn-parse-still", stop) {
            tracing::warn!("the parse workers run on until their next request: {e}");
        }
    }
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
            holds: AtomicUsize::new(0),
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
        // the answer is read in full
        if self.holds.load(Ordering::SeqCst) == 0 {
            worker.stand(b);
        }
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

    /// [`Worker::find_rewriting`] on the pack's worker.
    pub(crate) fn find_rewriting(
        &self,
        b: &saman::Blocking,
        pattern: &str,
        rewrite: Option<&str>,
        text: &str,
    ) -> Result<Vec<crate::structural::Match>, WorkerError> {
        self.in_turn(b, |w| w.find_rewriting(b, pattern, rewrite, text))
    }

    /// [`Worker::probe`] on the pack's worker.
    pub(crate) fn probe(
        &self,
        b: &saman::Blocking,
        text: &str,
        shape: bool,
    ) -> Result<(), WorkerError> {
        self.in_turn(b, |w| w.probe(b, text, shape))
    }

    /// The fold ranges of TEXT by the pack's worker.
    pub fn folds(
        &self,
        b: &saman::Blocking,
        text: &str,
    ) -> Result<Vec<super::folds::Fold>, WorkerError> {
        self.in_turn(b, |w| w.folds(b, text))
    }

    /// The list of the name at byte AT of TEXT, by the pack's worker.
    pub(crate) fn part(
        &self,
        b: &saman::Blocking,
        text: &str,
        at: usize,
        want: super::parts::Want,
    ) -> Result<super::parts::Looked, WorkerError> {
        self.in_turn(b, |w| w.part(b, text, at, want))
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
mod tests;

pub mod colours;
