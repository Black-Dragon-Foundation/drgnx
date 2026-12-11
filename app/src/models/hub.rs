//! The hub link as a cell: the link's typed state (`erindi::State`), written by the UI thread when the link tells it the
//! state changed ([`crate::frame::App::poll_hub`]). The status bar's hub segment reads it; nothing else writes it.

use tafl::{Engine, InstanceKey, Origin, State};

/// The link's state, as the documents read it.
#[derive(Clone, Copy)]
pub struct Link {
    cell: State<erindi::State>,
}

impl Link {
    /// The cell, holding STATE until the first message.
    pub fn new(e: &mut Engine, state: erindi::State) -> Link {
        let slab = e.slab(InstanceKey {
            doc: "hub".into(),
            path: std::sync::Arc::from(&[][..]),
        });
        Link {
            cell: e.durable(slab, state),
        }
    }

    /// The cell, to read inside a formula.
    pub fn cell(&self) -> State<erindi::State> {
        self.cell
    }

    /// The link's state now.
    pub fn get(&self, e: &Engine) -> erindi::State {
        e.peek(self.cell)
    }

    /// The one writer: the link says its state is STATE. True when the cell changed.
    pub fn set(&self, e: &mut Engine, state: erindi::State) -> bool {
        let changed = e.peek(self.cell) != state;
        e.write(Origin::Model, |w| self.cell.set(w, state));
        changed
    }
}
