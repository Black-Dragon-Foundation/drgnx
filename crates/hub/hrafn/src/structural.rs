//! Structural search: a code pattern with metavariables (ast-grep's syntax: `$NAME` one node, `$$$NAME` any number,
//! `$_` one node unnamed; the same name twice matches the same text) found in a file's syntax tree, and a rewrite
//! template that uses the same names. The engine is `ast-grep-core`, fed Hrafn's own grammars; it stays behind this
//! module, so a bump or a swap touches nothing else.

use crate::chunk::worker::WorkerError;
use crate::chunk::{Kinds, Pool, bounds, on_parse_stack};
use crate::files::Lang;
use ast_grep_core::matcher::PatternBuilder;
use ast_grep_core::matcher::PatternNode;
use ast_grep_core::meta_var::MetaVariable;
use ast_grep_core::replacer::{Replacer, TemplateFix};
use ast_grep_core::tree_sitter::{LanguageExt, StrDoc, TSLanguage};
use ast_grep_core::{AstGrep, Language, PatternError as AgError};
use std::borrow::Cow;
use std::collections::BTreeMap;
use std::sync::Arc;

/// One of Hrafn's grammars as ast-grep's language: its tree-sitter language and the character a metavariable's `$`
/// becomes before the pattern is parsed (`µ` where `$` cannot start a name).
#[derive(Clone)]
pub struct Grammar {
    lang: Lang,
    ts: TSLanguage,
    expando: char,
    /// What a refused pattern's message calls the language, for a grammar that is not one of Hrafn's.
    label: Option<std::sync::Arc<str>>,
    /// The library the language points into, kept open while this grammar (or a pattern made from it) lives.
    _keep: Option<std::sync::Arc<skald::registry::Loaded>>,
}

impl Grammar {
    /// LANG's grammar from the set SET; none for Org, Markdown and text, and while its pack's library is not built.
    pub(crate) fn of(set: &crate::chunk::ParserSet, lang: Lang) -> Option<Grammar> {
        // every grammar is its pack's build
        let kinds = set.kinds();
        if !kinds.langs().contains(&lang) {
            return None;
        }
        let (name, expando) = (kinds.grammar_name(&lang), kinds.sigil(lang));
        let loaded = set.loaded(name)?;
        Some(Grammar {
            lang,
            ts: loaded.language().clone(),
            expando,
            label: kinds.display_name(lang).map(Into::into),
            _keep: Some(loaded),
        })
    }
}

impl Grammar {
    /// A grammar the caller loaded (a fetched pack's, in its worker) with the character its metavariable sigil becomes;
    /// its language reads as text to the messages.
    pub(crate) fn from_parts(ts: tree_sitter::Language, expando: char, label: &str) -> Grammar {
        Grammar {
            lang: Lang::TEXT,
            ts,
            expando,
            label: Some(label.into()),
            _keep: None,
        }
    }
}

/// Whether TEXT of LANG parses in one file's time into a tree shaped like code (`chunk::bounds`): asked before a parse
/// that has no bound of its own. A language with no grammar: true. The hub's set asks the grammar's worker.
pub fn shaped(b: &saman::Blocking, set: &crate::chunk::ParserSet, lang: Lang, text: &str) -> bool {
    let Some(language) = language(set, lang) else {
        return true;
    };
    if set.workers(lang).is_some() {
        return set.probe(b, lang, text, true).is_ok();
    }
    let mut parser = tree_sitter::Parser::new();
    parser.set_language(&language).is_ok()
        && bounds::parse(&mut parser, text, bounds::Until::start()).is_ok()
}

/// Whether SET has a grammar for LANG.
pub fn has_grammar(set: &crate::chunk::ParserSet, lang: Lang) -> bool {
    Grammar::of(set, lang).is_some()
}

/// LANG's tree-sitter language in the set SET; none for Org, Markdown and text. A tree made from it points into the
/// set's library: its holder keeps the set. No other crate gets it: only hrafn parses (task bl-x2trc).
pub(crate) fn language(set: &crate::chunk::ParserSet, lang: Lang) -> Option<tree_sitter::Language> {
    Grammar::of(set, lang).map(|g| g.ts)
}

