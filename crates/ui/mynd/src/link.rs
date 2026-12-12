//! The hover link of "show markup" (spec 9.9): a block built by a Luau document records the line of the `ui.NAME(...)`
//! call that built it, so that hovering a block names its source line, and a source line names its blocks. The blocks of
//! the link are drawn with a ring.

use std::sync::Arc;

use kvardi::Lp;

use crate::block::BlockId;
use crate::host::Documents;

/// A place in a Luau module: the module's name (its path) and a line (from 1).
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Site {
    pub module: Arc<str>,
    pub line: u32,
}

impl Documents {
    /// The line of the Luau call that built block B; none for a block that Rust code built.
    pub fn site_of(&self, _b: BlockId) -> Option<Site> {
        None
    }

    /// The site of the innermost block with one at AT in window WINDOW (the last frame's places).
    pub fn site_at(&self, _window: u64, _at: (Lp, Lp)) -> Option<Site> {
        None
    }

    /// The blocks that the calls on line LINE of module MODULE built, in document order.
    pub fn blocks_on(&self, _module: &str, _line: u32) -> Vec<BlockId> {
        Vec::new()
    }

    /// Link BLOCKS: the next frame draws each with a ring. An empty list ends the link.
    pub fn link(&mut self, blocks: Vec<BlockId>) {
        self.inp.linked = blocks;
    }

    /// The blocks of the link now.
    pub fn linked(&self) -> &[BlockId] {
        &self.inp.linked
    }
}
