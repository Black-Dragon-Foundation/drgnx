//! A handle names a range of a file's text: its path, the symbol it is (if it is one), its first and last line (1-based,
//! both in the range) and a hash of the range's bytes. The hub sends a handle with every `code` answer and keeps the ones
//! it sent as the seen ledger ([`crate::ledger`]). The text form is written only by [`Handle::fmt`] and read only by
//! [`Handle::parse`].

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
    /// [`hash_of`] the range's text.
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
        if hash.len() != 2 * HASH_BYTES || !hash.bytes().all(|c| c.is_ascii_hexdigit()) {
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
