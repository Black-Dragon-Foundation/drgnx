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
//!   is marked `wild` and is a candidate of every [`Need::Folded`]. Any other non-ASCII letter of a case-insensitive
//!   literal is left out of its grams (its fold is not a byte-wise one).
//! - **Segments** ([`seg`]): immutable, one per batch of whole files, written in the transaction that writes the files'
//!   rows (the one writer, `snapshot.rs`), and merged by level.
//! - **Planner.** [`need_of_text`] and [`need_of_pattern`] turn a query into what a candidate must hold; a candidate
//!   share above [`SCAN_SHARE`] percent of the indexed blobs is not worth the lookups, and the answer is "scan".

pub mod merge;
pub mod plan;
pub(crate) mod seg;
pub mod sets;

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

/// The indexed blobs a query can match in (the store's answer, [`crate::CodeStore::snapshot_narrowed`]): their index ids,
/// which a snapshot's entries carry ([`crate::snapshot::Entry::nid`]), so no blob is looked up by name.
#[derive(Clone, Debug)]
pub struct Candidates {
    /// Ascending, without repeats.
    ids: Vec<u32>,
}

impl Candidates {
    pub(crate) fn new(ids: Vec<u32>) -> Candidates {
        Candidates { ids }
    }

    /// Whether the scan must read E's file: its blob is a candidate, or the index does not hold it.
    pub fn admits(&self, e: &crate::snapshot::Entry) -> bool {
        e.nid.is_none_or(|n| self.ids.binary_search(&n).is_ok())
    }

    /// How many indexed blobs qualify.
    pub fn len(&self) -> usize {
        self.ids.len()
    }

    pub fn is_empty(&self) -> bool {
        self.ids.is_empty()
    }

