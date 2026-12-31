//! Where the columns of a drawn row are: the one owner of "column to x" and "x to column". The edges are those of the
//! shaped glyphs that are drawn, so the cursor, both ends of a selection, the sideways move, the reveal of the cursor and
//! the pointer stand where the text does. A column that the row's text does not reach is one plain advance.
//!
//! Characters that run from right to left stand on the screen in the other order: a cursor before one is at its right
//! edge, and what is selected can be more than one part of the row ([`Row::parts`]).

use std::borrow::Cow;
use std::collections::HashMap;

use glitnir::text::TextRun;
use unicode_segmentation::UnicodeSegmentation;

/// The width of N columns of CELL device px each.
pub(crate) fn cells(n: u32, cell: f32) -> i32 {
    (n as f32 * cell).round() as i32
}

/// The edges of one row: (column, device px from where column 0 of the row is), both rising.
#[derive(Clone, Debug)]
pub(crate) struct Row {
    first: (u32, i32),
    rest: Vec<(u32, i32)>,
    /// The stretches that run from right to left: the numbers of their first and last edges. Between those the edges are
    /// what the widths add up to in the order of the text; on the screen the stretch is the mirror of that.
    turned: Vec<(usize, usize)>,
    cell: f32,
}

impl Row {
    /// A row whose text starts at column FROM and has no text yet. CELL is the advance of one column, device px.
    pub fn new(from: u32, cell: f32) -> Row {
        Row {
            first: (from, cells(from, cell)),
            rest: Vec::new(),
            turned: Vec::new(),
            cell,
        }
    }

    /// The last edge: where the row's text ends so far.
    pub fn end(&self) -> (u32, i32) {
        self.rest.last().copied().unwrap_or(self.first)
    }

