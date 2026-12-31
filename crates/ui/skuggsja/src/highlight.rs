//! Highlighting: a tree-sitter parse on the pool, the captures of the pack's `highlights.scm` mapped to the theme's syntax
//! tokens. A layout asks the tree for the spans of its visible chars.
//!
//! A file cannot hold the editor. A parse that runs past its time ([`parse_time`]) is stopped by a thread that watches
//! it, and that file shows no colour. The queries of one frame do at most [`FRAME_WORK_MOST`] of work: the rows past
//! that come in the next frames, and the answers given are kept until the tree or the text changes, so that each frame
//! gets further. None of this contains a fault in a grammar's own code, which ends the editor.
//!
//! The first paint never waits: [`Highlighter::start`] only starts the parse on the pool, and until the first tree is
//! installed the spans are empty (plain text). A parse is tagged with the buffer's `local_version` and is installed only
//! when the document has not moved; a parse of an older version is dropped. While the text after an edit is parsed, the
//! tree before it gives the spans, moved through the edits. After the first parse each
//! parse reuses the tree before it (one `InputEdit` found from the old and the new bytes), so a reload costs the changed
//! part.
//!
//! Markdown has a second layer: after the block tree, one tree of the inline grammar over each paragraph and table cell,
//! whose spans paint over the block spans. A text above [`CARRIED`] bytes has the block colours only, and so has a
//! paragraph above the `part_bytes_most` of the second grammar.
//!
//! A parse that nobody waits for ends: dropping the [`Pending`] that would take its result (a newer version, a text read
//! again, the document closed) cancels it.
//!
//! Spans are tokens, not colours: another theme gives the same spans other colours, with no new parse.
//!
//! A CSV or TSV text has no grammar and no parse: its columns are read from the text as it is when a part is asked for.

use crate::columns;
use crate::layout::Highlights;
use mot::Token;
use skald::builtin::Languages;
use skald::registry::{Grammars, Loaded};
use std::cell::{Cell, RefCell};
use std::collections::{BTreeSet, HashMap};
use std::fmt;
use std::ops::{ControlFlow, Range};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::Duration;
use tokio::sync::oneshot;
use tree_sitter::{
    InputEdit, ParseOptions, ParseState, Parser, Point, Query, QueryCursor, QueryCursorOptions,
    QueryCursorState, StreamingIterator, Tree,
};
use vefr::{Buffer, Moved, Rope};

/// Why a document shows no colour.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HighlightOff {
    /// The file is bigger than the setting `view.highlight-above`.
    AboveLimit { size: u64, limit: u64 },
    /// The language has no grammar loaded (not built, or removed).
    NoGrammar { language: String },
    /// The language's pack was fetched by the user and has no `highlights.scm` the editor knows.
    FetchedPack { language: String },
    /// The parse of this text ran past its time.
    TooCostly { language: String },
    /// The language is not from our list: its parser and its queries never run in this program.
    Foreign { language: String },
}

impl fmt::Display for HighlightOff {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            HighlightOff::AboveLimit { size, limit } => write!(
                f,
                "The file has {size} bytes, more than the {limit} bytes of the setting view.highlight-above, so it shows no colour."
            ),
            HighlightOff::NoGrammar { language } => write!(
                f,
                "No grammar for {language} is installed, so the file shows no colour."
            ),
            HighlightOff::FetchedPack { language } => write!(
                f,
                "The pack of {language} has no highlights the editor knows, so the file shows no colour."
            ),
            HighlightOff::TooCostly { language } => write!(
                f,
                "The {language} grammar takes too long to read this text, so the file shows no colour. You can still change it."
            ),
            HighlightOff::Foreign { language } => write!(
                f,
                "The parser of {language} is not from our list and is not run, so the file shows no colour."
            ),
        }
    }
}

impl HighlightOff {
    /// Why a file of SIZE bytes shows no colour under LIMIT (the setting `view.highlight-above`), when it does not.
    pub fn above_limit(size: u64, limit: u64) -> Option<HighlightOff> {
        (size > limit).then_some(HighlightOff::AboveLimit { size, limit })
    }
}

/// The reasons already told in this session: each is told once.
#[derive(Default)]
pub struct Told(BTreeSet<String>);

impl Told {
    /// Whether the user should be told WHY now (the first time for this reason: the size limit once, a language once).
    pub fn say(&mut self, why: &HighlightOff) -> bool {
        let key = match why {
            HighlightOff::AboveLimit { .. } => "above-limit".to_string(),
            HighlightOff::NoGrammar { language } => format!("no-grammar:{language}"),
            HighlightOff::FetchedPack { language } => format!("fetched-pack:{language}"),
            HighlightOff::TooCostly { language } => format!("too-costly:{language}"),
            HighlightOff::Foreign { language } => format!("foreign:{language}"),
        };
        self.0.insert(key)
    }
}

/// What the parses have done.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HlStats {
    /// Parses installed.
    pub parses: u64,
    /// Of those, parses that reused the tree of the version before.
    pub incremental: u64,
    /// Parses dropped because the document moved on.
    pub dropped: u64,
}

/// A pack's query, compiled, with the theme token of each of its captures.
struct Layer {
    query: Query,
    tokens: Vec<Option<Token>>,
}

/// The queries of a language: of its grammar, and of its second grammar when it has one.
struct Compiled {
    block: Layer,
    inline: Option<Layer>,
}

