//! Where the columns of a drawn row are: the one owner of "column to x" and "x to column". The edges are those of the
//! shaped glyphs that are drawn, so the cursor, both ends of a selection, the sideways move, the reveal of the cursor and
//! the pointer stand where the text does. A column that the row's text does not reach is one plain advance.

use std::borrow::Cow;
use std::collections::HashMap;

use glitnir::text::TextRun;
use unicode_segmentation::UnicodeSegmentation;

/// How wide the cursor is, logical px (the look's `.caret`).
pub(crate) const CARET_WIDE: f32 = 2.0;

/// The width of N columns of CELL device px each.
pub(crate) fn cells(n: u32, cell: f32) -> i32 {
    (n as f32 * cell).round() as i32
}

/// The edges of one row: (column, device px from where column 0 of the row is), both rising.
#[derive(Clone, Debug)]
pub(crate) struct Row {
    first: (u32, i32),
    rest: Vec<(u32, i32)>,
    cell: f32,
}

impl Row {
    /// A row whose text starts at column FROM and has no text yet. CELL is the advance of one column, device px.
    pub fn new(from: u32, cell: f32) -> Row {
        Row {
            first: (from, cells(from, cell)),
            rest: Vec::new(),
            cell,
        }
    }

    /// The last edge: where the row's text ends so far.
    pub fn end(&self) -> (u32, i32) {
        self.rest.last().copied().unwrap_or(self.first)
    }

    /// The row's text goes on with TEXT (its tabs expanded), drawn as RUN at AT.
    pub fn piece(&mut self, text: &str, at: i32, run: &TextRun) {
        let mut col = self.end().0;
        let mut glyphs = run.glyphs.iter().peekable();
        for (byte, g) in text.grapheme_indices(true) {
            let end = byte + g.len();
            while glyphs.next_if(|p| (p.cluster as usize) < end).is_some() {}
            let x = at + glyphs.peek().map_or_else(|| run.width(), |p| p.x);
            col = col.saturating_add(skuggsja::tabs::width(g));
            self.rest.push((col, x));
        }
    }

    /// The edge number I: the first, then the rest.
    fn edge(&self, i: usize) -> (u32, i32) {
        match i.checked_sub(1) {
            Some(i) => self.rest[i],
            None => self.first,
        }
    }

    /// The x of column COL; a column inside a wide character is at its start.
    pub fn x_of(&self, col: u32) -> i32 {
        let ((first, start), (last, end)) = (self.first, self.end());
        if col < first {
            start.saturating_sub(cells(first - col, self.cell))
        } else if col > last {
            end.saturating_add(cells(col - last, self.cell))
        } else {
            self.edge(self.rest.partition_point(|e| e.0 <= col)).1
        }
    }

    /// The column of the last edge at X or left of it.
    fn col_at_most(&self, x: i32) -> u32 {
        let ((first, start), (last, end)) = (self.first, self.end());
        if x < start {
            first.saturating_sub((start.saturating_sub(x) as f32 / self.cell).ceil() as u32)
        } else if x >= end {
            last.saturating_add((x.saturating_sub(end) as f32 / self.cell).floor() as u32)
        } else {
            self.edge(self.rest.partition_point(|e| e.1 <= x)).0
        }
    }

    /// The column of the first edge at X or right of it.
    fn col_at_least(&self, x: i32) -> u32 {
        let ((first, start), (last, end)) = (self.first, self.end());
        if x <= start {
            first.saturating_sub((start.saturating_sub(x) as f32 / self.cell).floor() as u32)
        } else if x > end {
            last.saturating_add((x.saturating_sub(end) as f32 / self.cell).ceil() as u32)
        } else {
            self.edge(self.rest.partition_point(|e| e.1 < x) + 1).0
        }
    }

    /// The column of the edge nearest to X, of those whose x is at most LIMIT.
    pub fn col_near(&self, x: i32, limit: i32) -> u32 {
        let (left, right) = (self.col_at_most(x), self.col_at_least(x));
        let near = if x - self.x_of(left) <= self.x_of(right) - x {
            left
        } else {
            right
        };
        if self.x_of(near) <= limit {
            near
        } else {
            self.col_at_most(limit)
        }
    }

    /// The column at the left edge of a view WIDTH px wide in which a cursor CARET px wide at column COL shows, when
    /// column LEFT is at the edge now: the view moves as little as it must.
    pub fn side(&self, col: u32, left: u32, width: i32, caret: i32) -> u32 {
        if col < left {
            return col;
        }
        let right = self.x_of(col).saturating_add(caret);
        if right.saturating_sub(self.x_of(left)) <= width {
            left
        } else {
            self.col_at_least(right.saturating_sub(width)).min(col)
        }
    }
}

/// The rows that a view's last frame drew, with the measure of that frame.
#[derive(Default)]
pub(crate) struct Rows {
    /// Device px for one logical px.
    pub eff: f32,
    /// The advance of one column, device px.
    cell: f32,
    rows: HashMap<u64, Row>,
}

impl Rows {
    pub fn new(eff: f32, cell: f32) -> Rows {
        Rows {
            eff,
            cell,
            rows: HashMap::new(),
        }
    }

    pub fn insert(&mut self, row: u64, edges: Row) {
        self.rows.insert(row, edges);
    }

    /// Row ROW; one that the frame did not draw is plain columns.
    pub fn row(&self, row: u64) -> Cow<'_, Row> {
        self.rows
            .get(&row)
            .map_or_else(|| Cow::Owned(Row::new(0, self.cell)), Cow::Borrowed)
    }

    /// The cursor's width, device px.
    pub fn caret(&self) -> i32 {
        (CARET_WIDE * self.eff).round().max(1.0) as i32
    }
}
