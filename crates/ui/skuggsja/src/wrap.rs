//! Soft wrap: where a line of text breaks into rows of at most COLS display columns, on grapheme clusters.

/// The char indices of TEXT where a new row starts (the first row's start, 0, is not listed). A row holds whole grapheme
/// clusters; a wide cluster (CJK, emoji) takes two columns, a tab runs to the next multiple of TAB_WIDTH of its row.
pub fn breaks(_text: &str, _cols: u32, _tab_width: u32) -> Vec<usize> {
    vec![usize::MAX]
}
