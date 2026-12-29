//! Tabs and cells. A column is one cell of the code font; a wide char (CJK, an emoji) is two, and a tab is blanks up to
//! the next multiple of the tab width. Every width here counts grapheme clusters, so a family emoji is one cluster of two
//! cells and an accent on a letter adds none.

use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthChar;

/// The cells of one grapheme cluster that is not a tab: 1 or 2. A cluster with an emoji variation selector is 2, a
/// cluster whose first char has no width (a control char, a lone accent) is 1.
pub fn width(cluster: &str) -> u32 {
    let Some(first) = cluster.chars().next() else {
        return 0;
    };
    if first.is_ascii() {
        return 1;
    }
    if cluster.contains('\u{fe0f}') {
        return 2;
    }
    u32::try_from(first.width().unwrap_or(1))
        .unwrap_or(1)
        .clamp(1, 2)
}

/// The cells of a tab that starts at column COL.
pub fn tab_cells(col: u32, tab_width: u32) -> u32 {
    let w = tab_width.max(1);
    w - col % w
}

/// The columns TEXT takes from column 0, tabs expanded.
pub fn cols(text: &str, tab_width: u32) -> u32 {
    cols_from(text, 0, tab_width)
}

/// The column where TEXT ends when it starts at column COL, tabs expanded.
pub fn cols_from(text: &str, mut col: u32, tab_width: u32) -> u32 {
    if text.is_ascii() && !text.contains('\t') {
        return col.saturating_add(u32::try_from(text.len()).unwrap_or(u32::MAX));
    }
    for g in text.graphemes(true) {
        col += if g == "\t" {
            tab_cells(col, tab_width)
        } else {
            width(g)
        };
    }
    col
}

/// TEXT with each tab replaced by blanks up to the next stop of TAB_WIDTH columns, from column 0.
pub fn expand(text: &str, tab_width: u32) -> String {
    if !text.contains('\t') {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len() + 8);
    let mut col = 0u32;
    for g in text.graphemes(true) {
        if g == "\t" {
            let n = tab_cells(col, tab_width);
            out.extend(std::iter::repeat_n(' ', n as usize));
            col += n;
        } else {
            out.push_str(g);
            col += width(g);
        }
    }
    out
}

/// For each char of TEXT (and one more for its end), the index in `expand(text)` where the char starts: a char that is
/// after a tab is moved by the blanks that tab became.
pub fn offsets(text: &str, tab_width: u32) -> Vec<usize> {
    let mut out = Vec::with_capacity(text.len() + 1);
    let (mut col, mut at) = (0u32, 0usize);
    for g in text.graphemes(true) {
        if g == "\t" {
            out.push(at);
            let n = tab_cells(col, tab_width);
            col += n;
            at += n as usize;
        } else {
            for _ in g.chars() {
                out.push(at);
                at += 1;
            }
            col += width(g);
        }
    }
    out.push(at);
    out
}
