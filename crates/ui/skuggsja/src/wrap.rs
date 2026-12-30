//! Soft wrap: where a line of TEXT breaks when a row holds COLS cells. A break is always between grapheme clusters
//! (never inside a family emoji or a letter with its accent), and each row holds at least one cluster, so a cluster wider
//! than the row cannot loop. A tab is measured from the start of its row. A text of words, whose letters are not all one
//! width, breaks after a blank ([`Words`]).

use crate::tabs;
use unicode_segmentation::UnicodeSegmentation;

/// How wide the letters of a text of words are, logical px: the printable characters of ASCII, and one cell of any other
/// character. With them a line breaks between two words, and inside one only when the word has no room in a row.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Words {
    pub ascii: [f32; 95],
    pub other: f32,
}

impl Words {
    fn of(&self, g: &str) -> f32 {
        match g.as_bytes() {
            [c @ 0x20..=0x7e] => self.ascii[usize::from(*c - 0x20)],
            _ => self.other * tabs::width(g) as f32,
        }
    }

    /// The chars of TEXT (as indices) where each row after the first starts, in rows WIDTH wide. The blanks after a word
    /// stay in its row, also past the edge.
    pub fn breaks(&self, text: &str, width: f32) -> Vec<usize> {
        let mut out = Vec::new();
        let (mut start, mut x, mut idx) = (0usize, 0.0f32, 0usize);
        // where the word that is read now starts, and how wide the row is up to there
        let mut word = (0usize, 0.0f32);
        for g in text.graphemes(true) {
            let blank = g.chars().all(char::is_whitespace);
            let w = self.of(g);
            if !blank && x + w > width && idx > start {
                let (at, before) = if word.0 > start { word } else { (idx, x) };
                out.push(at);
                x -= before;
                start = at;
                word = (at, 0.0);
            }
            x += w;
            idx += g.chars().count();
            if blank {
                word = (idx, x);
            }
        }
        out
    }
}

/// The chars of TEXT (as indices) where each row after the first starts. Empty when the text fits one row.
pub fn breaks(text: &str, cols: u32, tab_width: u32) -> Vec<usize> {
    let cols = cols.max(1);
    // plain ASCII with no tab: every char is one cell, so the rows are COLS chars each
    if text.is_ascii() && !text.contains('\t') {
        return (cols as usize..text.len()).step_by(cols as usize).collect();
    }
    let mut out = Vec::new();
    let (mut col, mut idx) = (0u32, 0usize);
    for g in text.graphemes(true) {
        let mut w = if g == "\t" {
            tabs::tab_cells(col, tab_width)
        } else {
            tabs::width(g)
        };
        if col > 0 && col + w > cols {
            out.push(idx);
            col = 0;
            if g == "\t" {
                w = tabs::tab_cells(0, tab_width);
            }
        }
        col += w;
        idx += g.chars().count();
    }
    out
}
