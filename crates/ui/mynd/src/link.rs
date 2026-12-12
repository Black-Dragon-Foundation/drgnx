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
    pub fn site_of(&self, b: BlockId) -> Option<Site> {
        self.tree.get(b)?.site.clone()
    }

    /// The site of the innermost block with one at AT in window WINDOW (the last frame's places).
    pub fn site_at(&self, window: u64, at: (Lp, Lp)) -> Option<Site> {
        self.hit(window, at)?
            .blocks
            .iter()
            .find_map(|b| self.site_of(*b))
    }

    /// The blocks that the calls on line LINE of module MODULE built, in the order of the arena (the order they were
    /// built in).
    pub fn blocks_on(&self, module: &str, line: u32) -> Vec<BlockId> {
        self.tree
            .ids()
            .filter(|b| {
                self.site_of(*b)
                    .is_some_and(|s| &*s.module == module && s.line == line)
            })
            .collect()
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
