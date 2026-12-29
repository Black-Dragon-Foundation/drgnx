//! A part of the text through its older changes: which characters it was at each place of the list, and which changes
//! touched it (docs/develop/history.md, "A part of the text").

use std::ops::Range;

use skra::StepEdit;
use vefr::Rope;

use super::{Stop, Then, Timeline, chars};

/// A part of the text of now, followed back.
#[derive(Clone, Debug)]
pub struct Scope {
    /// The first place that it is known at.
    reach: usize,
    /// The part of the text at each place from there, in chars.
    parts: Vec<Range<usize>>,
    /// Whether each change from there touched it.
    touched: Vec<bool>,
}

impl Scope {
    /// What the part was in the text at the place `at`.
    pub fn part(&self, at: usize) -> Option<Range<usize>> {
        self.parts.get(at.checked_sub(self.reach)?).cloned()
    }

    /// Whether the change with the number `change` touched the part.
    pub fn has(&self, change: usize) -> bool {
        let i = change.checked_sub(self.reach);
        i.and_then(|i| self.touched.get(i)).is_some_and(|t| *t)
    }
}

impl Timeline {
    /// The chars `part` of the text of now, followed back.
    pub fn scope(&self, part: Range<usize>) -> Scope {
        let reach = self.reach();
        let (mut parts, mut touched) = (vec![part], Vec::new());
        for change in self.changes[reach..].iter().rev() {
            let (part, hit) = back(&change.edits, &parts[parts.len() - 1]);
            parts.push(part);
            touched.push(hit);
        }
        parts.reverse();
        touched.reverse();
        Scope {
            reach,
            parts,
            touched,
        }
    }

    /// `now` with only the part of `scope` as it was at the place `at`; with no scope, the whole text of then.
    pub fn state_in(&self, now: &Rope, at: usize, scope: Option<&Scope>) -> Result<Then, Stop> {
        let then = self.state(now, at)?;
        let Some(scope) = scope else {
            return Ok(then);
        };
        let (Some(old), Some(new)) = (scope.part(at), scope.part(self.changes.len())) else {
            return Err(Stop::Gap);
        };
        let bytes =
            |text: &Rope, r: Range<usize>| text.offset_of_char(r.start)..text.offset_of_char(r.end);
        let old = then.text.bytes_in(bytes(&then.text, old));
        let old = old.map_err(|_| Stop::Unknown)?;
        let mut text = now.clone();
        text.replace(bytes(now, new), &old)
            .map_err(|_| Stop::Unknown)?;
        let secret = then.secret && old.contains(&(skra::history::MASK as u8));
        Ok(Then { text, secret })
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Edge {
    Start,
    End,
}

/// The chars `part` of the text after `edits` (from the last place to the first), in the text before them, and whether
/// one of them touched the part. Text that came in directly beside the part is not of it; text that went directly beside
/// it is; of a change that goes over an edge, its side of the edge is.
fn back(edits: &[StepEdit], part: &Range<usize>) -> (Range<usize>, bool) {
    let (mut start, mut end) = (None, None);
    let mut hit = false;
    // how many chars the edits before this place took out, and put in
    let (mut went, mut came) = (0, 0);
    for e in edits.iter().rev() {
        let (del, ins) = (chars(&e.del), chars(&e.ins));
        let from = e.at - went + came;
        let to = from + ins;
        let over = |at: usize, edge| e.at + through(e, at - from, edge);
        if start.is_none() {
            if from >= part.start {
                start = Some(part.start + went - came);
            } else if to > part.start {
                start = Some(over(part.start, Edge::Start));
            }
        }
        if end.is_none() {
            if from > part.end || from == part.end && ins > 0 {
                end = Some(part.end + went - came);
            } else if to > part.end {
                end = Some(over(part.end, Edge::End));
            }
        }
        hit |= if ins == 0 {
            (part.start..=part.end).contains(&from)
        } else {
            from < part.end && to > part.start
        };
        went += del;
        came += ins;
    }
    let start = start.unwrap_or_else(|| part.start + went - came);
    let end = end.unwrap_or_else(|| part.end + went - came);
    (start..end.max(start), hit)
}

/// Where an edge that stands `at` chars in what the edit `e` put in was in what it took out: at the same line, or in the
/// text that is the same at the start or at the end of both.
fn through(e: &StepEdit, at: usize, edge: Edge) -> usize {
    let head: String = e.ins.chars().take(at).collect();
    let (del, ins) = (chars(&e.del), chars(&e.ins));
    if head.ends_with('\n') {
        let line = head.matches('\n').count();
        return e.del.split_inclusive('\n').take(line).map(chars).sum();
    }
    let first = e.del.chars().zip(e.ins.chars());
    let first = first.take_while(|(a, b)| a == b).count();
    let last = e.del.chars().rev().zip(e.ins.chars().rev());
    let last = last.take(del.min(ins) - first);
    let last = last.take_while(|(a, b)| a == b).count();
    if at <= first {
        at
    } else if ins - at <= last {
        del - (ins - at)
    } else if edge == Edge::Start {
        first
    } else {
        del - last
    }
}

#[cfg(test)]
mod tests {
    //! test-pattern: pure (D).

    use super::*;

    fn edit(at: usize, del: &str, ins: &str) -> StepEdit {
        StepEdit {
            at,
            del: del.into(),
            ins: ins.into(),
            secret: (false, false),
        }
    }

    // Proves: each row of the table of the design ("The edges of a selection").
    #[test]
    fn the_edge_of_a_selection_follows_the_rule() {
        // the text now: aa|BBBB|cc, and the part is BBBB
        let part = 2..6;
        let of = |e: StepEdit| back(&[e], &part);
        assert_eq!(of(edit(3, "", "BB")), (2..4, true), "all of it is inside");
        assert_eq!(
            of(edit(0, "", "aa")),
            (0..4, false),
            "directly before the start"
        );
        assert_eq!(
            of(edit(6, "", "cc")),
            (2..6, false),
            "directly after the end"
        );
        assert_eq!(
            of(edit(1, "", "aBB")),
            (1..3, true),
            "over the start: the part inside"
        );
        assert_eq!(
            of(edit(5, "", "Bc")),
            (2..5, true),
            "over the end: the part inside"
        );
        assert_eq!(of(edit(2, "xy", "")), (2..8, true), "it went at the start");
        assert_eq!(of(edit(6, "xy", "")), (2..8, true), "it went at the end");
        assert_eq!(of(edit(0, "xyz", "a")), (4..8, false), "elsewhere");
        assert_eq!(of(edit(7, "xyz", "")), (2..6, false), "elsewhere");
    }

    // Proves: an edge in lines that one change put in is at the same line of the old ones.
    #[test]
    fn an_edge_inside_new_lines_goes_to_the_same_old_line() {
        let e = edit(0, "a\nb\nc\n", "A\nB\nC\nD\n");
        assert_eq!(back(&[e], &(2..6)), (2..6, true));
    }

    // Proves: two edits of one change move the part by both.
    #[test]
    fn the_edits_before_the_part_move_it() {
        // 0123456789 -> 0ab12345789: "ab" came in at 1, "6" went
        let edits = [edit(6, "6", ""), edit(1, "", "ab")];
        assert_eq!(back(&edits, &(3..5)), (1..3, false));
        assert_eq!(back(&edits, &(9..11)), (8..10, false));
        assert_eq!(back(&edits, &(6..9)), (4..8, true));
    }
}
