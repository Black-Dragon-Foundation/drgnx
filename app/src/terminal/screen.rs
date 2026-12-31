//! What one terminal holds: the rows that the hub sent, applied patch by patch, and the grid that a window of them
//! makes. It reads no engine and draws nothing.

use std::collections::{BTreeMap, BTreeSet};

use mot::Token;
use mynd::cells::{Cell, Cells, Cursor, Paint};
use rodd::{Colour, CursorShape, Face, Op, Patch, Row, Style, TermMeta};

/// The theme's colour for each of the 16 colours that a program names by number.
const NAMED: [Token; 16] = [
    Token::BorderStrong,
    Token::Error,
    Token::Ok,
    Token::Warn,
    Token::Accent,
    Token::Kw,
    Token::Ty,
    Token::Muted,
    Token::Subtle,
    Token::DelFg,
    Token::AddFg,
    Token::Const,
    Token::Fn,
    Token::A5,
    Token::Info,
    Token::Fg,
];

/// The rows of a terminal, oldest first: those above the screen, then the screen's.
#[derive(Default)]
pub(super) struct Screen {
    rows: Vec<Row>,
    styles: BTreeMap<u32, Style>,
    pub meta: TermMeta,
    pub version: u64,
}

/// Where a search stands: the row and the columns of a match, in letters.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Found {
    pub row: usize,
    pub from: usize,
    pub to: usize,
}

/// The colour C; none when the program left it to the view.
fn paint(c: Colour) -> Option<Paint> {
    match c {
        Colour::Default => None,
        Colour::Rgb(rgb) => Some(Paint::Program(rgb)),
        Colour::Ansi(n) => Some(Paint::Token(
            NAMED.get(usize::from(n)).copied().unwrap_or(Token::Fg),
        )),
    }
}

/// The look of one letter.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Look {
    ink: Paint,
    ground: Option<Paint>,
    strong: bool,
    italic: bool,
    underline: bool,
    strike: bool,
}

impl Look {
    fn of(style: Style) -> Look {
        let faint = style.faint.then_some(Paint::Token(Token::Subtle));
        let ink = paint(style.fg).or(faint).unwrap_or(Paint::Token(Token::Fg));
        let ground = paint(style.bg);
        let look = Look {
            ink,
            ground,
            strong: style.bold,
            italic: style.italic,
            underline: style.underline,
            strike: style.strike,
        };
        if style.inverse { look.inverted() } else { look }
    }

    fn inverted(self) -> Look {
        Look {
            ink: self.ground.unwrap_or(Paint::Token(Token::Editor)),
            ground: Some(self.ink),
            ..self
        }
    }

    fn cell(self, col: u32, wide: u32, text: String) -> Cell {
        Cell {
            col,
            wide,
            text,
            ink: self.ink,
            ground: self.ground,
            strong: self.strong,
            italic: self.italic,
            underline: self.underline,
            strike: self.strike,
        }
    }
}

fn wide_of(c: char) -> u32 {
    u32::try_from(rodd::fit_tty::char_width(c, &[])).unwrap_or(1)
}

impl Screen {
    /// Apply PATCH; false when it is made for rows that are not these: the hub must send them all again.
    pub fn apply(&mut self, patch: Patch) -> bool {
        if patch.base != 0 && patch.base != self.version {
            return false;
        }
        self.styles.extend(patch.styles);
        for op in patch.ops {
            match op {
                Op::Reset(rows) => self.rows = rows,
                Op::Insert { after, rows } => {
                    let at = match after {
                        None => 0,
                        Some(key) => match self.index(&key) {
                            Some(i) => i + 1,
                            None => return false,
                        },
                    };
                    self.rows.splice(at..at, rows);
                }
                Op::Replace(rows) => {
                    for row in rows {
                        match self.index(&row.key) {
                            Some(i) => self.rows[i] = row,
                            None => return false,
                        }
                    }
                }
                Op::Remove(keys) => {
                    // one look in a set for each row: a fast program removes very many at once
                    let gone: BTreeSet<String> = keys.into_iter().collect();
                    self.rows.retain(|r| !gone.contains(&r.key));
                }
            }
        }
        if let Some(meta) = patch.term {
            self.meta = meta;
        }
        self.version = patch.version;
        true
    }

    fn index(&self, key: &str) -> Option<usize> {
        self.rows.iter().rposition(|r| r.key == key)
    }

    /// How many rows lie above a screen of HIGH rows.
    pub fn above(&self, high: usize) -> usize {
        self.rows.len().saturating_sub(high)
    }