impl Language for Grammar {
    /// A metavariable's `$` (`$A`, `$$$A`, `$_`) as the expando character, one for one, so columns stay the user's.
    fn pre_process_pattern<'q>(&self, query: &'q str) -> Cow<'q, str> {
        if self.expando == '$' {
            return Cow::Borrowed(query);
        }
        let mut out = String::with_capacity(query.len());
        let mut dollars = 0;
        for c in query.chars() {
            if c == '$' {
                dollars += 1;
                continue;
            }
            let sigil = if c.is_ascii_uppercase() || c == '_' {
                self.expando
            } else {
                '$'
            };
            out.extend(std::iter::repeat_n(sigil, dollars));
            dollars = 0;
            out.push(c);
        }
        out.extend(std::iter::repeat_n('$', dollars));
        Cow::Owned(out)
    }
    fn expando_char(&self) -> char {
        self.expando
    }
    fn kind_to_id(&self, kind: &str) -> u16 {
        self.ts.id_for_node_kind(kind, true)
    }
    fn field_to_id(&self, field: &str) -> Option<u16> {
        self.ts.field_id_for_name(field).map(|f| f.get())
    }
    fn build_pattern(&self, builder: &PatternBuilder) -> Result<ast_grep_core::Pattern, AgError> {
        builder.build(|src| StrDoc::try_new(src, self.clone()))
    }
}

impl LanguageExt for Grammar {
    fn get_ts_language(&self) -> TSLanguage {
        self.ts.clone()
    }
}

/// Why a pattern is refused: its language has no grammar, or it does not parse in it (COL, from 0 in characters, where
/// the first error is; none when nothing parsed at all).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PatternError {
    pub lang: Lang,
    pub col: Option<usize>,
    no_grammar: bool,
    label: Option<String>,
    /// The pattern's tree is deeper than [`DEPTH_MAX`].
    too_deep: bool,
    /// Why the pattern is not given to the grammar in this process.
    unread: Option<String>,
}

impl PatternError {
    fn no_grammar(lang: Lang) -> PatternError {
        PatternError {
            lang,
            col: None,
            no_grammar: true,
            label: None,
            too_deep: false,
            unread: None,
        }
    }

    fn unread(lang: Lang, why: &str) -> PatternError {
        PatternError {
            no_grammar: false,
            unread: Some(why.to_owned()),
            ..PatternError::no_grammar(lang)
        }
    }
}

/// The deepest syntax tree that ast-grep is given: a pattern, and a file whose nodes it compares one with another. It
/// calls itself once per level. On a thread of the hub (2 MiB, debug build, 2026-12-29) a pattern and a comparison
/// pass 1,000 levels and overflow the stack before 3,000.
const DEPTH_MAX: usize = 500;

impl std::fmt::Display for PatternError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if let Some(why) = &self.unread {
            return write!(f, "the pattern is not used: {why}");
        }
        if self.no_grammar {
            return write!(f, "no grammar for {} files", self.lang.as_str());
        }
        if self.too_deep {
            return write!(
                f,
                "pattern nests too deeply (over {DEPTH_MAX} levels of its syntax tree)"
            );
        }
        match &self.label {
            Some(l) => write!(f, "pattern is not valid {l}")?,
            None => write!(f, "pattern is not valid {}", self.lang.as_str())?,
        }
        match self.col {
            Some(c) => write!(f, " at col {c}"),
            None => Ok(()),
        }
    }
}

impl std::error::Error for PatternError {}

/// Why a file is not searched.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Skip {
    /// Its bytes are not UTF-8 (the grammars read text).
    NotUtf8,
    /// The parser gave no tree.
    NoTree,
    /// The pattern compares two places of a file whose syntax tree is deeper than the comparison can go.
    TooDeep,
    /// The file's time ran out.
    Slow,
    /// The parse worker could not search the file.
    Worker,
}

impl Skip {
    pub fn reason(&self) -> &'static str {
        match self {
            Skip::NotUtf8 => "not UTF-8",
            Skip::NoTree => "the parser gave no tree",
            Skip::TooDeep => "nested too deeply to compare two places of the pattern",
            Skip::Slow => "it takes more than its time for one file",
            Skip::Worker => "the parse worker could not search it",
        }
    }
}

/// One match: bytes `[start, end)` of the file; LINE and END_LINE from 1, COL and END_COL characters of their lines
/// from 0; each named metavariable's text; and the template's expansion when the pattern has one.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Match {
    pub start: usize,
    pub end: usize,
    pub line: u32,
    pub col: u32,
    pub end_line: u32,
    pub end_col: u32,
    pub captures: BTreeMap<String, String>,
    pub replacement: Option<String>,
}

