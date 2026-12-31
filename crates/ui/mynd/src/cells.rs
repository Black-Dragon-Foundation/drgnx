//! A grid of monospace cells ([`crate::Ui::cells`]): a terminal's screen. Each piece of a row stands at its column, so
//! a letter that is wider than the font says does not move what comes after it.

use kvardi::Scale;
use stafr::{Fonts, Role};

/// The colour of a piece: a token of the theme, or one that the program in a terminal chose.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Paint {
    Token(mot::Token),
    Program([u8; 3]),
}

/// A piece of a row: letters of one look, from column COL over WIDE columns.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Cell {
    pub col: u32,
    pub wide: u32,
    pub text: String,
    pub ink: Paint,
    /// None: the surface under the grid.
    pub ground: Option<Paint>,
    pub strong: bool,
    pub italic: bool,
    pub underline: bool,
    pub strike: bool,
}

/// The shapes of a cursor that lie over its cell. A block cursor is a piece of the row with its colours exchanged.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Cursor {
    Hollow,
    Bar,
    Underline,
}

/// The rows of the grid, top to bottom, and the cursor with its row and column.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct Cells {
    pub rows: Vec<Vec<Cell>>,
    pub cursor: Option<(u32, u32, Cursor)>,
}

/// How wide a column is and how high a row, in device pixels at SCALE.
pub fn cell_size(b: &saman::Blocking, fonts: &Fonts, scale: &Scale) -> (f32, i32) {
    let wide = stafr::advance(b, fonts, Role::Code, "M", None, scale);
    let high = fonts.metrics(b, Role::Code, scale).line_height.0;
    (wide.max(1.0), high.max(1))
}
