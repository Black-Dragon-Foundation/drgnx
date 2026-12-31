//! What Find looks for, and where it is in a buffer (docs/develop/text-pane.md, "Find in file"). A look goes line by
//! line, so it can stop between two lines and no copy of the whole text is made. A pattern of the user has a limit on
//! its compiled size.

use std::ops::Range;
use std::sync::atomic::{AtomicBool, Ordering};

use regex::{Regex, RegexBuilder};

use crate::buffer::Buffer;

/// The most bytes of a line that a look reads.
pub const LINE_MOST: usize = 1 << 20;

/// The most bytes of a compiled pattern, and of what it needs while it runs.
const COMPILED_MOST: usize = 1 << 20;
const CACHE_MOST: usize = 4 << 20;

/// The text of the field and its options.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct Query {
    pub text: String,
    /// Case counts, or does not; none: it counts when the text has a capital letter.
    pub case: Option<bool>,
    /// Only a whole word.
    pub word: bool,
    /// The text is a pattern.
    pub regex: bool,
}

/// Why a text is no pattern that can be looked for, and at which of its chars (from 1).
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Wrong {
    pub why: String,
    pub at: Option<usize>,
}

/// Why a look ended with no list.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Ended {
    Stopped,
    /// This line (from 1) is too long.
    LongLine(usize),
}

/// A compiled [`Query`].
#[derive(Clone, Debug)]
pub struct Matcher {
    regex: Regex,
    pattern: bool,
}

impl Query {
    /// Whether case counts.
    pub fn exact_case(&self) -> bool {
        self.case
            .unwrap_or_else(|| self.text.chars().any(char::is_uppercase))
    }
}

/// The error of the regex crate, as a sentence and the place that it points at.
fn wrong(e: &regex::Error) -> Wrong {
    let regex::Error::Syntax(report) = e else {
        return Wrong {
            why: "The pattern is too large.".to_owned(),
            at: None,
        };
    };
    // the report has the pattern after four blanks, a line with a mark under the place, and the reason
    let at = report
        .lines()
        .find(|l| l.trim_start().starts_with('^'))
        .and_then(|l| l.find('^'))
        .map(|i| i.saturating_sub(3));
    let why = report.lines().last().unwrap_or_default();
    Wrong {
        why: why.trim_start_matches("error: ").to_owned(),
        at,
    }
}

fn build(pattern: &str, exact: bool) -> Result<Regex, regex::Error> {
    RegexBuilder::new(pattern)
        .case_insensitive(!exact)
        .size_limit(COMPILED_MOST)
        .dfa_size_limit(CACHE_MOST)
        .build()
}

impl Matcher {
    pub fn new(query: &Query) -> Result<Matcher, Wrong> {
        let mut pattern = if query.regex {
            // the place of an error is of the text of the user, not of what is built round it
            build(&query.text, query.exact_case()).map_err(|e| wrong(&e))?;
            query.text.clone()
        } else {
            regex::escape(&query.text)
        };
        if query.word {
            pattern = format!(r"\b{{start-half}}(?:{pattern})\b{{end-half}}");
        }
        let regex = build(&pattern, query.exact_case()).map_err(|e| wrong(&e))?;
        Ok(Matcher {
            regex,
            pattern: query.regex,
        })
    }

    /// The places (chars) in LINE of BUF, in their order; an empty one does not count.
    pub fn in_line(&self, buf: &Buffer, line: usize) -> Result<Vec<Range<usize>>, Ended> {
        let Some((start, text)) = line_of(buf, line)? else {
            return Ok(Vec::new());
        };
        let (mut byte, mut chars) = (0, 0);
        let mut places = Vec::new();
        for m in self.regex.find_iter(&text).filter(|m| !m.is_empty()) {
            chars += text[byte..m.start()].chars().count();
            let from = start + chars;
            chars += m.as_str().chars().count();
            byte = m.end();
            places.push(from..start + chars);
        }
        Ok(places)
    }

