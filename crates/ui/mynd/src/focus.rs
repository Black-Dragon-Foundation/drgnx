//! Focus: one focused block per window. The tab order is document order over the focusable blocks (fields, buttons,
//! lists, presentations with a default command) that the last frame placed; the focus ring is a decoration of the
//! focused block.

use crate::block::{BlockId, BlockName, Kind};
use crate::host::Documents;

impl Documents {
    /// Window WINDOW's focused block.
    pub fn focus(&self, window: u64) -> Option<BlockName> {
        self.focused(window).and_then(|b| self.key_of(b))
    }

    /// The focused block's id (none when the block is gone).
    pub fn focused(&self, window: u64) -> Option<BlockId> {
        self.inp
            .focus
            .get(&window)
            .copied()
            .filter(|b| self.tree.get(*b).is_some())
    }

    /// Focus block B in window WINDOW (a block that cannot take the focus is refused).
    pub fn set_focus(&mut self, window: u64, b: BlockId) -> bool {
        if !self.focusable(b) {
            return false;
        }
        self.inp.focus.insert(window, b);
        true
    }

    /// Whether B takes the focus: a field, a button, a list, or a presentation whose type has a default command.
    pub(crate) fn focusable(&self, b: BlockId) -> bool {
        match self.tree.get(b).map(|n| &n.kind) {
            Some(
                Kind::Input { .. }
                | Kind::Button { .. }
                | Kind::Each { windowed: true, .. }
                | Kind::View(_),
            ) => true,
            Some(Kind::Show { obj, .. }) => self
                .pres
                .by_type
                .get(obj.ty())
                .is_some_and(|p| p.default.is_some()),
            _ => false,
        }
    }

    /// Move window WINDOW's focus to the next focusable block in document order (BACK: the one before), wrapping.
    pub(crate) fn tab(&mut self, window: u64, back: bool) -> bool {
        let order: Vec<BlockId> = self
            .instances
            .iter()
            .flatten()
            .filter(|x| x.at.window == window)
            .flat_map(|x| self.tree.subtree(x.root))
            .filter(|b| self.focusable(*b) && self.lay.placed.contains_key(b))
            .collect();
        if order.is_empty() {
            return false;
        }
        let at = self
            .focused(window)
            .and_then(|f| order.iter().position(|b| *b == f));
        let n = order.len();
        let next = match (at, back) {
            (None, false) => 0,
            (None, true) => n - 1,
            (Some(i), false) => (i + 1) % n,
            (Some(i), true) => (i + n - 1) % n,
        };
        self.inp.focus.insert(window, order[next]);
        true
    }
}
