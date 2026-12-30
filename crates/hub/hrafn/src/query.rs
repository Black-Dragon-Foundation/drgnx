//! The query (storage design §12A.3 items 1, 2, 7): lists from symbols, names, paths, keywords and vectors, fused by
//! reciprocal rank, with tests and generated files demoted and hits in changed files moved to where their chunk is now.
//!
//! - **Routing.** A query that is one identifier and an exact name pins that name's definitions first (non-test before
//!   test, then by kind). Prefix and trigram matches on names, from the identifier-like tokens of the question, add a
//!   ranked list that is never pinned. A token that names a file (a path, a file name, a file's stem) adds a path
//!   list. Identifier tokens are exact phrases on the `symbols` column and their parts a phrase on `doc` and `body`;
//!   the other words are OR'ed over `doc` and `body`; `bm25(chunk_fts, 5, 2, 1)` ranks them on the FTS index,
//!   and the view's predicate is applied to the ranked candidates until the list is full.
//! - **A filter** (the paths of [`Extra::paths`], or the scope `tests` or `docs`) goes before every limit: the chunks
//!   that it keeps are found first (`Within`), and every list is made of those alone. At most [`SMALL`] of them are
//!   compared whole, with no candidate list.
//! - **Vectors** (when the caller gives the query's vector and its fingerprint's cache, attached as `vc`) are scanned by
//!   Hamming distance over the sign bits of the chunk vectors whose keys are this store's (the cache is the machine's),
//!   and the nearest [`SCAN`] keys' places re-ranked by their int8 values plus their path's vector
//!   (`Query::path_weight`) and their directories' (`Query::dir_weight`).
//! - **Fusion** is RRF with k = 60. A chunk of a test file or a generated file keeps [`DEMOTE`] of its score.
//! - **Re-anchoring.** The hits' files are read as they are now (the caller's `now`, at most [`REANCHOR_FILES`] files
//!   and [`REANCHOR_BUDGET`] in all, in one hop on saman's `FS` class, which gives `now` its token); a chunk that is no longer at its lines is looked for by its first line, else by
//!   its symbol, and the hit moves with it.

use crate::index::{Lag, lag, rows_lag};
use crate::memo::{self, Now, Signs};
use crate::schema::encode_symbol;
use crate::store::{CodeStore, StoreError, path_key};
use crate::tree::View;
use rusqlite::{Connection, OptionalExtension, params};
use std::collections::{BinaryHeap, HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

/// RRF's k.
pub const RRF_K: f64 = 60.0;
/// What a test or generated file's chunk keeps of its fused score.
pub const DEMOTE: f64 = 0.5;
/// How long each route's ranked list is.
const LIST: usize = 100;
/// How many chunks the Hamming scan hands to the int8 re-rank, and how many the re-rank keeps.
const SCAN: usize = 200;
const RERANKED: usize = 50;
/// How long the list of a route that reads names or paths is.
const NAMED: usize = 30;
/// A filter that keeps at most this many chunks: all of them are compared, and no list is cut before the fusion.
pub const SMALL: usize = 2000;
/// How many files a query re-anchors, and for how long.
pub const REANCHOR_FILES: usize = 20;
pub const REANCHOR_BUDGET: Duration = Duration::from_millis(50);
/// The longest preview, in characters.
const PREVIEW: usize = 400;

/// Words that name no code in a question.
const STOP: &[&str] = &[
    "the", "an", "of", "in", "to", "is", "are", "do", "does", "where", "how", "what", "which",
    "and", "or", "for", "with", "it", "that", "this", "from", "when", "why", "who", "can", "be",
];

/// Which files a query looks in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    /// Code, and tests below it (demoted).
    Code,
    Tests,
    Docs,
    All,
    /// The hits of [`Scope::Code`], then a few of [`Scope::Docs`] ([`mix`]).
    Auto,
}

/// How many docs hits an answer of [`Scope::Auto`] has at least, when its limit allows as many.
pub const DOCS_SHOWN: usize = 3;

/// The answer of [`Scope::Auto`] out of its two groups, the hits for which IS_DOCS holds and the others, each in its
/// order: the first K others, then [`DOCS_SHOWN`] docs, or as many as fill K when the others do not (never more than K
/// docs). A list with no docs hit is cut to K.
pub fn mix<T>(hits: Vec<T>, k: usize, is_docs: impl Fn(&T) -> bool) -> Vec<T> {
    let (docs, mut out): (Vec<T>, Vec<T>) = hits.into_iter().partition(is_docs);
    out.truncate(k);
    let shown = DOCS_SHOWN.min(k).max(k - out.len());
    out.extend(docs.into_iter().take(shown));
    out
}

impl Scope {
    pub fn parse(s: &str) -> Option<Scope> {
        match s {
            "code" => Some(Scope::Code),
            "tests" => Some(Scope::Tests),
            "docs" => Some(Scope::Docs),
            "all" => Some(Scope::All),
            "auto" => Some(Scope::Auto),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Scope::Code => "code",
            Scope::Tests => "tests",
            Scope::Docs => "docs",
            Scope::All => "all",
            Scope::Auto => "auto",
        }
    }

    pub(crate) fn admits(self, class: &str) -> bool {
        match self {
            Scope::Code | Scope::Auto => class == "code" || class == "test",
            Scope::Tests => class == "test",
            Scope::Docs => class == "docs",
            Scope::All => true,
        }
    }

    /// The task words of the query instruction a server's model is given for this scope (Qwen's code-task wording).
    pub fn instruction(self) -> &'static str {
        match self {
            Scope::Code | Scope::All | Scope::Auto => {
                "Given a question about a codebase, retrieve the code that answers it"
            }
            Scope::Tests => "Given a question about a codebase, retrieve the tests that cover it",
            Scope::Docs => {
                "Given a question about a codebase, retrieve the documentation that answers it"
            }
        }
    }
}

/// The weight of a chunk's path vector in its vector score. The dev halves of the four eval sets set it with
/// [`DIR_WEIGHT`] (Qwen3-Embedding-0.6B Q8; mean chunk MRR@10 over the grid {0.1, 0.2, 0.3, 0.5} × {0, 0.1}: 0.338 at
/// (0.1, 0.1), the best; 0.330 at the best without directories, (0.3, 0)).
pub const PATH_WEIGHT: f32 = 0.1;
/// The weight of the best of its directories' vectors; 0: directories are not embedded.
pub const DIR_WEIGHT: f32 = 0.1;

#[derive(Clone, Debug)]
pub struct Query {
    pub text: String,
    pub scope: Scope,
    pub k: u32,
    /// [`PATH_WEIGHT`] and [`DIR_WEIGHT`], except in an eval that tunes them.
    pub path_weight: f32,
    pub dir_weight: f32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Hit {
    pub path: String,
    pub line_start: u32,
    pub line_end: u32,
    pub symbol: Option<String>,
    pub score: f64,
    pub preview: String,
    /// The routes that found it: `symbol`, `name`, `path`, `keyword`, `vector`.
    pub routes: Vec<&'static str>,
    /// Its lines were found again in the file as it is now.
    pub reanchored: bool,
    /// One of the docs hits of an answer of [`Scope::Auto`].
    pub docs: bool,
}

/// What a part that took no part in an answer, or took part in a lesser form, is: a typed kind, never free text alone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoticeKind {
    /// No embedding model answered: the answer has no vectors.
    NoModel,
    /// An embedder that was asked did not answer (down, too slow): its vectors are missing from the answer.
    EmbedDown,
    /// The reranker failed or is missing: the fused order stands.
    Rerank,
    /// The built-in embedder lost its GPU and runs on the CPU.
    CpuFallback,
    /// The question asks for no vectors (a text or regex question): nothing is missing from the answer.
    NotAsked,
}

impl NoticeKind {
    /// The wire's name of the kind.
    pub fn as_str(self) -> &'static str {
        match self {
            NoticeKind::NotAsked => "not-asked",
            NoticeKind::NoModel => "no-model",
            NoticeKind::EmbedDown => "embed-down",
            NoticeKind::Rerank => "rerank",
            NoticeKind::CpuFallback => "cpu-fallback",
        }
    }
}

/// The part of the vectors' path that did not answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Part {
    /// A source of the hub, by the label it states (the local engine, a server, a provider).
    Named(String),
    /// The gateway's embedders.
    Gateway,
    /// The built-in model's worker.
    Builtin,
    /// The embedding of the chunks newer than the vectors.
    NewerChunks,
}

/// Why no vectors took part in an answer, when no source gives any.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NoModelWhy {
    /// The engine that would answer is waiting, by its own reason in words.
    EngineWaits(String),
    /// The built-in model's state in words (not downloaded, off, starting).
    Builtin(String),
}

/// Why the reranker took no part.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RerankWhy {
    /// `search.rerank` is on, and the reranker is not installed or has no GPU engine.
    NotInstalled,
    /// The reranker was asked and failed, by its error in words.
    Failed(String),
}

