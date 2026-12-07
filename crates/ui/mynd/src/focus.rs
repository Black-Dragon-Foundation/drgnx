//! Focus: one focused block per window. The tab order is document order over the focusable blocks (fields, buttons,
//! lists, presentations with a default command); the focus ring is a decoration of the focused block.

use crate::block::{BlockId, BlockName};
use crate::host::Documents;

impl Documents {
    /// Window WINDOW's focused block.
    pub fn focus(&self, _window: u64) -> Option<BlockName> {
        None
    }

    /// The focused block's id.
    pub fn focused(&self, _window: u64) -> Option<BlockId> {
        None
    }

    /// Focus block B in window WINDOW (a block that cannot take the focus is refused).
    pub fn set_focus(&mut self, _window: u64, _b: BlockId) -> bool {
        false
    }
}