/// The second grammar of a language, with its query: parsed over the nodes of the first one's tree.
#[derive(Clone)]
struct Inline {
    grammar: Arc<Loaded>,
    source: Arc<str>,
    /// The longest paragraph or table cell that it reads, in bytes: the `part_bytes_most` of the grammar's row in the
    /// pack. A longer one has the colours of the first grammar only.
    most: usize,
}

/// The installed tree, with the text it was parsed from (a clone of the rope: shared, not copied).
struct Live {
    tree: Tree,
    /// The second layer's trees, in the order of the text; they do not overlap.
    inline: Vec<Tree>,
    rope: Rope,
    /// The version of the text that the tree stands on.
    version: u64,
    /// Whether that text was parsed: not for a tree that was moved onto a text read again, whose colours show until the
    /// parse of that text ends.
    parsed: bool,
    /// The parts of the tree that the query is not asked about ([`heavy`]), in bytes.
    heavy: Vec<Range<usize>>,
    /// The parts where a query went past [`QUERY_WORK_MOST`]: not asked again for this tree.
    stopped: RefCell<Vec<Range<usize>>>,
}

/// A text of at most this many bytes keeps its colours while it is parsed again (moving the tree reads both texts), and
/// has the second layer of Markdown.
const CARRIED: usize = 4 << 20;

/// The work one query may do before it is stopped, in the runtime's own count: one unit is 1000 steps of the query over
/// the tree. It bounds the colours of any tree, in any language, by work and not by a clock.
pub const QUERY_WORK_MOST: u64 = 1000;

/// The work one query of a short range may do: a query of CHARS chars may do this and a unit for each 100 of them, at
/// most [`QUERY_WORK_MOST`]. A row of a person's file takes under 10 units; a hostile row took 800 (0.3 s).
const QUERY_ROW_WORK: u64 = 100;

/// The work of the queries of one frame, after which a row waits for the next one. One more query can pass it.
const FRAME_WORK_MOST: u64 = 200;

/// The answers kept for one tree and text.
const KEPT_MOST: usize = 4096;

/// The spans of a range of chars.
type Spans = Vec<(Range<usize>, Token)>;

/// The time the parse of a text of BYTES may take: 5 s, and 4 s for each MiB. A file of a person's takes a tenth of it
/// on a free machine, and a busy one is several times slower.
pub fn parse_time(bytes: usize) -> Duration {
    Duration::from_secs(5) + Duration::from_micros(bytes as u64 * 4)
}

/// Why a parse gave no tree.
enum NoTree {
    /// It ran past [`parse_time`].
    Slow,
    Broken(String),
}

impl From<String> for NoTree {
    fn from(why: String) -> NoTree {
        NoTree::Broken(why)
    }
}

/// A node with a longer run of children that have no name is in a [`heavy`] part: each step of the query over such a
/// child looks at all the siblings after it up to one with a name, so the cost grows with the square of the run.
const RUN_MOST: usize = 1000;

/// What a parse on the pool hands back.
struct Done {
    tree: Tree,
    inline: Vec<Tree>,
    heavy: Vec<Range<usize>>,
    rope: Rope,
    version: u64,
    incremental: bool,
    compiled: Arc<Compiled>,
}

/// The parse that runs now. Dropping it cancels the parse and its task.
struct Pending {
    version: u64,
    rx: oneshot::Receiver<Result<Done, NoTree>>,
    stop: saman::Cancel,
    _task: saman::Task<()>,
}

impl Drop for Pending {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

/// What a finished parse calls, from the pool: the owner's wake, so that a frame is drawn with the colours.
pub type Wake = Arc<dyn Fn() + Send + Sync>;

/// The colours of a row of LEN chars from SPANS (chars of the row, in the order they paint, so a later one is over an
/// earlier one): the pieces of the row in order, each with its token (none: the text's own colour). The pieces cover the
/// row with no gap.
pub fn segments(spans: &[(Range<usize>, Token)], len: usize) -> Vec<(Range<usize>, Option<Token>)> {
    let mut paint: Vec<Option<Token>> = vec![None; len];
    for (r, t) in spans {
        for p in paint.iter_mut().take(r.end.min(len)).skip(r.start) {
            *p = Some(*t);
        }
    }
    let mut out: Vec<(Range<usize>, Option<Token>)> = Vec::new();
    for (i, t) in paint.into_iter().enumerate() {
        match out.last_mut() {
            Some((r, last)) if *last == t => r.end = i + 1,
            _ => out.push((i..i + 1, t)),
        }
    }
    out
}

/// The highlighting of one document.
pub struct Highlighter {
    language: String,
    grammar: Option<Arc<Loaded>>,
    /// The snapshot that this colours under: its texts and its parser go together.
    languages: Arc<Languages>,
    source: Arc<str>,
    inline: Option<Inline>,
    pool: saman::Handle,
    limit: u64,
    compiled: Option<Arc<Compiled>>,
    live: Option<Live>,
    pending: Option<Pending>,
    /// The buffer version the last `sync` saw.
    seen: u64,
    /// The edits from the text that `live` is of to the version `seen`; none when the text does not remember them all, and
    /// then nothing is coloured.
    since: Option<Vec<Moved>>,
    /// The query did not compile or the parser failed: nothing more is started.
    broken: bool,
    stats: HlStats,
    /// The work of all the queries so far, in the units of [`QUERY_WORK_MOST`].
    work: Cell<u64>,
    off: Option<HighlightOff>,
    wake: Option<Wake>,
    guard: Option<Guard>,
    /// The work of the queries since the last [`Highlighter::sync`].
    frame: Cell<u64>,
    /// A row of this frame waits for the next one.
    owed: Cell<bool>,
    /// The spans given for a range of chars, of the installed tree and the text of `seen`.
    kept: RefCell<HashMap<(usize, usize), Spans>>,
    /// A text that is coloured by its columns: how they are read, and the text of `seen`.
    table: Option<(columns::Dialect, Rope)>,
}

/// What its owner wants to have dropped when the first parse of a text ended, or was refused: a parse that ends the process
/// never drops it.
pub type Guard = Box<dyn std::any::Any + Send>;

impl Highlighter {
    /// Starts the first parse of BUF as LANGUAGE on POOL, at once and without waiting for it. A file above LIMIT bytes
    /// or a language without a grammar is plain text, with a reason.
    pub fn start(
        buf: &Buffer,
        language: &str,
        grammars: &Grammars,
        pool: &saman::Handle,
        limit: u64,
    ) -> Highlighter {
        Highlighter::start_waking(buf, language, grammars, pool, limit, None)
    }

