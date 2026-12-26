//! A handle names a range of a file's text: its path, the symbol it is (if it is one), its first and last line (1-based,
//! both in the range) and a hash of the range's bytes. The hub sends a handle with every `code` answer and keeps the ones
//! it sent as the seen ledger ([`crate::ledger`]). The text form is written only by [`Handle::fmt`] and read only by
//! [`Handle::parse`].
//!
//! **A handle names the place that was shown, not a text at a number.** With repeated text, lines added above can put
//! the same text at the same number in another place. So a handle that was made from the whole file carries a window:
//! `HASH.K.WINDOW`, the K lines on each side of the range (fewer at the start and end of the file) that make it stand in
//! one place. When [`MAX_K`] lines are not enough (long runs of equal lines), the handle says so (`HASH.0`) and no change
//! takes it. [`find`] judges a place against a file by it. Both cost the length of the file, not its square.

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

impl Rolling {
    fn of(lines: &[&str]) -> Rolling {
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

    /// The hash of the window of the range of LEN lines at AT (from 0): K lines on each side, cut at the ends of the file.
    /// The counts of the lines before and after are a part of it.
    fn window(&self, at: usize, len: usize, k: usize) -> String {
        let n = self.upto.len() - 1;
        let lo = at.saturating_sub(k);
        let hi = at.saturating_add(len).saturating_add(k).min(n);
        let before = times(self.upto[lo], self.power[hi - lo]);
        let run = (self.upto[hi] + MODULUS - before) % MODULUS;
        let mut h = Sha256::new();
        h.update((at - lo).to_le_bytes());
        h.update((hi - (at + len)).to_le_bytes());
        h.update(run.to_le_bytes());
        h.finalize()
            .iter()
            .take(WINDOW_BYTES)
            .map(|b| format!("{b:02x}"))
            .collect()
    }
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

/// The places (from 0) other than AT whose run of LEN lines equals the run at AT. One pass over LINES (Knuth, Morris and
/// Pratt), so that a long range in a file of equal lines costs no more than a short one.
fn twins<T: PartialEq>(lines: &[T], at: usize, len: usize) -> Vec<usize> {
    let run = &lines[at..at + len];
    // at each line of the run, the length of its longest end that is also its start
    let mut back = vec![0; len];
    let mut k = 0;
    for i in 1..len {
        while k > 0 && run[i] != run[k] {
            k = back[k - 1];
        }
        k += usize::from(run[i] == run[k]);
        back[i] = k;
    }
    let mut found = Vec::new();
    let mut k = 0;
    for (i, line) in lines.iter().enumerate() {
        while k > 0 && (k == len || *line != run[k]) {
            k = back[k - 1];
        }
        k += usize::from(*line == run[k]);
        if k == len && i + 1 - len != at {
            found.push(i + 1 - len);
        }
    }
    found
}

/// BASE (the hash of the text of the lines START to END of FILE) with the window that makes them one place of FILE: the
/// smallest count of lines on each side, at least one. `BASE.0` when [`MAX_K`] lines do not; BASE alone when the lines are
/// not in FILE.
pub fn proof_of(file: &str, start: u32, end: u32, base: String) -> String {
    let lines: Vec<&str> = file.split_inclusive('\n').collect();
    let (start, end) = (start as usize, end as usize);
    if start == 0 || end < start || end > lines.len() {
        return base;
    }
    let (at, len) = (start - 1, end - start + 1);
    let texts: Vec<&str> = lines.iter().map(|l| bare(l)).collect();
    let mut others = twins(&texts, at, len);
    // a line K before or after the range, none past an end of the file
    let before = |q: usize, k: usize| q.checked_sub(k).map(|i| texts[i]);
    let after = |q: usize, k: usize| texts.get(q + len - 1 + k).copied();
    let mut k = 0;
    loop {
        k += 1;
        others.retain(|&q| before(q, k) == before(at, k) && after(q, k) == after(at, k));
        if others.is_empty() {
            break;
        }
        if k == MAX_K {
            return format!("{base}.0");
        }
    }
    let window = Rolling::of(&lines).window(at, len, k);
    format!("{base}.{k}.{window}")
}

/// The place that PROOF names, shown as the lines START to END, in the lines of a file as it is now:
/// - a proof with no window that says so (`HASH.0`) names no place;
/// - a full window that stands in one place names that place, wherever it is now;
/// - a full window in more than one place names none;
/// - with no full window, the text must stand at START and in no other place.
pub fn find(lines: &[&str], start: u32, end: u32, proof: &str) -> Found {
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
    if let Some((k, window)) = window
        && let Ok(k) = k.parse::<usize>()
    {
        let rolling = Rolling::of(lines);
        let mut places = (0..(lines.len() + 1).saturating_sub(len))
            .filter(|&p| rolling.window(p, len, k) == window && holds(lines, p, len, base));
        match (places.next(), places.next()) {
            (Some(p), None) => return Found::At(p as u32 + 1),
            (Some(_), Some(_)) => return Found::Several,
            (None, _) => {}
        }
    }
    if !holds(lines, at, len, base) {
        // the text can be elsewhere: it is not at the place that was shown
        return Found::Gone;
    }
    let texts: Vec<&str> = lines.iter().map(|l| bare(l)).collect();
    if twins(&texts, at, len).is_empty() {
        Found::At(start)
    } else {
        Found::Several
    }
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
        let text = crate::ledger::lines(file, start, end);
        let mut handle = Handle::of(path, symbol, &text, start, end);
        handle.hash = proof_of(file, start, end, handle.hash);
        handle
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
