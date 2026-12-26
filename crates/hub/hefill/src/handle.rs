//! A handle names a range of a file's text: its path, the symbol it is (if it is one), its first and last line (1-based,
//! both in the range) and a hash of the range's bytes. The hub sends a handle with every `code` answer and keeps the ones
//! it sent as the seen ledger ([`crate::ledger`]). The text form is written only by [`Handle::fmt`] and read only by
//! [`Handle::parse`].
//!
//! **A handle names the place that was shown, not a text at a number.** With repeated text, lines added above can put
//! the same text at the same number in another place. So a handle that was made from the whole file carries a window:
//! `HASH.K.WINDOW`, the K lines on each side of the range (at least [`MOVE_K`], fewer at the start and end of the file)
//! that make it stand in one place. When [`MAX_K`] lines are not enough (long runs of equal lines), the handle says so
//! (`HASH.0`) and no change takes it. [`Index::find`] judges a place against a file by it.
//!
//! An [`Index`] is one file as one call reads it: each pass over it is made once, so that the handles of many places cost
//! the length of the file and not that length for each place.

use std::cell::{Cell, OnceCell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// A range of a file's text, and what it held.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Handle {
    pub path: String,
    /// The definition the range is, when it is one.
    pub symbol: Option<String>,
    /// The first line of the range (1-based).
    pub start: u32,
    /// The last line of the range (1-based, in the range).
    pub end: u32,
    /// The proof of the range's text: [`hash_of`] the text, and `.K.WINDOW` when the maker had the whole file.
    pub hash: String,
}

/// The hash of TEXT: the first 12 hex characters of its SHA-256.
pub fn hash_of(text: &str) -> String {
    let digest = Sha256::digest(text.as_bytes());
    digest
        .iter()
        .take(HASH_BYTES)
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// The hex characters of [`line_hash`].
pub const LINE_HASH_HEX: usize = 6;

/// The hash of one line as a search answer shows it (`PATH:LINE@HASH: text`): the first characters of [`hash_of`] the
/// line without its line end.
pub fn line_hash(line: &str) -> String {
    let line = line.strip_suffix('\n').unwrap_or(line);
    let mut hash = hash_of(line.strip_suffix('\r').unwrap_or(line));
    hash.truncate(LINE_HASH_HEX);
    hash
}

/// The bytes of the digest that a handle keeps (2 hex characters each).
const HASH_BYTES: usize = 6;

/// The hex characters of the hash of a window: 64 bits, because it is compared at every line of a file.
const WINDOW_HEX: usize = 2 * WINDOW_BYTES;
const WINDOW_BYTES: usize = 8;

/// The most lines on each side of a range that a window takes.
pub const MAX_K: usize = 64;

/// The radix and the modulus (a Mersenne prime) of the rolling hash of the line digests.
const RADIX: u64 = 0x1f3d_5b79_9ab7_c2e5;
const MODULUS: u64 = (1 << 61) - 1;

/// What [`find`] says of a place in a file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Found {
    /// The place is here: its first line (1-based). It can differ from the number that the proof names.
    At(u32),
    /// The window names the place that starts at this line, and that is not certain enough to follow it: the text stands
    /// in another place too, or the window has fewer than [`MOVE_K`] lines on a side.
    Near(u32),
    /// The text is not there.
    Gone,
    /// More than one place can be the one that was shown.
    Several,
    /// The text repeats so often that the handle has no window: it names no place.
    Repeats,
}

/// LINE without its line end.
fn bare(line: &str) -> &str {
    let line = line.strip_suffix('\n').unwrap_or(line);
    line.strip_suffix('\r').unwrap_or(line)
}

/// The product of A and B modulo [`MODULUS`].
fn times(a: u64, b: u64) -> u64 {
    let wide = u128::from(a) * u128::from(b);
    let folded = (wide as u64 & MODULUS) + (wide >> 61) as u64;
    if folded >= MODULUS {
        folded - MODULUS
    } else {
        folded
    }
}

