//! Two texts as one: the lines that both have, those that go and those that come (docs/develop/history.md, "The
//! picture").

use std::ops::Range;

use hlidskjalf::compare::{Hunk, compare};
use vefr::Edit;

use super::chars;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Same,
    /// Only the text of now has it.
    Out,
    /// Only the other text has it.
    In,
    /// A place that waits for a choice: as it is now, and as it was.
    Now,
    Before,
    /// An empty line under such a place, where the question stands.
    Room,
}

/// How many of these lines each such place has.
const ROOM: usize = 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Line {
    pub kind: Kind,
    /// Its number (from 1) in the text that has it: of `Out` and `Now` in the text of now, of the others in the other
    /// one. None: no text of both is known.
    pub number: Option<u32>,
}

/// A place where the two texts differ.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Spot {
    /// Its lines in the picture.
    pub lines: Range<usize>,
    /// It waits for a choice: the number of its place in the change ([`super::TakeOut::places`]).
    pub ask: Option<usize>,
}

/// A place of the text of now that waits for a choice.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Ask {
    /// Its number among the places of the change.
    pub place: usize,
    /// Its lines in the text of now.
    pub lines: Range<usize>,
    pub old: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Picture {
    /// The lines, each one with a line end.
    pub text: String,
    pub lines: Vec<Line>,
    pub spots: Vec<Spot>,
    /// How many lines differ.
    pub count: usize,
    old: String,
    new: String,
    hunks: Vec<Hunk>,
}

fn lines(text: &str) -> Vec<&str> {
    text.split_inclusive('\n').collect()
}

impl Picture {
    /// What makes `old`, the text of now, the text `new`.
    pub fn of(old: String, new: String) -> Picture {
        Picture::asking(old, new, &[])
    }

    /// [`Picture::of`] with the places that wait for a choice, in order: both texts have them as they are now.
    pub(super) fn asking(old: String, new: String, asks: &[Ask]) -> Picture {
        let hunks = compare(&old, &new);
        let mut out = Picture {
            count: hunks.iter().map(|h| h.a.len().max(h.b.len())).sum(),
            ..Picture::default()
        };
        let (a, b) = (lines(&old), lines(&new));
        let (mut x, mut y) = (0, 0);
        let mut asks = asks.iter().peekable();
        for h in hunks.iter().map(Some).chain([None]) {
            let upto = h.map_or(a.len(), |h| h.a.start);
            while x < upto || asks.peek().is_some_and(|q| q.lines.start == x && x <= upto) {
                if let Some(q) = asks.next_if(|q| q.lines.start <= x) {
                    let from = out.lines.len();
                    let end = q.lines.end.min(a.len());
                    for (l, text) in a.iter().enumerate().take(end).skip(x) {
                        out.line(text, Kind::Now, Some(l));
                    }
                    y += q.lines.len();
                    x = x.max(q.lines.end);
                    for l in lines(&q.old) {
                        out.line(l, Kind::Before, None);
                    }
                    for _ in 0..ROOM {
                        out.line("", Kind::Room, None);
                    }
                    out.spots.push(Spot {
                        lines: from..out.lines.len(),
                        ask: Some(q.place),
                    });
                    continue;
                }
                if x >= upto {
                    break;
                }
                out.line(a[x], Kind::Same, Some(y));
                (x, y) = (x + 1, y + 1);
            }
            let Some(h) = h else { break };
            let from = out.lines.len();
            for l in h.a.clone() {
                out.line(a[l], Kind::Out, Some(l));
            }
            for l in h.b.clone() {
                out.line(b[l], Kind::In, Some(l));
            }
            out.spots.push(Spot {
                lines: from..out.lines.len(),
                ask: None,
            });
            (x, y) = (h.a.end, h.b.end);
        }
        (out.old, out.new, out.hunks) = (old, new, hunks);
        out
    }

    /// Only what one change did, as it did it: what it took out goes, and what it put in comes. The text around it is not
    /// known.
    pub fn only(went: &str, came: &str) -> Picture {
        let mut out = Picture::default();
        for l in lines(went) {
            out.line(l, Kind::Out, None);
        }
        for l in lines(came) {
            out.line(l, Kind::In, None);
        }
        out.count = out.lines.len();
        out.spots.push(Spot {
            lines: 0..out.lines.len(),
            ask: None,
        });
        out
    }

    fn line(&mut self, text: &str, kind: Kind, number: Option<usize>) {
        self.text.push_str(text);
        if !text.ends_with('\n') {
            self.text.push('\n');
        }
        self.lines.push(Line {
            kind,
            number: number.map(|n| u32::try_from(n + 1).unwrap_or(u32::MAX)),
        });
    }

    /// The two texts are one.
    pub fn is_nothing(&self) -> bool {
        self.spots.is_empty()
    }

    /// The text of now that the picture was made of, and the other one.
    pub fn texts(&self) -> (&str, &str) {
        (&self.old, &self.new)
    }

    /// What makes the text of now the other one; with `only`, a range of lines of the picture, just these: a line that
    /// goes and is not among them stays, and a line that comes and is not among them does not come.
    pub fn edits(&self, only: Option<&Range<usize>>) -> Vec<Edit> {
        let (a, b) = (lines(&self.old), lines(&self.new));
        let takes = |l: usize| only.is_none_or(|r| r.contains(&l));
        let spots = self.spots.iter().filter(|s| s.ask.is_none());
        let mut out = Vec::new();
        // the line and the char that the text of now was counted to
        let (mut line, mut at) = (0, 0);
        for (h, s) in self.hunks.iter().zip(spots) {
            at += a[line..h.a.start].iter().map(|l| chars(l)).sum::<usize>();
            let old: String = a[h.a.clone()].concat();
            let mut ins = String::new();
            let from = s.lines.start;
            for (i, l) in a[h.a.clone()].iter().enumerate() {
                if !takes(from + i) {
                    ins.push_str(l);
                }
            }
            for (i, l) in b[h.b.clone()].iter().enumerate() {
                if takes(from + h.a.len() + i) {
                    if !ins.is_empty() && !ins.ends_with('\n') {
                        ins.push('\n');
                    }
                    ins.push_str(l);
                }
            }
            let del = chars(&old);
            if ins != old {
                out.push(Edit { at, del, ins });
            }
            (line, at) = (h.a.end, at + del);
        }
        out.reverse();
        out
    }
}

