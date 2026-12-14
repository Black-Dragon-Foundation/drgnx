//! What to answer for a read, given what the session was sent before (the seen ledger, spec §5.1). Pure: the ledger's
//! entries and the file's current text in, the parts of the wanted range out. [`crate::seen`] keeps the entries.
//!
//! A part of the range is `New` (never sent, expired, or changed with its old text gone: send it in full), `Unchanged`
//! (sent at a call, and its lines are the same now: one short line) or `Changed` (sent at a call, and its lines differ:
//! a diff against the old text).

use crate::handle::Handle;

/// One range that was sent to the session, and the call that sent it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sent {
    pub handle: Handle,
    /// The number of the call that sent it (1, 2, … in the session).
    pub call: u64,
    /// The text that was sent, when the store still has it.
    pub text: Option<String>,
}

/// What a part of a read is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Never sent, expired, or changed with its old text gone.
    New,
    /// Sent at CALL as HANDLE; its lines are the same now.
    Unchanged { call: u64, handle: Handle },
    /// Sent at CALL as OLD; its lines differ now. OLD_TEXT is what was sent for these lines.
    Changed {
        call: u64,
        old: Handle,
        old_text: String,
    },
}

/// A run of lines START to END of the wanted range and what the ledger says of it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Part {
    pub start: u32,
    pub end: u32,
    pub kind: Kind,
}

/// The lines START to END (1-based, both in) of FILE, each with its line end.
pub fn lines(_file: &str, _start: u32, _end: u32) -> String {
    String::new()
}

/// The parts of the read of PATH lines START to END, whose file text is FILE now, as the call NOW; ENTRIES older than
/// MAX_CALLS calls are no entries. The parts are in line order and cover the range as far as the file goes.
pub fn judge(
    _ledger: &[Sent],
    _path: &str,
    start: u32,
    end: u32,
    _file: &str,
    _now: u64,
    _max_calls: u64,
) -> Vec<Part> {
    vec![Part {
        start,
        end,
        kind: Kind::New,
    }]
}

/// The one line that answers an unchanged part: the lines, the call, the handle and the way back to the text.
pub fn unchanged_text(_start: u32, _end: u32, _call: u64, _handle: &Handle) -> String {
    String::new()
}

/// The unified diff of OLD to NEW with no context lines; FIRST is the line of the range's first line in the file.
pub fn diff(_old: &str, _new: &str, _first: u32) -> String {
    String::new()
}

#[cfg(test)]
mod tests;
