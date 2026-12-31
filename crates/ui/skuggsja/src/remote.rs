//! The colours of a text that a closed process of the hub makes, for a language whose parser is not ours. The editor
//! never runs that parser: it keeps the pieces that came, moves them through the edits, and says which rows it drew and
//! has none for. A row has its colours at one version of the text, so an old answer never stands on new text by place.

use crate::highlight::Wake;
use mot::Token;
use std::cell::RefCell;
use std::collections::BTreeSet;
use std::ops::Range;
use vefr::{Buffer, Moved, Rope};

/// A row is asked for also when the row this far above or below it has no colour yet.
const AHEAD: u32 = 40;
/// Around each wanted row this many rows are asked for with it.
const MARGIN: u32 = 80;
/// The most rows one question asks for.
pub const ROWS_MOST: u32 = 1000;
/// The most rows of pieces that one text keeps: past them all go, and what is drawn is asked again.
const LINES_MOST: usize = 8000;

/// One piece of a row as the process answers: its first char and its chars in the row, and its token.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Piece {
    pub start: u32,
    pub len: u32,
    pub token: Token,
}

/// The pieces of one row, in chars of the text, in the order they paint.
struct Line {
    chars: Range<usize>,
    spans: Vec<(Range<usize>, Token)>,
}

/// What the editor holds of the colours of one text.
pub struct Remote {
    /// The version of the text that `lines` and `rope` stand on.
    version: u64,
    rope: Rope,
    /// In the order of the text; no two meet.
    lines: Vec<Line>,
    /// The rows that were answered for `version`.
    covered: BTreeSet<u32>,
    /// The rows that a draw asked for and has none for at `version`.
    wanted: RefCell<BTreeSet<u32>>,
    wake: Wake,
}

/// Where RANGE is after the edit M: what comes in at its end belongs to it, what comes in at its start does not.
fn moved(range: &mut Range<usize>, m: &Moved) {
    let (at, gone) = (m.at, m.at + m.del);
    let start = if range.start >= gone {
        range.start - m.del + m.ins
    } else if range.start >= at {
        at + m.ins
    } else {
        range.start
    };
    let end = if range.end >= gone {
        range.end - m.del + m.ins
    } else {
        range.end.min(at)
    };
    *range = start..end.max(start);
}

fn rows_of(rope: &Rope) -> u32 {
    rope.row_of_offset(rope.len()) + 1
}

impl Remote {
    pub(crate) fn new(buf: &Buffer, wake: Wake) -> Remote {
        Remote {
            version: buf.local_version(),
            rope: buf.rope().clone(),
            lines: Vec::new(),
            covered: BTreeSet::new(),
            wanted: RefCell::default(),
            wake,
        }
    }

    /// The version and the text that the pieces stand on: what a question is about.
    pub fn text(&self) -> (u64, &Rope) {
        (self.version, &self.rope)
    }

    /// The pieces move with the text of BUF; the rows are to be asked for again.
    pub(crate) fn sync(&mut self, buf: &Buffer) {
        if buf.local_version() == self.version {
            return;
        }
        match buf.edits_since(self.version) {
            Ok(edits) => {
                for line in &mut self.lines {
                    for m in &edits {
                        moved(&mut line.chars, m);
                        for (span, _) in &mut line.spans {
                            moved(span, m);
                        }
                    }
                }
            }
            // a text that does not remember that version has no colour
            Err(_) => self.lines.clear(),
        }
        if self.lines.len() > LINES_MOST {
            self.lines.clear();
        }
        self.version = buf.local_version();
        self.rope = buf.rope().clone();
        self.covered.clear();
        self.wanted.get_mut().clear();
    }

    /// The pieces of the chars CHARS, relative to their first; a draw that finds none asks for them.
    pub(crate) fn spans(&self, chars: Range<usize>) -> Vec<(Range<usize>, Token)> {
        self.want(chars.start);
        let first = self.lines.partition_point(|l| l.chars.end <= chars.start);
        let mut out = Vec::new();
        for line in self.lines[first..]
            .iter()
            .take_while(|l| l.chars.start < chars.end)
        {
            for (span, token) in &line.spans {
                let (start, end) = (span.start.max(chars.start), span.end.min(chars.end));
                if start < end {
                    out.push((start - chars.start..end - chars.start, *token));
                }
            }
        }
        out
    }

