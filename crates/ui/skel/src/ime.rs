//! The text around the cursor that an input method is told about: a `&str` the caller gives, and the cursor and the
//! selection's other end (the anchor) as 0-based character offsets into it. The protocols want other units (UTF-8
//! bytes on Wayland's text-input-v3); they are derived here, never kept.

/// Who changed the text that an input method is told about.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Cause {
    /// The input method's own commit or delete.
    InputMethod,
    #[default]
    Other,
}

/// The text around the cursor, the cursor and the anchor (characters of `text`; equal without a selection).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Surrounding {
    pub text: String,
    pub cursor: usize,
    pub anchor: usize,
}

/// The byte offset of character CHARS of TEXT (past the end: the text's length).
fn byte_of(text: &str, chars: usize) -> usize {
    text.char_indices()
        .nth(chars)
        .map_or(text.len(), |(b, _)| b)
}

/// The character at byte offset BYTES of TEXT, rounded down to a character boundary.
fn char_of(text: &str, bytes: usize) -> usize {
    text.char_indices().take_while(|(b, _)| *b < bytes).count()
}

impl Surrounding {
    /// A surrounding text from byte offsets (each rounded down to a character boundary).
    pub fn from_bytes(text: &str, cursor: usize, anchor: usize) -> Surrounding {
        Surrounding {
            text: text.to_string(),
            cursor: char_of(text, cursor),
            anchor: char_of(text, anchor),
        }
    }

    /// The cursor and the anchor as byte offsets into `text` (past its end: its length).
    pub fn byte_offsets(&self) -> (usize, usize) {
        (
            byte_of(&self.text, self.cursor),
            byte_of(&self.text, self.anchor),
        )
    }

    /// The selection: its first character and its length (the cursor, empty, without one).
    pub fn selected(&self) -> (usize, usize) {
        (
            self.cursor.min(self.anchor),
            self.cursor.abs_diff(self.anchor),
        )
    }

    /// The selection's text, empty without one.
    pub fn selected_text(&self) -> String {
        let (l, n) = self.selected();
        self.substring(l, n).map(|(s, _)| s).unwrap_or_default()
    }

    /// The part of (`location`, `length`) inside the text and the range it covers; `None` when nothing of it is.
    pub fn substring(&self, location: usize, length: usize) -> Option<(String, (usize, usize))> {
        let total = self.text.chars().count();
        let end = location.saturating_add(length).min(total);
        if location >= end {
            return None;
        }
        let got: String = self
            .text
            .chars()
            .skip(location)
            .take(end - location)
            .collect();
        Some((got, (location, end - location)))
    }
}