/// A pattern parsed in one language, with its rewrite template.
pub struct Pattern {
    pattern: ast_grep_core::Pattern,
    rewrite: Option<TemplateFix>,
    literals: Vec<String>,
    /// A metavariable stands twice, so a match compares two subtrees of the file.
    compares: bool,
    /// The parse worker that searches the files, with the pattern as typed and its rewrite: the hub's set.
    worker: Option<(Arc<Pool>, usize, String, Option<String>)>,
    /// The languages of the set that made this pattern; none for a pattern inside a worker, which reads no path.
    kinds: Option<Arc<Kinds>>,
    /// Last: it keeps the grammar's library open, so it drops after the compiled pattern that points into it.
    grammar: Grammar,
}

impl Pattern {
    /// PATTERN parsed as LANG in the set SET, with the template REWRITE, for a set with no workers (a tool, a test).
    /// The hub's set refuses: it takes [`Pattern::new_isolated`].
    pub fn new(
        set: &crate::chunk::ParserSet,
        lang: Lang,
        pattern: &str,
        rewrite: Option<&str>,
    ) -> Result<Pattern, PatternError> {
        if set.workers(lang).is_some() {
            return Err(PatternError::unread(lang, "its worker was not asked"));
        }
        let Some(grammar) = Grammar::of(set, lang) else {
            return Err(PatternError::no_grammar(lang));
        };
        let mut built = Pattern::in_grammar(grammar, pattern, rewrite)?;
        built.kinds = Some(set.kinds().clone());
        Ok(built)
    }

    /// PATTERN for any set: the grammar's worker reads it first (task bl-x2trc), and searches the files.
    pub fn new_isolated(
        b: &saman::Blocking,
        set: &crate::chunk::ParserSet,
        lang: Lang,
        pattern: &str,
        rewrite: Option<&str>,
    ) -> Result<Pattern, PatternError> {
        let Some((pool, kind)) = set.workers(lang) else {
            return Pattern::new(set, lang, pattern, rewrite);
        };
        let Some(grammar) = Grammar::of(set, lang) else {
            return Err(PatternError::no_grammar(lang));
        };
        let max = crate::chunk::worker::MAX_PATTERN;
        if pattern.len() > max {
            let why = format!("it is over {max} bytes");
            return Err(PatternError::unread(lang, &why));
        }
        match pool.with(b, kind, |w| w.find_rewriting(b, pattern, rewrite, "")) {
            // a pattern that the worker read and refused is refused here with the place of its fault
            Some(Ok(_) | Err(WorkerError::Pattern(_))) => {}
            Some(Err(e)) => return Err(PatternError::unread(lang, &e.to_string())),
            None => return Err(PatternError::no_grammar(lang)),
        }
        let (p, r) = (pattern.to_owned(), rewrite.map(str::to_owned));
        let built = on_parse_stack(b, move || Pattern::in_grammar(grammar, &p, r.as_deref()));
        let Some(built) = built else {
            return Err(PatternError::unread(lang, "its parse did not run"));
        };
        let mut built = built?;
        built.kinds = Some(set.kinds().clone());
        built.worker = Some((pool, kind, pattern.to_owned(), rewrite.map(str::to_owned)));
        Ok(built)
    }

    /// PATTERN parsed in GRAMMAR, with the template REWRITE.
    pub fn in_grammar(
        grammar: Grammar,
        pattern: &str,
        rewrite: Option<&str>,
    ) -> Result<Pattern, PatternError> {
        let lang = grammar.lang;
        let label = grammar.label.as_deref().map(str::to_owned);
        let refused = |col| PatternError {
            lang,
            col,
            no_grammar: false,
            label: label.clone(),
            too_deep: false,
            unread: None,
        };
        let processed = grammar.pre_process_pattern(pattern).into_owned();
        if let Some(col) = first_error(&grammar, &processed) {
            return Err(refused(Some(col)));
        }
        if depth_of(&grammar, &processed).is_some_and(|d| d > DEPTH_MAX) {
            return Err(PatternError {
                too_deep: true,
                ..refused(None)
            });
        }
        let compiled =
            ast_grep_core::Pattern::try_new(pattern, grammar.clone()).map_err(|_| refused(None))?;
        let rewrite = rewrite.map(|r| match TemplateFix::try_new(r, &grammar) {
            Ok(t) => t,
            Err(e) => match e {},
        });
        let mut literals = Vec::new();
        names(&grammar, &compiled.node, &mut literals);
        let compares = compares(&compiled.node);
        Ok(Pattern {
            grammar,
            pattern: compiled,
            rewrite,
            literals,
            compares,
            worker: None,
            kinds: None,
        })
    }

    pub fn lang(&self) -> Lang {
        self.grammar.lang
    }