    fn want(&self, at: usize) {
        let row = self
            .rope
            .row_of_offset(self.rope.offset_of_char(at.min(self.rope.char_len())));
        let last = rows_of(&self.rope) - 1;
        let mut new = false;
        let mut wanted = self.wanted.borrow_mut();
        for row in [row, row.saturating_sub(AHEAD), (row + AHEAD).min(last)] {
            if !self.covered.contains(&row) {
                new |= wanted.insert(row);
            }
        }
        drop(wanted);
        if new {
            (self.wake)();
        }
    }

    /// Whether a draw asked for rows that have no colour.
    pub fn waits(&self) -> bool {
        !self.wanted.borrow().is_empty()
    }

    /// The ranges of rows `[first, end)` to ask for now, around what was drawn and has none: in order, at most
    /// [`ROWS_MOST`] rows. A draw asks again for what does not fit.
    pub fn take_want(&mut self) -> Vec<[u32; 2]> {
        let rows = rows_of(&self.rope);
        let mut out: Vec<[u32; 2]> = Vec::new();
        let mut count = 0;
        for row in std::mem::take(self.wanted.get_mut()) {
            let from = out
                .last()
                .map_or(0, |r| r[1])
                .max(row.saturating_sub(MARGIN));
            for near in from..row.saturating_add(MARGIN + 1).min(rows) {
                if count == ROWS_MOST {
                    return out;
                }
                if self.covered.contains(&near) {
                    continue;
                }
                count += 1;
                match out.last_mut() {
                    Some(r) if r[1] == near => r[1] = near + 1,
                    _ => out.push([near, near + 1]),
                }
            }
        }
        out
    }

    /// The answer to the question for the ranges ASKED of the text ROPE at VERSION: the pieces of each row of ROWS go
    /// in, moved through the edits of BUF since then. A row that was asked and left out with a later one there has none;
    /// the ones after the last answered row are asked again.
    pub fn apply(
        &mut self,
        buf: &Buffer,
        version: u64,
        rope: &Rope,
        asked: &[[u32; 2]],
        rows: &[(u32, Vec<Piece>)],
    ) {
        self.sync(buf);
        let now = version == self.version;
        let since = if now {
            Vec::new()
        } else {
            match buf.edits_since(version) {
                Ok(edits) => edits,
                Err(_) => return,
            }
        };
        for (row, pieces) in rows {
            let Some(bytes) = rope.line_range(*row) else {
                continue;
            };
            let mut chars = rope.char_of_offset(bytes.start)..rope.char_of_offset(bytes.end);
            let mut spans: Vec<(Range<usize>, Token)> = pieces
                .iter()
                .map(|p| {
                    let start = (chars.start + p.start as usize).min(chars.end);
                    let end = (start + p.len as usize).min(chars.end);
                    (start..end, p.token)
                })
                .collect();
            for m in &since {
                moved(&mut chars, m);
                for (span, _) in &mut spans {
                    moved(span, m);
                }
            }
            let from = self.lines.partition_point(|l| l.chars.end < chars.start);
            let mut to = from;
            while let Some(l) = self.lines.get(to)
                && l.chars.start <= chars.end
            {
                to += 1;
            }
            // a row that only touches the new one stays
            let meets = |l: &Line| {
                l.chars.start == chars.start
                    || (l.chars.start < chars.end && chars.start < l.chars.end)
            };
            let mut near: Vec<Line> = self.lines.drain(from..to).filter(|l| !meets(l)).collect();
            near.push(Line { chars, spans });
            near.sort_by_key(|l| (l.chars.start, l.chars.end));
            self.lines.splice(from..from, near);
        }
        if now {
            let last = rows.iter().map(|(row, _)| *row).max();
            for row in asked.iter().flat_map(|[a, z]| *a..*z) {
                if last.is_none_or(|last| row <= last) {
                    self.covered.insert(row);
                }
            }
        }
    }

    /// Every row is to be asked for again, and the pieces stay until the answers come (a new process of the same text).
    pub fn ask_again(&mut self) {
        self.covered.clear();
        self.wanted.get_mut().clear();
    }

