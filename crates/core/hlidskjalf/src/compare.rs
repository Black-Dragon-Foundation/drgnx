//! The line diff of two texts: the stretches of lines that differ (docs/develop/text.md, "Compare and merge").
//!
//! Lines are the pieces that end in a newline (the last may not). Positions are line numbers, an end exclusive. The diff
//! is the shortest edit script (`similar`'s Myers diff); two hunks never touch.
//!
//! The cost of that diff grows with the square of what differs. A line that only one text has is in no match, so those
//! lines are taken out first: a file that is written new, or cut short, costs one pass. What is left (the same lines in
//! another order) has [`LIMIT`].

use std::collections::HashSet;
use std::ops::Range;
use std::time::Duration;

use similar::{Algorithm, DiffOp, TextDiff};

/// The most that the search for the shortest script takes. When it ends, the rest is one coarse hunk: it still turns the
/// first text into the second.
const LIMIT: Duration = Duration::from_secs(1);

/// One changed stretch: lines `a` of the first text became lines `b` of the second.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hunk {
    pub a: Range<usize>,
    pub b: Range<usize>,
}

/// The lines of LINES that OTHER has too, each with its number.
fn shared<'a>(lines: &[&'a str], other: &[&str]) -> (Vec<usize>, Vec<&'a str>) {
    let other: HashSet<&str> = other.iter().copied().collect();
    let both = lines.iter().enumerate();
    both.filter(|(_, l)| other.contains(**l))
        .map(|(n, l)| (n, *l))
        .unzip()
}

/// The hunks that turn A into B, in order. Equal texts have none.
pub fn compare(a: &str, b: &str) -> Vec<Hunk> {
    if a == b {
        return Vec::new();
    }
    let al: Vec<&str> = a.split_inclusive('\n').collect();
    let bl: Vec<&str> = b.split_inclusive('\n').collect();
    let ((an, a_both), (bn, b_both)) = (shared(&al, &bl), shared(&bl, &al));
    let mut by = TextDiff::configure();
    by.algorithm(Algorithm::Myers).timeout(LIMIT);
    let diff = by.diff_slices(&a_both, &b_both);
    let mut out = Vec::new();
    // the first lines after the last match
    let (mut x, mut y) = (0, 0);
    let mut matched = |i: usize, j: usize| {
        if i > x || j > y {
            out.push(Hunk { a: x..i, b: y..j });
        }
        (x, y) = (i + 1, j + 1);
    };
    for op in diff.ops() {
        if let DiffOp::Equal {
            old_index,
            new_index,
            len,
        } = *op
        {
            for n in 0..len {
                matched(an[old_index + n], bn[new_index + n]);
            }
        }
    }
    matched(al.len(), bl.len());
    out
}
