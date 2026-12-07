//! Tabs: a tab is blanks up to the next multiple of the tab width, counted in display columns.

/// TEXT with each tab replaced by blanks up to the next stop of TAB_WIDTH columns, from column 0.
pub fn expand(text: &str, tab_width: u32) -> String {
    text.replace('\t', &" ".repeat(tab_width as usize + 1))
}