    /// [`Highlighter::start`] with WAKE: each parse that ends calls it.
    pub fn start_waking(
        buf: &Buffer,
        language: &str,
        grammars: &Grammars,
        pool: &saman::Handle,
        limit: u64,
        wake: Option<Wake>,
    ) -> Highlighter {
        let languages = skald::builtin::opened();
        Highlighter::start_guarded(buf, language, grammars, &languages, pool, limit, wake, None)
    }

    /// [`Highlighter::start_waking`] under the snapshot LANGUAGES: the job of the first parse has GUARD, and drops it when
    /// it ends. With no parse it is dropped here.
    #[allow(clippy::too_many_arguments)]
    pub fn start_guarded(
        buf: &Buffer,
        language: &str,
        grammars: &Grammars,
        languages: &Arc<Languages>,
        pool: &saman::Handle,
        limit: u64,
        wake: Option<Wake>,
        guard: Option<Guard>,
    ) -> Highlighter {
        let mut h = Highlighter {
            language: language.to_string(),
            grammar: None,
            languages: languages.clone(),
            source: Arc::from(""),
            inline: None,
            pool: pool.clone(),
            limit,
            compiled: None,
            live: None,
            pending: None,
            seen: buf.local_version(),
            since: None,
            broken: false,
            stats: HlStats::default(),
            work: Cell::new(0),
            off: None,
            wake,
            guard: None,
            frame: Cell::new(0),
            owed: Cell::new(false),
            kept: RefCell::default(),
            table: None,
        };
        if let Some(dialect) = columns::dialect(language) {
            h.table = Some((dialect, buf.rope().clone()));
            h.sync(buf);
            return h;
        }
        // before any library or query of it is touched: a foreign language can name a grammar of ours
        if languages.get(language).is_some() && !languages.runs_here(language) {
            h.off = Some(HighlightOff::Foreign {
                language: language.to_string(),
            });
            return h;
        }
        let Ok(grammar) = grammars.get(grammar_of(languages, language)) else {
            h.off = Some(HighlightOff::NoGrammar {
                language: language.to_string(),
            });
            return h;
        };
        let Some(source) = query_of(languages, language) else {
            h.off = Some(HighlightOff::FetchedPack {
                language: language.to_string(),
            });
            return h;
        };
        h.grammar = Some(grammar);
        h.source = Arc::from(source);
        h.inline = inline_of(languages, language).and_then(|(name, source)| {
            let grammar = grammars.get(name).ok()?;
            let most = part_bytes_most(languages, language, name);
            Some(Inline {
                grammar,
                source: Arc::from(source),
                most,
            })
        });
        h.guard = guard;
        h.sync(buf);
        // a text that is too large has no parse
        h.guard = None;
        h
    }

    /// Whether LANGUAGES colours this language as the snapshot of this does: the same queries for the same grammars,
    /// and as much ours as before.
    pub fn same_texts(&self, languages: &Languages) -> bool {
        if self.table.is_some() {
            return true;
        }
        let of = |l: &Languages| {
            let language = self.language.as_str();
            let inline = inline_of(l, language).map(|(name, source)| {
                let most = part_bytes_most(l, language, name);
                (name.to_owned(), source.to_owned(), most)
            });
            (
                l.get(language).is_some(),
                l.runs_here(language),
                grammar_of(l, language).to_owned(),
                query_of(l, language).map(str::to_owned),
                inline,
            )
        };
        of(&self.languages) == of(languages)
    }

    /// Whether GRAMMARS has for this language the same libraries that this colours with, and none where it has none:
    /// then the colours stay as they are under GRAMMARS.
    pub fn same_grammars(&self, grammars: &Grammars) -> bool {
        if self.table.is_some() {
            return true;
        }
        let hash = |g: &Arc<Loaded>| g.sha256().to_owned();
        let second = inline_of(&self.languages, &self.language)
            .and_then(|(name, _)| grammars.get(name).ok());
        // a language with no colours under its snapshot: a library that came does not change that
        if matches!(self.off, Some(HighlightOff::Foreign { .. })) {
            return true;
        }
        self.grammar.as_ref().map(hash)
            == grammars
                .get(grammar_of(&self.languages, &self.language))
                .ok()
                .as_ref()
                .map(hash)
            && self.inline.as_ref().map(|i| hash(&i.grammar)) == second.as_ref().map(hash)
    }

