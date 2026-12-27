//! A place in a text, ours and the protocol's. Ours is a line and a column from 1, the column in bytes (as
//! `hrafn::resolve` has it). The protocol's is a line from 0 and a character from 0 in the units of the encoding that
//! the server chose.

use serde_json::Value;

/// The encodings that a client offers in `general.positionEncodings`, the best one first.
pub const OFFERED: [&str; 2] = ["utf-8", "utf-16"];

/// A line and a column from 1, the column in bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Place {
    pub line: u32,
    pub column: u32,
}

/// The protocol's `Position`: a line and a character from 0.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Position {
    pub line: u32,
    pub character: u32,
}

/// The units that a server counts a character in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Encoding {
    Utf8,
    Utf16,
    Utf32,
}

impl Encoding {
    /// The encoding of a server with these CAPABILITIES. A server that says nothing has UTF-16.
    pub fn of(_capabilities: &Value) -> Encoding {
        Encoding::Utf16
    }

    /// PLACE, whose line has the text LINE (without its end), as the server counts it. `None` for a place that is not
    /// in that line.
    pub fn position(self, _line: &str, _place: Place) -> Option<Position> {
        None
    }

    /// The server's POSITION, whose line has the text LINE, as our place. A character past the end of the line is the
    /// end of the line (the protocol's rule). `None` for a character inside one of the text's characters.
    pub fn place(self, _line: &str, _position: Position) -> Option<Place> {
        None
    }
}
