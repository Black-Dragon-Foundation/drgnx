//! The line diff of two texts: the stretches of lines that differ (docs/develop/text.md, "Compare and merge").
//!
//! Lines are the pieces that end in a newline (the last may not). Positions are line numbers, an end exclusive. The diff
//! is the shortest edit script (`similar`'s Myers diff); two hunks never touch.

use std::ops::Range;

use similar::{DiffTag, TextDiff};

/// One changed stretch: lines `a` of the first text became lines `b` of the second.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hunk {
    pub a: Range<usize>,
    pub b: Range<usize>,
}

/// The hunks that turn A into B, in order. Equal texts have none.
pub fn compare(a: &str, b: &str) -> Vec<Hunk> {
    let diff = TextDiff::from_lines(a, b);
    let mut out: Vec<Hunk> = Vec::new();
    for op in diff.ops() {
        let (tag, old, new) = op.as_tag_tuple();
        if tag == DiffTag::Equal {
            continue;
        }
        match out.last_mut() {
            Some(h) if h.a.end == old.start && h.b.end == new.start => {
                h.a.end = old.end;
                h.b.end = new.end;
            }
            _ => out.push(Hunk { a: old, b: new }),
        }
    }
    out
}