    /// On the UI thread, after the document changed: installs a finished parse that is of BUF's version, drops one that is
    /// not, and starts the parse of BUF's version.
    pub fn sync(&mut self, buf: &Buffer) {
        self.frame.set(0);
        self.owed.set(false);
        if self.seen != buf.local_version() {
            self.kept.get_mut().clear();
        }
        self.seen = buf.local_version();
        self.since = self
            .live
            .as_ref()
            .and_then(|l| buf.edits_since(l.version).ok());
        if let Some((_, rope)) = &mut self.table {
            *rope = buf.rope().clone();
            self.off = HighlightOff::above_limit(buf.len_bytes() as u64, self.limit);
            return;
        }
        if self.grammar.is_none() || self.broken {
            return;
        }
        let size = buf.len_bytes() as u64;
        if let Some(off) = HighlightOff::above_limit(size, self.limit) {
            self.off = Some(off);
            self.live = None;
            if self.pending.take().is_some() {
                self.stats.dropped += 1;
            }
            return;
        }
        if matches!(self.off, Some(HighlightOff::AboveLimit { .. })) {
            self.off = None;
        }
        if let Some(p) = self.pending.as_mut() {
            match p.rx.try_recv() {
                Ok(Ok(done)) => {
                    self.pending = None;
                    if done.version == self.seen {
                        self.install(done);
                        return;
                    }
                    self.stats.dropped += 1;
                }
                Ok(Err(why)) => {
                    self.pending = None;
                    self.broken = true;
                    match why {
                        NoTree::Slow => {
                            let off = HighlightOff::TooCostly {
                                language: self.language.clone(),
                            };
                            tracing::warn!("{off}");
                            self.off = Some(off);
                            self.live = None;
                            self.kept.get_mut().clear();
                        }
                        NoTree::Broken(why) => {
                            tracing::warn!(language = %self.language, "highlighting stops: {why}");
                        }
                    }
                    return;
                }
                Err(oneshot::error::TryRecvError::Empty) => {
                    if p.version == self.seen {
                        return;
                    }
                    self.pending = None;
                    self.stats.dropped += 1;
                }
                Err(oneshot::error::TryRecvError::Closed) => {
                    self.pending = None;
                    tracing::warn!(language = %self.language, "highlighting stops: the parse task ended");
                    self.broken = true;
                    return;
                }
            }
        }
        if self.ready(buf) {
            return;
        }
        self.launch(buf);
    }

    fn install(&mut self, done: Done) {
        self.stats.parses += 1;
        if done.incremental {
            self.stats.incremental += 1;
        }
        self.compiled = Some(done.compiled);
        self.kept.get_mut().clear();
        self.live = Some(Live {
            tree: done.tree,
            inline: done.inline,
            heavy: done.heavy,
            stopped: RefCell::default(),
            rope: done.rope,
            version: done.version,
            parsed: true,
        });
        self.since = Some(Vec::new());
    }

    /// The text was read again: it is BUF now, and its versions start again. The tree of the text before is moved onto
    /// it, so that what did not change keeps its colour while BUF is parsed.
    pub fn replaced(&mut self, buf: &Buffer) {
        self.pending = None;
        self.broken = false;
        self.kept.get_mut().clear();
        if matches!(self.off, Some(HighlightOff::TooCostly { .. })) {
            self.off = None;
        }
        self.live = self.live.take().and_then(|mut live| {
            // the heavy parts stand on the text before: such a tree is not moved
            if live.rope.len() > CARRIED || buf.len_bytes() > CARRIED || !live.heavy.is_empty() {
                return None;
            }
            live.stopped.get_mut().clear();
            // a mapped text that was written in place cannot be read: its tree goes
            let before = live.rope.to_vec().ok()?;
            let after = buf.rope().to_vec().ok()?;
            let edit = input_edit(&before, &after);
            live.tree.edit(&edit);
            for tree in &mut live.inline {
                tree.edit(&edit);
            }
            live.rope = buf.rope().clone();
            live.version = buf.local_version();
            live.parsed = false;
            Some(live)
        });
        self.sync(buf);
    }

    /// Starts the parse of BUF's version on the pool.
    fn launch(&mut self, buf: &Buffer) {
        let Some(grammar) = self.grammar.clone() else {
            return;
        };
        let (tx, rx) = oneshot::channel();
        let version = buf.local_version();
        let rope = buf.rope().clone();
        let old = self.live.as_ref().map(|l| (l.tree.clone(), l.rope.clone()));
        let (compiled, source) = (self.compiled.clone(), self.source.clone());
        let inline = self.inline.clone();
        let wake = self.wake.clone();
        let stop = saman::Cancel::new();
        let stopped = stop.clone();
        let guard = self.guard.take();
        let task = self.pool.spawn("highlight:parse", async move {
            // the parse runs on the pool's own worker, in one poll: the parser asks STOPPED between its steps
            let text = (rope, version);
            let late = Arc::new(AtomicBool::new(false));
            // the parse holds this thread until it ends: another one watches its time, and ends with it
            let (running, ended) = mpsc::channel::<()>();
            let (mark, halt) = (late.clone(), stopped.clone());
            let limit = parse_time(text.0.len());
            let watch = saman::spawn_thread("highlight-limit", move |b| {
                if let Err(mpsc::RecvTimeoutError::Timeout) = saman::recv_within(b, &ended, limit) {
                    mark.store(true, Ordering::Relaxed);
                    halt.cancel();
                }
            });
            if let Err(e) = watch {
                tracing::warn!("a parse runs with no limit of time: {e}");
            }
            let result = parse_job(&grammar, inline, compiled, &source, old, text, &stopped)
                .map_err(|e| match late.load(Ordering::Relaxed) {
                    true => NoTree::Slow,
                    false => e,
                });
            drop(running);
            drop(guard);
            saman::delivered(tx.send(result), "the highlight parse");
            if let Some(wake) = wake {
                wake();
            }
        });
        self.pending = Some(Pending {
            version,
            rx,
            stop,
            _task: task,
        });
    }

