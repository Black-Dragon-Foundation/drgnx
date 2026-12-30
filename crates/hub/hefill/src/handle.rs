//! A handle names a range of a file's text: its path, the symbol it is (if it is one), its first and last line (1-based,
//! both in the range) and a hash of the range's bytes. The hub sends a handle with every `code` answer and keeps the ones
//! it sent as the seen ledger ([`crate::ledger`]). The text form is written only by [`Handle::fmt`] and read only by
//! [`Handle::parse`].
//!
//! **A handle names the place that was shown, not a text at a number.** With repeated text, lines added above can put
//! the same text at the same number in another place. So a handle that was made from the whole file carries a window:
//! `HASH.K.WINDOW`, the K lines on each side of the range (at least [`MOVE_K`], fewer at the start and end of the file)
//! that make it stand in one place. WINDOW is 32 bits of the hash of the window with [`MOVE_K`] lines and 32 bits of the
//! hash of the window with K lines: the first finds the places, the second compares them, so one map of a file serves
//! every K. With K = [`MOVE_K`] the two halves are one number, which is written once (the form with both halves is read
//! too). When [`MAX_K`] lines are not enough (long runs of equal lines), the handle says so
//! (`HASH.0`) and no change takes it. [`Index::find`] judges a place against a file by it.
//!
//! What each part of `H:PATH:A-B@HASH.K.WINDOW~TAG` protects: PATH, A and B say the place that was shown; HASH says
//! that the lines there still hold the text that was seen; K and WINDOW say that this is the same place among equal
//! texts, and find it when lines above it moved it; TAG says the checkout, so a handle of one worktree changes no other.
//! An [`Index`] is one file as one call reads it: each pass over it is made once, so that the handles of many places cost
//! the length of the file and not that length for each place.
//!
//! **A read ends with a short proof**, `@A-B CODE`: 12 base32 characters, 40 bits of the text of the lines and 20 bits
//! of those lines with [`MOVE_K`] lines on each side, mixed with the checkout and the path ([`Checkout::short_line`]).
//! Only a range whose text stands once in the file gets one; any other gets the long form. A text that moved is taken
//! only when the lines around it moved with it. Who takes the call takes the checkout and the path out again
//! ([`Checkout::unsalt`]), so that a proof of another checkout or another file names no lines.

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

/// The characters of a short proof, Crockford's base32: no `i`, `l`, `o` or `u`.
const ALPHABET: &[u8; 32] = b"0123456789abcdefghjkmnpqrstvwxyz";
/// The bits of a short proof that are of the text of the lines, and those that are of the lines around them too.
const TEXT_BITS: u32 = 40;
const AROUND_BITS: u32 = 20;
const TEXT_MASK: u64 = (1 << TEXT_BITS) - 1;
const AROUND_MASK: u64 = (1 << AROUND_BITS) - 1;
/// The characters of a short proof, of 5 bits each.
pub const SHORT_LEN: usize = ((TEXT_BITS + AROUND_BITS) / 5) as usize;
const SHORT_BITS: u64 = (1 << (5 * SHORT_LEN)) - 1;
/// The mark of a short proof that the checkout and the path are taken out of ([`Checkout::unsalt`]).
const OPEN: char = '=';

fn encode(mut n: u64) -> String {
    let mut out = ['0'; SHORT_LEN];
    for c in out.iter_mut().rev() {
        *c = char::from(ALPHABET[(n & 31) as usize]);
        n >>= 5;
    }
    out.iter().collect()
}

fn decode(s: &str) -> Option<u64> {
    if s.len() != SHORT_LEN {
        return None;
    }
    s.bytes().try_fold(0u64, |n, c| {
        Some((n << 5) | ALPHABET.iter().position(|&a| a == c)? as u64)
    })
}

/// Whether S is a short proof as an answer writes it.
pub fn is_short(s: &str) -> bool {
    decode(s).is_some()
}

