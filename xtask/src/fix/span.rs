//! Byte offsets of `syn` spans: a span knows a line and a column (in characters), a diagnostic knows a byte.

use std::ops::Range;

use proc_macro2::{LineColumn, Span};

/// The line starts of a text.
pub struct Lines<'a> {
    text: &'a str,
    starts: Vec<usize>,
}

impl<'a> Lines<'a> {
    pub fn new(text: &'a str) -> Lines<'a> {
        let mut starts = vec![0];
        starts.extend(text.match_indices('\n').map(|(i, _)| i + 1));
        Lines { text, starts }
    }

    /// The byte offset of a position.
    pub fn offset(&self, p: LineColumn) -> usize {
        let Some(&line_start) = self.starts.get(p.line.saturating_sub(1)) else {
            return self.text.len();
        };
        let rest = &self.text[line_start..];
        let col = rest
            .char_indices()
            .nth(p.column)
            .map_or(rest.len(), |(i, _)| i);
        line_start + col
    }

    /// The bytes a span covers.
    pub fn range(&self, s: Span) -> Range<usize> {
        let start = self.offset(s.start());
        start..self.offset(s.end()).max(start)
    }

    /// The line (1 based) that holds a byte offset.
    pub fn line_of(&self, offset: usize) -> usize {
        self.starts.partition_point(|&s| s <= offset)
    }

    pub fn text(&self) -> &'a str {
        self.text
    }
}