    /// Each place in BUF, at most MOST of them.
    pub fn all(
        &self,
        buf: &Buffer,
        most: usize,
        stop: &AtomicBool,
    ) -> Result<Vec<Range<usize>>, Ended> {
        let mut places = Vec::new();
        for line in 0..buf.lines() {
            if stop.load(Ordering::Relaxed) {
                return Err(Ended::Stopped);
            }
            places.extend(self.in_line(buf, line)?);
            if places.len() >= most {
                places.truncate(most);
                break;
            }
        }
        Ok(places)
    }

    /// What WITH puts in the place PLACE of BUF. Of a pattern, `$1`, `${name}` and `\1` are its groups, `$$` is a
    /// dollar and `\\` a backslash.
    pub fn replacement(&self, buf: &Buffer, place: &Range<usize>, with: &str) -> String {
        if !self.pattern {
            return with.to_owned();
        }
        let line = buf.line_of_char(place.start);
        let Ok(Some((start, text))) = line_of(buf, line) else {
            return with.to_owned();
        };
        let byte = text
            .char_indices()
            .nth(place.start - start)
            .map_or(text.len(), |c| c.0);
        let mut out = String::new();
        match self.regex.captures_at(&text, byte) {
            Some(found) => found.expand(&dollars(with), &mut out),
            None => out.push_str(with),
        }
        out
    }
}

/// WITH in the one form that the regex crate expands.
fn dollars(with: &str) -> String {
    let mut out = String::new();
    let mut chars = with.chars().peekable();
    while let Some(c) = chars.next() {
        match (c, chars.peek().copied()) {
            // `$1x` is group 1 and then an x
            ('\\' | '$', Some(d)) if d.is_ascii_digit() => {
                chars.next();
                out.push_str("${");
                out.push(d);
                out.push('}');
            }
            ('\\', Some('\\')) => {
                chars.next();
                out.push('\\');
            }
            ('$', Some('$')) => {
                chars.next();
                out.push_str("$$");
            }
            _ => out.push(c),
        }
    }
    out
}

/// Where LINE of BUF starts (chars), and its text without its end.
fn line_of(buf: &Buffer, line: usize) -> Result<Option<(usize, String)>, Ended> {
    let Some(range) = buf.line_chars(line) else {
        return Ok(None);
    };
    // a char is one byte at least, so a range of more chars needs no look at its bytes
    if range.len() > LINE_MOST {
        return Err(Ended::LongLine(line + 1));
    }
    let mut text = buf.slice(range.clone());
    if text.len() > LINE_MOST {
        return Err(Ended::LongLine(line + 1));
    }
    if text.ends_with('\r') {
        text.pop();
    }
    Ok(Some((range.start, text)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn of(text: &str, regex: bool, word: bool) -> Matcher {
        let query = Query {
            text: text.to_owned(),
            case: None,
            word,
            regex,
        };
        Matcher::new(&query).unwrap()
    }

    #[test]
    fn a_wrong_pattern_says_where() {
        let query = Query {
            text: "a(".to_owned(),
            regex: true,
            ..Query::default()
        };
        let wrong = Matcher::new(&query).unwrap_err();
        assert_eq!((wrong.why.as_str(), wrong.at), ("unclosed group", Some(2)));
    }

    #[test]
    fn small_letters_find_both_cases_and_a_capital_makes_it_exact() {
        assert!(of("ab", false, false).regex.is_match("AB"));
        assert!(!of("Ab", false, false).regex.is_match("ab"));
        assert!(!of("ab", false, true).regex.is_match("cab"));
        assert!(of("-x", false, true).regex.is_match("a -x b"));
    }

    #[test]
    fn groups_of_a_replacement() {
        assert_eq!(dollars(r"$1x \2 $$ \\ ${n}"), r"${1}x ${2} $$ \ ${n}");
    }
}