/// The lines of a file as a rolling hash of a digest of each, without the line ends: the hash of any run of them is read
/// from two of its values.
struct Rolling {
    /// The hash of the first I lines, at I.
    upto: Vec<u64>,
    /// [`RADIX`] to the power of I, at I.
    power: Vec<u64>,
}

thread_local! {
    static WORK: Cell<u64> = const { Cell::new(0) };
}

/// The lines that this thread has hashed or passed over for handles: what a test of their cost counts.
pub fn counted_work() -> u64 {
    WORK.get()
}

fn count(lines: usize) {
    WORK.set(WORK.get() + lines as u64);
}

impl Rolling {
    fn of(lines: &[&str]) -> Rolling {
        count(lines.len());
        let (mut upto, mut power) = (vec![0], vec![1]);
        for (i, line) in lines.iter().enumerate() {
            let digest = Sha256::digest(bare(line).as_bytes());
            let value = digest
                .iter()
                .take(WINDOW_BYTES)
                .fold(0u64, |v, b| v << 8 | u64::from(*b))
                % MODULUS;
            upto.push((times(upto[i], RADIX) + value) % MODULUS);
            power.push(times(power[i], RADIX));
        }
        Rolling { upto, power }
    }

    /// The window of the range of LEN lines at AT (from 0): K lines on each side, cut at the ends of the file.
    fn key(&self, at: usize, len: usize, k: usize) -> Key {
        let n = self.upto.len() - 1;
        let lo = at.saturating_sub(k);
        let hi = at.saturating_add(len).saturating_add(k).min(n);
        let before = times(self.upto[lo], self.power[hi - lo]);
        let run = (self.upto[hi] + MODULUS - before) % MODULUS;
        (at - lo, hi - (at + len), run)
    }

    /// [`Rolling::key`] as a handle holds it.
    fn window(&self, at: usize, len: usize, k: usize) -> String {
        hex_of(self.key(at, len, k))
    }
}

/// A window: the lines before and after the range that are in it, and the rolling hash of all its lines.
type Key = (usize, usize, u64);

fn hex_of((before, after, run): Key) -> String {
    let mut h = Sha256::new();
    h.update(before.to_le_bytes());
    h.update(after.to_le_bytes());
    h.update(run.to_le_bytes());
    h.finalize()
        .iter()
        .take(WINDOW_BYTES)
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Whether the text of the range of LEN lines at AT (from 0) has the hash BASE: of one line as a search shows it
/// ([`line_hash`]), or of a range ([`hash_of`]).
fn holds(lines: &[&str], at: usize, len: usize, base: &str) -> bool {
    match lines.get(at..at + len) {
        Some([line]) if base.len() == LINE_HASH_HEX => line_hash(line) == base,
        Some(range) => hash_of(&range.concat()) == base,
        None => false,
    }
}

/// The fewest lines on each side of a range that a move of it is followed with.
pub const MOVE_K: usize = 3;

/// For each window of one size, the places (from 0) where it stands.
type Windows = Rc<HashMap<String, Vec<usize>>>;

/// One file as one call reads it: its lines, and each pass over them that a handle needs, made once.
pub struct Index<'a> {
    lines: Vec<&'a str>,
    rolling: OnceCell<Rolling>,
    /// The windows by the length of the range and the lines on each side. With no line on a side, a window is the text of
    /// the range.
    windows: RefCell<HashMap<(usize, usize), Windows>>,
}