/// One thing the reader of an answer must know about the vectors or the parts around them: a typed reason, each with its
/// data; the words are made from it ([`VectorsWhy::detail`]) and kept nowhere.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VectorsWhy {
    /// The question asks for no vectors (a text or regex question): nothing is missing from the answer.
    NotAsked,
    /// No embedding model answered: the answer has no vectors.
    NoModel(NoModelWhy),
    /// A part that was asked did not answer (down, too slow), by its error in words: its vectors are missing.
    EmbedDown { part: Part, error: String },
    /// The reranker failed or is missing: the fused order stands.
    Rerank(RerankWhy),
    /// The built-in embedder lost its GPU and runs on the CPU, by the reason in words.
    CpuFallback { reason: String },
}

impl VectorsWhy {
    /// The wire's kind.
    pub fn kind(&self) -> NoticeKind {
        match self {
            VectorsWhy::NotAsked => NoticeKind::NotAsked,
            VectorsWhy::NoModel(_) => NoticeKind::NoModel,
            VectorsWhy::EmbedDown { .. } => NoticeKind::EmbedDown,
            VectorsWhy::Rerank(_) => NoticeKind::Rerank,
            VectorsWhy::CpuFallback { .. } => NoticeKind::CpuFallback,
        }
    }

    /// The reason in words.
    pub fn detail(&self) -> String {
        match self {
            VectorsWhy::NotAsked => "this mode asks for no vectors".to_owned(),
            VectorsWhy::NoModel(NoModelWhy::EngineWaits(why)) => format!("the engine waits: {why}"),
            VectorsWhy::NoModel(NoModelWhy::Builtin(why)) => why.clone(),
            VectorsWhy::EmbedDown { part, error } => match part {
                Part::Named(label) => format!("{label}: {error}"),
                Part::Gateway => format!("the gateway's embedders: {error}"),
                Part::Builtin => format!("the built-in model did not answer: {error}"),
                Part::NewerChunks => format!("newer chunks have no vectors: {error}"),
            },
            VectorsWhy::Rerank(RerankWhy::NotInstalled) => "search.rerank is on, but the reranker is not installed or has no GPU engine (drgnx search download)".to_owned(),
            VectorsWhy::Rerank(RerankWhy::Failed(error)) => error.clone(),
            VectorsWhy::CpuFallback { reason } => {
                format!("the built-in model lost its GPU and runs on the CPU: {reason}")
            }
        }
    }
}

#[derive(Clone, Debug)]
pub struct Answer {
    pub hits: Vec<Hit>,
    pub lag: Lag,
    /// The model whose vectors took part; none when the answer is keyword, symbol and path results only.
    pub model: Option<String>,
    /// What the reader must know: why there are no vectors, which part did not answer. Each source adds its own.
    pub notices: Vec<VectorsWhy>,
}

impl Answer {
    /// Adds NOTICE, kept in order; the same reason is kept once.
    pub fn say(&mut self, notice: VectorsWhy) {
        if !self.notices.contains(&notice) {
            self.notices.push(notice);
        }
    }

    /// The line that ends a text answer, about the vectors: which model answered, and what it still has to embed. What
    /// the view lags in is the gate's to say (`Freshness`, printed by `QueryView::line`): nothing here says "current"
    /// about rows, because this answer did not look.
    pub fn lag_line(&self) -> String {
        self.vectors_line()
    }

    fn vectors_line(&self) -> String {
        let l = &self.lag;
        let stale = if l.dirty_files > 0 {
            format!("; {} files changed since indexing", l.dirty_files)
        } else {
            String::new()
        };
        // every notice is in the line: a part that did not answer is never left out because another one did
        let said = || -> String {
            self.notices
                .iter()
                .map(|n| format!("; {}: {}", n.kind().as_str(), n.detail()))
                .collect()
        };
        match &self.model {
            None => {
                // the reasons for no vectors go in the brackets; every other notice follows with its kind. No reason is
                // made up: an answer that says none says only that no vectors were used
                let explains = |k: NoticeKind| {
                    matches!(
                        k,
                        NoticeKind::NoModel | NoticeKind::EmbedDown | NoticeKind::NotAsked
                    )
                };
                let why: Vec<String> = self
                    .notices
                    .iter()
                    .filter(|n| matches!(n.kind(), NoticeKind::NoModel | NoticeKind::EmbedDown))
                    .map(VectorsWhy::detail)
                    .collect();
                let rest: String = self
                    .notices
                    .iter()
                    .filter(|n| !explains(n.kind()))
                    .map(|n| format!("; {}: {}", n.kind().as_str(), n.detail()))
                    .collect();
                let not_asked = self.notices.contains(&VectorsWhy::NotAsked);
                if not_asked && why.is_empty() {
                    // a question that asked for no vectors lacks nothing: no vectors line
                    return rest.trim_start_matches("; ").to_string();
                }
                let why = if why.is_empty() {
                    String::new()
                } else {
                    format!(" ({})", why.join("; "))
                };
                format!("vectors: not used{why}{stale}{rest}")
            }
            Some(m) if l.files_behind == 0 => {
                format!("vectors: current ({m}){stale}{}", said())
            }
            // the chunks not yet embedded are still found by exact and keyword search, never silently missing
            Some(m) => format!(
                "vectors: pending: {} chunks in {} files ({m}); their text is still found by exact, keyword and symbol search{stale}{}",
                l.chunks_behind.max(1),
                l.files_behind,
                said()
            ),
        }
    }
}

/// One identifier-like token: it holds a letter and one of `- _ : / .`, or it is the whole query.
fn identifier_like(t: &str, whole: bool) -> bool {
    t.chars().any(char::is_alphabetic)
        && (whole || t.chars().any(|c| matches!(c, '-' | '_' | ':')))
        && !t.contains(char::is_whitespace)
}

/// `"w"`, an FTS5 string.
pub(crate) fn quoted(w: &str) -> String {
    format!("\"{}\"", w.replace('"', "\"\""))
}

/// The alphanumeric pieces of T, lower-cased.
fn parts(t: &str) -> Vec<String> {
    t.split(|c: char| !c.is_alphanumeric())
        .filter(|p| !p.is_empty())
        .map(str::to_lowercase)
        .collect()
}

/// The FTS5 MATCH for the tokens, or none when there is nothing to match.
fn fts_match(tokens: &[String], whole: bool) -> Option<String> {
    let mut terms = Vec::new();
    let mut words: Vec<String> = Vec::new();
    for t in tokens {
        if identifier_like(t, whole && tokens.len() == 1) {
            terms.push(format!("symbols : {}", quoted(&encode_symbol(t))));
            let p = parts(t);
            if p.len() > 1 {
                terms.push(format!("{{doc body}} : {}", quoted(&p.join(" "))));
            }
            words.extend(p);
        } else {
            words.extend(parts(t));
        }
    }
    words.retain(|w| w.len() > 1 && !STOP.contains(&w.as_str()));
    words.sort();
    words.dedup();
    if !words.is_empty() {
        let list: Vec<String> = words.iter().map(|w| quoted(w)).collect();
        terms.push(format!("{{doc body}} : ({})", list.join(" OR ")));
    }
    (!terms.is_empty()).then(|| terms.join(" OR "))
}

pub(crate) fn kind_rank(kind: &str) -> u8 {
    match kind {
        "function" | "defun" | "fn" => 0,
        "macro" => 1,
        "method" | "constructor" => 2,
        "struct" | "class" | "type" | "enum" | "trait" | "interface" | "record" => 3,
        "variable" | "const" | "static" => 4,
        _ => 5,
    }
}

/// How many words make a query a phrase that a chunk may hold as written (fewer are just words).
const PHRASE_WORDS: usize = 3;

