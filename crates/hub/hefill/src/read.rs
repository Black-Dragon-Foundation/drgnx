//! `code op=read` (spec §5.1, plan Task 8): the text an agent gets for a range of a file, given what its session was sent
//! before. [`read`] is pure (the ledger and the file's text in, the answer and what to record out); [`through`] runs it
//! over the agent's ledger in the store: it judges, answers, and records what it sent, all in the caller's transaction.
//!
//! An answer is, in order: for each part of the range, its lines as the file has them (new; numbered on request), one
//! line (unchanged since a call) or the diff (changed since a call); then `@A-B HASH…`, the range and the proof of the
//! whole range as it is now (left out when every part was unchanged: the lines say it; `PATH@A-B HASH…` for a read by a
//! name); then `more: lines A-B` when the default cut the range.
//!
//! A large range is answered folded where the caller asks for it ([`Asked::fold`], [`crate::fold`]): the lines that are
//! sent are recorded, and no proof is given, so no change can name lines that the agent did not see.

use crate::fold::{self, Def, Piece, Shape};
use crate::handle::{Checkout, Handle, Index};
use crate::ledger::{Kind, Sent, diff, judge, lines, unchanged_text};
use crate::seen::{Put, SeenEvent, SeenState, ledger_of, state_of, transition};

/// What the last line of a folded answer says.
pub const FOLDED: &str =
    "folded (no proof): read a body by `lines` or `symbol`, or send `full: true` for every line";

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
    ledger: &[Sent],
    t: &Target,
    file: &str,
    asked: Asked<'_>,
    limit: Option<u32>,
    now: u64,
    max_calls: u64,
) -> Result<Outcome, Failure> {
    let Asked {
        fresh,
        at,
        fold: defs,
        numbers,
        ..
    } = asked;
    let total = file.split_inclusive('\n').count() as u32;
    if t.start > total {
        return Err(Failure::Refused(format!(
            "{} has {total} lines; lines {}-{} are past its end",
            t.path, t.start, t.end
        )));
    }
    let wanted_end = t.end.min(total);
    // the default cut: only the lines that are sent are judged, and the rest is named
    let mut end = match limit {
        Some(n) if n > 0 => wanted_end.min(t.start.saturating_add(n - 1)),
        _ => wanted_end,
    };
    let shape = match defs {
        Some(defs) => fold::shape(&t.path, file, t.start, end, defs),
        None => Shape::Full,
    };
    if let Shape::Cut(last) = shape {
        end = last;
    }
    let sent = Target {
        symbol: if end == wanted_end {
            t.symbol.clone()
        } else {
            None
        },
        end,
        ..t.clone()
    };
    let parts = judge(ledger, &t.path, t.start, end, file, now, max_calls);
    let lost = if fresh {
        parts
            .iter()
            .filter_map(|p| match &p.kind {
                Kind::New => None,
                Kind::Unchanged { call, .. } | Kind::Changed { call, .. } => Some(*call),
            })
            .max()
    } else {
        None
    };
    if let Shape::Folded { pieces, more } = shape {
        let unchanged = !fresh
            && parts
                .iter()
                .all(|p| matches!(p.kind, Kind::Unchanged { .. }));
        if !unchanged {
            let mut outcome = folded(&t.path, file, &pieces, numbers);
            // past the fold's bound, or past the bound of the lines of one read
            if let Some(from) = more.or((end < wanted_end).then_some(end + 1)) {
                outcome
                    .text
                    .push_str(&format!("\nmore: lines {from}-{wanted_end}"));
            }
            outcome.lost = lost;
            return Ok(outcome);
        }
    }
    let mut out: Vec<String> = Vec::new();
    let mut every_part_unchanged = !fresh;
    for p in &parts {
        match &p.kind {
            Kind::Unchanged { call, handle } if !fresh => {
                out.push(unchanged_text(p.start, p.end, *call, handle, at));
            }
            Kind::Changed { old_text, .. } if !fresh => {
                every_part_unchanged = false;
                let new = lines(file, p.start, p.end);
                out.extend(diff(old_text, &new, p.start).lines().map(str::to_owned));
            }
            _ => {
                every_part_unchanged = false;
                push_lines(&mut out, file, p.start, p.end, numbers);
            }
        }
    }
    let mut puts = Vec::new();
    if !every_part_unchanged {
        let handle = handle_of(&sent, file);
        // the one line that says the range: with the path when the caller asked by a name and does not know it
        let path = t.symbol.as_ref().map(|_| sent.path.as_str());
        out.push(match at {
            Some(at) => {
                let key = Index::new(file).short_key(sent.start, sent.end);
                at.short_line(path, &handle, key)
            }
            None => format!("{}@{}-{}", path.unwrap_or_default(), sent.start, sent.end),
        });
        puts.push(Put {
            text: lines(file, sent.start, sent.end),
            handle,
        });
    }
    if end < wanted_end {
        out.push(format!("more: lines {}-{}", end + 1, wanted_end));
    }
    Ok(Outcome {
        text: out.join("\n"),
        puts,
        lost,
    })
}

