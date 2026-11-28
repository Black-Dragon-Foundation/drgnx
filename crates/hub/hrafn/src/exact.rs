//! The exact engine: text and regular expressions over a snapshot's files (one-engine design §3a.3).
//!
//! - **What it reads.** Every file of the [`Snapshot`] the one admission lets the caller see ([`visible_name`]), parsed
//!   or not (a file over the parse cap, or one `.gitattributes` marks generated, is still searched here). Never a file
//!   the snapshot does not name, so an answer is the snapshot's and its `epoch` says which.
//! - **Which bytes.** A file's bytes on disk count only when their git blob id (sha1 of `blob <len>\0` and the bytes)
//!   is the snapshot's blob. Otherwise the door is asked once for the working tree's blob of the files that differ
//!   (`TreeGit::blobs`, which applies the conversions git does): the same blob means a conversion, and the disk bytes
//!   count. Any other is a file that changed after the snapshot: it is reported `moved`, never searched in its newer
//!   state, so no hit points into text the snapshot does not hold.
//! - **The matcher** is `grep-regex` (the regex crate's linear-time engine, as `rg` uses) and the search
//!   `grep-searcher`: line by line, or across lines when the pattern asks; CRLF lines, a UTF-8 BOM and bytes that are
//!   not UTF-8 are searched as they are. A NUL in the first 8 KiB makes the file binary: it is skipped, and said.
//! - **Complete** is true only when every visible file was searched to its end and no limit cut the hits.
//!
//! The edit set (§3a.6) is built here too: each hit as `(path, blob, range, captures, new text)`, and [`check`] lists
//! the hits a newer snapshot no longer holds. The writer that applies it lands with B2a.

use crate::door::TreeGit;
use crate::files::Caller;
#[cfg(doc)]
use crate::files::visible_name;
use crate::snapshot::Snapshot;
use std::fmt;
use std::ops::Range;
use std::path::Path;

/// How case counts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Case {
    /// Exactly as typed.
    Sensitive,
    /// Unicode simple case folding.
    Insensitive,
    /// Insensitive unless the pattern has an upper-case letter.
    #[default]
    Smart,
}

/// One exact query.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExactQuery {
    pub pattern: String,
    /// A regular expression; else the text is literal.
    pub regex: bool,
    pub case: Case,
    /// Whole words only.
    pub word: bool,
    /// A match may span lines (`\n` in the pattern); else lines are searched one by one.
    pub multiline: bool,
    /// Ignored files too: dot paths always, secret-looking names only for the user ([`visible_name`]).
    pub include_ignored: bool,
    pub caller: Caller,
    /// At most this many hits; a query cut here is not complete.
    pub limit: usize,
}

impl Default for ExactQuery {
    fn default() -> Self {
        ExactQuery {
            pattern: String::new(),
            regex: false,
            case: Case::default(),
            word: false,
            multiline: false,
            include_ignored: false,
            caller: Caller::default(),
            limit: 10_000,
        }
    }
}

/// One match.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExactHit {
    pub path: String,
    /// The snapshot's blob of the file the hit is in.
    pub blob: String,
    /// The match's first line, 1-based.
    pub line: u32,
    /// The match's bytes in the file.
    pub range: Range<usize>,
    /// The match's first line's text (lossy where it is not UTF-8), without its line end.
    pub text: String,
    /// The regular expression's groups, by number (0 is the whole match); `None` for a group that took no part.
    pub captures: Vec<Option<String>>,
}

/// Why a visible file was not searched.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Skip {
    /// A NUL in its first 8 KiB.
    Binary,
    /// It could not be read (gone, or no permission) and the door had no blob of it.
    Unreadable,
}

/// The answer, at the snapshot's epoch.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ExactAnswer {
    pub epoch: u64,
    pub hits: Vec<ExactHit>,
    /// Every visible file was searched to its end and the limit did not cut the hits.
    pub complete: bool,
    /// The files whose bytes now are not the snapshot's: not searched.
    pub moved: Vec<String>,
    pub skipped: Vec<(String, Skip)>,
}

#[derive(Debug)]
pub enum ExactError {
    /// The pattern does not compile.
    Pattern(grep_regex::Error),
    Io(std::io::Error),
}

impl fmt::Display for ExactError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ExactError::Pattern(e) => write!(f, "pattern: {e}"),
            ExactError::Io(e) => write!(f, "exact search: {e}"),
        }
    }
}

impl std::error::Error for ExactError {}

/// Search Q over SNAP's files under ROOT (the view's checkout), asking DOOR for the blobs of files whose bytes differ.
pub fn scan(
    snap: &Snapshot,
    _root: &Path,
    _door: &dyn TreeGit,
    _q: &ExactQuery,
) -> Result<ExactAnswer, ExactError> {
    Ok(ExactAnswer {
        epoch: snap.epoch,
        ..ExactAnswer::default()
    })
}

/// One edit of an edit set: the hit's bytes in the blob it was found in, and what replaces them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Edit {
    pub path: String,
    pub blob: String,
    pub range: Range<usize>,
    pub captures: Vec<Option<String>>,
    pub new_text: String,
}

/// The edits a replace over an answer makes, at the answer's epoch.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EditSet {
    pub epoch: u64,
    pub edits: Vec<Edit>,
}

/// REPLACE over ANSWER's hits: `$1`, `${name}` and `$$` as the regex crate expands them, the literal text for a query
/// that is not a regular expression.
pub fn edit_set(
    _q: &ExactQuery,
    answer: &ExactAnswer,
    _replace: &str,
) -> Result<EditSet, ExactError> {
    Ok(EditSet {
        epoch: answer.epoch,
        edits: Vec::new(),
    })
}

/// An edit a newer snapshot no longer holds the bytes of.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Conflict {
    /// The file's blob moved from WAS to NOW.
    Changed {
        path: String,
        was: String,
        now: String,
    },
    /// The file is gone from the view.
    Gone { path: String },
}

/// The edits of SET whose files NEWER holds at another blob, or not at all: each file once, in path order.
pub fn check(_set: &EditSet, _newer: &Snapshot) -> Vec<Conflict> {
    Vec::new()
}