/// The ranked lists of the routes, each of chunk ids, best first.
#[derive(Default)]
struct Lists {
    pinned: Vec<i64>,
    /// The query as written, when it is one identifier or key (it holds `-`, `_`, `:`, `/` or `.`) or a phrase of
    /// [`PHRASE_WORDS`] words or more (lower-cased, and then matched in any case: the bool), and the chunks whose words
    /// hold it as a phrase: the ones whose text holds it literally rank after the definitions, before the rest.
    exact: Option<(String, bool, Vec<i64>)>,
    ranked: Vec<(&'static str, Vec<i64>)>,
}

/// One token that names something exactly: a letter, and one of `- _ : / .`.
fn exact_like(t: &str) -> bool {
    t.chars().any(char::is_alphabetic)
        && t.chars().any(|c| matches!(c, '-' | '_' | ':' | '/' | '.'))
}

fn ids(c: &Connection, sql: &'static str, p: impl rusqlite::Params) -> rusqlite::Result<Vec<i64>> {
    c.prepare(sql)?.query_map(p, |r| r.get(0))?.collect()
}

/// The `file` rows (alias `f`) through which a view sees a row (alias ROW) of `chunk`, `symbol` or `ref`: the files
/// that hold its content (`f.parse = ROW.parse`, on the `file_parse` index) whose row is their path's row in the view,
/// the tree's over the base's (`?V` is the view's tree, 0 for the base, so the base view reads one row). A tombstone
/// has no parse key and matches nothing. A row of content that two files hold is seen once through each, with its
/// own `f.path`. One primary-key probe of `file` per file. Every route applies it **before** its `limit` (H16 overlay
/// design §4), and the view's tree is each statement's last parameter.
macro_rules! seen_through {
    ($row:literal, $view:literal) => {
        concat!(
            "file f on f.parse = ",
            $row,
            ".parse and f.tree = (select max(o.tree) from file o where o.tree in (0, ",
            $view,
            ") and o.path = f.path)"
        )
    };
}
pub(crate) use seen_through;

/// An exact name's definitions in the view (?1 the name).
pub const PINNED_SQL: &str = concat!(
    "select s.chunk, s.kind, f.class, f.path from symbol s cross join ",
    seen_through!("s", "?2"),
    " where s.name = ?1"
);

/// The rows of `file` that a view (?1) sees, by path.
pub const VIEW_FILES_SQL: &str = "select f.path, f.parse, f.class, f.generated from file f \
     where f.tree in (0, ?1) and f.parse is not null \
     and f.tree = (select max(o.tree) from file o where o.tree in (0, ?1) and o.path = f.path) order by f.path";

/// The chunks of a content (?1 its parse key).
pub const PARSE_CHUNKS_SQL: &str = "select id, key, embed from chunk where parse = ?1";

/// The chunks that a question with a filter ranks. They are found before any list is cut: a chunk of a file that the
/// filter keeps cannot lose its place to one that it does not keep.
struct Within {
    chunks: HashMap<i64, Place>,
    /// The embeddable keys, each with its chunks.
    keys: HashMap<[u8; 32], Vec<i64>>,
    /// The ids of `chunks`, as the JSON list that the keyword ranking takes.
    ids: String,
}

/// The first file, by path, through which the filter keeps a chunk.
struct Place {
    path: String,
    class: String,
    generated: bool,
}

impl Within {
    fn of(c: &Connection, view: View, scope: Scope, extra: &Extra) -> rusqlite::Result<Within> {
        let mut out = Within {
            chunks: HashMap::new(),
            keys: HashMap::new(),
            ids: String::new(),
        };
        let mut files = c.prepare(VIEW_FILES_SQL)?;
        let mut chunks = c.prepare(PARSE_CHUNKS_SQL)?;
        let mut rows = files.query([view.tree()])?;
        while let Some(r) = rows.next()? {
            let (path, class): (String, String) = (r.get(0)?, r.get(2)?);
            // `auto` shows the docs after the code and the tests: the filter keeps both groups
            let of_scope = scope.admits(&class) || (scope == Scope::Auto && class == "docs");
            if !of_scope || !extra.keeps(&path) {
                continue;
            }
            let generated = r.get::<_, i64>(3)? != 0;
            let parse: rusqlite::types::Value = r.get(1)?;
            let mut of = chunks.query([parse])?;
            while let Some(chunk) = of.next()? {
                let id: i64 = chunk.get(0)?;
                if out.chunks.contains_key(&id) {
                    continue;
                }
                if chunk.get::<_, i64>(2)? != 0
                    && let Ok(key) = <[u8; 32]>::try_from(chunk.get::<_, Vec<u8>>(1)?)
                {
                    out.keys.entry(key).or_default().push(id);
                }
                out.chunks.insert(
                    id,
                    Place {
                        path: path.clone(),
                        class: class.clone(),
                        generated,
                    },
                );
            }
        }
        let ids: Vec<String> = out.chunks.keys().map(i64::to_string).collect();
        out.ids = format!("[{}]", ids.join(","));
        Ok(out)
    }

    fn small(&self) -> bool {
        self.chunks.len() <= SMALL
    }

    /// The places of KEY's text: at most 8, as [`KEY_CHUNKS_SQL`] gives them.
    fn places(&self, key: &[u8; 32]) -> Vec<(i64, String)> {
        let mut ids = self.keys.get(key).cloned().unwrap_or_default();
        ids.sort_unstable();
        ids.iter()
            .take(8)
            .filter_map(|id| Some((*id, self.chunks.get(id)?.path.clone())))
            .collect()
    }
}

/// The ids that SQL gives for BINDS, of the list of a name or path route. SQL's last parameter is its limit: with a
/// filter it limits nothing, because the filter goes first.
fn route(
    c: &Connection,
    sql: &'static str,
    binds: &[&dyn rusqlite::ToSql],
    within: Option<&Within>,
) -> rusqlite::Result<Vec<i64>> {
    let limit: i64 = match within {
        Some(_) => -1,
        None => NAMED as i64,
    };
    let mut all = binds.to_vec();
    all.push(&limit);
    let mut out = ids(c, sql, rusqlite::params_from_iter(all))?;
    if let Some(w) = within {
        out.retain(|id| w.chunks.contains_key(id));
        if !w.small() {
            out.truncate(NAMED);
        }
    }
    Ok(out)
}

fn pinned(
    c: &Connection,
    name: &str,
    view: View,
    within: Option<&Within>,
) -> rusqlite::Result<Vec<i64>> {
    let mut rows: Vec<(i64, String, String, String)> = c
        .prepare(PINNED_SQL)?
        .query_map(params![name, view.tree()], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        })?
        .collect::<Result<_, _>>()?;
    if let Some(w) = within {
        rows.retain(|r| w.chunks.contains_key(&r.0));
    }
    rows.sort_by(|a, b| {
        (a.2 == "test", kind_rank(&a.1), &a.3, a.0).cmp(&(
            b.2 == "test",
            kind_rank(&b.1),
            &b.3,
            b.0,
        ))
    });
    Ok(rows.into_iter().map(|r| r.0).collect())
}

/// The symbols whose name starts with ?1 (a `like` pattern), on the `symbol_name_nc` index: `like` ignores case, so
/// only an index of the same collation serves it (a scan of `symbol` was 18 ms at 50,000 chunks).
///
/// `cross join` keeps `symbol` the outer loop: without statistics the planner would walk every file row and probe its
/// symbols instead.
pub const NAME_PREFIX_SQL: &str = concat!(
    "select s.chunk from symbol s cross join ",
    seen_through!("s", "?2"),
    " where s.name like ?1 escape '\\' order by length(s.name) limit ?3"
);
pub const NAME_EXACT_SQL: &str = concat!(
    "select s.chunk from symbol s cross join ",
    seen_through!("s", "?2"),
    " where s.name = ?1 limit ?3"
);
pub const NAME_TRIGRAM_SQL: &str = concat!(
    "select s.chunk from symbol_fts join symbol s on s.id = symbol_fts.rowid cross join ",
    seen_through!("s", "?2"),
    " where symbol_fts match ?1 limit ?3"
);

fn names(
    c: &Connection,
    token: &str,
    view: View,
    within: Option<&Within>,
) -> rusqlite::Result<Vec<i64>> {
    let v = view.tree();
    let mut out = route(c, NAME_EXACT_SQL, &[&token, &v], within)?;
    let like = format!(
        "{}%",
        token
            .replace('\\', "\\\\")
            .replace('%', "\\%")
            .replace('_', "\\_")
    );
    out.extend(route(c, NAME_PREFIX_SQL, &[&like, &v], within)?);
    if token.chars().count() >= 3 {
        out.extend(route(c, NAME_TRIGRAM_SQL, &[&quoted(token), &v], within)?);
    }
    Ok(out)
}

/// The first chunk of each file whose path holds ?1 (the `file` table has a row per file; the `chunk` table has one per
/// chunk, each with its text: a scan of it for a `like` was 7 ms per token at 50,000 chunks).
pub const PATH_ANY_SQL: &str = "select id from (
       select (select min(c.id) from chunk c where c.parse = f.parse) as id, f.path as p
       from file f where f.tree in (0, ?2) and f.blob is not null and lower(f.path) like ?1 escape '\\'
         and f.tree = (select max(o.tree) from file o where o.tree in (0, ?2) and o.path = f.path))
     where id is not null order by length(p) limit ?3";
/// The same for a path whose file name is ?1 or starts with it (`/name.` in ?1, `name.` in ?2).
pub const PATH_NAME_SQL: &str = "select id from (
       select (select min(c.id) from chunk c where c.parse = f.parse) as id, f.path as p
       from file f where f.tree in (0, ?3) and f.blob is not null
         and (lower(f.path) like ?1 escape '\\' or lower(f.path) like ?2 escape '\\')
         and f.tree = (select max(o.tree) from file o where o.tree in (0, ?3) and o.path = f.path))
     where id is not null order by length(p) limit ?4";

fn paths(
    c: &Connection,
    token: &str,
    view: View,
    within: Option<&Within>,
) -> rusqlite::Result<Vec<i64>> {
    let (t, v) = (token.to_lowercase(), view.tree());
    let like = |s: &str| {
        s.replace('\\', "\\\\")
            .replace('%', "\\%")
            .replace('_', "\\_")
    };
    if t.contains('/') || t.contains('.') {
        route(c, PATH_ANY_SQL, &[&format!("%{}%", like(&t)), &v], within)
    } else {
        let (below, at_top) = (format!("%/{}.%", like(&t)), format!("{}.%", like(&t)));
        route(c, PATH_NAME_SQL, &[&below, &at_top, &v], within)
    }
}

