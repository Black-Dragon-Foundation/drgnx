//! The cursor of a one-line text: where it goes and what it selects. It moves by the letters that a person sees
//! (grapheme clusters) and by the words of the file view ([`crate::view`]'s classes). Positions are byte offsets on
//! the boundaries of letters; text in the right-to-left script moves in its order of reading, as in a file.

use std::ops::Range;
use unicode_segmentation::UnicodeSegmentation as _;

use crate::view::class;

/// A selection: the cursor is HEAD, the other end ANCHOR (the same with nothing selected).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Cut {
    pub anchor: usize,
    pub head: usize,
}

impl Cut {
    pub fn at(at: usize) -> Cut {
        Cut {
            anchor: at,
            head: at,
        }
    }

    /// The selected bytes; empty with nothing selected.
    pub fn range(self) -> Range<usize> {
        self.anchor.min(self.head)..self.anchor.max(self.head)
    }

    pub fn is_empty(self) -> bool {
        self.anchor == self.head
    }
}

/// A move of the cursor.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Move {
    Left,
    Right,
    WordLeft,
    WordRight,
    Start,
    End,
}

/// CUT of TEXT after the move WHAT; EXTEND keeps the other end where it is. Without it a selection ends at its own
/// side for Left and Right.
pub fn moved(text: &str, cut: Cut, what: Move, extend: bool) -> Cut {
    let from = cut.range();
    let head = match what {
        Move::Left if !extend && !cut.is_empty() => from.start,
        Move::Right if !extend && !cut.is_empty() => from.end,
        Move::Left => left(text, cut.head),
        Move::Right => right(text, cut.head),
        Move::WordLeft => word_left(text, cut.head),
        Move::WordRight => word_right(text, cut.head),
        Move::Start => 0,
        Move::End => text.len(),
    };
    Cut {
        anchor: if extend { cut.anchor } else { head },
        head,
    }
}

/// Upper, lower, or each word with a capital first letter.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Case {
    Upper,
    Lower,
    Capital,
}

/// TEXT in the case that CASE says.
pub(crate) fn cased(text: &str, case: Case) -> String {
    match case {
        Case::Upper => text.to_uppercase(),
        Case::Lower => text.to_lowercase(),
        Case::Capital => text
            .split_word_bounds()
            .map(|w| {
                let mut letters = w.graphemes(true);
                let first = letters.next().map(str::to_uppercase).unwrap_or_default();
                first + &letters.as_str().to_lowercase()
            })
            .collect(),
    }
}

/// An edit of a one-line text that is no typing: exchanges, case, and the other end of the selection.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Tweak {
    SwapLetters,
    SwapWords,
    SwapEnds,
    Case(Case),
    /// Delete up to and with the next place of this letter; nothing when it is not there.
    CutTo(char),
}

/// The first word from FROM: a run of letters and digits.
fn word_from(text: &str, from: usize) -> Option<Range<usize>> {
    let rest = &text[from..];
    let start = from + rest.find(|c| class(c) == 1)?;
    let end = text[start..]
        .find(|c| class(c) != 1)
        .map_or(text.len(), |i| start + i);
    Some(start..end)
}

/// The word that AT is in or after.
fn word_to(text: &str, at: usize) -> Option<Range<usize>> {
    let (i, c) = text[..at]
        .char_indices()
        .rev()
        .find(|(_, c)| class(*c) == 1)?;
    let last = i + c.len_utf8();
    let start = text[..last]
        .char_indices()
        .rev()
        .find(|(_, c)| class(*c) != 1)
        .map_or(0, |(i, c)| i + c.len_utf8());
    let end = text[last..]
        .find(|c| class(c) != 1)
        .map_or(text.len(), |i| last + i);
    Some(start..end)
}

/// TEXT and CUT after TWEAK; none when it has nothing to do.
pub fn tweaked(text: &str, cut: Cut, tweak: Tweak) -> Option<(String, Cut)> {
    let mut now = text.to_owned();
    let after = match tweak {
        Tweak::CutTo(letter) => {
            let from = cut.range().start;
            let at = from + text[from..].find(letter)?;
            now.replace_range(from..at + letter.len_utf8(), "");
            Cut::at(from)
        }
        Tweak::SwapEnds => Cut {
            anchor: cut.head,
            head: cut.anchor,
        },
        Tweak::SwapLetters => {
            let head = cut.head;
            let (mid, end) = if head == text.len() {
                (left(text, head), head)
            } else {
                (head, right(text, head))
            };
            let start = left(text, mid);
            if start >= mid || mid >= end {
                return None;
            }
            let turned = format!("{}{}", &text[mid..end], &text[start..mid]);
            now.replace_range(start..end, &turned);
            Cut::at(end)
        }
        Tweak::SwapWords => {
            let one = word_to(text, cut.head)?;
            let two = word_from(text, one.end)?;
            let turned = format!(
                "{}{}{}",
                &text[two.clone()],
                &text[one.end..two.start],
                &text[one.clone()]
            );
            now.replace_range(one.start..two.end, &turned);
            Cut::at(two.end)
        }
        Tweak::Case(case) => {
            let at = if cut.is_empty() {
                let word = word_at(text, cut.head).range();
                if word.end > cut.head {
                    cut.head..word.end
                } else {
                    word_from(text, cut.head)?
                }
            } else {
                cut.range()
            };
            let new = cased(&text[at.clone()], case);
            now.replace_range(at.clone(), &new);
            let end = at.start + new.len();
            if cut.is_empty() {
                Cut::at(end)
            } else {
                Cut {
                    anchor: at.start,
                    head: end,
                }
            }
        }
    };
    Some((now, after))
}

