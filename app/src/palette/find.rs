//! How a typed text fits the words of a row: a command's title, or a file's name. No regard to case.

/// How well it fits, the best one first.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub(super) enum Fit {
    /// The words are the text.
    Whole,
    /// The words start with it.
    Start,
    /// One of the words starts with it.
    Word,
    /// Each word of the text is somewhere in them.
    Inside,
}

/// The end of TEXT (in lower case) in WORDS, when it stands there from the byte FROM on.
fn ends(words: &str, from: usize, text: &str) -> Option<usize> {
    let mut left = text;
    for (i, c) in words[from..].char_indices() {
        if left.is_empty() {
            return Some(from + i);
        }
        for l in c.to_lowercase() {
            left = left.strip_prefix(l)?;
        }
    }
    left.is_empty().then_some(words.len())
}

/// Where TEXT (in lower case) stands in WORDS, at the start of a word when there is such a place; and whether it is one.
fn find(words: &str, text: &str) -> Option<((usize, usize), bool)> {
    let mut inside = None;
    let mut before = None::<char>;
    for (i, c) in words.char_indices() {
        if let Some(end) = ends(words, i, text) {
            if !before.is_some_and(char::is_alphanumeric) {
                return Some(((i, end), true));
            }
            inside.get_or_insert((i, end));
        }
        before = Some(c);
    }
    inside.map(|at| (at, false))
}

/// How TEXT (trimmed, in lower case, not empty) fits WORDS, and the bytes of WORDS where it stands.
pub(super) fn fit(words: &str, text: &str) -> Option<(Fit, Vec<(usize, usize)>)> {
    if let Some((at, word)) = find(words, text) {
        let whole = words.trim_end_matches('\u{2026}').len();
        let fit = match (at, word) {
            ((0, end), _) if end >= whole => Fit::Whole,
            ((0, _), _) => Fit::Start,
            (_, true) => Fit::Word,
            (_, false) => Fit::Inside,
        };
        return Some((fit, vec![at]));
    }
    let mut marks = Vec::new();
    for part in text.split_whitespace() {
        marks.push(find(words, part)?.0);
    }
    marks.sort_unstable();
    Some((Fit::Inside, marks))
}

/// Whether NAME has the letters of TEXT (in lower case), in their order.
pub(super) fn has_letters(name: &str, text: &str) -> bool {
    let mut name = name.chars().flat_map(char::to_lowercase);
    text.chars()
        .filter(|c| !c.is_whitespace())
        .all(|c| name.any(|n| n == c))
}

#[cfg(test)]
mod tests {
    //! test-pattern: table

    use super::*;

    fn kind(words: &str, text: &str) -> Option<Fit> {
        fit(words, text).map(|(fit, _)| fit)
    }

    /// Proves: the whole title is better than its start, that better than a word in it, and that better than a part of a
    /// word.
    #[test]
    fn a_text_fits_whole_then_at_the_start_then_at_a_word_then_inside() {
        assert_eq!(kind("Open folder\u{2026}", "open folder"), Some(Fit::Whole));
        assert_eq!(kind("Open folder\u{2026}", "open"), Some(Fit::Start));
        assert_eq!(kind("Close the dock", "dock"), Some(Fit::Word));
        assert_eq!(kind("Undock", "dock"), Some(Fit::Inside));
        assert_eq!(kind("Go to a line", "line go"), Some(Fit::Inside));
        assert_eq!(kind("Go to a line", "file"), None);
    }

    /// Proves: the places are bytes of the words, also after letters of more than one byte.
    #[test]
    fn the_places_are_bytes_of_the_words() {
        assert_eq!(fit("\u{c9}t\u{e9} Save", "save").unwrap().1, [(6, 10)]);
        assert_eq!(fit("\u{c9}t\u{e9}", "\u{e9}t").unwrap().1, [(0, 3)]);
    }

    /// Proves: letters count in their order only.
    #[test]
    fn the_letters_of_a_name_count_in_their_order() {
        assert!(has_letters("README.md", "rdm"));
        assert!(!has_letters("main.rs", "read"));
    }
}
