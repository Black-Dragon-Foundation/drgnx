//! The indent of a text that comes in from another place: its lines go as deep as the place where it goes in, and keep
//! what they are in or out from each other.

use skjal::Sel;

use super::PastePlace;
use super::lines::{Indent, LOOK, blank_cols, indent_of};
use super::motion::Body;
use crate::host::Documents;

/// The most bytes that get another indent, at all the cursors together: this is done at each key in the list of pieces.
const FIT_MAX: usize = 8 << 20;

/// A place in a text, as the lines that come in there see it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Spot {
    /// The columns that the lines get.
    lead: usize,
    /// The columns that are there already before the first line.
    there: usize,
    /// A text is before the place in its line: the first line goes on in that line, as it is.
    goes_on: bool,
    /// A text of the same line comes after the place: it gets the columns too when the text that comes in ends its line.
    before_text: bool,
}

impl Spot {
    /// The place of S in BODY, for a text that ends its last line (WHOLE).
    fn of(body: &Body<'_>, s: &Sel, unit: Indent, whole: bool) -> Spot {
        let r = s.range();
        let line = body.line_of(r.start);
        let (start, end) = (body.range(line).start, body.end_of(line));
        let text = body.text_from(start, end);
        let own = blank_cols(&body.lead(line, end), 0);
        if text < r.start {
            return Spot {
                lead: own,
                there: 0,
                goes_on: true,
                before_text: false,
            };
        }
        let last = body.line_of(r.end);
        let before_text = body.text_from(r.end, body.end_of(last)) < body.end_of(last);
        let there = blank_cols(&body.lead(line, r.start), 0);
        let lead = if there > 0 {
            there
        } else if text == end {
            above(body, line, unit)
        } else if whole || !r.is_empty() {
            own
        } else {
            0
        };
        Spot {
            lead,
            there,
            goes_on: false,
            before_text: before_text && there > 0,
        }
    }
}

/// The columns of a new line in place of the empty LINE: those of the last text above it, one level more after an opener.
fn above(body: &Body<'_>, line: usize, unit: Indent) -> usize {
    for n in (line.saturating_sub(LOOK)..line).rev() {
        let end = body.end_of(n);
        if body.text_from(body.range(n).start, end) == end {
            continue;
        }
        let own = blank_cols(&body.lead(n, end), 0);
        let more = opens(&body.line_text(n));
        return own + if more { unit.level() } else { 0 };
    }
    0
}

/// Whether what comes after LINE is one level deeper.
fn opens(line: &str) -> bool {
    line.trim_end().ends_with(['{', '(', '[', ':'])
}

fn closes(line: &str) -> bool {
    line.trim_start().starts_with(['}', ')', ']'])
}

/// COLS columns of blanks in a text that is indented as UNIT says.
fn blanks(cols: usize, unit: Indent) -> String {
    match unit {
        Indent::Spaces(_) => " ".repeat(cols),
        Indent::Tabs => {
            let level = unit.level();
            "\t".repeat(cols / level) + &" ".repeat(cols % level)
        }
    }
}

/// One line of a text that comes in: how deep it is there, and what it is without its blanks.
struct Line<'t> {
    deep: usize,
    text: &'t str,
}

/// The lines of TEXT. A tab is one level of UNIT, whatever it was where the text comes from.
fn lines(text: &str, unit: Indent) -> Vec<Line<'_>> {
    text.split('\n')
        .map(|line| {
            let text = line.trim_start_matches([' ', '\t']);
            let lead = &line[..line.len() - text.len()];
            let tabs = lead.matches('\t').count();
            let deep = tabs * unit.level() + (lead.len() - tabs);
            Line { deep, text }
        })
        .collect()
}

