//! The places of a text in a buffer, read part by part: no copy of the whole text is made.

use std::ops::Range;

use memchr::memmem::Finder;

use crate::buffer::Buffer;
use crate::rope::Rope;

/// How many bytes are read at a time.
const PART: usize = 256 * 1024;

/// The byte places of a text, from the start on; two never share a byte.
struct Found<'a> {
    rope: &'a Rope,
    text: Finder<'static>,
    /// The bytes that were read last, where they start in the rope, and how far in them the search is.
    part: Vec<u8>,
    start: usize,
    at: usize,
    end: usize,
}

impl Iterator for Found<'_> {
    type Item = Range<usize>;

    fn next(&mut self) -> Option<Range<usize>> {
        let n = self.text.needle().len();
        if n == 0 {
            return None;
        }
        loop {
            if let Some(i) = self.text.find(&self.part[self.at..]) {
                let from = self.start + self.at + i;
                self.at += i + n;
                return Some(from..from + n);
            }
            let read = self.start + self.part.len();
            if read >= self.end {
                return None;
            }
            // a place may start in the last bytes of this part and end in the next one
            let from = (self.start + self.at).max(read.saturating_sub(n - 1));
            let to = from.saturating_add(PART.max(2 * n)).min(self.end);
            self.part = self.rope.bytes_in(from..to).ok()?;
            (self.start, self.at) = (from, 0);
        }
    }
}

impl Buffer {
    /// Where TEXT is whole in CHARS (all in chars), in the order of the text; of places that share a char the first one.
    pub fn find(&self, text: &str, chars: Range<usize>) -> impl Iterator<Item = Range<usize>> {
        let rope = self.rope();
        let len = text.chars().count();
        let found = Found {
            rope,
            text: Finder::new(text).into_owned(),
            part: Vec::new(),
            start: rope.offset_of_char(chars.start),
            at: 0,
            end: rope.offset_of_char(chars.end),
        };
        found.map(move |r| {
            let from = rope.char_of_offset(r.start);
            from..from + len
        })
    }
}