/// `new`, which was made from `old`, with what became of `old` since: `now`. None: both changed one place.
pub fn moved_along(old: &str, new: &str, now: &str) -> Option<String> {
    if old == now {
        return Some(new.to_owned());
    }
    let touch = |x: &Range<usize>, y: &Range<usize>| {
        if x.is_empty() || y.is_empty() {
            x.start <= y.end && y.start <= x.end
        } else {
            x.start < y.end && y.start < x.end
        }
    };
    let (mine, theirs) = (compare(old, new), compare(old, now));
    if mine
        .iter()
        .any(|m| theirs.iter().any(|t| touch(&m.a, &t.a)))
    {
        return None;
    }
    let (a, b, c) = (lines(old), lines(new), lines(now));
    let mine = mine.iter().map(|h| (h.a.clone(), &b[h.b.clone()]));
    let theirs = theirs.iter().map(|h| (h.a.clone(), &c[h.b.clone()]));
    let mut all: Vec<(Range<usize>, &[&str])> = mine.chain(theirs).collect();
    all.sort_by_key(|(at, _)| (at.start, at.end));
    let mut out = String::with_capacity(now.len().max(new.len()));
    let mut x = 0;
    for (at, lines) in all {
        out.extend(a[x..at.start].iter().copied());
        out.extend(lines.iter().copied());
        x = at.end;
    }
    out.extend(a[x..].iter().copied());
    Some(out)
}

#[cfg(test)]
mod tests {
    //! test-pattern: pure (D) and property (P).

    use proptest::prelude::*;

    use super::*;

    fn apply(text: &str, edits: &[Edit]) -> String {
        let mut chars: Vec<char> = text.chars().collect();
        for e in edits {
            chars.splice(e.at..e.at + e.del, e.ins.chars());
        }
        chars.into_iter().collect()
    }

    fn shown(p: &Picture) -> Vec<String> {
        let sign = |k| match k {
            Kind::Same => ' ',
            Kind::Out => '-',
            Kind::In => '+',
            Kind::Now => 'n',
            Kind::Before => 'b',
            Kind::Room => 'r',
        };
        let number = |l: &Line| l.number.map_or_else(String::new, |n| n.to_string());
        let rows = p.text.lines().zip(&p.lines);
        rows.map(|(t, l)| format!("{}{}{t}", number(l), sign(l.kind)))
            .collect()
    }

    // Proves: lines that go have their number of now, all others that of the result; a chosen part brings only its lines.
    #[test]
    fn the_lines_that_go_stand_before_those_that_come() {
        let p = Picture::of("a\nb\nc\n".into(), "a\nx\ny\nc\nd".into());
        assert_eq!(shown(&p), ["1 a", "2-b", "2+x", "3+y", "4 c", "5+d"]);
        assert_eq!((p.count, p.spots.len()), (3, 2));
        assert_eq!(apply("a\nb\nc\n", &p.edits(None)), "a\nx\ny\nc\nd");
        assert_eq!(apply("a\nb\nc\n", &p.edits(Some(&(3..4)))), "a\nb\ny\nc\n");
    }

    // Proves: a place that waits shows both texts and is no part of what is made.
    #[test]
    fn a_place_that_waits_shows_both_texts() {
        let asks = [Ask {
            place: 0,
            lines: 2..3,
            old: "C\n".into(),
        }];
        let p = Picture::asking("a\nb\nc\nd\n".into(), "a\nc\nd\n".into(), &asks);
        assert_eq!(shown(&p), ["1 a", "2-b", "3nc", "bC", "r", "r", "3 d"]);
        assert_eq!(p.spots[1].ask, Some(0));
        assert_eq!(apply("a\nb\nc\nd\n", &p.edits(None)), "a\nc\nd\n");
    }

    proptest! {
        #[test]
        fn the_edits_make_the_other_text(a in "[ab\n]{0,24}", b in "[ab\n]{0,24}") {
            let p = Picture::of(a.clone(), b.clone());
            prop_assert_eq!(apply(&a, &p.edits(None)), b);
        }

        #[test]
        fn a_result_that_moves_along_has_both_changes(
            head in "([a-c]\n){2,4}", tail in "([d-f]\n){2,4}", x in "[x\n]{1,4}", y in "[y\n]{1,4}",
        ) {
            let old = format!("{head}=\n=\n{tail}");
            let new = format!("{x}\n{head}=\n=\n{tail}");
            let now = format!("{head}=\n=\n{tail}{y}\n");
            let both = format!("{x}\n{head}=\n=\n{tail}{y}\n");
            prop_assert_eq!(moved_along(&old, &new, &now), Some(both));
        }
    }

    #[test]
    fn two_changes_of_one_line_do_not_move_along() {
        assert_eq!(moved_along("a\nb\n", "a\nx\n", "a\ny\n"), None);
        assert_eq!(
            moved_along("a\n", "a\nx\n", "a\ny\n"),
            None,
            "both at the end"
        );
    }
}
