//! The line diff of two texts (stub).

use std::ops::Range;

/// One changed stretch: lines `a` of the first text became lines `b` of the second.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hunk {
    pub a: Range<usize>,
    pub b: Range<usize>,
}

/// The hunks that turn A into B, in order (stub).
pub fn compare(_a: &str, _b: &str) -> Vec<Hunk> {
    vec![Hunk { a: 0..0, b: 0..0 }]
}
