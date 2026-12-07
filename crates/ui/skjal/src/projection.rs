//! One text projection for every view kind: what search, copy, selection and the accessibility tree read. A document,
//! a set of excerpts and a live output each answer for rows of text.

use std::ops::Range;

use crate::document::Document;

/// Rows of text, each with its newline (the last row of a text may have none). Rows past the end are empty.
pub trait TextProjection {
    /// The text of the rows in `rows`.
    fn text(&self, rows: Range<usize>) -> String;

    /// How many rows there are (an empty text has one).
    fn len_rows(&self) -> usize;
}

/// The rows of `text` in `rows`, each with its newline.
pub(crate) fn rows_of(text: &str, rows: Range<usize>) -> String {
    text.split_inclusive('\n')
        .skip(rows.start)
        .take(rows.end.saturating_sub(rows.start))
        .collect()
}

impl TextProjection for Document {
    /// A mapped file that changed under the document projects no text (its edits cannot be read against it).
    fn text(&self, rows: Range<usize>) -> String {
        let rope = self.buffer().rope();
        let at = |r: usize| {
            u32::try_from(r)
                .ok()
                .and_then(|r| rope.offset_for_row(r))
                .unwrap_or(rope.len())
        };
        let (start, end) = (at(rows.start), at(rows.end));
        if start >= end {
            return String::new();
        }
        rope.bytes_in(start..end)
            .map(|b| String::from_utf8_lossy(&b).into_owned())
            .unwrap_or_default()
    }

    fn len_rows(&self) -> usize {
        self.buffer().lines()
    }
}

/// A live output (a terminal's or a task's lines): text that is not a document's.
#[derive(Clone, Debug, Default)]
pub struct Output {
    lines: Vec<String>,
}

impl Output {
    pub fn new() -> Output {
        Output::default()
    }

    /// Adds one line (without its newline).
    pub fn push_line(&mut self, line: &str) {
        self.lines.push(line.to_string());
    }
}

impl TextProjection for Output {
    fn text(&self, rows: Range<usize>) -> String {
        self.lines
            .iter()
            .skip(rows.start)
            .take(rows.end.saturating_sub(rows.start))
            .flat_map(|l| [l.as_str(), "\n"])
            .collect()
    }

    fn len_rows(&self) -> usize {
        self.lines.len().max(1)
    }
}