    /// Whether the file PATH is of this pattern's language, by its name.
    pub(crate) fn takes(&self, path: &str) -> bool {
        self.kinds
            .as_ref()
            .is_some_and(|k| k.classify(path, b"").0 == self.grammar.lang)
    }

    /// The pattern's names that are not metavariables (identifiers and symbols, not keywords, strings or punctuation),
    /// each once, in order: a file that matches holds every one as written, so a search reads only files holding them
    /// (none: every file of the language is read).
    pub fn literals(&self) -> &[String] {
        &self.literals
    }

    /// [`Pattern::find`] in the set's parse worker, when it has one: the grammar then parses TEXT in that process.
    pub fn find_isolated(&self, b: &saman::Blocking, text: &[u8]) -> Result<Vec<Match>, Skip> {
        let Some((pool, kind, pattern, rewrite)) = &self.worker else {
            return self.find_here(text);
        };
        let utf8 = std::str::from_utf8(text).map_err(|_| Skip::NotUtf8)?;
        let asked = pool.with(b, *kind, |w| {
            w.find_rewriting(b, pattern, rewrite.as_deref(), utf8)
        });
        let Some(found) = asked else {
            return Err(Skip::Worker);
        };
        found.map_err(|e| {
            tracing::warn!("a structural search: {e}");
            Skip::Worker
        })
    }

    /// Ends the parse workers that are at rest: the search has ended.
    pub(crate) fn rest(&self) {
        if let Some((pool, ..)) = &self.worker {
            pool.rest();
        }
    }

    /// The matches in TEXT, in order, outermost only (a match inside another is not reported), for a set with no
    /// workers; a pattern of the hub's set takes [`Pattern::find_isolated`].
    pub fn find(&self, text: &[u8]) -> Result<Vec<Match>, Skip> {
        if self.worker.is_some() {
            return Err(Skip::Worker);
        }
        self.find_here(text)
    }

    /// [`Pattern::find`] in this process.
    pub(crate) fn find_here(&self, text: &[u8]) -> Result<Vec<Match>, Skip> {
        let text = std::str::from_utf8(text).map_err(|_| Skip::NotUtf8)?;
        let until = bounds::Until::start();
        // the parse with a limit of time first: the matcher's own parse has none
        let mut parser = tree_sitter::Parser::new();
        parser
            .set_language(&self.grammar.ts)
            .map_err(|_| Skip::NoTree)?;
        if let Err(bounds::Refused::Slow) = bounds::timed(&mut parser, text, until) {
            return Err(Skip::Slow);
        }
        if self.compares && depth_of(&self.grammar, text).is_some_and(|d| d > DEPTH_MAX) {
            return Err(Skip::TooDeep);
        }
        let doc = StrDoc::try_new(text, self.grammar.clone()).map_err(|_| Skip::NoTree)?;
        let root = AstGrep::doc(doc);
        let lines = LineStarts::new(text);
        let mut out = Vec::new();
        let mut last_end = 0;
        for nm in root.root().find_all(&self.pattern) {
            if until.passed() {
                return Err(Skip::Slow);
            }
            let r = nm.range();
            if r.start < last_end {
                continue;
            }
            last_end = r.end;
            let env = nm.get_env();
            let captures = env
                .get_matched_variables()
                .filter_map(|v| match v {
                    MetaVariable::Capture(name, _) => {
                        env.get_match(&name).map(|n| (name, n.text().into_owned()))
                    }
                    MetaVariable::MultiCapture(name) => {
                        let ns = env.get_multiple_matches(&name);
                        let text = match (ns.first(), ns.last()) {
                            (Some(a), Some(b)) => text[a.range().start..b.range().end].to_owned(),
                            _ => String::new(),
                        };
                        Some((name, text))
                    }
                    _ => None,
                })
                .collect();
            let replacement = self
                .rewrite
                .as_ref()
                .map(|t| String::from_utf8_lossy(&t.generate_replacement(&nm)).into_owned());
            let (line, col) = lines.at(text, r.start);
            let (end_line, end_col) = lines.at(text, r.end);
            out.push(Match {
                start: r.start,
                end: r.end,
                line,
                col,
                end_line,
                end_col,
                captures,
                replacement,
            });
        }
        Ok(out)
    }
}

/// The column (characters from 0) of the first error in SRC parsed by G; none when it parses. As ast-grep reads a
/// pattern, the chain of single children from the root (an error node wrapping one whole node, as an expression at a
/// Rust file's top level is, and a missing `;` after it) is not an error: only one inside the node the pattern is.
fn first_error(g: &Grammar, src: &str) -> Option<usize> {
    if src.trim().is_empty() {
        return None; // nothing to point at: the pattern is refused as empty
    }
    let mut parser = tree_sitter::Parser::new();
    parser.set_language(&g.ts).ok()?;
    let at = error_at(&mut parser, src)?;
    let line_start = src[..at].rfind('\n').map_or(0, |i| i + 1);
    Some(src[line_start..at].chars().count())
}