    /// The row's text goes on with TEXT (its tabs expanded), drawn as RUN at AT.
    pub fn piece(&mut self, text: &str, at: i32, run: &TextRun) {
        let (mut col, mut x) = self.end();
        let glyphs = &run.glyphs;
        // the next glyph; and of the stretch from right to left that the text is in: its glyphs that are left, the glyph
        // after it, and its first edge
        let mut next = 0;
        let mut turn: Option<(usize, usize, usize)> = None;
        for (byte, g) in text.grapheme_indices(true) {
            let end = byte + g.len();
            let before = |i: usize| (glyphs[i].cluster as usize) < end;
            if turn.is_none() {
                let falls = |i: usize| glyphs[i + 1].cluster <= glyphs[i].cluster;
                let last = (next..glyphs.len().saturating_sub(1))
                    .find(|i| !falls(*i))
                    .unwrap_or(glyphs.len().saturating_sub(1));
                if next < last && glyphs[last].cluster < glyphs[next].cluster && before(last) {
                    turn = Some((last + 1, last + 1, self.rest.len()));
                }
            }
            if let Some((left, after, from)) = &mut turn {
                // the first character of the stretch is the last one of its glyphs
                while *left > next && before(*left - 1) {
                    *left -= 1;
                    x += glyphs[*left].adv;
                }
                if *left == next {
                    next = *after;
                    let to = self.rest.len() + 1;
                    // one character alone has no order
                    if to - *from > 1 {
                        self.turned.push((*from, to));
                    }
                    turn = None;
                }
            } else {
                while next < glyphs.len() && before(next) {
                    next += 1;
                }
                x = at + glyphs.get(next).map_or_else(|| run.width(), |p| p.x);
            }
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

    /// The stretch from right to left that a cursor at column COL is in: the numbers of its first and last edges.
    fn turned_at(&self, col: u32) -> Option<(usize, usize)> {
        if self.turned.is_empty() || col < self.first.0 || col > self.end().0 {
            return None;
        }
        let i = self.rest.partition_point(|e| e.0 <= col);
        self.turned
            .iter()
            .copied()
            .find(|t| (t.0..t.1).contains(&i))
    }

    /// Where a cursor at column COL is: at the edge where the character after it starts. A column inside a wide character
    /// is at its start.
    pub fn x_of(&self, col: u32) -> i32 {
        let x = self.edge_of(col);
        match self.turned_at(col) {
            Some(t) => self.edge(t.0).1 + self.edge(t.1).1 - x,
            None => x,
        }
    }

    /// The left side of a cursor CARET px wide at column COL: it stands on the character after it, which in a stretch from
    /// right to left is at the left of the edge. So it never hides a thin character before it.
    pub fn caret_x(&self, col: u32, caret: i32) -> i32 {
        let x = self.x_of(col);
        if self.turned_at(col).is_some() {
            x.saturating_sub(caret)
        } else {
            x
        }
    }

    /// How wide the row is up to column COL, in the order of the text: what a view that starts at COL has cut off.
    pub fn edge_of(&self, col: u32) -> i32 {
        let ((first, start), (last, end)) = (self.first, self.end());
        if col < first {
            start.saturating_sub(cells(first - col, self.cell))
        } else if col > last {
            end.saturating_add(cells(col - last, self.cell))
        } else {
            self.edge(self.rest.partition_point(|e| e.0 <= col)).1
        }
    }

    /// Where the characters from column FROM to column TO are on the screen, from left to right: one part, or more where
    /// text that runs from right to left is cut.
    pub fn parts(&self, from: u32, to: u32) -> Vec<(i32, i32)> {
        let (mut at, end) = (self.edge_of(from), self.edge_of(to));
        let mut out: Vec<(i32, i32)> = Vec::new();
        let mut add = |a: i32, z: i32| match out.last_mut() {
            _ if a >= z => {}
            Some(last) if last.1 == a => last.1 = z,
            _ => out.push((a, z)),
        };
        for t in &self.turned {
            let (left, right) = (self.edge(t.0).1, self.edge(t.1).1);
            let (a, z) = (at.max(left), end.min(right));
            if a < z {
                add(at, a);
                add(left + right - z, left + right - a);
                at = z;
            }
        }
        add(at, end);
        out
    }

    /// The place X of the screen in the order of the text.
    fn in_order(&self, x: i32) -> i32 {
        self.turned
            .iter()
            .map(|t| (self.edge(t.0).1, self.edge(t.1).1))
            .find(|(left, right)| *left < x && x < *right)
            .map_or(x, |(left, right)| left + right - x)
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

    /// The column of the edge nearest to the place X of the screen, of those whose x is at most LIMIT.
    pub fn col_near(&self, x: i32, limit: i32) -> u32 {
        let x = self.in_order(x);
        let (left, right) = (self.col_at_most(x), self.col_at_least(x));
        let near = if x - self.edge_of(left) <= self.edge_of(right) - x {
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
        let at = self.caret_x(col, caret);
        // the column whose edge the cursor is at, in the order of the text
        let col = if self.turned.is_empty() {
            col
        } else {
            self.col_at_most(at)
        };
        if col < left {
            return col;
        }
        let right = at.saturating_add(caret);
        if right.saturating_sub(self.edge_of(left)) <= width {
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
    /// How wide a cursor is, logical px ([`crate::Rules::cursor_width`]).
    wide: f32,
    rows: HashMap<u64, Row>,
}

impl Rows {
    pub fn new(eff: f32, cell: f32, wide: f32) -> Rows {
        Rows {
            eff,
            cell,
            wide,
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
        (self.wide * self.eff).round().max(1.0) as i32
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use glitnir::atlas::{AtlasKind, GlyphId};
    use glitnir::geom::{Px, Rect};

    /// A run whose glyphs start at the bytes CLUSTERS of its text, from left to right, each 10 px wide.
    fn run(clusters: &[u32]) -> TextRun {
        TextRun {
            x: 0,
            baseline: 0,
            glyphs: (0..)
                .zip(clusters)
                .map(|(i, cluster)| glitnir::text::PlacedGlyph {
                    key: GlyphId {
                        font: 0,
                        glyph: 0,
                        size_px: 10,
                        scale120: 120,
                    },
                    x: i * 10,
                    adv: 10,
                    kind: AtlasKind::A8,
                    cluster: *cluster,
                })
                .collect(),
            color: 0,
            masks: glitnir::masks::Masks::default(),
            clip: Rect::new(Px(0), Px(0), Px(0), Px(0)),
            ellipsis: None,
        }
    }

    /// `ab`, four Hebrew letters, `c`: the letters are drawn from right to left.
    fn turned() -> Row {
        let mut row = Row::new(0, 10.0);
        row.piece(
            "ab\u{5E9}\u{5DC}\u{5D5}\u{5DD}c",
            0,
            &run(&[0, 1, 8, 6, 4, 2, 10]),
        );
        row
    }

    #[test]
    fn a_cursor_in_text_from_right_to_left_is_before_the_next_character() {
        let row = turned();
        let at: Vec<i32> = (0..=8).map(|col| row.x_of(col)).collect();
        assert_eq!(at, [0, 10, 60, 50, 40, 30, 60, 70, 80]);
        // the cursor stands on that character, also when it is drawn at its right side
        let left: Vec<i32> = (0..=8).map(|col| row.caret_x(col, 2)).collect();
        assert_eq!(left, [0, 10, 58, 48, 38, 28, 60, 70, 80]);
        // a press beside a letter goes to that place
        for (x, col) in [(1, 0), (11, 1), (49, 3), (38, 4), (31, 5), (68, 7)] {
            assert_eq!(row.col_near(x, 1000), col, "at {x}");
        }
    }

    #[test]
    fn a_selection_in_text_from_right_to_left_is_where_its_letters_are() {
        let row = turned();
        for (from, to, parts) in [
            (2, 5, &[(30, 60)][..]),
            (2, 6, &[(20, 60)]),
            (0, 4, &[(0, 20), (40, 60)]),
            (4, 7, &[(20, 40), (60, 70)]),
            (0, 9, &[(0, 90)]),
            (3, 3, &[]),
        ] {
            assert_eq!(row.parts(from, to), parts, "{from}..{to}");
        }
    }

    #[test]
    fn a_view_moves_to_a_cursor_in_text_from_right_to_left() {
        let row = turned();
        // 32 px wide: the cursor at column 5 is at x 28, the one at column 2 at x 58
        assert_eq!(row.side(5, 0, 32, 2), 0);
        assert_eq!(row.side(2, 0, 32, 2), 3);
        assert_eq!(row.side(5, 6, 32, 2), 2);
    }

    #[test]
    fn text_from_left_to_right_and_one_letter_alone_keep_their_order() {
        let mut row = Row::new(0, 10.0);
        row.piece("a\u{5DD}bc", 0, &run(&[0, 1, 3, 4]));
        let at: Vec<i32> = (0..=5).map(|col| row.x_of(col)).collect();
        assert_eq!(at, [0, 10, 20, 30, 40, 50]);
        assert_eq!(row.parts(1, 3), [(10, 30)]);
        assert_eq!(row.side(1, 3, 32, 2), 1);
    }
}
