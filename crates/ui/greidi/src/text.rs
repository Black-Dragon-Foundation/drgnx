//! A node's name from text: runs of white space become one space, and the ends are trimmed (what a screen reader reads).

/// TEXT as a node's name.
pub fn name(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}
