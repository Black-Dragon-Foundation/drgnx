//! `code op=read` (spec §5.1, plan Task 8): the text an agent gets for a range of a file, given what its session was sent
//! before. [`read`] is pure (the ledger and the file's text in, the answer and what to record out); [`through`] runs it
//! over the agent's ledger in the store: it judges, answers, and records what it sent, all in the caller's transaction.
//!
//! An answer is, in order: for each part of the range, its lines with line numbers (new), one line (unchanged since a
//! call) or the diff (changed since a call); then `handle: H:…`, the handle of the whole range as it is now (left out when
//! every part was unchanged: the lines say it); then `more: lines A-B` when the default cut the range.

use crate::handle::Handle;
use crate::ledger::Sent;
use crate::seen::Put;

/// A range of a file that a read is about.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    pub path: String,
    /// The definition the range is, when it is one.
    pub symbol: Option<String>,
    /// The first line (1-based) and the last line (in the range).
    pub start: u32,
    pub end: u32,
}

/// What a read answers, and what the ledger is to be told.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Outcome {
    pub text: String,
    /// The ranges this answer sent in full or as a diff: they are seen now.
    pub puts: Vec<Put>,
    /// A `fresh` read of a range the ledger said was sent at this call: the client lost it, so that call's entries and
    /// the older ones are dropped.
    pub lost: Option<u64>,
}

/// Why a read answers no text.
#[derive(Debug)]
pub enum Failure {
    /// The ask names no lines (the range is past the end of the file, say): the words for the agent.
    Refused(String),
    /// The store failed.
    Store(urdr::Error),
}

impl From<urdr::Error> for Failure {
    fn from(e: urdr::Error) -> Failure {
        Failure::Store(e)
    }
}

/// The text of the read of T in FILE, as the call NOW, with LEDGER as it is. LIMIT cuts the range to that many lines (the
/// default of a read that names no lines and no symbol); MAX_CALLS is the bound of `workbench.seen-max-calls`. FRESH
/// answers every line, whatever the ledger says.
pub fn read(
    _ledger: &[Sent],
    _t: &Target,
    _file: &str,
    _fresh: bool,
    _limit: Option<u32>,
    _now: u64,
    _max_calls: u64,
) -> Result<Outcome, Failure> {
    Ok(Outcome {
        text: String::new(),
        puts: Vec::new(),
        lost: None,
    })
}

/// [`read`] for the agent KEY, over its ledger in the store: the ledger is read, the read is judged, and what it sent is
/// recorded (and, for a `fresh` read, what the client lost is dropped) in the caller's transaction.
pub fn through(
    _c: &urdr::Connection,
    _key: &str,
    _t: &Target,
    _file: &str,
    _fresh: bool,
    _limit: Option<u32>,
    _max_calls: u64,
) -> Result<String, Failure> {
    Ok(String::new())
}

/// The handle of the whole range of T, as FILE holds it now.
pub fn handle_of(t: &Target, file: &str) -> Handle {
    Handle::of(
        &t.path,
        t.symbol.as_deref(),
        &crate::ledger::lines(file, t.start, t.end),
        t.start,
        t.end,
    )
}

#[cfg(test)]
mod tests;