/// What [`find`] says of a place in a file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Found {
    /// The place is here: its first line (1-based). It can differ from the number that the proof names.
    At(u32),
    /// The window names the place that starts at this line, and that is not certain enough to follow it: the text stands
    /// in another place too.
    Near(u32),
    /// The text is at the numbers that were shown, and the window stands once, at this line: which of the two is meant,
    /// no text says.
    Either(u32),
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

    /// 32 bits of [`Rolling::key`], as a handle holds it.
    fn short(&self, at: usize, len: usize, k: usize) -> u32 {
        (mix(self.key(at, len, k)) >> 32) as u32
    }
}

/// A window: the lines before and after the range that are in it, and the rolling hash of all its lines.
type Key = (usize, usize, u64);

/// One number of a window: the three of them, well mixed (splitmix64).
fn mix((before, after, run): Key) -> u64 {
    let mut x = run
        .wrapping_add((before as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15))
        .wrapping_add((after as u64).wrapping_mul(0xbf58_476d_1ce4_e5b9));
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

/// The two 32 bits of a window of a proof ([`Rolling::short`] with [`MOVE_K`] lines, and with its own K). One number is
/// both, which is the form of a window of [`MOVE_K`] lines.
fn halves(window: &str) -> Option<(u32, u32)> {
    let number = |s: &str| u32::from_str_radix(s, 16).ok();
    if window.len() == WINDOW_HEX / 2 {
        return number(window).map(|n| (n, n));
    }
    let (three, full) = window.split_at_checked(WINDOW_HEX / 2)?;
    Some((number(three)?, number(full)?))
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

/// For each window of one size, the places (from 0) where it stands. With no line on a side the key is the whole number
/// of the window, else its 32 bits ([`Rolling::short`]).
type Windows = Rc<HashMap<u64, Vec<usize>>>;

/// One file as one call reads it: its lines, and each pass over them that a handle needs, made once.
pub struct Index<'a> {
    lines: Vec<&'a str>,
    rolling: OnceCell<Rolling>,
    /// The windows of the last length that was asked for, one map with no line on a side (the text of the range) and
    /// one with [`MOVE_K`]: a call with many lengths keeps two maps, not two for each. A larger window is compared at the
    /// places of the smaller one.
    windows: [RefCell<Option<(usize, Windows)>>; 2],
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
            windows: Default::default(),
        }
    }

    /// How many places the maps of this file keep.
    #[cfg(test)]
    fn kept_entries(&self) -> usize {
        self.windows
            .iter()
            .filter_map(|slot| slot.borrow().as_ref().map(|(_, map)| map.clone()))
            .flat_map(|map| map.values().map(Vec::len).collect::<Vec<_>>())
            .sum()
    }

    fn rolling(&self) -> &Rolling {
        self.rolling.get_or_init(|| Rolling::of(&self.lines))
    }

    fn windows(&self, len: usize, k: usize) -> Windows {
        let slot = &self.windows[usize::from(k != 0)];
        if let Some((of, made)) = slot.borrow().as_ref()
            && *of == len
        {
            return made.clone();
        }
        // the old map goes before the new one is made
        slot.replace(None);
        let rolling = self.rolling();
        let places = (self.lines.len() + 1).saturating_sub(len);
        count(places);
        let mut made: HashMap<u64, Vec<usize>> = HashMap::new();
        for p in 0..places {
            let key = if k == 0 {
                mix(rolling.key(p, len, k))
            } else {
                u64::from(rolling.short(p, len, k))
            };
            made.entry(key).or_default().push(p);
        }
        let made = Rc::new(made);
        slot.replace(Some((len, made.clone())));
        made
    }

    /// Whether the text of the LEN lines at AT (from 0) stands nowhere else.
    pub(crate) fn alone(&self, at: usize, len: usize) -> bool {
        let text = mix(self.rolling().key(at, len, 0));
        self.windows(len, 0)
            .get(&text)
            .is_some_and(|p| p.len() == 1)
    }

    /// The number of the lines START to END for a short proof, of their text and of what is around them; none when the
    /// text does not stand once.
    pub fn short_key(&self, start: u32, end: u32) -> Option<u64> {
        let (start, end) = (start as usize, end as usize);
        if start == 0 || end < start || end > self.lines.len() {
            return None;
        }
        let (at, len) = (start - 1, end - start + 1);
        self.alone(at, len)
            .then(|| (self.text_part(at, len) << AROUND_BITS) | self.around_part(at, len))
    }

    fn text_part(&self, at: usize, len: usize) -> u64 {
        mix(self.rolling().key(at, len, 0)) & TEXT_MASK
    }

    fn around_part(&self, at: usize, len: usize) -> u64 {
        mix(self.rolling().key(at, len, MOVE_K)) >> (u64::BITS - AROUND_BITS)
    }

    /// The first lines (from 1) of the places of LEN lines that have the text of the short proof PROOF, with the
    /// checkout taken out; none for a proof of another form.
    pub fn short_places(&self, len: u32, proof: &str) -> Vec<u32> {
        let Some(key) = proof.strip_prefix(OPEN).and_then(decode) else {
            return Vec::new();
        };
        if len == 0 {
            return Vec::new();
        }
        let mut at: Vec<u32> = self
            .windows(len as usize, 0)
            .iter()
            .filter(|(number, _)| *number & TEXT_MASK == key >> AROUND_BITS)
            .flat_map(|(_, places)| places.iter().map(|&p| p as u32 + 1))
            .collect();
        at.sort_unstable();
        at
    }

    /// [`Index::find`] of a short proof: as of a long one, by the text and by what is around it.
    fn find_short(&self, start: u32, len: u32, proof: &str) -> Found {
        let Some(key) = proof.strip_prefix(OPEN).and_then(decode) else {
            return Found::Gone;
        };
        let text = self.short_places(len, proof);
        let near: Vec<u32> = text
            .iter()
            .copied()
            .filter(|&p| self.around_part(p as usize - 1, len as usize) == key & AROUND_MASK)
            .collect();
        let here = text.contains(&start);
        match near.as_slice() {
            [at] if *at == start => Found::At(start),
            [at] if here => Found::Either(*at),
            [at] if text.len() == 1 => Found::At(*at),
            [at] => Found::Near(*at),
            [] if here && text.len() == 1 => Found::At(start),
            // the text moved and what is around it changed too: the refusal shows where it stands now
            [] if !here && text.len() == 1 => Found::Near(text[0]),
            [] if here => Found::Several,
            [] => Found::Gone,
            _ => Found::Several,
        }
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
        let rolling = self.rolling();
        let three = rolling.short(at, len, MOVE_K);
        let windows = self.windows(len, MOVE_K);
        let near: &[usize] = windows.get(&u64::from(three)).map_or(&[], Vec::as_slice);
        let unique = |k: usize| self.places(near, at, len, k).take(2).count() == 1;
        if !unique(MAX_K) {
            return format!("{base}.0");
        }
        // a larger window of two places is equal only when the smaller one is: the fewest lines are found by halves
        let (mut low, mut high) = (MOVE_K, MAX_K);
        while low < high {
            let mid = low.midpoint(high);
            if unique(mid) {
                high = mid;
            } else {
                low = mid + 1;
            }
        }
        if low == MOVE_K {
            return format!("{base}.{low}.{three:08x}");
        }
        format!(
            "{base}.{low}.{three:08x}{:08x}",
            rolling.short(at, len, low)
        )
    }

    /// Those of the places NEAR whose window of K lines is the one of the range of LEN lines at AT.
    fn places<'b>(
        &'b self,
        near: &'b [usize],
        at: usize,
        len: usize,
        k: usize,
    ) -> impl Iterator<Item = usize> + 'b {
        let want = self.rolling().short(at, len, k);
        near.iter().copied().filter(move |&p| {
            count(1);
            self.rolling().short(p, len, k) == want
        })
    }

    /// The place that PROOF names, shown as the lines START to END, in the file as it is now:
    /// - a proof that says that it has no window (`HASH.0`) names no place;
    /// - a full window that stands once, at START, names that place;
    /// - a full window that stands once, elsewhere, while the text is at START too: in doubt, so no place
    ///   ([`Found::Either`]);
    /// - a full window that stands once, elsewhere, names that place when the text of the range stands nowhere else; else
    ///   it is [`Found::Near`] that place;
    /// - a full window in more than one place names none;
    /// - with no full window, the text must stand at START and in no other place.
    pub fn find(&self, start: u32, end: u32, proof: &str) -> Found {
        if proof.starts_with(OPEN) {
            return self.find_short(start, (end + 1).saturating_sub(start), proof);
        }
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
            && let Some((three, full)) = halves(window)
            && len <= self.lines.len()
        {
            let windows = self.windows(len, MOVE_K);
            let rolling = self.rolling();
            let mut places = windows
                .get(&u64::from(three))
                .into_iter()
                .flatten()
                .copied()
                .filter(|&p| {
                    count(1);
                    rolling.short(p, len, k) == full && holds(&self.lines, p, len, base)
                });
            match (places.next(), places.next()) {
                (Some(p), None) if p == at => return Found::At(start),
                (Some(p), None) if here => return Found::Either(p as u32 + 1),
                (Some(p), None) if self.alone(p, len) => {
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
            base && k.parse::<usize>().is_ok_and(|k| {
                k > 0
                    && (is_hex(window, WINDOW_HEX)
                        || (k == MOVE_K && is_hex(window, WINDOW_HEX / 2)))
            })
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

    /// Whether TEXT, whole lines, is the text that the proof is of.
    pub fn holds(&self, text: &str) -> bool {
        match self.hash.strip_prefix(OPEN) {
            Some(code) => {
                let index = Index::new(text);
                let part = index.text_part(0, index.line_count());
                decode(code).is_some_and(|key| key >> AROUND_BITS == part)
            }
            None => hash_of(text) == self.text_hash(),
        }
    }

    /// The text form: `H:PATH:START-END@HASH`, or `H:PATH#SYMBOL:START-END@HASH` for a symbol; in an answer for a linked
    /// worktree it ends in `~TAG`.
    pub fn text(&self, at: &Checkout) -> String {
        let path = escape(&self.path);
        let name = match &self.symbol {
            Some(s) => format!("{path}#{s}"),
            None => path,
        };
        format!(
            "H:{name}:{}-{}@{}",
            self.start,
            self.end,
            at.proof(&self.hash)
        )
    }

    /// The handle a text form names; none for any other text. Two forms: `H:PATH…` of a row, and the proof that ends a
    /// read, with the path put in front: `PATH@A-B HASH…` ([`Checkout::proof_line`]).
    pub fn parse(s: &str) -> Option<Handle> {
        let Some(rest) = s.strip_prefix("H:") else {
            return Handle::parse_proof(s);
        };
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

    /// `PATH@A-B PROOF`: the form of a read's last line with its path, with a long proof or a short one.
    fn parse_proof(s: &str) -> Option<Handle> {
        let (path, rest) = s.rsplit_once('@')?;
        let (range, hash) = rest.split_once(' ')?;
        let (start, end) = range.split_once('-')?;
        let (start, end) = (start.parse::<u32>().ok()?, end.parse::<u32>().ok()?);
        let proven =
            is_proof(hash, 2 * HASH_BYTES) || is_short(hash.strip_prefix(OPEN).unwrap_or(hash));
        if path.is_empty() || start == 0 || end < start || !proven {
            return None;
        }
        Some(Handle {
            path: path.to_owned(),
            symbol: None,
            start,
            end,
            hash: hash.to_owned(),
        })
    }
}

// A handle or a place of a linked worktree ends in `~TAG`, after its whole proof. This is the one owner of that form:
// an answer writes a handle and a place only with the [`Checkout`] it is for ([`Handle::text`], [`Checkout::place`]),
// and who takes a tag off asks [`untagged`]. No text of a file is ever searched for handles.

/// The hex characters of a checkout's tag.
const TAG_HEX: usize = 12;

/// The tag of the handles of the linked worktree at PATH (its real path).
pub fn checkout_tag(path: &str) -> String {
    let mut tag = hash_of(path);
    tag.truncate(TAG_HEX);
    tag
}

/// The checkout that an answer's handles and places are of. There is no default: a maker is told.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Checkout(Option<String>);

impl Checkout {
    /// A repository's main checkout, or a folder that git does not know: no tag.
    pub const fn main() -> Checkout {
        Checkout(None)
    }

    /// A linked worktree, with its tag ([`checkout_tag`]).
    pub fn linked(tag: String) -> Checkout {
        Checkout(Some(tag))
    }

    /// The tag; none for a main checkout.
    pub fn tag(&self) -> Option<&str> {
        self.0.as_deref()
    }

    /// The place of line LINE of PATH with its PROOF, as an answer writes it.
    pub fn place(&self, path: &str, line: u32, proof: &str) -> String {
        format!("{path}:{line}@{}", self.proof(proof))
    }

    /// The proof of H as a read ends with it: `@A-B HASH…`, and with PATH in front `PATH@A-B HASH…`, which is what
    /// `change` takes as `at`. The one writer of this form.
    pub fn proof_line(&self, path: Option<&str>, h: &Handle) -> String {
        format!(
            "{}@{}-{} {}",
            path.unwrap_or_default(),
            h.start,
            h.end,
            self.proof(&h.hash)
        )
    }

    fn proof(&self, proof: &str) -> String {
        match &self.0 {
            Some(tag) => format!("{proof}~{tag}"),
            None => proof.to_owned(),
        }
    }

    /// [`Checkout::proof_line`] in the short form when KEY ([`Index::short_key`]) is of the lines of H: `@A-B CODE`,
    /// which holds the checkout and the path too.
    pub fn short_line(&self, path: Option<&str>, h: &Handle, key: Option<u64>) -> String {
        match key {
            Some(key) => format!(
                "{}@{}-{} {}",
                path.unwrap_or_default(),
                h.start,
                h.end,
                encode(key ^ self.salt(&h.path))
            ),
            None => self.proof_line(path, h),
        }
    }

    /// S, `PATH@A-B CODE` with a short proof that a caller sent for this checkout, with the checkout and the path taken
    /// out of the proof; none for any other text.
    pub fn unsalt(&self, s: &str) -> Option<String> {
        let (head, code) = s.rsplit_once(' ')?;
        let (path, _) = head.rsplit_once('@')?;
        let code = decode(code)?;
        Some(format!("{head} {OPEN}{}", encode(code ^ self.salt(path))))
    }

    /// What the checkout and PATH put into a short proof.
    fn salt(&self, path: &str) -> u64 {
        let path = path.strip_prefix("./").unwrap_or(path);
        let digest = Sha256::digest(format!("{}\0{path}", self.tag().unwrap_or_default()));
        let mut first = [0u8; 8];
        first.copy_from_slice(&digest[..8]);
        u64::from_be_bytes(first) & SHORT_BITS
    }
}

/// S without its tag, and the tag: S as it is when it is no handle or place with a tag.
pub fn untagged(s: &str) -> (&str, Option<&str>) {
    match s.rsplit_once('~') {
        Some((plain, tag))
            if tag.len() == TAG_HEX
                && tag.bytes().all(|c| c.is_ascii_hexdigit())
                && is_proven(plain) =>
        {
            (plain, Some(tag))
        }
        _ => (s, None),
    }
}

/// Whether S, whole, is a handle or a place with the proof of its text.
pub fn is_proven(s: &str) -> bool {
    let number = |n: &str| !n.is_empty() && n.bytes().all(|c| c.is_ascii_digit());
    Handle::parse(s).is_some()
        || s.rsplit_once('@').is_some_and(|(place, proof)| {
            is_proof(proof, LINE_HASH_HEX)
                && place.rsplit_once(':').is_some_and(|(_, lines)| {
                    lines
                        .split_once('-')
                        .map_or(number(lines), |(a, b)| number(a) && number(b))
                })
        })
}

#[cfg(test)]
mod tests;