impl<'a> Index<'a> {
    /// The file with the text FILE.
    pub fn new(file: &'a str) -> Index<'a> {
        Index::of(file.split_inclusive('\n').collect())
    }

    /// The file with the lines LINES, each with its line end.
    pub fn of(lines: Vec<&'a str>) -> Index<'a> {
        Index {
            lines,
            rolling: OnceCell::new(),
            windows: RefCell::default(),
        }
    }

    fn rolling(&self) -> &Rolling {
        self.rolling.get_or_init(|| Rolling::of(&self.lines))
    }

    fn windows(&self, len: usize, k: usize) -> Windows {
        if let Some(made) = self.windows.borrow().get(&(len, k)) {
            return made.clone();
        }
        let rolling = self.rolling();
        let places = (self.lines.len() + 1).saturating_sub(len);
        count(places);
        let mut equal: HashMap<Key, Vec<usize>> = HashMap::new();
        for p in 0..places {
            equal.entry(rolling.key(p, len, k)).or_default().push(p);
        }
        // hashed once for each distinct window: in a file of equal lines there are few
        let made: HashMap<String, Vec<usize>> =
            equal.into_iter().map(|(w, at)| (hex_of(w), at)).collect();
        let made = Rc::new(made);
        self.windows.borrow_mut().insert((len, k), made.clone());
        made
    }

    /// Whether the text of the LEN lines at AT (from 0) stands nowhere else.
    fn alone(&self, at: usize, len: usize) -> bool {
        let text = self.rolling().window(at, len, 0);
        self.windows(len, 0)
            .get(&text)
            .is_some_and(|p| p.len() == 1)
    }

    /// BASE (the hash of the text of the lines START to END) with the window that makes them one place of the file: the
    /// smallest count of lines on each side, at least [`MOVE_K`]. `BASE.0` when [`MAX_K`] lines do not; BASE alone when
    /// the lines are not in the file.
    pub fn proof(&self, start: u32, end: u32, base: String) -> String {
        let (start, end) = (start as usize, end as usize);
        if start == 0 || end < start || end > self.lines.len() {
            return base;
        }
        let (at, len) = (start - 1, end - start + 1);
        for k in MOVE_K..=MAX_K {
            let window = self.rolling().window(at, len, k);
            if self
                .windows(len, k)
                .get(&window)
                .is_some_and(|p| p.len() == 1)
            {
                return format!("{base}.{k}.{window}");
            }
        }
        format!("{base}.0")
    }

    /// The place that PROOF names, shown as the lines START to END, in the file as it is now:
    /// - a proof that says that it has no window (`HASH.0`) names no place;
    /// - a full window that stands once, at START, names that place;
    /// - a full window that stands once, elsewhere, while the text is at START too: in doubt, so no place;
    /// - a full window that stands once, elsewhere, names that place when it has [`MOVE_K`] lines on a side and the text
    ///   of the range stands nowhere else; else it is [`Found::Near`] that place;
    /// - a full window in more than one place names none;
    /// - with no full window, the text must stand at START and in no other place.
    pub fn find(&self, start: u32, end: u32, proof: &str) -> Found {
        let mut parts = proof.split('.');
        let base = parts.next().unwrap_or_default();
        let k = parts.next();
        if k == Some("0") {
            return Found::Repeats;
        }
        let window = k.zip(parts.next());
        let (Some(at), Some(len)) = (
            (start as usize).checked_sub(1),
            (end as usize + 1).checked_sub(start as usize),
        ) else {
            return Found::Gone;
        };
        if len == 0 {
            return Found::Gone;
        }
        let here = holds(&self.lines, at, len, base);
        if let Some((k, window)) = window
            && let Ok(k) = k.parse::<usize>()
            && len <= self.lines.len()
        {
            let windows = self.windows(len, k);
            let mut places = windows
                .get(window)
                .into_iter()
                .flatten()
                .copied()
                .filter(|&p| holds(&self.lines, p, len, base));
            match (places.next(), places.next()) {
                (Some(p), None) if p == at => return Found::At(start),
                (Some(_), None) if here => return Found::Several,
                (Some(p), None) if k >= MOVE_K && self.alone(p, len) => {
                    return Found::At(p as u32 + 1);
                }
                (Some(p), None) => return Found::Near(p as u32 + 1),
                (Some(_), Some(_)) => return Found::Several,
                (None, _) => {}
            }
        }
        if !here {
            // the text can be elsewhere: it is not at the place that was shown
            Found::Gone
        } else if self.alone(at, len) {
            Found::At(start)
        } else {
            Found::Several
        }
    }

    /// How many lines the file has.
    pub fn line_count(&self) -> usize {
        self.lines.len()
    }

    /// The text of the lines START to END (1-based, both in), as far as the file has them.
    pub fn text(&self, start: u32, end: u32) -> String {
        let n = self.lines.len();
        let from = (start.max(1) as usize - 1).min(n);
        let to = (end as usize).clamp(from, n);
        self.lines[from..to].concat()
    }

    /// The handle of the lines START to END of PATH, which name that place of the file.
    pub fn handle(&self, path: &str, symbol: Option<&str>, start: u32, end: u32) -> Handle {
        let text = self.text(start, end);
        let mut handle = Handle::of(path, symbol, &text, start, end);
        handle.hash = self.proof(start, end, handle.hash);
        handle
    }
}

/// [`Index::proof`] of one place of FILE.
pub fn proof_of(file: &str, start: u32, end: u32, base: String) -> String {
    Index::new(file).proof(start, end, base)
}

/// [`Index::find`] of one place in LINES.
pub fn find(lines: &[&str], start: u32, end: u32, proof: &str) -> Found {
    Index::of(lines.to_vec()).find(start, end, proof)
}

/// Whether PROOF has the form of a proof whose text hash has HEX characters.
pub fn is_proof(proof: &str, hex: usize) -> bool {
    let is_hex = |s: &str, n: usize| s.len() == n && s.bytes().all(|c| c.is_ascii_hexdigit());
    let mut parts = proof.split('.');
    let base = parts.next().is_some_and(|b| is_hex(b, hex));
    match (parts.next(), parts.next(), parts.next()) {
        (None, ..) | (Some("0"), None, _) => base,
        (Some(k), Some(window), None) => {
            base && k.parse::<usize>().is_ok_and(|k| k > 0) && is_hex(window, WINDOW_HEX)
        }
        _ => false,
    }
}

/// A path in the text form: `%` and `#` are written as `%25` and `%23`, so the one `#` of a symbol handle is the last.
fn escape(path: &str) -> String {
    path.replace('%', "%25").replace('#', "%23")
}

/// [`escape`] the other way.
fn unescape(path: &str) -> String {
    path.replace("%23", "#").replace("%25", "%")
}

impl Handle {
    /// The handle of the range START to END of PATH, whose text is TEXT.
    pub fn of(path: &str, symbol: Option<&str>, text: &str, start: u32, end: u32) -> Handle {
        Handle {
            path: path.to_owned(),
            symbol: symbol.map(str::to_owned),
            start,
            end,
            hash: hash_of(text),
        }
    }

    /// The handle of the lines START to END of PATH, whose whole text now is FILE: it names that place ([`proof_of`]).
    pub fn in_file(path: &str, symbol: Option<&str>, file: &str, start: u32, end: u32) -> Handle {
        Index::new(file).handle(path, symbol, start, end)
    }

    /// The hash of the text of the range, without the window.
    pub fn text_hash(&self) -> &str {
        self.hash.split('.').next().unwrap_or_default()
    }

    /// The text form: `H:PATH:START-END@HASH`, or `H:PATH#SYMBOL:START-END@HASH` for a symbol.
    pub fn fmt(&self) -> String {
        let path = escape(&self.path);
        let name = match &self.symbol {
            Some(s) => format!("{path}#{s}"),
            None => path,
        };
        format!("H:{name}:{}-{}@{}", self.start, self.end, self.hash)
    }

    /// The handle a text form names; none for any other text.
    pub fn parse(s: &str) -> Option<Handle> {
        let rest = s.strip_prefix("H:")?;
        let (rest, hash) = rest.rsplit_once('@')?;
        if !is_proof(hash, 2 * HASH_BYTES) {
            return None;
        }
        let (name, range) = rest.rsplit_once(':')?;
        let (start, end) = range.split_once('-')?;
        let (start, end) = (start.parse::<u32>().ok()?, end.parse::<u32>().ok()?);
        if start == 0 || end < start {
            return None;
        }
        let (path, symbol) = match name.rsplit_once('#') {
            Some((path, symbol)) if !symbol.is_empty() => (path, Some(symbol.to_owned())),
            Some(_) => return None,
            None => (name, None),
        };
        if path.is_empty() {
            return None;
        }
        Some(Handle {
            path: unescape(path),
            symbol,
            start,
            end,
            hash: hash.to_owned(),
        })
    }
}

#[cfg(test)]
mod tests;