/// Where SRC's first error starts, past the chain of single children from the root ([`first_error`]); none when it
/// parses.
fn error_at(parser: &mut tree_sitter::Parser, src: &str) -> Option<usize> {
    let tree = parser.parse(src, None)?;
    let mut n = tree.root_node();
    loop {
        let single = match n.child_count() {
            1 => true,
            2 => n
                .child(1)
                .is_some_and(|c| c.is_missing() || c.kind().is_empty()),
            _ => false,
        };
        match n.child(0) {
            Some(c) if single => n = c,
            _ => break,
        }
    }
    error_in(n)
}

/// Where the first error node in N's tree starts (N's own, else its children's in order). A loop: a tree can nest
/// deeper than a stack holds.
fn error_in(n: tree_sitter::Node) -> Option<usize> {
    let mut todo = vec![n];
    while let Some(n) = todo.pop() {
        if n.is_error() {
            return Some(n.start_byte());
        }
        if n.has_error() {
            let mut cursor = n.walk();
            let from = todo.len();
            todo.extend(n.children(&mut cursor));
            // the first child comes off first
            todo[from..].reverse();
        }
    }
    None
}

/// The levels of the syntax tree of SRC under its root; none when G gives no tree.
fn depth_of(g: &Grammar, src: &str) -> Option<usize> {
    let mut parser = tree_sitter::Parser::new();
    parser.set_language(&g.ts).ok()?;
    let tree = parser.parse(src, None)?;
    let mut cursor = tree.walk();
    let (mut level, mut deepest) = (0, 0);
    loop {
        if cursor.goto_first_child() {
            level += 1;
            deepest = deepest.max(level);
            continue;
        }
        while !cursor.goto_next_sibling() {
            if !cursor.goto_parent() {
                return Some(deepest);
            }
            level -= 1;
        }
    }
}

/// The names under N (a pattern's tree) that are not metavariables, each once, into OUT.
fn names(g: &Grammar, root: &PatternNode, out: &mut Vec<String>) {
    for n in pattern_nodes(root) {
        if let PatternNode::Terminal {
            text,
            is_named,
            kind_id,
        } = n
        {
            let kind = g.ts.node_kind_for_id(*kind_id).unwrap_or("");
            if *is_named && is_name_kind(kind) && !text.is_empty() && !out.contains(text) {
                out.push(text.clone());
            }
        }
    }
}

/// Whether a metavariable stands twice under ROOT.
fn compares(root: &PatternNode) -> bool {
    let mut seen = std::collections::BTreeSet::new();
    pattern_nodes(root).into_iter().any(|n| {
        matches!(
            n,
            PatternNode::MetaVar {
                meta_var: MetaVariable::Capture(name, _) | MetaVariable::MultiCapture(name),
            } if !seen.insert(name.clone())
        )
    })
}

/// Every node of the pattern's tree under ROOT, parent first, children in order.
fn pattern_nodes(root: &PatternNode) -> Vec<&PatternNode> {
    let mut todo = vec![root];
    let mut out = Vec::new();
    while let Some(n) = todo.pop() {
        out.push(n);
        if let PatternNode::Internal { children, .. } = n {
            todo.extend(children.iter().rev());
        }
    }
    out
}

/// Whether a leaf of KIND is a name whose source text is the text a match holds (an identifier, a field or type name,
/// a Lisp symbol), not a literal written several ways (strings, numbers, characters).
fn is_name_kind(kind: &str) -> bool {
    kind == "symbol" || kind.ends_with("identifier") || kind == "variable_name" || kind == "word"
}

/// Where each line of a text starts, for byte offsets as line and character column.
struct LineStarts(Vec<usize>);

impl LineStarts {
    fn new(text: &str) -> LineStarts {
        LineStarts(
            std::iter::once(0)
                .chain(text.match_indices('\n').map(|(i, _)| i + 1))
                .collect(),
        )
    }

    /// Byte AT of TEXT as (line from 1, characters from 0).
    fn at(&self, text: &str, at: usize) -> (u32, u32) {
        let i = self.0.partition_point(|s| *s <= at) - 1;
        let col = text[self.0[i]..at].chars().count();
        (i as u32 + 1, col as u32)
    }
}
