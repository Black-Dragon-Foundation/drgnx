//! The frame: what a window's documents draw. It syncs the structure (`when`, `switch`, `each`, `list`), lays the
//! blocks out, emits their display items and the damage, and gives one `Content` layer commit per window.

use glitnir::layer::LayerCommit;
use kvardi::{Lp, Scale};
use tafl::{Engine, Key};

use crate::block::{BlockId, InstanceId};
use crate::host::Documents;
use crate::layout::{Anchor, Hit, Placed};

/// What a frame needs: the engine, the window's scale, the fonts, the one shaped-line cache, the atlases the glyphs
/// go into, and the theme.
pub struct WindowFrame<'a> {
    pub engine: &'a mut Engine,
    pub window: u64,
    pub scale: Scale,
    pub fonts: &'a stafr::Fonts,
    pub cache: &'a mut stafr::LineCache,
    pub atlases: &'a mut glitnir::atlas::Atlases,
    pub theme: &'a mot::Theme,
}

/// The frame's counters since the documents were made.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counters {
    /// Block layouts run.
    pub layouts: u64,
    /// Texts measured (a miss of the measure cache: a new text, width or scale).
    pub measures: u64,
    /// Frames that drew.
    pub frames: u64,
}

impl Documents {
    /// The frame of window W.window for the instances ROOTS: one `Content` layer, its scene and its damage (empty when
    /// nothing changed).
    pub fn frame(
        &mut self,
        _w: WindowFrame,
        _roots: &[InstanceId],
    ) -> villa::Result<Vec<LayerCommit>> {
        Ok(Vec::new())
    }

    /// Where block B was placed in the last frame; `None` when it was not (hidden by its track's drop order, out of
    /// its list's window, or gone).
    pub fn placed(&self, b: BlockId) -> Option<Placed> {
        self.lay.placed.get(&b).copied()
    }

    /// What window WINDOW's point AT hits in the last frame's layout.
    pub fn hit(&self, _window: u64, _at: (Lp, Lp)) -> Option<Hit> {
        None
    }

    /// Scroll list block B so that A holds (the next frame places its rows from it).
    pub fn scroll_to(&mut self, b: BlockId, a: Anchor) {
        self.lay.anchors.insert(b, a);
    }

    /// List block B's anchor.
    pub fn anchor(&self, b: BlockId) -> Option<Anchor> {
        self.lay.anchors.get(&b).copied()
    }

    /// The block built for the item with key K of list or each block B, when it is built.
    pub fn item_block(&self, _b: BlockId, _k: Key) -> Option<BlockId> {
        None
    }

    /// How many times block B was laid out.
    pub fn layouts_of(&self, b: BlockId) -> u64 {
        self.lay.runs.get(&b).copied().unwrap_or(0)
    }

    pub fn counters(&self) -> Counters {
        Counters::default()
    }
}
