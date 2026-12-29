//! Where a cursor in lines that the disk changed goes: it keeps its line of the block and its column, as far as the new
//! lines have them. Its anchor alone would go to the start of the block, for the text around it went away.

use std::collections::HashMap;
use std::collections::hash_map::Entry;

use skra::StepEdit;

/// At which char each line of a text starts, and the end of the text.
fn starts(text: &str) -> Vec<usize> {
    let mut at = 0;
    let mut out = vec![0];
    for line in text.split_inclusive('\n') {
        at += line.chars().count();
        out.push(at);
    }
    out
}

/// For each of PLACES, a char of the text before EDITS (which go from the last place to the first): the char that it is at
/// after them, when an edit takes the text on both of its sides away; none for the others.
pub(super) fn moves(edits: &[StepEdit], places: &[usize]) -> Vec<Option<usize>> {
    // each edit from the first place on: its number, where it starts and ends, and how far the edits before it move it
    let mut spans = Vec::with_capacity(edits.len());
    let mut shift = 0isize;
    for (i, e) in edits.iter().enumerate().rev() {
        let gone = e.del.chars().count();
        spans.push((i, e.at, e.at + gone, shift));
        shift += e.ins.chars().count() as isize - gone as isize;
    }
    let mut lines: HashMap<usize, (Vec<usize>, Vec<usize>)> = HashMap::new();
    let mut place = |at: usize| {
        let near = spans.partition_point(|s| s.2 <= at);
        let &(i, start, _, shift) = spans.get(near).filter(|s| s.1 < at)?;
        let (old, new) = match lines.entry(i) {
            Entry::Occupied(known) => known.into_mut(),
            Entry::Vacant(free) => free.insert((starts(&edits[i].del), starts(&edits[i].ins))),
        };
        let line = old.partition_point(|s| *s <= at - start) - 1;
        let column = at - start - old[line];
        // a text with no line has only its start
        let to = line.min(new.len().saturating_sub(2));
        let ends = new.get(to + 1).copied().unwrap_or(0);
        let newline = usize::from(to + 2 < new.len() || edits[i].ins.ends_with('\n'));
        let last = ends.saturating_sub(newline).max(new[to]);
        Some((start + (new[to] + column).min(last)).saturating_add_signed(shift))
    };
    places.iter().map(|at| place(*at)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn edit(at: usize, del: &str, ins: &str) -> StepEdit {
        StepEdit {
            at,
            del: del.to_owned(),
            ins: ins.to_owned(),
            secret: (false, false),
        }
    }

    #[test]
    fn a_place_in_changed_lines_keeps_its_line_and_column() {
        // "head\n" goes first and becomes longer by 3
        let edits = [
            edit(10, "one\ntwo\nthree\n", "ONE\nT\n"),
            edit(0, "head\n", "heading\n"),
        ];
        let places = [0, 2, 5, 10, 12, 16, 20, 24, 25];
        assert_eq!(
            moves(&edits, &places),
            [
                None,
                Some(2),
                None,
                None,
                // line 0 of the block, column 2
                Some(13 + 2),
                // line 1, column 2: the new line has one char
                Some(13 + 5),
                // line 2 is not there any more: the last line
                Some(13 + 5),
                None,
                None,
            ]
        );
        // the end of a block with no newline, and lines that went
        assert_eq!(moves(&[edit(0, "abc\nxyz", "q")], &[6]), [Some(1)]);
        assert_eq!(moves(&[edit(3, "abc\n", "")], &[5]), [Some(3)]);
    }
}