/// How deep each of LINES is in from the edge of the text: the first one, and what the others count from. A text that was
/// copied from the middle of its first line has no blanks before that line; the others tell where it was.
fn edges(lines: &[Line<'_>], unit: Indent) -> (usize, usize) {
    let has = |l: &&Line<'_>| !l.text.trim().is_empty();
    let Some((first, rest)) = lines.split_first() else {
        return (0, 0);
    };
    let least = rest.iter().filter(has).map(|l| l.deep).min();
    let Some(least) = least else {
        return (first.deep, first.deep);
    };
    if !has(&first) {
        return (first.deep, least);
    }
    if first.deep > 0 || least == 0 {
        let edge = first.deep.min(least);
        return (edge, edge);
    }
    let ends_there = rest
        .iter()
        .filter(has)
        .any(|l| l.deep == least && closes(l.text));
    if ends_there || !opens(first.text) {
        return (0, least);
    }
    let steps = rest.iter().filter(has).map(|l| l.deep - least);
    let step = steps.filter(|s| *s > 0).min().unwrap_or(unit.level());
    (0, least.saturating_sub(step))
}

/// TEXT for the place AT, in a text that is indented as UNIT says.
fn fit(text: &str, at: Spot, unit: Indent) -> String {
    let lines = lines(text, unit);
    let (first, edge) = edges(&lines, unit);
    let extra = |n: usize, l: &Line<'_>| l.deep.saturating_sub(if n == 0 { first } else { edge });
    // spaces that come into a text with tabs: the smallest step of the text is one tab
    let step = if unit == Indent::Tabs && !text.contains('\t') {
        let deep = lines.iter().enumerate().map(|(n, l)| extra(n, l));
        deep.filter(|d| *d > 0).min()
    } else {
        None
    };
    let mut out = String::with_capacity(text.len() + lines.len() * at.lead);
    let last = lines.len() - 1;
    for (n, l) in lines.iter().enumerate() {
        if n > 0 {
            out.push('\n');
        }
        if n == 0 && at.goes_on {
            let as_it_is = text.split('\n').next().unwrap_or_default();
            out.push_str(as_it_is);
            continue;
        }
        if l.text.trim().is_empty() {
            if n == last && n > 0 && l.text.is_empty() && at.before_text {
                out.push_str(&blanks(at.lead, unit));
            }
            out.push_str(l.text);
            continue;
        }
        let more = match step {
            Some(step) => extra(n, l) * unit.level() / step,
            None => extra(n, l),
        };
        let there = if n == 0 { at.there } else { 0 };
        out.push_str(&blanks(at.lead + more - there, unit));
        out.push_str(l.text);
    }
    out
}

impl Documents {
    /// What each cursor of PLACE gets of TEXT (with its PARTS, as [`Documents::paste_parts`] takes them) with the indent of
    /// that cursor. None when the text is too long for it, or the place is gone.
    pub fn fitted(
        &self,
        place: &PastePlace,
        text: &str,
        parts: Option<&[String]>,
    ) -> Option<Vec<String>> {
        if !self.paste_open(place) {
            return None;
        }
        let parts = self.split(text, parts, place.cursors());
        let st = self.text.store.state();
        let doc = st.docs.get(place.doc()).ok()?;
        let body = Body::of(doc);
        let unit = indent_of(doc.buffer()).unwrap_or(Indent::NEW);
        let mut out = Vec::new();
        let mut size = 0;
        for (i, s) in place.now(doc.buffer())?.iter().enumerate() {
            let part = parts.as_ref().and_then(|p| p.get(i));
            let part = part.map_or(text, String::as_str);
            size += part.len();
            if size > FIT_MAX {
                return None;
            }
            let at = Spot::of(&body, s, unit, part.ends_with('\n'));
            size = size.saturating_add(part.matches('\n').count().saturating_mul(at.lead));
            if size > FIT_MAX {
                return None;
            }
            out.push(fit(part, at, unit));
        }
        Some(out)
    }
}

#[cfg(test)]
mod tests {
    //! test-pattern: pure (memory).

    use skjal::Document;

    use super::*;

    /// BUF with TEXT in place of the marks `<` and `>`, or at the one mark `|`.
    fn pasted(buf: &str, text: &str) -> String {
        let (from, to) = match buf.find('|') {
            Some(at) => (at, at),
            None => (buf.find('<').unwrap(), buf.find('>').unwrap() - 1),
        };
        let plain = buf.replace(['|', '<', '>'], "");
        let doc = Document::open_bytes(std::path::Path::new("/x"), plain.as_bytes(), None);
        let unit = indent_of(doc.buffer()).unwrap_or(Indent::NEW);
        let sel = Sel {
            anchor: from,
            head: to,
        };
        let at = Spot::of(&Body::of(&doc), &sel, unit, text.ends_with('\n'));
        let fitted = fit(text, at, unit);
        format!("{}{fitted}{}", &plain[..from], &plain[to..])
    }

    // Proves: the lines of a piece go to the depth of the place, and keep their steps from each other.
    #[test]
    fn a_piece_goes_to_the_depth_of_its_place() {
        let body = "        if a {\n            b();\n        }\n";
        // on an empty line: as deep as the text above, one more after an opener
        assert_eq!(
            pasted("fn x() {\n|\n}\n", body),
            "fn x() {\n    if a {\n        b();\n    }\n\n}\n"
        );
        assert_eq!(pasted("    one\n\n|", "two\n"), "    one\n\n    two\n");
        // after the blanks of a line, which are there already
        assert_eq!(
            pasted("fn x() {\n    |\n}", "  a\n    b"),
            "fn x() {\n    a\n      b\n}"
        );
        // before a line of text: the line stays as deep as it is
        assert_eq!(pasted("  a\n|  b\n", "c\n"), "  a\n  c\n  b\n");
        assert_eq!(pasted("  a\n  |b\n", "c\n"), "  a\n  c\n  b\n");
        // over whole lines
        assert_eq!(pasted("  a\n<  b\n>", "      c\n"), "  a\n  c\n");
        // in the middle of a line the first line stays as it is
        assert_eq!(
            pasted("    let a = |;", "  f(\n    1,\n  )"),
            "    let a =   f(\n      1,\n    );"
        );
    }

    // Proves: a text that was copied from the middle of its first line is put right by its other lines.
    #[test]
    fn a_text_from_the_middle_of_a_line_finds_its_edge() {
        assert_eq!(
            pasted("  |", "if a {\n        b\n    }"),
            "  if a {\n      b\n  }"
        );
        assert_eq!(
            pasted("  |", "if a {\n        b\n          c"),
            "  if a {\n    b\n      c"
        );
        assert_eq!(pasted("  |", "a\n        b"), "  a\n  b");
    }

    // Proves: tabs and spaces become what the text at the place has; empty lines get no blanks; line ends stay.
    #[test]
    fn the_blanks_are_those_of_the_place() {
        assert_eq!(
            pasted("{\n\ta\n|", "x {\n  y {\n    z\n"),
            "{\n\ta\n\tx {\n\t\ty {\n\t\t\tz\n"
        );
        assert_eq!(pasted("{\n  a\n|", "x {\n\ty\n"), "{\n  a\n  x {\n    y\n");
        assert_eq!(
            pasted("    a\n|", "b {\r\n\r\n   \n  c\r\n"),
            "    a\n    b {\r\n\r\n\n        c\r\n"
        );
    }
}
