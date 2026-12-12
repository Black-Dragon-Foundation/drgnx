//! The hover link of "show markup" (spec 9.9): a block built by a Luau document records the line of the `ui.NAME(...)`
//! call that built it, so that hovering a block names its source line, and a source line names its blocks. The blocks of
//! the link are drawn with a ring.

use std::sync::Arc;

use kvardi::Lp;
use skra::DocId;
use tafl::{Obj, Rd};
use vefr::Bias;

use crate::block::BlockId;
use crate::host::Documents;
use crate::view::{Ranged, TextPos};

/// A place in a Luau module: the module's name (its path) and a line (from 1).
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Site {
    pub module: Arc<str>,
    pub line: u32,
}

tafl::model! {
    /// A line of a source text that the hover link names: the item of the set a markup pane decorates with
    /// [`Deco::Link`](crate::view::Deco::Link).
    pub struct LinkLine { pub from: TextPos, pub to: TextPos }
}

impl Ranged for LinkLine {
    fn range(it: Obj<Self>, r: &Rd) -> (TextPos, TextPos) {
        (it.from(r), it.to(r))
    }
}

impl Documents {
    /// The line of source DOC (the text of module MODULE) that built the block under AT in window WINDOW, as the
    /// decoration the markup pane's view shows: the whole line, held by anchors. None over a block that MODULE did not
    /// build.
    pub fn hover_link(
        &self,
        window: u64,
        at: (Lp, Lp),
        module: &str,
        doc: DocId,
    ) -> Option<LinkLine> {
        let site = self.site_at(window, at).filter(|s| &*s.module == module)?;
        let line = usize::try_from(site.line).ok()?.checked_sub(1)?;
        self.text_doc(doc, |d| {
            let b = d.buffer();
            let r = b.line_chars(line)?;
            Some(LinkLine {
                from: TextPos(b.anchor(r.start, Bias::Right)),
                to: TextPos(b.anchor(r.end, Bias::Left)),
            })
        })
        .ok()
        .flatten()
    }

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