    /// The qualifying blobs' ids, ascending.
    pub(crate) fn ids(&self) -> &[u32] {
        &self.ids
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

/// The weight of the byte pair A, B (already folded): the sum of each byte's frequency class (the common letters and
/// the space weigh least, the rarest bytes most), a byte-pair hash breaking ties so equal classes do not tie.
pub fn pair_weight(a: u8, b: u8) -> u16 {
    fn class(b: u8) -> u16 {
        match b {
            b' ' | b'\n' | b'e' | b't' | b'a' | b'o' | b'i' | b'n' | b's' | b'r' => 0,
            b'a'..=b'z' | b'(' | b')' | b'_' | b'.' | b',' | b';' | b'=' | b'{' | b'}' | b'\t' => 1,
            b'0'..=b'9'
            | b'"'
            | b'\''
            | b':'
            | b'<'
            | b'>'
            | b'['
            | b']'
            | b'/'
            | b'-'
            | b'+'
            | b'*'
            | b'&'
            | b'#'
            | b'!'
            | b'|' => 2,
            0x00..=0x7f => 3,
            _ => 4,
        }
    }
    (class(a) + class(b)) * 256 + u16::from(a.wrapping_mul(31) ^ b.wrapping_mul(17))
}

/// BYTES with ASCII upper case folded to lower.
fn fold(bytes: &[u8]) -> Vec<u8> {
    bytes.iter().map(u8::to_ascii_lowercase).collect()
}

/// A gram's key: the 32-bit FNV-1a hash of its bytes.
fn key(bytes: &[u8]) -> Gram {
    bytes.iter().fold(0x811c_9dc5u32, |h, b| {
        (h ^ u32::from(*b)).wrapping_mul(0x0100_0193)
    })
}

/// Every sparse n-gram of LC (already folded) as `(start, end)`: `MIN_GRAM..=MAX_GRAM` bytes whose two edge pairs both
/// weigh more than every pair inside. Each start looks ahead until an inside pair is as heavy as its own edge.
fn selected(lc: &[u8], mut found: impl FnMut(usize, usize)) {
    let w: Vec<u16> = lc.windows(2).map(|p| pair_weight(p[0], p[1])).collect();
    for i in 0..w.len().saturating_sub(1) {
        let edge = i32::from(w[i]);
        let last = (i + MAX_GRAM - 2).min(w.len() - 1);
        let mut inside = -1i32;
        for (e, &we) in w.iter().enumerate().take(last + 1).skip(i + 1) {
            if edge <= inside {
                break;
            }
            let we = i32::from(we);
            if we.min(edge) > inside {
                found(i, e + 2);
            }
            inside = inside.max(we);
        }
    }
}

/// Whether BYTES hold the Kelvin sign (E2 84 AA) or the long s (C5 BF): the code points that a Unicode case-insensitive
/// match takes for `k` and `s`.
fn is_wild(bytes: &[u8]) -> bool {
    bytes.windows(3).any(|w| w == [0xE2, 0x84, 0xAA]) || bytes.windows(2).any(|w| w == [0xC5, 0xBF])
}

/// All of BYTES' grams.
pub fn build_all(bytes: &[u8]) -> Grams {
    let lc = fold(bytes);
    let mut keys = Vec::new();
    selected(&lc, |s, e| keys.push(key(&lc[s..e])));
    keys.sort_unstable();
    keys.dedup();
    Grams {
        keys,
        wild: is_wild(bytes),
    }
}

/// The fewest grams that cover LITERAL (empty: the literal is too short, or has no usable gram). With CI the grams
/// that hold a non-ASCII byte are left out: a non-ASCII letter folds to another byte sequence.
pub fn covering(literal: &[u8], ci: bool) -> Vec<Gram> {
    let lc = fold(&literal[..literal.len().min(MAX_LITERAL)]);
    let mut grams: Vec<(usize, usize)> = Vec::new();
    selected(&lc, |s, e| {
        if !(ci && lc[s..e].iter().any(|b| *b >= 0x80)) {
            grams.push((s, e));
        }
    });
    let mut out = Vec::new();
    let mut pos = 0;
    while pos < lc.len() {
        match grams
            .iter()
            .filter(|(s, e)| *s <= pos && *e > pos)
            .max_by_key(|(_, e)| *e)
        {
            Some((s, e)) => {
                out.push(key(&lc[*s..*e]));
                pos = *e;
            }
            None => pos += 1,
        }
    }
    out.sort_unstable();
    out.dedup();
    out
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
    pub fn literal(literal: &[u8], ci: bool) -> Need {
        let grams = covering(literal, ci);
        if grams.is_empty() {
            Need::Any
        } else {
            Need::All(grams)
        }
    }

    /// Every part (parts that need nothing dropped).
    pub fn and(parts: Vec<Need>) -> Need {
        let mut parts: Vec<Need> = parts.into_iter().filter(|p| *p != Need::Any).collect();
        match parts.len() {
            0 => Need::Any,
            1 => parts.remove(0),
            _ => Need::And(parts),
        }
    }

    /// One of the parts (any part that needs nothing makes it need nothing).
    pub fn or(mut parts: Vec<Need>) -> Need {
        if parts.is_empty() || parts.contains(&Need::Any) {
            return Need::Any;
        }
        if parts.len() == 1 {
            return parts.remove(0);
        }
        Need::Or(parts)
    }

    /// SELF, or a `wild` blob.
    pub fn folded(inner: Need) -> Need {
        match inner {
            Need::Any => Need::Any,
            n => Need::Folded(Box::new(n)),
        }
    }

    /// Whether a blob with GRAMS can hold a match: the pure form of what [`seg::plan`] asks the store.
    pub fn admits(&self, grams: &Grams) -> bool {
        match self {
            Need::Any => true,
            Need::All(g) => g.iter().all(|k| grams.keys.binary_search(k).is_ok()),
            Need::And(p) => p.iter().all(|n| n.admits(grams)),
            Need::Or(p) => p.iter().any(|n| n.admits(grams)),
            Need::Folded(n) => grams.wild || n.admits(grams),
        }
    }
}

/// The need of a text or regular-expression query: PATTERN literal (REGEX false) or a regular expression, CI for a
/// case-insensitive (or smart-case) query. A case-insensitive reading, or a case-insensitive group in the expression,
/// makes the need [`Need::Folded`].
pub fn need_of_text(pattern: &str, regex: bool, ci: bool) -> Need {
    let (inner, folded) = if regex {
        let Ok(hir) = regex_syntax::ParserBuilder::new()
            .case_insensitive(ci)
            .build()
            .parse(pattern)
        else {
            return Need::Any;
        };
        let mut folded = false;
        let n = hir_need(&hir, ci, &mut folded);
        (n, folded)
    } else {
        (Need::literal(pattern.as_bytes(), ci), false)
    };
    if ci || folded {
        Need::folded(inner)
    } else {
        inner
    }
}

/// The bytes HIR is when it is a run of literal text: a literal, or (in a case-insensitive expression) a class that
/// holds one letter's case pair and nothing else (the Kelvin sign and the long s with `k` and `s`).
fn run_bytes(hir: &regex_syntax::hir::Hir, folded: &mut bool) -> Option<Vec<u8>> {
    use regex_syntax::hir::{Class, HirKind};
    match hir.kind() {
        HirKind::Literal(l) => Some(l.0.to_vec()),
        HirKind::Class(Class::Unicode(u)) => {
            let mut letter: Option<u8> = None;
            for r in u.iter() {
                if (r.end() as u32) - (r.start() as u32) > 4 {
                    return None;
                }
                for c in r.start()..=r.end() {
                    let b = match c {
                        '\u{212A}' => b'k',
                        '\u{17F}' => b's',
                        c if c.is_ascii() => c.to_ascii_lowercase() as u8,
                        _ => return None,
                    };
                    if letter.is_some_and(|l| l != b) {
                        return None;
                    }
                    letter = Some(b);
                }
            }
            *folded = true;
            letter.map(|b| vec![b])
        }
        _ => None,
    }
}

/// What every match of HIR must hold.
fn hir_need(hir: &regex_syntax::hir::Hir, ci: bool, folded: &mut bool) -> Need {
    use regex_syntax::hir::HirKind;
    match hir.kind() {
        HirKind::Capture(c) => hir_need(&c.sub, ci, folded),
        HirKind::Repetition(r) if r.min >= 1 => hir_need(&r.sub, ci, folded),
        HirKind::Alternation(alts) => {
            Need::or(alts.iter().map(|a| hir_need(a, ci, folded)).collect())
        }
        HirKind::Concat(parts) => {
            let (mut out, mut run): (Vec<Need>, Vec<u8>) = (Vec::new(), Vec::new());
            for p in parts {
                if let Some(b) = run_bytes(p, folded) {
                    run.extend(b);
                    continue;
                }
                // a zero-width assertion leaves the text on both sides of it adjacent
                if matches!(p.kind(), HirKind::Look(_) | HirKind::Empty) {
                    continue;
                }
                out.push(Need::literal(&std::mem::take(&mut run), ci || *folded));
                out.push(hir_need(p, ci, folded));
            }
            out.push(Need::literal(&run, ci || *folded));
            Need::and(out)
        }
        HirKind::Literal(_) | HirKind::Class(_) => match run_bytes(hir, folded) {
            Some(b) => Need::literal(&b, ci || *folded),
            None => Need::Any,
        },
        _ => Need::Any,
    }
}

/// The need of a structural pattern: its LITERALS (`structural::Pattern::literals`: the names written in it outside
/// metavariables, which a file that matches holds as written). A name too short for a gram needs nothing.
pub fn need_of_pattern(literals: &[String]) -> Need {
    Need::and(
        literals
            .iter()
            .map(|t| Need::literal(t.as_bytes(), true))
            .collect(),
    )
}
