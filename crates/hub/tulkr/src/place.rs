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
    pub fn of(capabilities: &Value) -> Encoding {
        match capabilities.get("positionEncoding").and_then(Value::as_str) {
            Some("utf-8") => Encoding::Utf8,
            Some("utf-32") => Encoding::Utf32,
            _ => Encoding::Utf16,
        }
    }

    fn units(self, c: char) -> usize {
        match self {
            Encoding::Utf8 => c.len_utf8(),
            Encoding::Utf16 => c.len_utf16(),
            Encoding::Utf32 => 1,
        }
    }

    /// PLACE, whose line has the text LINE (without its end), as the server counts it. `None` for a place that is not
    /// in that line.
    pub fn position(self, line: &str, place: Place) -> Option<Position> {
        let bytes = usize::try_from(place.column.checked_sub(1)?).ok()?;
        let character: usize = line.get(..bytes)?.chars().map(|c| self.units(c)).sum();
        Some(Position {
            line: place.line.checked_sub(1)?,
            character: u32::try_from(character).ok()?,
        })
    }

    /// The server's POSITION, whose line has the text LINE (without its end), as our place. A character past the end of
    /// the line is the end of the line (the protocol's rule). `None` for a character inside one of the text's characters.
    pub fn place(self, line: &str, position: Position) -> Option<Place> {
        let wanted = usize::try_from(position.character).ok()?;
        let (mut units, mut bytes) = (0, 0);
        for c in line.chars() {
            if units >= wanted {
                break;
            }
            units += self.units(c);
            bytes += c.len_utf8();
        }
        if units > wanted {
            return None;
        }
        Some(Place {
            line: position.line.checked_add(1)?,
            column: u32::try_from(bytes).ok()?.checked_add(1)?,
        })
    }

    /// The server's POSITION in TEXT, whose lines end with `\n` or `\r\n`, as our place. The line after the last one is
    /// the end of the text: a server names it for a range that goes to the end. `None` for a line further on, and as
    /// [`Encoding::place`].
    pub fn place_in(self, text: &str, position: Position) -> Option<Place> {
        let wanted = usize::try_from(position.line).ok()?;
        if let Some(line) = text.split('\n').nth(wanted) {
            return self.place(line.strip_suffix('\r').unwrap_or(line), position);
        }
        if wanted != text.split('\n').count() {
            return None;
        }
        let last = text.split('\n').next_back()?;
        Some(Place {
            line: position.line,
            column: u32::try_from(last.len()).ok()?.checked_add(1)?,
        })
    }
}
