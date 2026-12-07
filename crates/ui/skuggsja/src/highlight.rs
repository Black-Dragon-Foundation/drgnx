//! Highlighting: a tree-sitter parse on the pool, the captures of the pack's `highlights.scm` mapped to the theme's syntax
//! tokens. The parse is the only kept result (no span cache): a layout asks the tree for the spans of its visible chars.

use crate::layout::Highlights;
use skald::registry::Grammars;
use std::collections::BTreeSet;
use std::fmt;
use std::ops::Range;
use vefr::Buffer;

/// Why a document shows no colour.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HighlightOff {
    /// The file is bigger than the setting `view.highlight-above`.
    AboveLimit { size: u64, limit: u64 },
    /// The language has no grammar loaded (not built, or removed).
    NoGrammar { language: String },
    /// The language's pack was fetched by the user and has no `highlights.scm` the editor knows.
    FetchedPack { language: String },
}

impl fmt::Display for HighlightOff {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "")
    }
}

/// The reasons already told in this session: each is told once.
#[derive(Default)]
pub struct Told(BTreeSet<String>);

impl Told {
    /// Whether the user should be told WHY now (the first time for this reason).
    pub fn say(&mut self, _why: &HighlightOff) -> bool {
        self.0.clear();
        false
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

/// The highlighting of one document.
pub struct Highlighter {
    stats: HlStats,
    off: Option<HighlightOff>,
}

impl Highlighter {
    /// Starts the first parse of BUF as LANGUAGE on POOL, at once and without waiting for it. A file above LIMIT bytes
    /// or a language without a grammar is plain text, with a reason.
    pub fn start(
        _buf: &Buffer,
        _language: &str,
        _grammars: &Grammars,
        _pool: &saman::Handle,
        _limit: u64,
    ) -> Highlighter {
        Highlighter {
            stats: HlStats {
                parses: u64::MAX,
                ..HlStats::default()
            },
            off: None,
        }
    }

    /// On the UI thread, after the document changed: installs a finished parse that is of BUF's version, drops one that is
    /// not, and starts the parse of BUF's version.
    pub fn sync(&mut self, _buf: &Buffer) {}

    /// Whether the installed tree is of BUF's version.
    pub fn ready(&self, _buf: &Buffer) -> bool {
        false
    }

    pub fn off(&self) -> Option<&HighlightOff> {
        self.off.as_ref()
    }

    pub fn stats(&self) -> HlStats {
        self.stats
    }
}

impl Highlights for Highlighter {
    fn spans(&self, _chars: Range<usize>) -> Vec<(Range<usize>, mot::Token)> {
        Vec::new()
    }
}

/// The theme token of the capture NAME: the longest dot-prefix of NAME that is known (`keyword.control` is `keyword`).
pub fn token_for(_name: &str) -> Option<mot::Token> {
    Some(mot::Token::Fg)
}

/// The built-in packs' `highlights.scm`, as `(pack, text)`.
pub fn builtin_queries() -> Vec<(&'static str, &'static str)> {
    Vec::new()
}

/// The grammar a pack's language is parsed with.
pub fn grammar_of(pack: &str) -> &str {
    pack
}
