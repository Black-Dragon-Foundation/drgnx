//! The clipboard manager of the editor (docs/develop/clipboard.md): the pieces that the user copied, cut, killed or pasted
//! from another program, and the view that shows them. The user is their only reader: no wire method, no tool of an agent
//! and no Luau type gives one.

pub(crate) mod act;
mod change;
mod closed;
pub(crate) mod copies;
mod marks;
pub mod owner;
mod page;
pub(crate) mod pointed;
pub mod rows;
mod small;
mod small_page;
mod target;
pub(crate) mod view;

use crate::frame::App;
use owner::Pieces;

pub(crate) use page::PieceRow;

impl App {
    /// The pieces, to read.
    pub fn pieces(&self) -> &Pieces {
        &self.pieces
    }

    /// The pieces hold on the disk what was copied so far. The run loop calls it when the editor ends.
    pub fn end_pieces(&mut self, b: &saman::Blocking) {
        self.pieces.end(b);
    }
}