    /// The text of every row that is held, one line each.
    #[cfg(test)]
    fn text(&self) -> String {
        let rows = self.rows.iter().map(|r| r.text.trim_end());
        let mut out = rows.collect::<Vec<_>>().join("\n");
        out.truncate(out.trim_end().len());
        out
    }

    /// The matches of QUERY in the rows that are held, newest first. Letters are compared with no case when QUERY has
    /// no capital.
    pub fn find(&self, query: &str) -> Vec<Found> {
        if query.is_empty() {
            return Vec::new();
        }
        let cased = query.chars().any(char::is_uppercase);
        let fold = |c: char| {
            if cased {
                c
            } else {
                c.to_lowercase().next().unwrap_or(c)
            }
        };
        let wanted: Vec<char> = query.chars().map(fold).collect();
        let mut out = Vec::new();
        for (row, r) in self.rows.iter().enumerate().rev() {
            let text: Vec<char> = r.text.chars().map(fold).collect();
            for from in (0..text.len().saturating_sub(wanted.len() - 1)).rev() {
                if text[from..from + wanted.len()] == wanted[..] {
                    out.push(Found {
                        row,
                        from,
                        to: from + wanted.len(),
                    });
                }
            }
        }
        out
    }

    /// The number of the row that is first on a screen of HIGH rows, scrolled BACK rows up.
    pub fn first(&self, high: usize, back: usize) -> usize {
        let end = self.rows.len().saturating_sub(back.min(self.above(high)));
        end.saturating_sub(high)
    }

    /// How many rows are held.
    pub fn len(&self) -> usize {
        self.rows.len()
    }

    /// The text from the cell FROM to the cell TO, each a row and a column, the later one with it.
    pub fn text_between(&self, from: (usize, u32), to: (usize, u32)) -> String {
        let (from, to) = (from.min(to), from.max(to));
        let mut lines = Vec::new();
        for i in from.0..=to.0.min(self.rows.len().saturating_sub(1)) {
            let Some(row) = self.rows.get(i) else {
                break;
            };
            let first = if i == from.0 { from.1 } else { 0 };
            let last = if i == to.0 { to.1 } else { u32::MAX };
            let mut col = 0;
            let mut line = String::new();
            for c in row.text.chars() {
                let wide = wide_of(c);
                if col + wide.max(1) > first && col <= last {
                    line.push(c);
                }
                col += wide;
            }
            lines.push(line.trim_end().to_owned());
        }
        lines.join("\n")
    }

    /// The grid of a screen of HIGH rows that is scrolled BACK rows up, with the match FOUND and the cells of SELECTED
    /// marked. FOCUSED: the terminal has the keys, so a block cursor is filled.
    pub fn grid(
        &self,
        high: usize,
        back: usize,
        found: Option<Found>,
        selected: Option<((usize, u32), (usize, u32))>,
        focused: bool,
    ) -> Cells {
        let start = self.first(high, back);
        let end = (start + high).min(self.rows.len());
        let selected = selected.map(|(a, b)| (a.min(b), a.max(b)));
        let (key, col, shape, visible) = &self.meta.cursor;
        let mut grid = Cells::default();
        for (n, i) in (start..end).enumerate() {
            let Some(row) = self.rows.get(i) else {
                continue;
            };
            let cursor = (*visible && row.key == *key).then_some(*col as usize);
            let shape = if focused {
                *shape
            } else {
                CursorShape::BlockHollow
            };
            let block = cursor.filter(|_| shape == CursorShape::Block);
            let marked = found.filter(|f| f.row == i);
            let chosen = selected
                .filter(|(a, b)| (a.0..=b.0).contains(&i))
                .map(|(a, b)| {
                    let first = if i == a.0 { a.1 } else { 0 };
                    let last = if i == b.0 { b.1 } else { u32::MAX };
                    (first, last)
                });
            let (cells, at) = self.cells(row, block, marked, chosen, cursor);
            grid.rows.push(cells);
            let over = match shape {
                CursorShape::Block => None,
                CursorShape::BlockHollow => Some(Cursor::Hollow),
                CursorShape::Bar => Some(Cursor::Bar),
                CursorShape::Underline => Some(Cursor::Underline),
            };
            if let (Some(over), Some(at)) = (over, at) {
                grid.cursor = Some((u32::try_from(n).unwrap_or(0), at, over));
            }
        }
        grid
    }

