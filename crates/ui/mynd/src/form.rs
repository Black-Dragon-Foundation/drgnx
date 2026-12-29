//! Forms and levels: the places an object is shown in (one presentation per type, one arm per form), and the look's
//! elevations a card is drawn at.

/// Where and how an object is shown: its default form, or as a row, a tab, a chip, a field, in a gutter, inline.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub enum Form {
    #[default]
    Default,
    Row,
    Tab,
    Chip,
    Field,
    Gutter,
    Inline,
}

/// The look's elevations: in the buffer, raised (a card), an overlay (a popup), modal (the palette).
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Level {
    InBuffer,
    Raised,
    Overlay,
    Modal,
}

impl Level {
    /// The look's surface token of the level.
    pub fn surface(self) -> mot::Token {
        match self {
            Level::InBuffer => mot::Token::Editor,
            Level::Raised => mot::Token::Panel,
            Level::Overlay | Level::Modal => mot::Token::Raised,
        }
    }
}
