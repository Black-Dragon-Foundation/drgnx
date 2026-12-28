//! The clipboard manager of the editor (docs/develop/clipboard.md): the pieces that the user copied, cut, killed or pasted
//! from another program. The user is their only reader: no wire method, no tool of an agent and no Luau type gives one.

pub mod owner;

use crate::frame::App;
use owner::Pieces;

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