/// The vectors the scan reads: the attached cache's (`vc`) chunk vectors, and nothing else. The cache is the machine's,
/// so the keys are kept to this store's own ([`REPO_KEYS_SQL`]) as they are read; a key's chunks are looked up
/// ([`KEY_CHUNKS_SQL`]) only for a vector that can enter the best SCAN, not for each of them: a lookup per vector was
/// 160 ms of the 180 at 50,000 chunks. (A join of `chunk` with the vectors and `c.id in (select min(id) … group by
/// key)` made SQLite probe a list once per vector: 37 s for 16,000 chunks.)
pub const NEAREST_SQL: &str = "select key, vec, last_used from vc.chunk_vec";

/// The cache's chunk vectors written (or held again) from `last_used` ?1 on, by the `last_used` index: what a query
/// appends to the sign bits it holds. The vectors of the time ?1 itself are read again, because a later commit can have
/// the same time.
pub const NEWER_SQL: &str = "select key, vec, last_used from vc.chunk_vec where last_used >= ?1";

/// The store's own embeddable chunk keys, one pass over the key index.
pub const REPO_KEYS_SQL: &str = "select distinct key from chunk where embed = 1";

/// The visible chunks of a content key (?1), in the view ?2: one per chunk row that holds the text (rows are shared by
/// every file of one parse key), with the first path that names it, at most 8 (none: the vector is kept for a file that
/// is gone, or only another worktree has the content). A text in two files of one parse key is one hit, scored with that
/// first path, as the keyword route ranks it.
pub const KEY_CHUNKS_SQL: &str = concat!(
    "select c.id, min(f.path) from chunk c cross join ",
    seen_through!("c", "?2"),
    " where c.key = ?1 and c.embed = 1 group by c.id order by 1 limit 8"
);

/// A chunk text's vector for key ?1: one primary-key probe of the cache's `chunk_vec`.
pub const VEC_SQL: &str = "select vec, scale from vc.chunk_vec where key = ?1";

/// A path's vector for key ?1: one primary-key probe of the cache's `path_vec`.
pub const PATH_VEC_SQL: &str = "select vec, scale from vc.path_vec where key = ?1";

/// How often STORE's queries read the vectors' sign bits whole (every vector of the attached cache) since it opened.
pub fn sign_loads(store: &crate::CodeStore) -> u64 {
    crate::memo::lock(&store.memo()).sign_loads
}

/// Read the sign bits of CACHE's vectors of DIMS dimensions before a question needs them: the first question by meaning
/// after a start then follows what changed since, and does not read every vector. The read is one of the index's own work
/// ([`crate::CodeStore::attach_cache`]), so it holds no reader that a question waits for.
pub async fn read_signs(
    store: &crate::CodeStore,
    cache: &crate::cache::VectorCache,
    dims: usize,
) -> Result<(), StoreError> {
    let (memo, model) = (store.memo(), cache.fp_hex().to_string());
    // before the read begins: what it sees is never older than this
    let at = store.now(Some(cache));
    store
        .attach_cache(cache.path(), move |c| {
            let tag = centre_of(c)?.as_deref().map_or(0, centre_tag);
            signs_at(c, &memo, at, (&model, dims, dims.div_ceil(8), tag))?;
            Ok(())
        })
        .await
}

/// The centre of the attached cache (made once per fingerprint), when it has one.
fn centre_of(c: &Connection) -> rusqlite::Result<Option<Vec<f32>>> {
    Ok(
        c.query_row("select value from vc.meta where key = 'centre'", [], |r| {
            r.get::<_, String>(0)
        })
        .optional()?
        .and_then(|t| serde_json::from_str(&t).ok()),
    )
}

/// The int8 dot product of the query's values QINTS with the stored vector BLOB (sign bits first, BYTES of them),
/// dequantised by the vector's own scale.
fn dot8(blob: &[u8], bytes: usize, qints: &[i8], scale: f64) -> f64 {
    let dot: i64 = blob
        .get(bytes..)
        .unwrap_or_default()
        .iter()
        .zip(qints)
        .map(|(a, b)| i64::from(*a as i8) * i64::from(*b))
        .sum();
    dot as f64 * scale
}

/// The nearest chunks of MODEL to the query vector V: Hamming over the chunk vectors' sign bits for the best SCAN
/// keys, each key resolved to every place the view sees its text, then each place scored by
/// `dot8(q, chunk) + PATH_WEIGHT · dot8(q, its path) + DIR_WEIGHT · the best dot8(q, a directory of it)` (the weights
/// are the query's; a path without a vector adds nothing) and the best RERANKED kept. The sign bits are read whole once
/// and then follow each change ([`signs_at`], `memo.rs`); a path's and its directories' terms are read once per query.
/// With WITHIN only its chunks are compared, and when they are few each of them is compared and kept.
fn nearest(
    c: &Connection,
    (memo, now): (&memo::Shared, Now),
    model: &str,
    v: &[f32],
    view: View,
    weights: (f32, f32),
    (hidden, within): (&HashSet<String>, Option<&Within>),
) -> rusqlite::Result<Vec<(i64, f64)>> {
    // the sign bits are around the cache's centre, the query's too
    let centre = centre_of(c)?;
    let tag = centre.as_deref().map_or(0, centre_tag);
    let (qbits, qints, _) = crate::cache::quantize_around(v, centre.as_deref());
    let bytes = qbits.len();
    // (distance, first chunk id, the key's index): a key enters the SCAN by its nearest bits
    let mut heap: BinaryHeap<(u32, i64, usize)> = BinaryHeap::with_capacity(SCAN + 1);
    let mut places: HashMap<usize, Vec<(i64, String)>> = HashMap::new();
    let candidates: Vec<(usize, [u8; 32])>;
    let whole = within.filter(|w| w.small());
    if let Some(w) = whole {
        candidates = w
            .keys
            .keys()
            .enumerate()
            .map(|(i, key)| {
                places.insert(i, w.places(key));
                (i, *key)
            })
            .collect();
    } else {
        let signs = signs_at(c, memo, now, (model, v.len(), bytes, tag))?;
        let mut located = c.prepare(KEY_CHUNKS_SQL)?;
        for (i, key) in signs.keys.iter().enumerate() {
            let d: u32 = signs
                .get(i)
                .iter()
                .zip(&qbits)
                .map(|(a, b)| (a ^ b).count_ones())
                .sum();
            let full = heap.len() >= SCAN;
            if full && heap.peek().is_some_and(|w| d > w.0) {
                continue;
            }
            let at: Vec<(i64, String)> = match within {
                Some(w) => w.places(key),
                None => located
                    .query_map(params![&key[..], view.tree()], |r| {
                        Ok((r.get(0)?, r.get(1)?))
                    })?
                    .collect::<Result<_, _>>()?,
            };
            let Some(&(id, _)) = at.first() else {
                continue;
            };
            if !full {
                heap.push((d, id, i));
                places.insert(i, at);
            } else if heap.peek().is_some_and(|w| (d, id, i) < *w) {
                if let Some((_, _, out)) = heap.pop() {
                    places.remove(&out);
                }
                heap.push((d, id, i));
                places.insert(i, at);
            }
        }
        candidates = heap
            .into_iter()
            .map(|(_, _, i)| (i, signs.keys[i]))
            .collect();
    }
    let mut chunk_vec = c.prepare(VEC_SQL)?;
    let mut terms = PathTerms::new(c, &qints, bytes, weights)?;
    let mut scored: Vec<(i64, f64)> = Vec::new();
    for (i, key) in candidates {
        let row: Option<(Vec<u8>, f64)> = chunk_vec
            .query_row([&key[..]], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?;
        let Some(chunk) = row.map(|(blob, scale)| dot8(&blob, bytes, &qints, scale)) else {
            continue;
        };
        for (id, path) in places.remove(&i).unwrap_or_default() {
            if !hidden.contains(&path) {
                scored.push((id, chunk + terms.of(&path)?));
            }
        }
    }
    scored.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
    if whole.is_none() {
        scored.truncate(RERANKED);
    }
    Ok(scored)
}

/// What a chunk's score gets from its path and its directories: `PATH_WEIGHT · dot8(q, the path) + DIR_WEIGHT · the best
/// dot8(q, a directory of it)`, each vector read once per query.
struct PathTerms<'c> {
    st: rusqlite::Statement<'c>,
    qints: Vec<i8>,
    bytes: usize,
    weights: (f32, f32),
    paths: HashMap<String, f64>,
    dirs: HashMap<String, f64>,
}

