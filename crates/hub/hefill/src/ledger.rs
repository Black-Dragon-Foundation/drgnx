//! What to answer for a read, given what the session was sent before (the seen ledger, spec §5.1). Pure: the ledger's
//! entries and the file's current text in, the parts of the wanted range out. [`crate::seen`] keeps the entries.
//!
//! A part of the range is `New` (never sent, expired, or changed with its old text gone: send it in full), `Unchanged`
//! (sent at a call, and its lines are the same now: one short line) or `Changed` (sent at a call, and its lines differ:
//! a diff against the old text).

use crate::handle::{Checkout, Handle};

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
pub fn lines(file: &str, start: u32, end: u32) -> String {
    let skip = start.saturating_sub(1) as usize;
    let take = (end as usize + 1).saturating_sub(start.max(1) as usize);
    file.split_inclusive('\n').skip(skip).take(take).collect()
}

/// What one line of the wanted range is, before the lines are grouped into parts.
#[derive(Clone, PartialEq, Eq)]
enum Verdict {
    New,
    /// Unchanged since the entry at this place of the ledger.
    Unchanged(usize),
    /// Changed since the entry at this place of the ledger; the old line.
    Changed(usize, String),
}

impl Verdict {
    /// Whether the next line belongs to the part of this one.
    fn same_part(&self, other: &Verdict) -> bool {
        match (self, other) {
            (Verdict::New, Verdict::New) => true,
            (Verdict::Unchanged(a), Verdict::Unchanged(b)) => a == b,
            (Verdict::Changed(a, _), Verdict::Changed(b, _)) => a == b,
            _ => false,
        }
    }
}

/// The parts of the read of PATH lines START to END, whose file text is FILE now, as the call NOW; ENTRIES older than
/// MAX_CALLS calls are no entries. The parts are in line order and cover the range as far as the file goes.
pub fn judge(
    ledger: &[Sent],
    path: &str,
    start: u32,
    end: u32,
    file: &str,
    now: u64,
    max_calls: u64,
) -> Vec<Part> {
    let now_lines: Vec<&str> = file.split_inclusive('\n').collect();
    let last = end.min(now_lines.len() as u32);
    // the entries that count, newest call first; a range with no text left is proved by its hash alone
    let mut live: Vec<(usize, &Sent)> = ledger
        .iter()
        .enumerate()
        .filter(|(_, s)| s.handle.path == path && now.saturating_sub(s.call) < max_calls)
        .collect();
    live.sort_by_key(|(i, s)| (std::cmp::Reverse(s.call), std::cmp::Reverse(*i)));
    let whole_same: Vec<bool> = ledger
        .iter()
        .map(|s| {
            s.text.is_none()
                && crate::handle::hash_of(&lines(file, s.handle.start, s.handle.end))
                    == s.handle.text_hash()
        })
        .collect();
    let verdict = |n: u32| -> Verdict {
        let Some((i, s)) = live
            .iter()
            .find(|(_, s)| (s.handle.start..=s.handle.end).contains(&n))
        else {
            return Verdict::New;
        };
        let now_line = now_lines[n as usize - 1];
        match &s.text {
            None if whole_same[*i] => Verdict::Unchanged(*i),
            None => Verdict::New,
            Some(text) => match text
                .split_inclusive('\n')
                .nth((n - s.handle.start) as usize)
            {
                Some(old) if old == now_line => Verdict::Unchanged(*i),
                Some(old) => Verdict::Changed(*i, old.to_owned()),
                None => Verdict::New,
            },
        }
    };
    let mut parts: Vec<(Part, Verdict)> = Vec::new();
    for n in start.max(1)..=last {
        let v = verdict(n);
        if let Some((part, first)) = parts.last_mut()
            && first.same_part(&v)
        {
            part.end = n;
            if let (Kind::Changed { old_text, .. }, Verdict::Changed(_, line)) =
                (&mut part.kind, &v)
            {
                old_text.push_str(line);
            }
            continue;
        }
        let kind = match &v {
            Verdict::New => Kind::New,
            Verdict::Unchanged(i) => Kind::Unchanged {
                call: ledger[*i].call,
                handle: ledger[*i].handle.clone(),
            },
            Verdict::Changed(i, line) => Kind::Changed {
                call: ledger[*i].call,
                old: ledger[*i].handle.clone(),
                old_text: line.clone(),
            },
        };
        parts.push((
            Part {
                start: n,
                end: n,
                kind,
            },
            v,
        ));
    }
    parts.into_iter().map(|(p, _)| p).collect()
}

/// Whether the calls under the session key KEY can come from more than one agent: one connection of an outside agent
/// carries its main agent and every agent that it started, and a tool call does not say which of them it is. No key is
/// known to have one agent only, so every key can. What the hub was sent or has sent under such a key is no proof of
/// what the caller saw: a read answers its text, and a change takes only a place that carries its own proof.
pub fn may_serve_many(_key: &str) -> bool {
    true
}

/// TEXT with each line behind its number, the first of them FIRST, as a read shows them.
pub fn numbered(text: &str, first: u32) -> String {
    text.lines()
        .zip(first..)
        .map(|(line, n)| format!("{n}: {line}"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// The one line that answers an unchanged part: the lines, the call, the handle and the way back to the text.
pub fn unchanged_text(
    start: u32,
    end: u32,
    call: u64,
    handle: &Handle,
    at: Option<&Checkout>,
) -> String {
    let named = at.map_or_else(String::new, |at| format!(" ({})", handle.text(at)));
    format!("{start}-{end} unchanged since call {call}{named}; read fresh=true for the text")
}

/// The unified diff of OLD to NEW with no context lines; FIRST is the line of the range's first line in the file.
pub fn diff(old: &str, new: &str, first: u32) -> String {
    let d = similar::TextDiff::from_lines(old, new);
    let (old_lines, new_lines) = (d.old_slices(), d.new_slices());
    let mut out = String::new();
    // the places are counted here: the library's own places are wrong when it moved an insertion over a deletion
    // (`spor::diff` has the whole story; this crate does not know the streams)
    let (mut old_at, mut new_at) = (first, first);
    for op in d.ops() {
        let (tag, o, n) = op.as_tag_tuple();
        let (old_line, new_line) = (old_at, new_at);
        old_at += o.len() as u32;
        new_at += n.len() as u32;
        if tag == similar::DiffTag::Equal {
            continue;
        }
        out.push_str(&format!(
            "@@ -{old_line},{} +{new_line},{} @@\n",
            o.len(),
            n.len()
        ));
        for (mark, side) in [('-', &old_lines[o]), ('+', &new_lines[n])] {
            for line in side {
                out.push(mark);
                out.push_str(line);
                if !line.ends_with('\n') {
                    out.push('\n');
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests;
