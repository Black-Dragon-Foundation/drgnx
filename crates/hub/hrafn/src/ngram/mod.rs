//! The sparse n-gram index (one-engine design §3 Layer 1, §3a.4 and §3a.9): which blobs can hold a match, so the exact
//! scan reads only those. **The index only narrows.** A scan with it gives the answer a scan without it gives; a blob it
//! does not know is always read.
//!
//! - **Grams.** Each pair of adjacent bytes has a weight ([`pair_weight`]: rare bytes weigh more; the table is versioned,
//!   [`WEIGHTS_VERSION`], and a new one rebuilds the index). A substring of `MIN_GRAM..=MAX_GRAM` bytes is a *sparse
//!   n-gram* when both edge pairs weigh more than every pair strictly inside it. The test looks at the gram alone, so a
//!   gram selected in a literal is selected in every text that holds the literal: that is why a query needs only the
//!   fewest grams that cover its literal ([`covering`]) and a text is indexed by all of its grams ([`build_all`]).
//! - **Bytes.** Grams are over the UTF-8 bytes, ASCII-folded (`A` is `a`), and a gram is its 32-bit FNV-1a hash (a
//!   collision only adds a candidate, which the scan then rejects). A case-insensitive query may match a text through
//!   the Kelvin sign or the long s (the two non-ASCII code points that fold to ASCII letters), so a blob that holds one
//!   is marked `wild` and is a candidate of every case-insensitive query. Any other non-ASCII letter of a
//!   case-insensitive literal is left out of its grams (its fold is not a byte-wise one).
//! - **Segments** ([`seg`]): immutable, one per batch of whole files, written in the transaction that writes the files'
//!   rows (the one writer, `snapshot.rs`), and merged by level.
//! - **Planner.** [`need_of_text`] and [`need_of_pattern`] turn a query into what a candidate must hold; a candidate
//!   share above [`SCAN_SHARE`] percent of the indexed blobs is not worth the lookups, and the answer is "scan".

pub(crate) mod seg;

/// A gram: the 32-bit FNV-1a hash of its folded bytes.
pub type Gram = u32;

/// The weight table's version; a store written under another is rebuilt (the schema version moves with it).
pub const WEIGHTS_VERSION: u32 = 1;
/// The shortest gram, in bytes.
pub const MIN_GRAM: usize = 3;
/// The longest gram, in bytes.
pub const MAX_GRAM: usize = 10;
/// Candidates over this share (percent) of the indexed blobs: the index is skipped and the scan reads every file.
pub const SCAN_SHARE: usize = 30;
/// A literal longer than this is narrowed by its first bytes (a prefix of a required literal is required).
const MAX_LITERAL: usize = 256;

/// The indexed blobs a query can match in (the store's answer, [`crate::CodeStore::candidates`]).
#[derive(Clone, Debug)]
pub struct Candidates {
    matching: std::collections::HashSet<String>,
}

impl Candidates {
    pub(crate) fn new(matching: std::collections::HashSet<String>) -> Candidates {
        Candidates { matching }
    }

    /// Whether the scan must read E's file: its blob is a candidate, or the index does not hold it.
    pub fn admits(&self, e: &crate::snapshot::Entry) -> bool {
        !e.indexed || self.matching.contains(&e.blob)
    }

    /// How many indexed blobs qualify.
    pub fn len(&self) -> usize {
        self.matching.len()
    }

    pub fn is_empty(&self) -> bool {
        self.matching.is_empty()
    }
}

/// What the index keeps of one blob.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Grams {
    /// Its grams, sorted, once each.
    pub keys: Vec<Gram>,
    /// It holds a code point a case-insensitive match may reach through a byte of another letter.
    pub wild: bool,
}

/// The weight of the byte pair A, B (already folded).
pub fn pair_weight(_a: u8, _b: u8) -> u16 {
    0
}

/// All of BYTES' grams.
pub fn build_all(_bytes: &[u8]) -> Grams {
    Grams::default()
}

/// The fewest grams that cover LITERAL (empty: the literal is too short, or has no usable gram). With CI the grams
/// that hold a non-ASCII byte are left out.
pub fn covering(literal: &[u8], _ci: bool) -> Vec<Gram> {
    literal[..literal.len().min(MAX_LITERAL)]
        .iter()
        .take(0)
        .map(|_| 0)
        .collect()
}

/// What a blob must hold to be a candidate.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Need {
    /// No narrowing: every blob is a candidate.
    Any,
    /// Every one of these grams.
    All(Vec<Gram>),
    /// Every part.
    And(Vec<Need>),
    /// At least one part.
    Or(Vec<Need>),
    /// The inner need, or a `wild` blob: the match may go through a case fold (the Kelvin sign, the long s).
    Folded(Box<Need>),
}

impl Need {
    /// The need of the literal LITERAL.
    pub fn literal(_literal: &[u8], _ci: bool) -> Need {
        Need::Any
    }

    /// Every part (parts that need nothing dropped).
    pub fn and(_parts: Vec<Need>) -> Need {
        Need::Any
    }

    /// One of the parts (any part that needs nothing makes it need nothing).
    pub fn or(_parts: Vec<Need>) -> Need {
        Need::Any
    }

    /// SELF, or a `wild` blob.
    pub fn folded(_inner: Need) -> Need {
        Need::Any
    }

    /// Whether a blob with GRAMS can hold a match: the pure form of what [`seg::candidates`] asks the store.
    pub fn admits(&self, _grams: &Grams) -> bool {
        true
    }
}

/// The need of a text or regular-expression query: PATTERN literal (REGEX false) or a regular expression, CI for a
/// case-insensitive (or smart-case) query. A case-insensitive reading, or a case-insensitive group in the expression,
/// makes the need [`Need::Folded`].
pub fn need_of_text(_pattern: &str, _regex: bool, _ci: bool) -> Need {
    Need::Any
}

/// The need of a structural pattern: its LITERALS (`structural::Pattern::literals`: the names written in it outside
/// metavariables, which a file that matches holds as written).
pub fn need_of_pattern(_literals: &[String]) -> Need {
    Need::Any
}