impl<'c> PathTerms<'c> {
    fn new(
        c: &'c Connection,
        qints: &[i8],
        bytes: usize,
        weights: (f32, f32),
    ) -> rusqlite::Result<PathTerms<'c>> {
        Ok(PathTerms {
            st: c.prepare(PATH_VEC_SQL)?,
            qints: qints.to_vec(),
            bytes,
            weights,
            paths: HashMap::new(),
            dirs: HashMap::new(),
        })
    }

    fn dot(&mut self, path: &str) -> rusqlite::Result<Option<f64>> {
        let row: Option<(Vec<u8>, f64)> = self
            .st
            .query_row([&path_key(path)[..]], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?;
        Ok(row.map(|(blob, scale)| dot8(&blob, self.bytes, &self.qints, scale)))
    }

    fn of(&mut self, path: &str) -> rusqlite::Result<f64> {
        let (path_weight, dir_weight) = self.weights;
        let mut score = 0.0;
        if path_weight != 0.0 {
            let p = match self.paths.get(path) {
                Some(p) => *p,
                None => {
                    let p = self.dot(path)?.unwrap_or(0.0);
                    self.paths.insert(path.to_string(), p);
                    p
                }
            };
            score += f64::from(path_weight) * p;
        }
        if dir_weight != 0.0 {
            let mut best: Option<f64> = None;
            for (j, _) in path.match_indices('/') {
                let dir = &path[..=j];
                let d = match self.dirs.get(dir) {
                    Some(d) => *d,
                    None => {
                        let d = self.dot(dir)?.unwrap_or(f64::MIN);
                        self.dirs.insert(dir.to_string(), d);
                        d
                    }
                };
                if d > f64::MIN {
                    best = Some(best.map_or(d, |b| b.max(d)));
                }
            }
            score += f64::from(dir_weight) * best.unwrap_or(0.0);
        }
        Ok(score)
    }
}

impl Extra {
    fn in_paths(&self, path: &str) -> bool {
        self.paths.as_ref().is_none_or(|g| g.allows(path))
    }

    /// Whether the stored chunks of PATH are in the lists.
    fn keeps(&self, path: &str) -> bool {
        !self.hidden.contains(path) && self.in_paths(path)
    }

    /// The memory chunks' places in the lists: ids below zero, so that no stored chunk has one.
    fn id(i: usize) -> i64 {
        -1 - i as i64
    }

    fn metas(&self) -> HashMap<i64, Meta> {
        self.chunks
            .iter()
            .enumerate()
            .map(|(i, m)| {
                let meta = Meta {
                    path: m.path.clone(),
                    line_start: m.line_start,
                    line_end: m.line_end,
                    symbol: m.symbol.clone(),
                    embed_text: m.embed_text.clone(),
                    class: m.class.clone(),
                    generated: m.generated,
                };
                (Extra::id(i), meta)
            })
            .collect()
    }

    /// Each memory chunk's score against the query vector V, as [`nearest`] scores a stored one; a vector of other
    /// dimensions is another model's and is left out.
    fn near(
        &self,
        c: &Connection,
        v: &[f32],
        weights: (f32, f32),
    ) -> rusqlite::Result<Vec<(i64, f64)>> {
        if self.chunks.is_empty() {
            return Ok(Vec::new());
        }
        let (bits, qints, _) = crate::cache::quantize_around(v, None);
        let mut terms = PathTerms::new(c, &qints, bits.len(), weights)?;
        let mut out = Vec::new();
        for (i, m) in self.chunks.iter().enumerate() {
            if m.row.vec.len() == bits.len() + qints.len() && self.in_paths(&m.path) {
                let chunk = dot8(&m.row.vec, bits.len(), &qints, m.row.scale);
                out.push((Extra::id(i), chunk + terms.of(&m.path)?));
            }
        }
        Ok(out)
    }
}

/// The sign bits of (MODEL, DIMS, BYTES, CENTRE) that hold all that NOW asks for: the kept ones, the kept ones brought up
/// to this read, or all of them read. The kept ones are taken and put under the lock, and no SQL runs under it.
fn signs_at(
    c: &Connection,
    memo: &memo::Shared,
    now: Now,
    (model, dims, bytes, centre): (&str, usize, usize, u64),
) -> rusqlite::Result<Arc<Signs>> {
    let kept = memo::lock(memo).signs().filter(|k| {
        let s = &k.value;
        s.model == model && s.dims == dims && s.bytes == bytes && s.centre == centre
    });
    let Some(kept) = kept else {
        let read = Arc::new(signs(c, model, dims, bytes, centre)?);
        let mut memo = memo::lock(memo);
        memo.sign_loads += 1;
        memo.put_signs(now, read.clone());
        return Ok(read);
    };
    if let Some(signs) = kept.for_read(now) {
        return Ok(signs);
    }
    let memo::Kept { at, value } = kept;
    let mut next = Signs::clone(&value);
    follow(
        c,
        &mut next,
        !at.store.reaches(now.store),
        !at.reaches_cache(now),
    )?;
    let next = Arc::new(next);
    // a read that began before a part of what is kept can lack a vector that the kept mark has passed: it serves this
    // question and is not kept
    if now.reaches(at) {
        memo::lock(memo).put_signs(now, next.clone());
    }
    Ok(next)
}

/// The attached cache's (MODEL's) vectors of DIMS dimensions whose keys are this store's, in the cache's order: each
/// key and its sign bits (BYTES of them). A stored vector is its sign bits and then one byte a dimension, so a vector
/// of other dims has another length and is left out.
fn signs(
    c: &Connection,
    model: &str,
    dims: usize,
    bytes: usize,
    centre: u64,
) -> rusqlite::Result<Signs> {
    let mut out = Signs {
        model: model.to_string(),
        dims,
        bytes,
        centre,
        keys: Vec::new(),
        bits: Vec::new(),
        ours: Arc::new(repo_keys(c)?),
        have: HashSet::new(),
        mark: 0,
    };
    let mut st = c.prepare(NEAREST_SQL)?;
    append(&mut out, st.query([])?)?;
    Ok(out)
}

/// A number for a centre: the sign bits read under another one are read again (FNV-1a over the values' bits; 0 is
/// for no centre).
fn centre_tag(centre: &[f32]) -> u64 {
    centre
        .iter()
        .fold(0xcbf2_9ce4_8422_2325u64, |h, x| {
            (h ^ u64::from(x.to_bits())).wrapping_mul(0x0100_0000_01b3)
        })
        .max(1)
}

/// The store's embeddable keys ([`REPO_KEYS_SQL`]).
fn repo_keys(c: &Connection) -> rusqlite::Result<HashSet<[u8; 32]>> {
    let mut st = c.prepare(REPO_KEYS_SQL)?;
    let keys = st.query_map([], |r| r.get::<_, Vec<u8>>(0))?;
    let mut set = HashSet::new();
    for k in keys {
        if let Ok(k) = <[u8; 32]>::try_from(k?.as_slice()) {
            set.insert(k);
        }
    }
    Ok(set)
}

/// The rows `(key, vec, last_used)` of the store's keys and S's size appended to S, its mark moved past them.
fn append(s: &mut Signs, mut rows: rusqlite::Rows<'_>) -> rusqlite::Result<()> {
    while let Some(r) = rows.next()? {
        s.mark = s.mark.max(r.get(2)?);
        let blob = r.get_ref(1)?.as_blob()?;
        if blob.len() != s.bytes + s.dims {
            continue;
        }
        let Ok(key) = <[u8; 32]>::try_from(r.get_ref(0)?.as_blob()?) else {
            continue;
        };
        if s.ours.contains(&key) {
            s.push(key, blob);
        }
    }
    Ok(())
}

/// S brought up to what moved without reading every vector again: after a write of the STORE its keys are read again (one
/// pass over the key index), those that went are dropped and those that came are looked up in the cache (one probe
/// each); after the writer of the CACHE committed, the vectors from S's mark on are appended. A vector the cache dropped
/// (unheld, collected) stays until the next whole read; the re-rank's probe finds none and skips it.
fn follow(c: &Connection, s: &mut Signs, store: bool, cache: bool) -> rusqlite::Result<()> {
    if store {
        let ours = repo_keys(c)?;
        // a key of ours with no vector yet is not looked up again: its vector, when written, is not before the mark
        let came: Vec<[u8; 32]> = ours.difference(&s.ours).copied().collect();
        s.ours = Arc::new(ours);
        s.keep_ours();
        let mut probe = c.prepare(VEC_SQL)?;
        for key in came {
            let blob: Option<Vec<u8>> = probe.query_row([&key[..]], |r| r.get(0)).optional()?;
            if let Some(blob) = blob.filter(|b| b.len() == s.bytes + s.dims) {
                s.push(key, &blob);
            }
        }
    }
    if cache {
        let mut st = c.prepare(NEWER_SQL)?;
        let mark = s.mark;
        append(s, st.query([mark])?)?;
    }
    Ok(())
}

/// The keyword ranking (?1 the MATCH, ?2 how many), on the FTS index alone: every match is scored (with shared content,
/// once per distinct content, not per tree), the rowid breaking ties so a longer ranking extends a shorter one.
pub const KEYWORD_RANK_SQL: &str = "select rowid from chunk_fts where chunk_fts match ?1 \
     order by bm25(chunk_fts, 5, 2, 1), rowid limit ?2";