    /// Whether the installed tree is of BUF's version.
    pub fn ready(&self, buf: &Buffer) -> bool {
        self.table.is_some()
            || self
                .live
                .as_ref()
                .is_some_and(|l| l.parsed && l.version == buf.local_version())
    }

    /// Whether a parse runs, or its tree waits for the next [`Highlighter::sync`].
    pub fn waits(&self) -> bool {
        self.pending.is_some() || self.owed.get()
    }

    pub fn off(&self) -> Option<&HighlightOff> {
        self.off.as_ref()
    }

    pub fn stats(&self) -> HlStats {
        self.stats
    }

    /// The work that the queries of the colours have done, in the units of [`QUERY_WORK_MOST`].
    pub fn query_work(&self) -> u64 {
        self.work.get()
    }
}

/// The parse of ROPE (the text of VERSION): the query compiled first where it is not yet, the old tree reused when there
/// is one. It ends with an error when STOP is cancelled; then nobody reads the result.
fn parse_job(
    grammar: &Loaded,
    second: Option<Inline>,
    compiled: Option<Arc<Compiled>>,
    source: &str,
    old: Option<(Tree, Rope)>,
    (rope, version): (Rope, u64),
    stop: &saman::Cancel,
) -> Result<Done, NoTree> {
    let bytes = rope.to_vec().map_err(|e| e.to_string())?;
    let mut parser = Parser::new();
    parser
        .set_language(grammar.language())
        .map_err(|e| format!("The grammar does not load: {e}"))?;
    let (old_tree, incremental) = match old {
        Some((mut tree, old_rope)) => {
            let before = old_rope.to_vec().map_err(|e| e.to_string())?;
            tree.edit(&input_edit(&before, &bytes));
            (Some(tree), true)
        }
        None => (None, false),
    };
    let tree = parse_until(&mut parser, &bytes, old_tree.as_ref(), stop)
        .ok_or_else(|| "The parser gave no tree.".to_string())?;
    let inline = match &second {
        Some(s) if bytes.len() <= CARRIED => inline_trees(&tree, &bytes, s, stop)?,
        _ => Vec::new(),
    };
    let compiled = match compiled {
        Some(c) => c,
        None => Arc::new(Compiled {
            block: Layer::of(grammar, source)?,
            inline: match &second {
                Some(s) => Some(Layer::of(&s.grammar, &s.source)?),
                None => None,
            },
        }),
    };
    Ok(Done {
        heavy: heavy(&tree),
        tree,
        inline,
        rope,
        version,
        incremental,
        compiled,
    })
}

impl Layer {
    fn of(grammar: &Loaded, source: &str) -> Result<Layer, String> {
        let query = Query::new(grammar.language(), source)
            .map_err(|e| format!("The pack's highlights do not compile: {e}"))?;
        let tokens = query.capture_names().iter().map(|n| token_for(n)).collect();
        Ok(Layer { query, tokens })
    }

    /// Adds the spans of NODE within BYTES of ROPE to OUT, as chars of the text now (BEFORE maps them), clipped to CHARS.
    /// Adds the work of the query to WORK; false when the query was stopped at [`QUERY_WORK_MOST`], and then OUT has a
    /// part of the spans only.
    #[must_use]
    fn paint(
        &self,
        node: tree_sitter::Node<'_>,
        rope: &Rope,
        (bytes, chars): (&Range<usize>, &Range<usize>),
        before: &Before,
        (work, most): (&Cell<u64>, u64),
        out: &mut Vec<(Range<usize>, Token)>,
    ) -> bool {
        let mut cursor = QueryCursor::new();
        cursor.set_byte_range(bytes.clone());
        let text = |node: tree_sitter::Node<'_>| {
            std::iter::once(rope.bytes_in(node.byte_range()).unwrap_or_default())
        };
        let mut done = 0;
        let mut ask = |_: &QueryCursorState| {
            done += 1;
            work.set(work.get() + 1);
            if done < most {
                ControlFlow::Continue(())
            } else {
                ControlFlow::Break(())
            }
        };
        let mut caps = cursor.captures_with_options(
            &self.query,
            node,
            text,
            QueryCursorOptions::new().progress_callback(&mut ask),
        );
        while let Some((m, i)) = caps.next() {
            let c = m.captures()[*i];
            let Some(Some(tok)) = self.tokens.get(c.index as usize) else {
                continue;
            };
            let r = c.node.byte_range();
            let (s, e) = (r.start.max(bytes.start), r.end.min(bytes.end));
            if s < e {
                let now = before.now(rope.char_of_offset(s)..rope.char_of_offset(e));
                let (s, e) = (now.start.max(chars.start), now.end.min(chars.end));
                if s < e {
                    out.push((s..e, *tok));
                }
            }
        }
        drop(caps);
        done < most
    }
}

