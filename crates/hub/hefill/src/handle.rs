//! A handle names a range of a file's text: its path, the symbol it is (if it is one), its first and last line (1-based,
//! both in the range) and a hash of the range's bytes. The hub sends a handle with every `code` answer and keeps the ones
//! it sent as the seen ledger ([`crate::ledger`]). The text form is written only by [`Handle::fmt`] and read only by
//! [`Handle::parse`].

use serde::{Deserialize, Serialize};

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
pub fn hash_of(_text: &str) -> String {
    "000000000000".to_owned()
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
        String::new()
    }

    /// The handle a text form names; none for any other text.
    pub fn parse(_s: &str) -> Option<Handle> {
        None
    }
}

#[cfg(test)]
mod tests;