/// [`KEYWORD_RANK_SQL`] among the chunks of a filter alone (?3 their ids as a JSON list): the `+` keeps the FTS index
/// the outer loop, and only a match that stays is scored. The statistics of the score stay those of the whole store, so
/// the order is the unfiltered one.
pub const KEYWORD_WITHIN_SQL: &str = "select rowid from chunk_fts where chunk_fts match ?1 \
     and +rowid in (select value from json_each(?3)) order by bm25(chunk_fts, 5, 2, 1), rowid limit ?2";

/// Whether the view (?2) sees chunk ?1.
pub const VISIBLE_SQL: &str = concat!(
    "select 1 from chunk c cross join ",
    seen_through!("c", "?2"),
    " where c.id = ?1"
);

/// The keyword list: the best LIST chunks for the MATCH M that VIEW sees. FTS5 ranks first, on its own index
/// ([`KEYWORD_RANK_SQL`], a top-N sort), and the view's predicate ([`VISIBLE_SQL`], two primary-key probes) is then
/// applied in rank order until LIST are seen: still before the limit (H16 overlay design §4), but only on candidates
/// that can enter the list. Joining every match before ranking was 80 of the query's 143 ms at 50,000 chunks, where a
/// common word matches 40,000 of them. When the view hides most of the best (another tree's content), the ranking is
/// asked again for four times as many.
fn keywords(
    c: &Connection,
    m: &str,
    view: View,
    within: Option<&Within>,
) -> rusqlite::Result<Vec<i64>> {
    if let Some(w) = within {
        let limit: i64 = if w.small() { -1 } else { LIST as i64 };
        return ids(c, KEYWORD_WITHIN_SQL, params![m, limit, w.ids]);
    }
    let mut visible = c.prepare(VISIBLE_SQL)?;
    let mut out = Vec::new();
    let (mut checked, mut n) = (0, 4 * LIST);
    loop {
        let ranked = ids(c, KEYWORD_RANK_SQL, params![m, n as i64])?;
        for id in &ranked[checked.min(ranked.len())..] {
            if visible.exists(params![id, view.tree()])? {
                out.push(*id);
                if out.len() == LIST {
                    return Ok(out);
                }
            }
        }
        if ranked.len() < n {
            return Ok(out);
        }
        (checked, n) = (ranked.len(), n * 4);
    }
}

fn lists(
    c: &Connection,
    memo: (&memo::Shared, Now),
    text: &str,
    qvec: Option<(&str, &[f32])>,
    view: View,
    weights: (f32, f32),
    (extra, within): (&Extra, Option<&Within>),
) -> rusqlite::Result<Lists> {
    let tokens: Vec<String> = text.split_whitespace().map(str::to_string).collect();
    let mut out = Lists::default();
    if tokens.is_empty() {
        return Ok(out);
    }
    let whole = tokens.len() == 1;
    if whole {
        out.pinned = pinned(c, &tokens[0], view, within)?;
        let p = parts(&tokens[0]);
        if exact_like(&tokens[0]) && !p.is_empty() {
            let m = format!("{{doc body}} : {}", quoted(&p.join(" ")));
            // a MATCH the engine cannot read is no list
            if let Ok(found) = keywords(c, &m, view, within) {
                out.exact = Some((tokens[0].clone(), false, found));
            }
        }
    } else if tokens.len() >= PHRASE_WORDS {
        // a phrase (a log line, an error text, a row's name): the chunks that hold its words in order, then the ones
        // that hold it as written, in any case
        let p: Vec<String> = tokens.iter().flat_map(|t| parts(t)).collect();
        if !p.is_empty() {
            let m = format!("{{doc body}} : {}", quoted(&p.join(" ")));
            if let Ok(found) = keywords(c, &m, view, within) {
                out.exact = Some((tokens.join(" ").to_lowercase(), true, found));
            }
        }
    }
    let mut named = Vec::new();
    for t in tokens.iter().filter(|t| identifier_like(t, whole)) {
        named.extend(names(c, t, view, within)?);
    }
    if !named.is_empty() {
        out.ranked.push(("name", named));
    }
    let mut on_paths = Vec::new();
    // a word that names no code (`how`) is no file name either
    let names_no_code = |t: &str| {
        let p = parts(t);
        !p.is_empty() && p.iter().all(|w| STOP.contains(&w.as_str()))
    };
    for t in tokens
        .iter()
        .filter(|t| t.chars().count() >= 3 && !names_no_code(t))
    {
        on_paths.extend(paths(c, t, view, within)?);
    }
    if !on_paths.is_empty() {
        out.ranked.push(("path", on_paths));
    }
    if let Some(m) = fts_match(&tokens, whole) {
        // a MATCH the engine cannot read (a stray operator) is no list, not an error
        if let Ok(found) = keywords(c, &m, view, within) {
            out.ranked.push(("keyword", found));
        }
    }
    if let Some((model, v)) = qvec {
        let mut near = nearest(c, memo, model, v, view, weights, (&extra.hidden, within))?;
        near.extend(extra.near(c, v, weights)?);
        near.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
        if !within.is_some_and(Within::small) {
            near.truncate(RERANKED);
        }
        out.ranked
            .push(("vector", near.into_iter().map(|s| s.0).collect()));
    }
    Ok(out)
}

struct Meta {
    path: String,
    line_start: u32,
    line_end: u32,
    symbol: Option<String>,
    embed_text: String,
    class: String,
    generated: bool,
}

/// A hit's chunk and the class of the view's file row it is seen through; none when the view does not see it.
pub const META_SQL: &str = concat!(
    "select f.path, c.line_start, c.line_end, c.symbol, c.embed_text, f.class, f.generated from chunk c cross join ",
    seen_through!("c", "?2"),
    " where c.id = ?1 order by f.path limit 1"
);

/// [`meta`], with the file through which WITHIN keeps the chunk: the same text in a file that the filter does not keep
/// is not the hit's.
fn meta_within(
    c: &Connection,
    id: i64,
    view: View,
    within: Option<&Within>,
) -> rusqlite::Result<Option<Meta>> {
    let mut found = meta(c, id, view)?;
    if let Some(m) = &mut found
        && let Some(p) = within.and_then(|w| w.chunks.get(&id))
    {
        (m.path, m.class, m.generated) = (p.path.clone(), p.class.clone(), p.generated);
    }
    Ok(found)
}

fn meta(c: &Connection, id: i64, view: View) -> rusqlite::Result<Option<Meta>> {
    let mut st = c.prepare(META_SQL)?;
    let mut rows = st.query(params![id, view.tree()])?;
    Ok(match rows.next()? {
        Some(r) => Some(Meta {
            path: r.get(0)?,
            line_start: r.get(1)?,
            line_end: r.get(2)?,
            symbol: r.get(3)?,
            embed_text: r.get(4)?,
            class: r.get(5)?,
            generated: r.get::<_, i64>(6)? != 0,
        }),
        None => None,
    })
}

/// The chunk's own text: what follows the header (a chunk with no header lines starts with the newline that ends it).
fn body(embed_text: &str) -> &str {
    if let Some(b) = embed_text.strip_prefix('\n') {
        return b;
    }
    embed_text.split_once("\n\n").map_or(embed_text, |(_, b)| b)
}

fn preview(embed_text: &str) -> String {
    let b = body(embed_text).trim_end();
    let mut out: String = b.lines().take(8).collect::<Vec<_>>().join("\n");
    if out.chars().count() > PREVIEW {
        out = out.chars().take(PREVIEW).collect();
        out.push('…');
    }
    out
}

/// The hit's lines found again in TEXT (the file as it is now): none when its first line is where it was, the
/// shifted lines when it moved, `Err` when nothing like it is left.
fn reanchor(h: &Hit, embed_text: &str, text: &str) -> Result<Option<(u32, u32)>, ()> {
    let lines: Vec<&str> = text.lines().collect();
    let first = body(embed_text)
        .lines()
        .find(|l| !l.trim().is_empty())
        .map(str::trim_end);
    let at = h.line_start as usize;
    if first.is_some_and(|f| {
        lines
            .get(at.wrapping_sub(1))
            .is_some_and(|l| l.trim_end() == f)
    }) {
        return Ok(None);
    }
    let found = first
        .and_then(|f| {
            (0..lines.len())
                .filter(|i| lines[*i].trim_end() == f)
                .min_by_key(|i| i.abs_diff(at.saturating_sub(1)))
        })
        .or_else(|| {
            let sym = h.symbol.as_deref()?;
            (0..lines.len())
                .filter(|i| lines[*i].contains(sym))
                .min_by_key(|i| i.abs_diff(at.saturating_sub(1)))
        });
    match found {
        Some(i) => {
            let len = h.line_end.saturating_sub(h.line_start);
            let start = i as u32 + 1;
            Ok(Some((start, start + len)))
        }
        None => Err(()),
    }
}