/// The addresses `http://…` and `https://…` that stand as they are in the part PART of a text: the Markdown grammar
/// has no node for them, only for one between `<` and `>` and for the target of a link.
fn bare_links(
    part: Range<usize>,
    rope: &Rope,
    (bytes, chars): (&Range<usize>, &Range<usize>),
    before: &Before,
    out: &mut Vec<(Range<usize>, Token)>,
) {
    let (from, to) = (part.start.max(bytes.start), part.end.min(bytes.end));
    if from >= to {
        return;
    }
    let text = rope.bytes_in(from..to).unwrap_or_default();
    let mut at = 0;
    while let Some(found) = text[at..].windows(4).position(|w| w == b"http") {
        let start = at + found;
        at = start + 4;
        let rest = &text[at..];
        let scheme = if rest.starts_with(b"s://") {
            4
        } else if rest.starts_with(b"://") {
            3
        } else {
            continue;
        };
        // inside a code span it is code
        if start > 0 && text[start - 1] == b'`' {
            continue;
        }
        let stop = |c: &u8| *c <= b' ' || matches!(c, b'<' | b'>' | b'"' | b'`');
        let mut end = at + scheme;
        end += text[end..]
            .iter()
            .position(stop)
            .unwrap_or(text.len() - end);
        while end > at + scheme && b".,;:!?)]}'".contains(&text[end - 1]) {
            end -= 1;
        }
        if end == at + scheme {
            continue;
        }
        let now = before.now(rope.char_of_offset(from + start)..rope.char_of_offset(from + end));
        let (s, e) = (now.start.max(chars.start), now.end.min(chars.end));
        if s < e {
            out.push((s..e, Token::Const));
        }
        at = end;
    }
}

/// The byte ranges of the parts of TREE where a node has a run of more than [`RUN_MOST`] children with no name. Only an
/// error has such a run: a list of a grammar is a balanced tree, and its items have names. So the walk enters only what
/// has an error, and it calls itself nowhere.
fn heavy(tree: &Tree) -> Vec<Range<usize>> {
    let mut out = Vec::new();
    let mut left = vec![tree.root_node()];
    let mut cursor = tree.walk();
    while let Some(node) = left.pop() {
        if !node.has_error() {
            continue;
        }
        let (mut run, mut most, kept) = (0, 0, left.len());
        for child in node.children(&mut cursor) {
            run = if child.is_named() { 0 } else { run + 1 };
            most = run.max(most);
            left.push(child);
        }
        if most > RUN_MOST {
            left.truncate(kept);
            out.push(node.byte_range());
        }
    }
    out
}

/// The ranges of NODE that the second grammar reads: the node less its named children (the marks that continue a block
/// quote or a list), as the grammar's own binding cuts them.
fn cut(node: tree_sitter::Node<'_>) -> Vec<tree_sitter::Range> {
    let mut out = Vec::new();
    let (mut at, mut point) = (node.start_byte(), node.start_position());
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        if child.start_byte() > at {
            out.push(tree_sitter::Range {
                start_byte: at,
                end_byte: child.start_byte(),
                start_point: point,
                end_point: child.start_position(),
            });
        }
        (at, point) = (child.end_byte(), child.end_position());
    }
    if node.end_byte() > at {
        out.push(tree_sitter::Range {
            start_byte: at,
            end_byte: node.end_byte(),
            start_point: point,
            end_point: node.end_position(),
        });
    }
    out
}

/// The tree of BYTES, or none when STOP is cancelled: the parser asks between its steps.
fn parse_until(
    parser: &mut Parser,
    bytes: &[u8],
    old: Option<&Tree>,
    stop: &saman::Cancel,
) -> Option<Tree> {
    if stop.is_cancelled() {
        return None;
    }
    let mut ask = |_: &ParseState| {
        if stop.is_cancelled() {
            ControlFlow::Break(())
        } else {
            ControlFlow::Continue(())
        }
    };
    parser.parse_with_options(
        &mut |at, _| bytes.get(at..).unwrap_or_default(),
        old,
        Some(ParseOptions::new().progress_callback(&mut ask)),
    )
}

/// One tree of SECOND's grammar for each `inline` and `pipe_table_cell` node of BLOCK of at most its bound, in the
/// order of the text. One per node, so that a mark left open in one paragraph does not reach the next. The walk calls
/// itself nowhere: a text may nest deeply.
fn inline_trees(
    block: &Tree,
    bytes: &[u8],
    second: &Inline,
    stop: &saman::Cancel,
) -> Result<Vec<Tree>, String> {
    let mut parser = Parser::new();
    parser
        .set_language(second.grammar.language())
        .map_err(|e| format!("The grammar does not load: {e}"))?;
    let mut out = Vec::new();
    let mut cursor = block.walk();
    loop {
        let node = cursor.node();
        if matches!(node.kind(), "inline" | "pipe_table_cell") {
            let ranges = cut(node);
            // no range at all would mean the whole text to the parser
            if !ranges.is_empty() && node.byte_range().len() <= second.most {
                parser
                    .set_included_ranges(&ranges)
                    .map_err(|e| format!("The ranges of a paragraph are wrong: {e}"))?;
                // a short paragraph ends before the parser asks: this also asks between them
                let tree = parse_until(&mut parser, bytes, None, stop)
                    .ok_or_else(|| "The parser gave no tree.".to_string())?;
                out.push(tree);
            }
        } else if cursor.goto_first_child() {
            continue;
        }
        while !cursor.goto_next_sibling() {
            if !cursor.goto_parent() {
                return Ok(out);
            }
        }
    }
}

