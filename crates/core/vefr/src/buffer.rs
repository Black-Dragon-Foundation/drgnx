//! The buffer: a rope (owned chunks, or a mapped file with edits over it) plus the edits' bookkeeping: the local
//! version, and the window of recent edits that anchors move through. A pure model: no thread, no I/O (the map's open
//! is `mapped.rs`), no store. Positions are chars everywhere, as in `skra`'s events.

use crate::anchor::Window;
use crate::rope::Rope;
use crate::stamp::{Applied, Edit, Stamp};

pub struct Buffer {
    rope: Rope,
    version: u64,
    window: Window,
}

impl Buffer {
    pub(crate) fn from_rope(rope: Rope) -> Buffer {
        Buffer {
            rope,
            version: 0,
            window: Window::default(),
        }
    }

    /// A buffer over `b`, owned. Text that is not valid UTF-8 is kept as it is; a char is then a lead byte.
    pub fn from_bytes(b: &[u8]) -> Buffer {
        Buffer::from_rope(Rope::from_bytes(b))
    }

    pub fn rope(&self) -> &Rope {
        &self.rope
    }

    /// The text as it is now, for another thread to read. It shares the text and knows no anchor of this buffer.
    pub fn view(&self) -> Buffer {
        Buffer::from_rope(self.rope.clone())
    }

    /// A copy that goes on from this one: it shares the text, it knows the anchors of this buffer, and an edit of it is
    /// none of this one. For a change that is only shown.
    pub fn fork(&self) -> Buffer {
        Buffer {
            rope: self.rope.clone(),
            version: self.version,
            window: self.window.clone(),
        }
    }

    pub(crate) fn window(&self) -> &Window {
        &self.window
    }

    pub fn len_chars(&self) -> usize {
        self.rope.char_len()
    }

    pub fn len_bytes(&self) -> usize {
        self.rope.len()
    }

    /// The number of lines (an empty text has one).
    pub fn lines(&self) -> usize {
        self.rope.summary().lines.row as usize + 1
    }

    /// The byte offset of char `c` (the end when `c` is past it).
    pub fn char_to_byte(&self, c: usize) -> usize {
        self.rope.offset_of_char(c)
    }

    /// The char offset of byte `b` (the end when `b` is past it; inside a char, that char's start).
    pub fn byte_to_char(&self, b: usize) -> usize {
        self.rope.char_of_offset(b)
    }

    /// The chars of line `row` (from 0) without its newline; `None` past the last line.
    pub fn line_chars(&self, row: usize) -> Option<std::ops::Range<usize>> {
        let r = self.rope.line_range(u32::try_from(row).ok()?)?;
        Some(self.rope.char_of_offset(r.start)..self.rope.char_of_offset(r.end))
    }

    /// The line (from 0) that holds char `c`.
    pub fn line_of_char(&self, c: usize) -> usize {
        self.rope.row_of_offset(self.rope.offset_of_char(c)) as usize
    }

    /// The text of the chars in `chars`, clamped to the text. Invalid UTF-8 shows as U+FFFD.
    pub fn slice(&self, chars: std::ops::Range<usize>) -> String {
        let len = self.len_chars();
        let (s, e) = (chars.start.min(len), chars.end.min(len));
        if s >= e {
            return String::new();
        }
        let bytes = self
            .rope
            .bytes_in(self.rope.offset_of_char(s)..self.rope.offset_of_char(e))
            .unwrap_or_default();
        String::from_utf8_lossy(&bytes).into_owned()
    }

    /// How many edits this buffer has applied. An anchor and `Applied.local_version` count in it.
    pub fn local_version(&self) -> u64 {
        self.version
    }

    /// Applies `e`, made under the stamp `s`. `Invalid` when it reaches past the end of the text.
    pub fn apply(&mut self, e: Edit, s: Stamp) -> villa::Result<Applied> {
        let len = self.len_chars();
        let end = e.at.checked_add(e.del).filter(|end| *end <= len);
        let Some(end) = end else {
            return Err(villa::Error::invalid(format!(
                "the edit at {} for {} chars reaches past the end of the text ({len} chars)",
                e.at, e.del
            )));
        };
        let deleted = self.slice(e.at..end);
        let (b0, b1) = (
            self.rope.offset_of_char(e.at),
            self.rope.offset_of_char(end),
        );
        self.rope.replace(b0..b1, e.ins.as_bytes())?;
        self.version += 1;
        self.window.push(e.at, e.del, e.ins.chars().count());
        Ok(Applied {
            stamp: s,
            edit: e,
            deleted,
            local_version: self.version,
        })
    }
}