/// How a search reads a hit's file as it is now, by path (none: it cannot be read). It runs on a blocking thread of
/// saman's `FS` class and gets that thread's token: the re-anchored files are read in one hop.
pub type NowText = Arc<dyn Fn(&saman::Blocking, &str) -> Option<String> + Send + Sync>;

/// F as a [`NowText`] (the closure's types inferred from the bound).
pub fn now_with(
    f: impl Fn(&saman::Blocking, &str) -> Option<String> + Send + Sync + 'static,
) -> NowText {
    Arc::new(f)
}

/// A chunk of a text that no store holds (an agent's overlay), with its vector: ranked beside the stored chunks.
#[derive(Clone, Debug)]
pub struct MemChunk {
    pub path: String,
    pub line_start: u32,
    pub line_end: u32,
    pub symbol: Option<String>,
    pub class: String,
    pub generated: bool,
    pub embed_text: String,
    pub row: crate::cache::QuantRow,
}

/// What a search ranks that is not in the store.
#[derive(Clone, Debug, Default)]
pub struct Extra {
    /// The paths whose stored chunks are not of the text that the caller sees: they leave every list.
    pub hidden: HashSet<String>,
    /// The chunks of those texts that have a vector.
    pub chunks: Vec<MemChunk>,
    /// The only files that are ranked (none: every one). It goes before every limit ([`SMALL`]).
    pub paths: Option<Arc<crate::files::PathGlobs>>,
}

/// The answer to Q: hits from the store's lists, the vectors of QVEC's model when given, and HITS' lines found again
/// by NOW (the file as it is now, by path; [`NowText`]).
pub async fn search(
    store: &CodeStore,
    q: &Query,
    view: View,
    qvec: Option<(&crate::cache::VectorCache, &[f32])>,
    now: &NowText,
) -> Result<Answer, StoreError> {
    let mut a = search_with(store, q, view, qvec, now, Arc::default()).await?;
    a.hits = mix(a.hits, q.k.max(1) as usize, |h| h.docs);
    Ok(a)
}