    /// No piece is kept (the text must not be shown with them any more).
    pub fn forget(&mut self) {
        self.lines.clear();
        self.ask_again();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use vefr::{Edit, Stamp, WriterKey};

    fn change(buf: &mut Buffer, at: usize, del: usize, ins: &str) {
        let from = buf.char_to_byte(at);
        let gone = buf.char_to_byte(at + del) - from;
        buf.apply(
            Edit {
                at: from,
                del: gone,
                ins: ins.into(),
            },
            Stamp {
                writer: WriterKey([1; 16]),
                seq: 1,
            },
        )
        .unwrap();
    }

    fn one() -> Vec<(u32, Vec<Piece>)> {
        let piece = Piece {
            start: 1,
            len: 2,
            token: Token::Kw,
        };
        vec![(1, vec![piece])]
    }

    /// The chars of row 1 that have a piece, and the text there.
    fn painted(remote: &Remote, buf: &Buffer) -> String {
        let row = buf.line_chars(1).unwrap();
        let spans = remote.spans(row.clone());
        spans
            .iter()
            .map(|(s, _)| buf.slice(row.start + s.start..row.start + s.end))
            .collect()
    }

    /// Catches: pieces of an old answer painted by place on the text that is there now.
    #[test]
    fn old_colours_never_stand_on_new_text() {
        let asked = [[0, 2]];
        // edits before the row, in it before the piece, inside the piece, after it, and after the row
        for (at, del, ins, want) in [
            (0, 0, "zz\n", None),
            (0, 1, "", Some("bc")),
            (4, 0, "yy", Some("bc")),
            (6, 0, "_", Some("b_c")),
            // "cd" goes: "b" is not new text, and keeps its colour
            (6, 2, "", Some("b")),
            // typed at the end of the piece: it takes its colour; typed one char later: it does not
            (7, 0, "!", Some("bc!")),
            (8, 0, "!", Some("bc")),
        ] {
            let mut buf = Buffer::from_bytes(b"one\nabcd\n");
            let mut remote = Remote::new(&buf, Arc::new(|| {}));
            let (version, rope) = remote.text();
            let rope = rope.clone();
            // the answer comes after the edit, in this order and then in the other one
            change(&mut buf, at, del, ins);
            remote.apply(&buf, version, &rope, &asked, &one());
            let row = usize::from(want.is_none()) + 1;
            let chars = buf.line_chars(row).unwrap();
            let got: String = remote
                .spans(chars.clone())
                .iter()
                .map(|(s, _)| buf.slice(chars.start + s.start..chars.start + s.end))
                .collect();
            assert_eq!(got, want.unwrap_or("bc"), "{at} {del} {ins:?} late");

            let mut buf = Buffer::from_bytes(b"one\nabcd\n");
            let mut remote = Remote::new(&buf, Arc::new(|| {}));
            let (version, rope) = remote.text();
            let rope = rope.clone();
            remote.apply(&buf, version, &rope, &asked, &one());
            assert_eq!(painted(&remote, &buf), "bc");
            change(&mut buf, at, del, ins);
            remote.sync(&buf);
            let chars = buf.line_chars(row).unwrap();
            let got: String = remote
                .spans(chars.clone())
                .iter()
                .map(|(s, _)| buf.slice(chars.start + s.start..chars.start + s.end))
                .collect();
            assert_eq!(got, want.unwrap_or("bc"), "{at} {del} {ins:?} early");
        }
    }

    /// Catches: a draw that wakes without end, and a question for rows that were answered.
    #[test]
    fn a_row_with_colours_is_not_asked_again_until_the_text_changes() {
        let mut buf = Buffer::from_bytes(b"one\nabcd\n");
        let mut remote = Remote::new(&buf, Arc::new(|| {}));
        remote.spans(0..3);
        let want = remote.take_want();
        assert_eq!(want, [[0, 3]]);
        let (version, rope) = remote.text();
        let rope = rope.clone();
        let rows: Vec<(u32, Vec<Piece>)> = (0..3).map(|r| (r, Vec::new())).collect();
        remote.apply(&buf, version, &rope, &want, &rows);
        remote.spans(0..3);
        assert!(!remote.waits());
        change(&mut buf, 0, 0, "x");
        remote.sync(&buf);
        remote.spans(0..4);
        assert_eq!(remote.take_want(), [[0, 3]]);
    }
}