/// The boundary of letters before AT.
pub fn left(text: &str, at: usize) -> usize {
    text[..at]
        .grapheme_indices(true)
        .next_back()
        .map_or(0, |(i, _)| i)
}

/// The boundary of letters after AT.
pub fn right(text: &str, at: usize) -> usize {
    text[at..]
        .graphemes(true)
        .next()
        .map_or(text.len(), |g| at + g.len())
}

/// The start of the run of one class that ends before AT, blanks before the cursor passed over.
pub fn word_left(text: &str, at: usize) -> usize {
    let mut chars = text[..at].char_indices().rev().peekable();
    while chars.peek().is_some_and(|(_, c)| class(*c) == 0) {
        chars.next();
    }
    let Some(&(_, first)) = chars.peek() else {
        return 0;
    };
    let mut start = at;
    for (i, c) in chars {
        if class(c) != class(first) {
            break;
        }
        start = i;
    }
    start
}

/// The end of the run of one class that starts after AT, blanks after the cursor passed over.
pub fn word_right(text: &str, at: usize) -> usize {
    let mut chars = text[at..].char_indices().peekable();
    while chars.peek().is_some_and(|(_, c)| class(*c) == 0) {
        chars.next();
    }
    let Some(&(_, first)) = chars.peek() else {
        return text.len();
    };
    chars
        .find(|(_, c)| class(*c) != class(first))
        .map_or(text.len(), |(i, _)| at + i)
}

/// What a double click at AT selects: the run of one class there, else the one that ends there.
pub fn word_at(text: &str, at: usize) -> Cut {
    let here = text[at..].chars().next();
    let c = here.or_else(|| text[..at].chars().next_back());
    let Some(of) = c.map(class) else {
        return Cut::at(at);
    };
    let start = text[..at]
        .char_indices()
        .rev()
        .take_while(|(_, c)| class(*c) == of)
        .last()
        .map_or(at, |(i, _)| i);
    let end = text[at..]
        .char_indices()
        .find(|(_, c)| class(*c) != of)
        .map_or(text.len(), |(i, _)| at + i);
    Cut {
        anchor: start,
        head: end,
    }
}

#[cfg(test)]
mod tests {
    //! test-pattern: pure (D): a text and a place in, a place out.
    use super::*;

    #[test]
    fn a_move_goes_by_what_a_person_sees_as_one_letter() {
        // e with a combining accent, a flag of two code points, a Hebrew letter
        let text = "ae\u{301}\u{1f1ee}\u{1f1f3}\u{5d0}";
        let mut at = 0;
        let mut seen = vec![0];
        while at < text.len() {
            at = right(text, at);
            seen.push(at);
        }
        assert_eq!(seen, [0, 1, 4, 12, 14]);
        assert_eq!(left(text, 14), 12);
        assert_eq!(left(text, 4), 1);
        assert_eq!(left(text, 0), 0);
    }

    #[test]
    fn a_move_by_word_passes_the_blanks_and_stops_at_signs() {
        let text = "one two_2.. (x)";
        assert_eq!(word_right(text, 0), 3);
        assert_eq!(word_right(text, 3), 9);
        assert_eq!(word_right(text, 9), 11);
        assert_eq!(word_left(text, 15), 14);
        assert_eq!(word_left(text, 12), 9);
        assert_eq!(word_left(text, 4), 0);
        assert_eq!(word_left(text, 0), 0);
        assert_eq!(word_right(text, text.len()), text.len());
    }

    #[test]
    fn a_selection_ends_at_its_side_and_grows_with_extend() {
        let text = "abc def";
        let cut = moved(text, Cut::at(7), Move::WordLeft, true);
        assert_eq!(cut, Cut { anchor: 7, head: 4 });
        assert_eq!(moved(text, cut, Move::Left, false), Cut::at(4));
        assert_eq!(moved(text, cut, Move::Right, false), Cut::at(7));
        assert_eq!(
            moved(text, cut, Move::Start, true),
            Cut { anchor: 7, head: 0 }
        );
        assert_eq!(moved(text, cut, Move::End, false), Cut::at(7));
    }

    #[test]
    fn a_double_click_takes_the_word() {
        let text = "abc  def";
        assert_eq!(word_at(text, 1), Cut { anchor: 0, head: 3 });
        assert_eq!(word_at(text, 8), Cut { anchor: 5, head: 8 });
        assert_eq!(word_at(text, 3), Cut { anchor: 3, head: 5 });
        assert_eq!(word_at("", 0), Cut::at(0));
    }
}
