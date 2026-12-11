//! The native matcher of `ui.match`: the query's letters appear in the text in order (a subsequence), any case. An
//! empty query matches everything.

/// Whether TEXT matches QUERY.
pub(crate) fn matches(text: &str, query: &str) -> bool {
    let mut t = text.chars().flat_map(char::to_lowercase);
    query
        .chars()
        .flat_map(char::to_lowercase)
        .all(|q| t.any(|c| c == q))
}

#[cfg(test)]
mod tests {
    use super::matches;

    #[test]
    fn letters_in_order_match_in_any_case() {
        assert!(matches("file-19.rs", "9"));
        assert!(matches("Main.rs", "mrs"));
        assert!(matches("anything", ""));
        assert!(!matches("main.rs", "sm"));
    }
}
