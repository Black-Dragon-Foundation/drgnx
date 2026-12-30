//! What the pointer is over, for its shape: the one reader of the last frame's layout for it. A view says nothing of the
//! pointer's shape: it follows from what its blocks are (docs/develop/ui.md, "The shape of the pointer").

use kvardi::Lp;

use crate::block::{BlockId, Kind, Style};
use crate::host::Documents;

/// What a point of a window is to the pointer.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Under {
    /// Text that takes a cursor (a file's text, or a field), or that can be selected.
    Text,
    /// Words that a click follows ([`Style::Link`]).
    Link,
    /// All the rest: rows, buttons, text that is only shown, a scroll bar, line numbers, a disabled part, or nothing.
    Other,
}

impl Documents {
    /// What the point AT of window WINDOW is, in the last frame that was built. While a command picks an object, a click
    /// on a text picks too, so nothing is [`Under::Text`].
    pub fn under(&self, window: u64, at: (Lp, Lp)) -> Under {
        let Some(hit) = self.hit(window, at) else {
            return Under::Other;
        };
        let blocks = || {
            hit.blocks
                .iter()
                .filter_map(|b| Some((*b, self.tree.get(*b)?)))
        };
        if self.picking().is_some() || blocks().any(|(_, n)| n.mods.disabled) {
            return Under::Other;
        }
        // the innermost block that a press does something with says it
        blocks()
            .find_map(|(b, n)| match &n.kind {
                Kind::Input { .. } => Some(Under::Text),
                Kind::View(_) => Some(self.under_view(b, at)),
                Kind::Button { .. } => Some(Under::Other),
                _ if n.mods.press.is_some() => Some(match n.mods.style {
                    Style::Link | Style::LinkSmall => Under::Link,
                    _ => Under::Other,
                }),
                _ => None,
            })
            .unwrap_or(if self.on_words(window, at) {
                Under::Text
            } else {
                Under::Other
            })
    }

    /// The place X of view block B: its text has the line numbers before it and the scroll bar after it.
    fn under_view(&self, b: BlockId, (x, y): (Lp, Lp)) -> Under {
        let seen = self
            .view_at_block(b)
            .and_then(|v| self.text.panes.get(&v.key())?.seen);
        match seen {
            Some(s) if x.0 >= s.x && s.bar_x.is_none_or(|bar| x.0 < bar) && !s.on_across(y.0) => {
                Under::Text
            }
            _ => Under::Other,
        }
    }
}
