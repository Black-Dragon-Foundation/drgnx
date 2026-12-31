//! The words of texts, and which of them go with what was typed (docs/guide/completion.md). Pure.

use std::collections::HashMap;

use mynd::view::is_word;

/// The most rows that a list has.
pub(super) const ROWS_MOST: usize = 256;
/// The fewest characters of a word of the list.
const LEAST: usize = 3;
/// The most characters of one.
const MOST: usize = 128;

/// A text that gives words.
pub(super) struct Source {
    pub text: String,
    /// The line of the file that the text starts with.
    pub first: usize,
    /// The line of the cursor in this file; none for another file, whose words stand after all of this one's.
    pub near: Option<usize>,
    /// The place of the word that is being typed, as line and column of its end: it is no word of the list.
    pub typing: Option<(usize, usize)>,
}

/// Each word of SOURCES, with how far from the cursor its nearest place is.
pub(super) fn gather(sources: &[Source]) -> HashMap<String, usize> {
    let mut all: HashMap<String, usize> = HashMap::new();
    for source in sources {
        for (i, line) in source.text.split('\n').enumerate() {
            let at = source.first + i;
            let far = source.near.map_or(usize::MAX, |n| n.abs_diff(at));
            let typing = source.typing.filter(|t| t.0 == at).map(|t| t.1);
            let (mut start, mut column, mut letters) = (None, 0, 0);
            for (byte, c) in line.char_indices().chain([(line.len(), ' ')]) {
                if is_word(c) {
                    start.get_or_insert(byte);
                    letters += 1;
                } else if let Some(from) = start.take() {
                    let word = &line[from..byte];
                    let digit = word.starts_with(|c: char| c.is_ascii_digit());
                    if (LEAST..=MOST).contains(&letters) && !digit && typing != Some(column) {
                        match all.get_mut(word) {
                            Some(best) => *best = far.min(*best),
                            None => {
                                all.insert(word.to_owned(), far);
                            }
                        }
                    }
                    letters = 0;
                }
                column += 1;
            }
        }
    }
    all
}

/// Whether TYPED is made of the first letters of the parts of WORD (`nw` for `next_wait` and `NextWait`).
fn of_parts(word: &str, typed: &str) -> bool {
    let mut left = typed.chars().flat_map(char::to_lowercase).peekable();
    let mut matching = false;
    let mut before = '_';
    let mut first = true;
    for c in word.chars() {
        let starts = c != '_' && (before == '_' || (c.is_uppercase() && !before.is_uppercase()));
        before = c;
        if c == '_' {
            continue;
        }
        if starts {
            matching = true;
        }
        if matching && left.peek().is_some_and(|t| c.to_lowercase().eq([*t])) {
            left.next();
        } else if first {
            return false;
        } else {
            matching = false;
        }
        first = false;
    }
    left.peek().is_none()
}

/// Whether WORD goes with what was typed: its start, in any case, or the first letters of its parts.
pub(super) fn goes(word: &str, typed: &str) -> bool {
    word.to_lowercase().starts_with(&typed.to_lowercase()) || of_parts(word, typed)
}

/// The words of ALL that go with TYPED, the best first: the same case at the start, then any case, then the parts; in
/// each of these the near one before the far one.
pub(super) fn rank(all: &HashMap<String, usize>, typed: &str) -> Vec<String> {
    let low = typed.to_lowercase();
    let mut found: Vec<(u8, usize, &str)> = all
        .iter()
        .filter_map(|(word, far)| {
            let class = if word.starts_with(typed) {
                0
            } else if word.to_lowercase().starts_with(&low) {
                1
            } else if of_parts(word, typed) {
                2
            } else {
                return None;
            };
            Some((class, *far, word.as_str()))
        })
        .collect();
    found.sort_unstable();
    found.truncate(ROWS_MOST);
    found.into_iter().map(|(_, _, w)| w.to_owned()).collect()
}

#[cfg(test)]
mod tests {
    //! test-pattern: unit

    use super::*;

    fn of(text: &str, typing: Option<(usize, usize)>) -> HashMap<String, usize> {
        gather(&[Source {
            text: text.to_owned(),
            first: 0,
            near: Some(0),
            typing,
        }])
    }

    #[test]
    fn the_word_that_is_typed_is_no_word_of_the_list() {
        let all = of("next_wait 12abc ab\nnex", Some((1, 3)));
        assert_eq!(rank(&all, "nex"), ["next_wait"]);
        let all = of("nex\nnex", Some((1, 3)));
        assert_eq!(rank(&all, "nex"), ["nex"]);
    }

    #[test]
    fn the_case_comes_before_the_parts_and_near_before_far() {
        let all = of("NextWave\nnext_wait\nnewest new_width", None);
        assert_eq!(
            rank(&all, "ne"),
            ["next_wait", "new_width", "newest", "NextWave"]
        );
        assert_eq!(rank(&all, "nw"), ["NextWave", "next_wait", "new_width"]);
        assert!(rank(&all, "xt").is_empty());
    }
}