/// [`search`], with the two groups of [`Scope::Auto`] not yet cut together ([`mix`]: the caller narrows them first),
/// over the store and EXTRA: the hidden paths' stored chunks are in no list, and the memory chunks rank by
/// their vectors. A memory chunk's lines are of the text it was made from, so they are not looked for again.
pub async fn search_with(
    store: &CodeStore,
    q: &Query,
    view: View,
    qvec: Option<(&crate::cache::VectorCache, &[f32])>,
    now: &NowText,
    extra: Arc<Extra>,
) -> Result<Answer, StoreError> {
    let (text, scope, k) = (q.text.clone(), q.scope, q.k.max(1) as usize);
    let weights = (q.path_weight, q.dir_weight);
    let owned = qvec.map(|(m, v)| (m.fp_hex().to_string(), v.to_vec()));
    let memo = store.memo();
    // before the read begins: what it sees is never older than this
    let at = store.now(qvec.map(|(c, _)| c));
    let cache = qvec.map(|(c, _)| c.path().to_path_buf());
    let kept = extra.clone();
    let (mut hits, texts) = store
        .handle()
        .read_with(cache, move |c| {
            // the hits of the lists of WITHIN (none: of the whole view), and whether anything matched at all
            let rank =
                |within: Option<&Within>| -> rusqlite::Result<(Vec<Hit>, Vec<String>, bool)> {
                    let mut l = lists(
                        c,
                        (&memo, at),
                        &text,
                        owned.as_ref().map(|(m, v)| (m.as_str(), v.as_slice())),
                        view,
                        weights,
                        (&extra, within),
                    )?;
                    // the hidden paths leave each list before its ranks are counted (a filter's lists never had them)
                    let mut metas: HashMap<i64, Meta> = extra.metas();
                    if !extra.hidden.is_empty() && within.is_none() {
                        let mut gone = HashSet::new();
                        let exact = l.exact.iter().flat_map(|e| e.2.iter());
                        let ranked = l.ranked.iter().flat_map(|r| r.1.iter());
                        for id in l.pinned.iter().chain(exact).chain(ranked) {
                            if *id >= 0
                                && meta(c, *id, view)?
                                    .is_some_and(|m| extra.hidden.contains(&m.path))
                            {
                                gone.insert(*id);
                            }
                        }
                        let keep = |id: &i64| !gone.contains(id);
                        l.pinned.retain(keep);
                        if let Some(e) = &mut l.exact {
                            e.2.retain(keep);
                        }
                        for (_, list) in &mut l.ranked {
                            list.retain(keep);
                        }
                    }
                    let mut score: HashMap<i64, f64> = HashMap::new();
                    let mut routes: HashMap<i64, Vec<&'static str>> = HashMap::new();
                    for (route, list) in &l.ranked {
                        let mut seen = HashSet::new();
                        let mut rank = 0.0;
                        for id in list {
                            if !seen.insert(*id) {
                                continue;
                            }
                            rank += 1.0;
                            *score.entry(*id).or_insert(0.0) += 1.0 / (RRF_K + rank);
                            routes.entry(*id).or_default().push(route);
                        }
                    }
                    let mut order: Vec<(i64, f64, bool)> = Vec::new();
                    for id in &l.pinned {
                        routes.entry(*id).or_default().insert(0, "symbol");
                        order.push((*id, score.get(id).copied().unwrap_or(0.0) + 1.0, true));
                    }
                    let mut rest: Vec<(i64, f64, bool)> = score
                        .iter()
                        .filter(|(id, _)| !l.pinned.contains(id))
                        .map(|(id, s)| (*id, *s, false))
                        .collect();
                    for (id, ..) in order.iter().chain(&rest) {
                        if *id >= 0
                            && let Some(m) = meta_within(c, *id, view, within)?
                        {
                            metas.insert(*id, m);
                        }
                    }
                    for (id, s, _) in &mut rest {
                        if metas
                            .get(id)
                            .is_some_and(|m| m.class == "test" || m.generated)
                        {
                            *s *= DEMOTE;
                        }
                    }
                    // the lists are read once; `Auto` cuts two groups out of them, so the docs take no place of a code hit
                    let groups = match scope {
                        Scope::Auto => vec![(Scope::Code, false), (Scope::Docs, true)],
                        one => vec![(one, false)],
                    };
                    let mut hits = Vec::new();
                    let mut texts = Vec::new();
                    for (scope, docs) in groups {
                        let (mut order, mut rest) = (order.clone(), rest.clone());
                        let mut routes = routes.clone();
                        order.retain(|(id, ..)| {
                            metas.get(id).is_some_and(|m| scope.admits(&m.class))
                        });
                        rest.retain(|(id, ..)| {
                            metas.get(id).is_some_and(|m| scope.admits(&m.class))
                        });
                        // the chunks that hold the identifier as written: after the definitions, code before tests and generated
                        // files, each in the keyword ranking's order
                        if let Some((literal, fold, ids)) = &l.exact {
                            let mut exact: Vec<i64> = Vec::new();
                            for id in ids {
                                if l.pinned.contains(id) || exact.contains(id) {
                                    continue;
                                }
                                if !metas.contains_key(id)
                                    && let Some(m) = meta_within(c, *id, view, within)?
                                {
                                    metas.insert(*id, m);
                                }
                                if metas.get(id).is_some_and(|m| {
                                    let b = body(&m.embed_text);
                                    scope.admits(&m.class)
                                        && if *fold {
                                            b.to_lowercase().contains(literal.as_str())
                                        } else {
                                            b.contains(literal.as_str())
                                        }
                                }) {
                                    exact.push(*id);
                                }
                            }
                            exact.sort_by_key(|id| {
                                let m = &metas[id];
                                m.class == "test" || m.generated
                            });
                            rest.retain(|(id, ..)| !exact.contains(id));
                            for id in exact {
                                routes.entry(id).or_default().insert(0, "exact");
                                order.push((
                                    id,
                                    score.get(&id).copied().unwrap_or(0.0) + 0.5,
                                    true,
                                ));
                            }
                        }
                        rest.sort_by(|a, b| {
                            b.1.total_cmp(&a.1).then_with(|| {
                                let (ma, mb) = (&metas[&a.0], &metas[&b.0]);
                                (&ma.path, ma.line_start).cmp(&(&mb.path, mb.line_start))
                            })
                        });
                        for (id, s, _) in order.into_iter().chain(rest).take(k) {
                            let m = &metas[&id];
                            hits.push(Hit {
                                path: m.path.clone(),
                                line_start: m.line_start,
                                line_end: m.line_end,
                                symbol: m.symbol.clone(),
                                score: s,
                                preview: preview(&m.embed_text),
                                routes: routes.remove(&id).unwrap_or_default(),
                                reanchored: false,
                                docs,
                            });
                            texts.push(m.embed_text.clone());
                        }
                    }
                    Ok((hits, texts, !score.is_empty() || !l.pinned.is_empty()))
                };
            // a path filter, and the scopes that name a part of the files, go before every limit
            let filtered = extra.paths.is_some() || matches!(scope, Scope::Tests | Scope::Docs);
            let within = match filtered {
                true => Some(Within::of(c, view, scope, &extra)?),
                false => None,
            };
            let (mut hits, mut texts, matched) = rank(within.as_ref())?;
            // the default scope cuts after the lists: when it took all that they had, ask again among its files alone
            if hits.is_empty() && matched && !filtered && scope != Scope::All {
                let within = Within::of(c, view, scope, &extra)?;
                (hits, texts, _) = rank(Some(&within))?;
            }
            Ok((hits, texts))
        })
        .await?;
    // re-anchor, within the files and the time it may take
    let started = stund::Instant::now();
    // the first hits' files, at most REANCHOR_FILES, read by NOW in one hop on saman's `FS` class
    let mut files: Vec<String> = Vec::new();
    for h in &hits {
        if files.len() >= REANCHOR_FILES {
            break;
        }
        if !files.contains(&h.path) && !kept.hidden.contains(&h.path) {
            files.push(h.path.clone());
        }
    }
    let current: HashMap<String, Option<String>> = if files.is_empty() {
        HashMap::new()
    } else {
        let now = Arc::clone(now);
        saman::blocking::FS
            .run("hrafn-reanchor-read", move |b| {
                let mut out = HashMap::new();
                for p in files {
                    if started.elapsed() > REANCHOR_BUDGET {
                        break;
                    }
                    let text = now(b, &p);
                    out.insert(p, text);
                }
                out
            })
            .await?
    };
    for (h, t) in hits.iter_mut().zip(&texts) {
        if started.elapsed() > REANCHOR_BUDGET {
            break;
        }
        if let Some(Some(file)) = current.get(&h.path)
            && let Ok(Some((a, b))) = reanchor(h, t, file)
        {
            (h.line_start, h.line_end, h.reanchored) = (a, b, true);
        }
    }
    let model = qvec.map(|(c, _)| c.fp_hex().to_string());
    let lag = match qvec {
        Some((c, _)) => lag(store, Some(c), view).await?,
        None => rows_lag(store, view).await?,
    };
    // this search was given a query vector or none: why none is the caller's to say (it asked, or it did not), so no
    // notice is made up here
    Ok(Answer {
        hits,
        lag,
        model,
        notices: Vec::new(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::door::DoorKind;
    use crate::store::{ChunkIn, FileRow, SymbolIn, chunk_key};

    /// N chunks of PATH, each defining one symbol `needle`.
    fn needles(path: &str, n: usize) -> (Vec<ChunkIn>, Vec<SymbolIn>) {
        let chunks = (0..n)
            .map(|i| {
                let text = format!("{path} {i}");
                ChunkIn {
                    start: 0,
                    end: 1,
                    line_start: i as u32 + 1,
                    line_end: i as u32 + 1,
                    symbol: Some("needle".into()),
                    key: chunk_key(&text),
                    embed: true,
                    embed_text: text,
                    symbols: "needle".into(),
                    doc: String::new(),
                    body: "needle".into(),
                }
            })
            .collect();
        let symbols = (0..n)
            .map(|i| SymbolIn {
                name: "needle".into(),
                kind: "function".into(),
                start: 0,
                end: 1,
                chunk: i,
                definer: "defun".into(),
                doc1: None,
                ..SymbolIn::default()
            })
            .collect();
        (chunks, symbols)
    }

    fn row(path: &str, blob: &str) -> FileRow {
        FileRow {
            path: path.into(),
            blob: Some(blob.into()),
            class: "code".into(),
            lang: "elisp".into(),
            generated: false,
            size: 1,
            indexed_at: 1,
            parsed: true,
        }
    }

    /// Pattern D. With no vectors, the words of a question that name no code (`how`) are not looked up as file names:
    /// the file `how.rs` is no answer to "how does the stall detector work", and the file that holds the words ranks
    /// first.
    #[test]
    fn question_words_are_not_file_names() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let s = CodeStore::open(b, &dir.path().join("p.db")).unwrap();
            saman::block_on_current(async {
                let chunk = |path: &str, body: &str| {
                    let text = format!("{path} {body}");
                    ChunkIn {
                        start: 0,
                        end: 1,
                        line_start: 1,
                        line_end: 1,
                        symbol: None,
                        key: chunk_key(&text),
                        embed: true,
                        embed_text: text,
                        symbols: String::new(),
                        doc: String::new(),
                        body: body.into(),
                    }
                };
                for (path, body) in [
                    ("how.rs", "unrelated"),
                    ("zeta.rs", "the stall detector reports a stall"),
                ] {
                    s.write_file(View::Base, row(path, path), vec![chunk(path, body)], vec![])
                        .await
                        .unwrap();
                }
                let q = Query {
                    text: "how does the stall detector work".into(),
                    scope: Scope::Code,
                    k: 10,
                    path_weight: PATH_WEIGHT,
                    dir_weight: DIR_WEIGHT,
                };
                let a = search(&s, &q, View::Base, None, &now_with(|_, _| None))
                    .await
                    .unwrap();
                let paths: Vec<&str> = a.hits.iter().map(|h| h.path.as_str()).collect();
                assert_eq!(paths, ["zeta.rs"], "{:?}", a.hits);
            })
        })
        .unwrap();
    }

    /// Pattern D. 40 symbols named `needle` that only a worktree has, written first so they come first in every index:
    /// the Base view's name routes still return 30 base hits each, none of them the tree's.
    #[test]
    fn base_view_filters_before_limit() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let s = CodeStore::open(b, &dir.path().join("p.db")).unwrap();
            saman::block_on_current(async {
                let t = s.tree_open("wt", "/w", "/g", DoorKind::Cli).await.unwrap();
                let (c, y) = needles("t.el", 40);
                s.write_file(View::Tree(t), row("t.el", "T"), c, y)
                    .await
                    .unwrap();
                let (c, y) = needles("b.el", 35);
                let base: HashSet<i64> = s
                    .write_file(View::Base, row("b.el", "B"), c, y)
                    .await
                    .unwrap()
                    .into_iter()
                    .collect();
                let found = s
                    .handle()
                    .read(|c| Ok(names(c, "needle", View::Base, None)?))
                    .await
                    .unwrap();
                assert_eq!(found.len(), 90, "30 from each of the three name routes");
                assert!(found.iter().all(|id| base.contains(id)), "{found:?}");
                let pinned = s
                    .handle()
                    .read(|c| Ok(pinned(c, "needle", View::Base, None)?))
                    .await
                    .unwrap();
                assert_eq!(pinned.len(), 35);
                assert!(pinned.iter().all(|id| base.contains(id)));
            })
        })
        .unwrap();
    }

    /// Pattern D. 500 chunks only a worktree has outrank 150 of the base's on the keyword (a shorter body that says it
    /// more often): the Base view's keyword list is still LIST base chunks, best first, and the tree's view still
    /// starts with its own.
    #[test]
    fn keyword_list_filters_before_limit() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let s = CodeStore::open(b, &dir.path().join("p.db")).unwrap();
            saman::block_on_current(async {
                let t = s.tree_open("wt", "/w", "/g", DoorKind::Cli).await.unwrap();
                let chunk = |path: &str, i: usize, body: &str| {
                    let text = format!("{path} {i} {body}");
                    ChunkIn {
                        start: 0,
                        end: 1,
                        line_start: i as u32 + 1,
                        line_end: i as u32 + 1,
                        symbol: None,
                        key: chunk_key(&text),
                        embed: true,
                        embed_text: text,
                        symbols: String::new(),
                        doc: String::new(),
                        body: body.into(),
                    }
                };
                let mut tree = HashSet::new();
                for f in 0..50 {
                    let path = format!("t{f}.el");
                    let cs = (0..10).map(|i| chunk(&path, i, "walrus walrus")).collect();
                    tree.extend(
                        s.write_file(View::Tree(t), row(&path, &format!("T{f}")), cs, vec![])
                            .await
                            .unwrap(),
                    );
                }
                let mut base = HashSet::new();
                for f in 0..15 {
                    let path = format!("b{f}.el");
                    let cs = (0..10)
                        .map(|i| {
                            chunk(
                                &path,
                                i,
                                &format!("walrus and the {i} other words of a longer body"),
                            )
                        })
                        .collect();
                    base.extend(
                        s.write_file(View::Base, row(&path, &format!("B{f}")), cs, vec![])
                            .await
                            .unwrap(),
                    );
                }
                let m = fts_match(&["walrus".to_string()], false).unwrap();
                let (b, w) = s
                    .handle()
                    .read(move |c| {
                        Ok((
                            keywords(c, &m, View::Base, None)?,
                            keywords(c, &m, View::Tree(t), None)?,
                        ))
                    })
                    .await
                    .unwrap();
                assert_eq!(b.len(), LIST, "{} base hits", b.len());
                assert!(
                    b.iter().all(|id| base.contains(id)),
                    "a hidden chunk in the base's list"
                );
                assert_eq!(w.len(), LIST);
                assert!(
                    w.iter().all(|id| tree.contains(id)),
                    "the tree's own chunks rank first in its view"
                );
            })
        })
        .unwrap();
    }
}