/// The folded answer of PIECES: the lines that are sent, each run of them recorded as seen, and one line for each body.
/// With no NUMBERS each run starts with `@A-B`, so that a place among the signatures is still known.
fn folded(path: &str, file: &str, pieces: &[Piece], numbers: bool) -> Outcome {
    let index = Index::new(file);
    let (mut out, mut puts) = (Vec::new(), Vec::new());
    for piece in pieces {
        match *piece {
            Piece::Lines(from, to) => {
                if !numbers {
                    out.push(format!("@{from}-{to}"));
                }
                push_lines(&mut out, file, from, to, numbers);
                puts.push(Put {
                    handle: index.handle(path, None, from, to),
                    text: index.text(from, to),
                });
            }
            Piece::Body { from, to, bytes } => out.push(format!(
                "… {from}-{to} folded: {} lines, {:.1} KB",
                to - from + 1,
                bytes as f64 / 1000.0
            )),
        }
    }
    out.push(FOLDED.to_owned());
    Outcome {
        text: out.join("\n"),
        puts,
        lost: None,
    }
}

/// The lines START to END of FILE onto OUT, as they are in the file (without their line ends); with NUMBERS each as
/// `N: text`.
fn push_lines(out: &mut Vec<String>, file: &str, start: u32, end: u32, numbers: bool) {
    let text = lines(file, start, end);
    for (n, line) in (start..).zip(text.split_inclusive('\n')) {
        let line = line.strip_suffix('\n').unwrap_or(line);
        let line = line.strip_suffix('\r').unwrap_or(line);
        out.push(match numbers {
            true => format!("{n}: {line}"),
            false => line.to_owned(),
        });
    }
}

/// How a read under a key is to be answered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Asked<'a> {
    /// The caller says that it lost what it was sent.
    pub fresh: bool,
    /// More than one agent can ask under the key and the request does not say which, so every line of the range is
    /// answered ([`crate::ledger::may_serve_many`]).
    pub whole: bool,
    /// The checkout that the answer's proof is for; none when it is not known, and the answer then has no proof.
    pub at: Option<&'a Checkout>,
    /// The definitions of the file, for a caller that wants a large range folded; none: every line.
    pub fold: Option<&'a [Def]>,
    /// A number on each line.
    pub numbers: bool,
}

/// [`read`] for the agent KEY, over its ledger in the store: the ledger is read, the read is judged, and what it sent is
/// recorded (and, for a `fresh` read, what the client lost is dropped) in the caller's transaction.
pub fn through(
    c: &urdr::Connection,
    key: &str,
    t: &Target,
    file: &str,
    asked: Asked<'_>,
    limit: Option<u32>,
    max_calls: u64,
) -> Result<String, Failure> {
    let calls = match state_of(c, key)? {
        Some(SeenState::Open { calls } | SeenState::Reset { calls, .. }) => calls,
        None => 0,
    };
    let ledger = ledger_of(c, key)?;
    let mut outcome = read(&ledger, t, file, asked, limit, calls + 1, max_calls)?;
    if asked.whole {
        let fresh = Asked {
            fresh: true,
            ..asked
        };
        let all = read(&[], t, file, fresh, limit, calls + 1, max_calls)?;
        (outcome.text, outcome.puts) = (all.text, all.puts);
    }
    if let Some(call) = outcome.lost {
        transition(c, key, SeenEvent::Lost { call })?;
    }
    transition(
        c,
        key,
        SeenEvent::Sent {
            entries: outcome.puts,
            keep: max_calls,
        },
    )?;
    Ok(outcome.text)
}

/// The handle of the whole range of T, as FILE holds it now.
pub fn handle_of(t: &Target, file: &str) -> Handle {
    Handle::in_file(&t.path, t.symbol.as_deref(), file, t.start, t.end)
}
#[cfg(test)]
mod tests;
