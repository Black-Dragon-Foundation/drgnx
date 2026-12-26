//! The sums of a text: bytes, chars and lines.

use std::ops::AddAssign;

/// (row, column in bytes), ordered by row then column.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct Point {
    pub row: u32,
    pub column: u32,
}

impl AddAssign for Point {
    fn add_assign(&mut self, o: Point) {
        if o.row == 0 {
            self.column += o.column;
        } else {
            self.row += o.row;
            self.column = o.column;
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TextSummary {
    pub len: u64,
    pub chars: u64,
    /// the newlines, and the bytes after the last one
    pub lines: Point,
}
