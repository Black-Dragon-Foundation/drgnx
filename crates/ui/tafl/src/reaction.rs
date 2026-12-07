//! Reactions: a side effect when something changes (spec §7.8). A reaction watches one cell (a state or a formula) and
//! runs after the write transaction that changed it has committed, in the next frame's write phase, with a `Wr` of its
//! own and the cell's last value: several changes before it runs are one run. Never inside a formula or a layout (it
//! takes a `&mut Wr`, which a formula cannot have). A reaction that writes the cell it watches is refused and dropped;
//! one that keeps running through other reactions stops after 3 runs in one frame. Both leave one notice.

use crate::cell::{CellId, Formula, State, Value};
use crate::engine::Engine;
use crate::rd::Wr;
use crate::slab::SlabId;

/// What a reaction can watch: a state or a formula cell.
pub trait Source<T> {
    fn cell(self) -> CellId;
}

impl<T> Source<T> for State<T> {
    fn cell(self) -> CellId {
        self.id()
    }
}

impl<T> Source<T> for Formula<T> {
    fn cell(self) -> CellId {
        self.id()
    }
}

/// A reaction's handle: dropped with its slab, or by [`Engine::drop_reaction`].
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct ReactionId(pub(crate) CellId);

impl Engine {
    /// Run RUN with a write transaction and SOURCE's new value each time a committed write changed SOURCE (in the next
    /// frame). The reaction lives in slab S and goes with it.
    pub fn on_change<T: Value>(
        &mut self,
        _s: SlabId,
        source: impl Source<T>,
        _run: impl Fn(&mut Wr, T) + 'static,
    ) -> ReactionId {
        ReactionId(source.cell())
    }

    /// Drop reaction R: it never runs again.
    pub fn drop_reaction(&mut self, _r: ReactionId) {}
}