/// The one edit that turns BEFORE into AFTER: the bytes between their common start and their common end.
fn input_edit(before: &[u8], after: &[u8]) -> InputEdit {
    let most = before.len().min(after.len());
    let start = before.iter().zip(after).take_while(|(a, b)| a == b).count();
    let end = before[start..]
        .iter()
        .rev()
        .zip(after[start..].iter().rev())
        .take(most - start)
        .take_while(|(a, b)| a == b)
        .count();
    let (old_end, new_end) = (before.len() - end, after.len() - end);
    InputEdit {
        start_byte: start,
        old_end_byte: old_end,
        new_end_byte: new_end,
        start_position: point(before, start),
        old_end_position: point(before, old_end),
        new_end_position: point(after, new_end),
    }
}

/// The row and column (in bytes) of byte AT of BYTES.
fn point(bytes: &[u8], at: usize) -> Point {
    let head = &bytes[..at];
    let row = head.iter().filter(|&&b| b == b'\n').count();
    let column = head.iter().rev().take_while(|&&b| b != b'\n').count();
    Point { row, column }
}

/// A part of the text now, as it was in the text before some edits.
struct Before {
    /// Where the part was, with all that was deleted in it.
    chars: Range<usize>,
    /// How far the edits left of the part moved it, before the first one of `edits`.
    shift: isize,
    /// The edits inside the part, oldest first, each with how far the ones after it and left of the part moved it.
    edits: Vec<(Moved, isize)>,
}

impl Before {
    /// Where CHARS of the text now were before EDITS (oldest first).
    fn of(chars: Range<usize>, edits: &[Moved]) -> Before {
        let (mut a, mut b, mut shift) = (chars.start, chars.end, 0);
        let mut inside = Vec::new();
        for m in edits.iter().rev() {
            let end = m.at + m.ins;
            if end <= a {
                a = a - m.ins + m.del;
                b = b - m.ins + m.del;
                shift += m.ins as isize - m.del as isize;
            } else if m.at < b {
                a = a.min(m.at);
                b = b.max(end) - m.ins + m.del;
                inside.push((*m, std::mem::take(&mut shift)));
            }
        }
        inside.reverse();
        Before {
            chars: a..b,
            shift,
            edits: inside,
        }
    }

    /// Where the span SPAN of the text before is now, right wherever it is in the part. What came in at its end belongs to
    /// it, what came in at its start does not.
    fn now(&self, span: Range<usize>) -> Range<usize> {
        let (mut s, mut e) = (
            span.start as isize + self.shift,
            span.end as isize + self.shift,
        );
        for (m, shift) in &self.edits {
            let (at, del, ins) = (m.at as isize, m.del as isize, m.ins as isize);
            if s >= at + del {
                s += ins - del;
            } else if s >= at {
                s = at + ins;
            }
            if e >= at + del {
                e += ins - del;
            } else if e > at {
                e = at;
            }
            s += shift;
            e += shift;
        }
        s.max(0) as usize..e.max(0) as usize
    }
}

impl Highlights for Highlighter {
    /// While the text after an edit is parsed, the tree before it colours it: a span goes with its text, and what is typed
    /// at the end of a span belongs to it.
    fn spans(&self, chars: Range<usize>) -> Vec<(Range<usize>, Token)> {
        if let Some((dialect, rope)) = &self.table {
            if self.off.is_some() {
                return Vec::new();
            }
            let mut kept = self.kept.borrow_mut();
            if kept.len() >= KEPT_MOST {
                kept.clear();
            }
            return kept
                .entry((chars.start, chars.end))
                .or_insert_with(|| columns::spans(rope, *dialect, chars))
                .clone();
        }
        let (Some(live), Some(compiled), Some(edits)) = (&self.live, &self.compiled, &self.since)
        else {
            return Vec::new();
        };
        let key = (chars.start, chars.end);
        if let Some(kept) = self.kept.borrow().get(&key) {
            return kept.clone();
        }
        if self.frame.get() >= FRAME_WORK_MOST {
            // the next frame asks again, and finds the rows of this one kept
            if !self.owed.replace(true)
                && let Some(wake) = &self.wake
            {
                wake();
            }
            return Vec::new();
        }
        let most = (QUERY_ROW_WORK + chars.len() as u64 / 100).min(QUERY_WORK_MOST);
        let started = self.work.get();
        let before = Before::of(chars.clone(), edits);
        let rope = &live.rope;
        let bytes = rope.offset_of_char(before.chars.start)..rope.offset_of_char(before.chars.end);
        let mut out = Vec::new();
        let meets = |part: &Range<usize>| part.start < bytes.end && bytes.start < part.end;
        if live.heavy.iter().any(meets) || live.stopped.borrow().iter().any(meets) {
            return out;
        }
        let at = (&bytes, &chars);
        let block = &compiled.block;
        let root = live.tree.root_node();
        let mut whole = block.paint(root, rope, at, &before, (&self.work, most), &mut out);
        if let Some(inline) = &compiled.inline {
            let first = live
                .inline
                .partition_point(|t| t.root_node().end_byte() <= bytes.start);
            for tree in live.inline[first..]
                .iter()
                .take_while(|t| t.root_node().start_byte() < bytes.end)
            {
                let root = tree.root_node();
                whole &= inline.paint(root, rope, at, &before, (&self.work, most), &mut out);
                bare_links(root.byte_range(), rope, at, &before, &mut out);
            }
        }
        if !whole {
            live.stopped.borrow_mut().push(bytes);
            out.clear();
        }
        self.frame
            .set(self.frame.get() + (self.work.get() - started));
        let mut kept = self.kept.borrow_mut();
        if kept.len() < KEPT_MOST {
            kept.insert(key, out.clone());
        }
        out
    }
}

