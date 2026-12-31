//! Colours by column for TSV and CSV: drgnx's own reader, with no grammar and no parse. The spans of a part are read
//! from the text as it is now, from at most [`BACK`] bytes before it, so a file of any size costs the same and an edit
//! shows at once. The first column has the colour of plain text; the others take the theme's syntax tokens in turn.

use mot::Token;
use std::ops::Range;
use vefr::Rope;

/// The bytes before a part that are read to find where its records start: a quoted field can hold line ends.
const BACK: usize = 16 << 10;

/// A part that is farther than this from the start of its line has no colour: its column is not known without the line.
const LINE_MOST: usize = 64 << 10;

/// A quoted field is at most this long. A quote that closes only later is a quote of the text, so one wrong quote does
/// not colour the rest of a file.
const QUOTED_MOST: usize = 4 << 10;

const COLUMNS: [Option<Token>; 6] = [
    None,
    Some(Token::Kw),
    Some(Token::Str),
    Some(Token::Ty),
    Some(Token::Const),
    Some(Token::Fn),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Dialect {
    separator: u8,
    /// Whether a field in quotes holds separators, line ends and doubled quotes.
    quotes: bool,
}

/// How the columns of a text of LANGUAGE are read; `None`: it has none.
pub(crate) fn dialect(language: &str) -> Option<Dialect> {
    let (separator, quotes) = match language {
        "csv" => (b',', true),
        "tsv" => (b'\t', false),
        _ => return None,
    };
    Some(Dialect { separator, quotes })
}

/// The colours of CHARS of ROPE.
pub(crate) fn spans(
    rope: &Rope,
    dialect: Dialect,
    chars: Range<usize>,
) -> Vec<(Range<usize>, Token)> {
    let separator = dialect.separator;
    let bytes = rope.offset_of_char(chars.start)..rope.offset_of_char(chars.end);
    let back = if dialect.quotes { BACK } else { 0 };
    let row = rope.row_of_offset(bytes.start.saturating_sub(back));
    let Some(from) = rope
        .offset_for_row(row)
        .filter(|from| bytes.start.saturating_sub(*from) <= back + LINE_MOST)
    else {
        return Vec::new();
    };
    let to = rope.clip(bytes.end.saturating_add(QUOTED_MOST).min(rope.len()));
    // a mapped text that was written in place cannot be read: it has no colour
    let Ok(text) = rope.bytes_in(from..to) else {
        return Vec::new();
    };
    let ends = if dialect.quotes {
        ends_of_quotes(&text, separator)
    } else {
        Vec::new()
    };
    let mut out = Vec::new();
    let mut push = |part: Range<usize>, token: Token| {
        let (start, end) = (part.start.max(bytes.start), part.end.min(bytes.end));
        if start < end {
            out.push((rope.char_of_offset(start)..rope.char_of_offset(end), token));
        }
    };
    let (mut at, mut column) = (0, 0);
    while at < text.len() && from + at < bytes.end {
        let mut end = at;
        if dialect.quotes
            && text[at] == b'"'
            && let Some(close) = closing(&text, at, separator, &ends)
        {
            end = close + 1;
        }
        end += text[end..]
            .iter()
            .position(|c| *c == separator || *c == b'\n')
            .unwrap_or(text.len() - end);
        if let Some(token) = COLUMNS[column % COLUMNS.len()] {
            push(from + at..from + end, token);
        }
        if text.get(end) == Some(&separator) {
            push(from + end..from + end + 1, Token::Punct);
            column += 1;
        } else {
            column = 0;
        }
        at = end + 1;
    }
    out
}

fn ends_a_field(text: &[u8], at: usize, separator: u8) -> bool {
    text.get(at)
        .is_none_or(|c| *c == separator || *c == b'\n' || *c == b'\r')
}

fn quotes_from(text: &[u8], at: usize) -> usize {
    text[at..].iter().take_while(|c| **c == b'"').count()
}

/// Each place where a quoted field can end: the last quote of a run with an odd number of them, before a separator or
/// an end. Read one time for a part, so that many wrong quotes cost no more.
fn ends_of_quotes(text: &[u8], separator: u8) -> Vec<usize> {
    let mut ends = Vec::new();
    let mut at = 0;
    while at < text.len() {
        if text[at] != b'"' {
            at += 1;
            continue;
        }
        let run = quotes_from(text, at);
        at += run;
        if !run.is_multiple_of(2) && ends_a_field(text, at, separator) {
            ends.push(at - 1);
        }
    }
    ends
}

/// The last quote of the field that the quote at AT opens.
fn closing(text: &[u8], at: usize, separator: u8, ends: &[usize]) -> Option<usize> {
    let run = quotes_from(text, at);
    // the field is closed within the run that opens it: it is empty, or holds doubled quotes alone
    if run.is_multiple_of(2) && ends_a_field(text, at + run, separator) {
        return Some(at + run - 1);
    }
    let next = ends.partition_point(|end| *end < at + run);
    ends.get(next)
        .copied()
        .filter(|end| end - at <= QUOTED_MOST)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The colour of the first char of NEEDLE in TEXT (ASCII).
    fn of(language: &str, text: &str, needle: &str) -> Option<Token> {
        let rope = Rope::from_bytes(text.as_bytes());
        let at = text.find(needle).expect("the needle");
        let dialect = dialect(language).expect("a language with columns");
        spans(&rope, dialect, 0..text.len())
            .into_iter()
            .find(|(r, _)| r.contains(&at))
            .map(|(_, t)| t)
    }

    #[test]
    fn a_tsv_column_is_split_at_each_tab() {
        let text = "aa\tbb\t\"c\td\"\nee\tff\n";
        assert_eq!(of("tsv", text, "aa"), None);
        assert_eq!(of("tsv", text, "bb"), Some(Token::Kw));
        assert_eq!(of("tsv", text, "\"c"), Some(Token::Str));
        assert_eq!(of("tsv", text, "d\""), Some(Token::Ty));
        assert_eq!(of("tsv", text, "ee"), None);
        assert_eq!(of("tsv", text, "ff"), Some(Token::Kw));
    }

    #[test]
    fn a_quoted_csv_field_holds_separators_line_ends_and_doubled_quotes() {
        let text = "id,\"x,y\nz \"\"q\"\", w\",last\r\nnext,two\n\"\",after\n\"\"\"\",more\n";
        for inside in ["x,", "y", "z ", "q", "w"] {
            assert_eq!(of("csv", text, inside), Some(Token::Kw), "{inside}");
        }
        assert_eq!(of("csv", text, "last"), Some(Token::Str));
        assert_eq!(of("csv", text, "next"), None);
        assert_eq!(of("csv", text, "two"), Some(Token::Kw));
        assert_eq!(of("csv", text, "after"), Some(Token::Kw));
        assert_eq!(of("csv", text, "more"), Some(Token::Kw));
    }

    #[test]
    fn a_wrong_quote_does_not_colour_the_rest() {
        let far = "k,v\n".repeat(QUOTED_MOST / 2);
        let text = format!("a,\"open,bb\n{far}c,\",dd\n");
        assert_eq!(of("csv", &text, "open"), Some(Token::Kw));
        assert_eq!(of("csv", &text, "bb"), Some(Token::Str));
        assert_eq!(of("csv", &text, "v"), Some(Token::Kw));
        assert_eq!(of("csv", &text, "dd"), Some(Token::Str));
    }

    /// The end of a large text is coloured from what is near it, whatever stands at its top.
    #[test]
    fn the_end_of_a_large_text_reads_only_what_is_near() {
        let text = format!("\"never closed\n{}zz,ww\n", "k,v\n".repeat(100_000));
        let rope = Rope::from_bytes(text.as_bytes());
        let csv = dialect("csv").expect("csv");
        let last = text.len() - 6..text.len() - 1;
        let at = last.start;
        assert_eq!(
            spans(&rope, csv, last),
            [(at + 2..at + 3, Token::Punct), (at + 3..at + 5, Token::Kw)]
        );
        // a line that goes on for longer than what is read has no colour far in it
        let long = "x,".repeat(LINE_MOST);
        let rope = Rope::from_bytes(long.as_bytes());
        assert_eq!(spans(&rope, csv, long.len() - 10..long.len()), []);
    }
}
