//! The values of the text views and of the input that a host sets for all its documents. The host reads its settings and
//! gives them here: nothing below the host reads a setting.

use std::time::Duration;

/// The values, as they are with no host that sets them.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Rules {
    /// A text of a file has a gutter with its line numbers.
    pub line_numbers: bool,
    /// The caret of a text of a file blinks. The caret of a field blinks in each case.
    pub cursor_blinks: bool,
    /// How long a caret that blinks is on, and then off.
    pub blink_time: Duration,
    /// The width of a cursor, logical px.
    pub cursor_width: f32,
    /// The most cursors of one view.
    pub cursors_most: usize,
    /// The most bytes of text that one copy takes.
    pub copy_most: usize,
    /// How far a press moves before it is a drag, logical px.
    pub drag_px: f32,
    /// The most rows of the field of a talk.
    pub message_rows: usize,
}

impl Default for Rules {
    fn default() -> Rules {
        Rules {
            line_numbers: true,
            cursor_blinks: false,
            blink_time: Duration::from_millis(530),
            cursor_width: 2.0,
            cursors_most: skjal::CURSORS_MOST,
            copy_most: 8 << 20,
            drag_px: 4.0,
            message_rows: crate::kit::size::COMPOSER_ROWS,
        }
    }
}