/// The theme token of the capture NAME: the longest dot-prefix of NAME that is known (`keyword.control` is `keyword`).
pub fn token_for(name: &str) -> Option<Token> {
    let mut prefix = name;
    loop {
        let known = match prefix {
            "keyword" => Some(Token::Kw),
            "function" => Some(Token::Fn),
            "string" => Some(Token::Str),
            "type" => Some(Token::Ty),
            "constant" | "number" | "boolean" => Some(Token::Const),
            "comment" => Some(Token::Comment),
            "punctuation" | "operator" => Some(Token::Punct),
            _ => None,
        };
        if known.is_some() {
            return known;
        }
        prefix = prefix.rsplit_once('.')?.0;
    }
}

/// The built-in packs' `highlights.scm`, as `(pack, text)`.
pub fn builtin_queries() -> Vec<(&'static str, &'static str)> {
    skald::builtin::manifests()
        .iter()
        .filter_map(|m| {
            let source = skald::builtin::file(&m.pack, "queries/highlights.scm")?;
            Some((m.pack.as_str(), source))
        })
        .collect()
}

/// The `highlights.scm` of the language PACK of LANGUAGES, when it is a pack and has one.
fn query_of<'a>(languages: &'a Languages, pack: &str) -> Option<&'a str> {
    languages.get(pack)?;
    languages.file(pack, "queries/highlights.scm")
}

/// The grammar a pack's language is parsed with: the first its manifest names.
pub fn grammar_of<'a>(languages: &'a Languages, pack: &'a str) -> &'a str {
    languages
        .get(pack)
        .and_then(|m| m.grammars.first())
        .map_or(pack, |g| g.name.as_str())
}

/// The second grammar of a pack's language, with its query, when it has one: `GRAMMAR-inline` and
/// `queries/highlights-inline.scm`.
pub fn inline_of<'a>(languages: &'a Languages, pack: &str) -> Option<(&'a str, &'a str)> {
    let m = languages.get(pack)?;
    let inline = format!("{}-inline", m.grammars.first()?.name);
    let name = m.grammars.iter().find(|g| g.name == inline)?.name.as_str();
    let source = languages.file(pack, "queries/highlights-inline.scm")?;
    Some((name, source))
}

/// The longest inline part that the grammar GRAMMAR of PACK reads, in bytes; no bound when its row gives none.
fn part_bytes_most(languages: &Languages, pack: &str, grammar: &str) -> usize {
    languages
        .get(pack)
        .and_then(|m| m.grammars.iter().find(|g| g.name == grammar))
        .and_then(|g| g.part_bytes_most)
        .unwrap_or(usize::MAX)
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn grammars(b: &saman::Blocking) -> Grammars {
        let lock = stig::var("DRGNX_PACK_LOCK").expect("the check sets DRGNX_PACK_LOCK");
        let dir = stig::var("DRGNX_PACK_GRAMMARS").expect("the check sets DRGNX_PACK_GRAMMARS");
        Grammars::load_lock(b, Path::new(&lock), Path::new(&dir)).expect("the pack job's grammars")
    }

    /// The text takes this grammar minutes, and then more stack than the thread has: it ends only by the cancel.
    #[test]
    fn a_parse_that_is_cancelled_ends() {
        saman::entry(|b| {
            let g = grammars(b);
            let loaded = g
                .get("markdown-inline")
                .expect("the second grammar is built");
            let stop = saman::Cancel::new();
            let stopped = stop.clone();
            let (begins, begun) = std::sync::mpsc::channel();
            let parse = saman::spawn_thread("parse", move |_| {
                let mut parser = Parser::new();
                parser
                    .set_language(loaded.language())
                    .expect("the language");
                let text = "*a ".repeat(70_000);
                saman::delivered(begins.send(()), "the parse begins");
                parse_until(&mut parser, text.as_bytes(), None, &stopped).is_none()
            })
            .expect("a thread");
            saman::recv(b, &begun).expect("the parse begins");
            stop.cancel();
            assert!(
                saman::join(b, parse).expect("the parse"),
                "no tree of a cancelled parse"
            );
        })
        .expect("the thread");
    }

    #[test]
    fn dropping_the_highlighter_cancels_its_parse() {
        saman::entry(|tok| {
            saman::block_on_current(async {
                let b = Buffer::from_bytes(b"fn main() {}\n");
                let pool = saman::Handle::current().expect("the test's runtime is the pool");
                let h = Highlighter::start(&b, "rust", &grammars(tok), &pool, 1 << 20);
                let stop = h.pending.as_ref().expect("a parse waits").stop.clone();
                assert!(!stop.is_cancelled());
                drop(h);
                assert!(stop.is_cancelled());
            })
        })
        .expect("the thread");
    }
}
