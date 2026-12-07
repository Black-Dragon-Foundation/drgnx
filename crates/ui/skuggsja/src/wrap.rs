//! Soft wrap: where a line of TEXT breaks when a row holds COLS cells. A break is always between grapheme clusters
//! (never inside a family emoji or a letter with its accent), and each row holds at least one cluster, so a cluster wider
//! than the row cannot loop. A tab is measured from the start of its row.

use crate::tabs;
use unicode_segmentation::UnicodeSegmentation;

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
