//! How many tokens a model counts for a text, with no tokenizer: seven counts of the text, each times a factor. The
//! tests that hold what a tool's answer costs use it.
//!
//! Source of the factors: a fit against the real counts of 7,343 answers of tools, of 2026-12-29. Its middle error is
//! 2.5 %, and 9 of 10 answers are within 8.2 %.

const WORD: f64 = 1.427;
/// Each letter after the fifth of a word.
const LONG_LETTER: f64 = 0.638;
const DIGIT: f64 = 0.614;
const SIGN: f64 = 0.761;
const LINE_END: f64 = 1.352;
/// A capital after a small letter.
const HUMP: f64 = 0.193;
/// A run of two or more spaces.
const SPACES: f64 = 0.575;
/// What each answer costs beside its text.
pub const PER_ANSWER: f64 = 31.8;

/// The tokens of TEXT, without [`PER_ANSWER`].
pub fn of(text: &str) -> f64 {
    let (mut words, mut long, mut digits, mut signs, mut ends, mut humps, mut spaces) =
        (0u32, 0u32, 0u32, 0u32, 0u32, 0u32, 0u32);
    let (mut letters, mut run, mut small) = (0u32, 0u32, false);
    for c in text.chars() {
        if c.is_alphabetic() {
            letters += 1;
            words += u32::from(letters == 1);
            long += u32::from(letters > 5);
            humps += u32::from(small && c.is_uppercase());
        } else {
            letters = 0;
            digits += u32::from(c.is_numeric());
            signs += u32::from(!c.is_numeric() && !c.is_whitespace());
            ends += u32::from(c == '\n');
        }
        small = c.is_lowercase();
        run = if c == ' ' { run + 1 } else { 0 };
        spaces += u32::from(run == 2);
    }
    [
        (words, WORD),
        (long, LONG_LETTER),
        (digits, DIGIT),
        (signs, SIGN),
        (ends, LINE_END),
        (humps, HUMP),
        (spaces, SPACES),
    ]
    .iter()
    .map(|(n, factor)| f64::from(*n) * factor)
    .sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_of_the_seven_counts_adds_its_factor() {
        let near = |text: &str, want: f64| {
            let got = of(text);
            assert!((got - want).abs() < 1e-9, "{text:?}: {got}, not {want}");
        };
        near("", 0.0);
        near("abcde", WORD);
        near("abcdefg", WORD + 2.0 * LONG_LETTER);
        near("12", 2.0 * DIGIT);
        near("()", 2.0 * SIGN);
        near("a\nb\n", 2.0 * WORD + 2.0 * LINE_END);
        near("aB", WORD + HUMP);
        near("a    b", 2.0 * WORD + SPACES);
    }
}