    /// The pieces of ROW, with the letter at BLOCK inverted and the match MARKED; and the column of the letter at
    /// CURSOR.
    fn cells(
        &self,
        row: &Row,
        block: Option<usize>,
        marked: Option<Found>,
        chosen: Option<(u32, u32)>,
        cursor: Option<usize>,
    ) -> (Vec<Cell>, Option<u32>) {
        let plain = Look::of(Style::default());
        let looks: Vec<(usize, usize, Look)> = row
            .runs
            .iter()
            .filter_map(|(from, to, face)| match Face::parse(face) {
                Face::Style(id) => self
                    .styles
                    .get(&id)
                    .map(|s| (*from as usize, *to as usize, Look::of(*s))),
                Face::Named(_) => None,
            })
            .collect();
        let mut out: Vec<Cell> = Vec::new();
        let (mut col, mut at, mut last) = (0u32, None, None);
        let mut count = 0;
        for (i, c) in row.text.chars().enumerate() {
            count = i + 1;
            let mut look = looks
                .iter()
                .find(|(from, to, _)| (*from..*to).contains(&i))
                .map_or(plain, |l| l.2);
            if marked.is_some_and(|f| (f.from..f.to).contains(&i))
                || chosen.is_some_and(|(first, last)| (first..=last).contains(&col))
            {
                look.ground = Some(Paint::Token(Token::Sel));
            }
            if block == Some(i) {
                look = look.inverted();
            }
            if cursor == Some(i) {
                at = Some(col);
            }
            let wide = wide_of(c);
            // letters of one width and one look stand together; a wide one stands alone
            match out.last_mut() {
                Some(cell) if wide == 1 && last == Some((look, 1)) => {
                    cell.text.push(c);
                    cell.wide += 1;
                }
                Some(cell) if wide == 0 => cell.text.push(c),
                _ => out.push(look.cell(col, wide, c.to_string())),
            }
            if wide > 0 {
                last = Some((look, wide));
            }
            col += wide;
        }
        // the cursor stands after the row's text
        if let Some(c) = cursor.filter(|c| *c >= count) {
            let there = col + u32::try_from(c - count).unwrap_or(0);
            at = Some(there);
            if block.is_some() {
                out.push(plain.inverted().cell(there, 1, " ".to_owned()));
            }
        }
        (out, at)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(key: &str, text: &str) -> Row {
        Row {
            key: key.to_owned(),
            text: text.to_owned(),
            ..Row::default()
        }
    }

    fn patch(base: u64, version: u64, ops: Vec<Op>) -> Patch {
        Patch {
            view: "term:a".to_owned(),
            class: "editor".to_owned(),
            hub: 1,
            base,
            version,
            env_epoch: 0,
            ops,
            images: Vec::new(),
            styles: Vec::new(),
            term: None,
            model: None,
        }
    }

    /// Proves: patches change the rows in order, and one that was made for other rows is refused.
    #[test]
    fn patches_apply_in_order_and_a_gap_is_refused() {
        let mut s = Screen::default();
        assert!(s.apply(patch(0, 1, vec![Op::Reset(vec![row("1", "one")])])));
        let more = Op::Insert {
            after: Some("1".to_owned()),
            rows: vec![row("2", "two")],
        };
        assert!(s.apply(patch(1, 2, vec![more])));
        assert_eq!(s.text(), "one\ntwo");
        assert!(!s.apply(patch(5, 6, vec![Op::Remove(vec!["1".to_owned()])])));
        assert_eq!(s.text(), "one\ntwo");
    }

    /// Proves: after very much output, a picture holds one screen of rows, and rows that are removed are gone.
    #[test]
    fn much_output_draws_one_screen() {
        let mut s = Screen::default();
        let rows = (0..20_000).map(|i| row(&i.to_string(), "line")).collect();
        assert!(s.apply(patch(0, 1, vec![Op::Reset(rows)])));
        let old = (0..10_000).map(|i| i.to_string()).collect();
        assert!(s.apply(patch(1, 2, vec![Op::Remove(old)])));
        assert_eq!(s.len(), 10_000);
        assert_eq!(s.grid(24, 0, None, None, true).rows.len(), 24);
        assert_eq!(s.text_between((0, 0), (1, 9)), "line\nline");
    }

    /// Proves: a search goes from the newest row to the oldest, with no case for a query with no capital.
    #[test]
    fn a_search_finds_the_newest_first() {
        let mut s = Screen::default();
        s.apply(patch(
            0,
            1,
            vec![Op::Reset(vec![row("1", "Make all"), row("2", "make")])],
        ));
        let rows: Vec<usize> = s.find("make").iter().map(|f| f.row).collect();
        assert_eq!(rows, [1, 0]);
        assert_eq!(s.find("Make").len(), 1);
    }
}
