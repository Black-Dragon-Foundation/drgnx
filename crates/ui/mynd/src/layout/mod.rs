//! Layout: three families (flow for text, blocks stacked down a column, tracks along a row or a column), a size kind
//! per axis, two passes per axis (widths flow down, heights flow up). A block whose size does not depend on its
//! content is a relayout boundary: a change inside it lays out nothing outside. Lists place their rows from an anchor
//! (an item's key and its offset, never a pixel), with summed heights for the rows not built.

pub mod bar;
mod free_room;
mod heights;
pub(crate) mod pass;
pub mod text;

use std::collections::{HashMap, HashSet};

use glitnir::geom::Rect;
use kvardi::{Lp, Px, Scale};
use tafl::{AnyList, AnyObj, Engine, Key};

pub use heights::Heights;

use crate::block::{BlockId, BlockName};
use crate::frame::Counters;

/// A rectangle in logical px.
#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub struct LpRect {
    pub x: Lp,
    pub y: Lp,
    pub w: Lp,
    pub h: Lp,
}

impl LpRect {
    pub fn new(x: Lp, y: Lp, w: Lp, h: Lp) -> LpRect {
        LpRect { x, y, w, h }
    }

    /// The rectangle in device px at S: each edge rounded on its own (`kvardi`'s one rule), so the parts of a track
    /// sum to the track and neighbours share their edge.
    pub fn to_px(&self, s: &Scale) -> Rect {
        let (l, t) = (self.x.to_px(s).0, self.y.to_px(s).0);
        let (r, b) = (self.right().to_px(s).0, self.bottom().to_px(s).0);
        Rect::new(Px(l), Px(t), Px(r - l), Px(b - t))
    }

    pub fn contains(&self, at: (Lp, Lp)) -> bool {
        at.0.0 >= self.x.0
            && at.1.0 >= self.y.0
            && at.0.0 < self.x.0 + self.w.0
            && at.1.0 < self.y.0 + self.h.0
    }

    pub fn right(&self) -> Lp {
        Lp(self.x.0 + self.w.0)
    }

    pub fn bottom(&self) -> Lp {
        Lp(self.y.0 + self.h.0)
    }
}

/// Where a block was placed, and its text's baseline.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Placed {
    pub rect: LpRect,
    pub baseline: Option<Lp>,
}

/// A list's scroll position: the item KEY's top is OFFSET below the list's top (negative: scrolled partly out).
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Anchor {
    pub key: Key,
    pub offset: Lp,
}

/// What a point hits: the blocks from the innermost out, and the innermost presentation's object and type.
#[derive(Clone, PartialEq, Debug)]
pub struct Hit {
    pub chain: Vec<BlockName>,
    pub blocks: Vec<BlockId>,
    pub object: Option<AnyObj>,
    pub ty: Option<&'static str>,
}

/// The layout's store: each block's place in the last frame, the lists' anchors and heights, each block's last layout
/// (keyed by what it was laid out for: an entry whose input differs is a miss), the scale it was laid out at, each
/// window's display items, and the counters.
#[derive(Default)]
pub(crate) struct Layout {
    pub placed: HashMap<BlockId, Placed>,
    /// Where each window's last frame drew the caret of its focused field, and that field (window device px).
    pub carets: HashMap<u64, (BlockId, Rect)>,
    /// Where the last frame that drew each field put its cursor's places: the byte offset, and its place from the
    /// window's left. A press on the field takes the nearest.
    pub stops: HashMap<BlockId, Vec<(usize, Lp)>>,
    pub anchors: HashMap<BlockId, Anchor>,
    /// The rows that the last layout of each list had built, each with its place under the list's top: when the row of the
    /// anchor goes, a row beside it holds the list ([`Layout::held`]).
    pub tops: HashMap<BlockId, Vec<(Key, f32)>>,
    /// How much of each list with a thumb is over its view, and how high all its rows are (logical px).
    pub bars: HashMap<BlockId, (f32, f32)>,
    /// Where the letters of each text that can be selected are.
    pub words: HashMap<BlockId, crate::picked::Words>,
    /// The lists that follow their end ([`crate::Ui::talk_list`]) and that the user moved away from it.
    pub loose: HashSet<BlockId>,
    /// The row that each list must show, asked for before its layout: the next one brings the row into view.
    pub shows: HashMap<BlockId, tafl::Key>,
    /// By the name of a group in a window: the row, and the part of it, that its list starts with when it is there and
    /// has rows ([`crate::Documents::start_list`]).
    pub starts: HashMap<String, f32>,
    pub heights: HashMap<BlockId, Heights>,
    /// Layout passes per block (a test's look at what a change laid out).
    pub runs: HashMap<BlockId, u64>,
    pub cache: HashMap<BlockId, pass::Entry>,
    /// The effective scale's bits the cache was laid out at: another scale lays everything out again.
    pub scale: Option<u32>,
    /// Each window's layers and their display items of the last frame.
    pub layers: crate::layers::Layers,
    pub counters: Counters,
    /// Each split's two scroll offsets (logical px); its only writer is `Documents::scroll_split`.
    pub splits: HashMap<BlockId, (Lp, Lp)>,
    /// Each `place`'s position in its stack in the last frame (logical px).
    pub places: HashMap<BlockId, (f32, f32)>,
    /// Each canvas's shapes in the last frame, for its items and its hit test.
    pub shapes: HashMap<BlockId, Vec<crate::spatial::ShapeSpec>>,
    /// What each picture block shows in this frame.
    pub pictured: HashMap<BlockId, crate::picture::Shown>,
    /// The pictures that the last frame of each window drew.
    pub drawn: HashMap<u64, Vec<crate::picture::Drawn>>,
}

impl Layout {
    /// Where list block B of the rows LIST stands: the row that holds it, and its place under the list's top. A row that is
    /// gone gives the list to the next one of the last layout, else to the one before it, so nothing on the screen moves.
    pub fn held(&self, e: &mut Engine, b: BlockId, list: AnyList) -> (usize, f32) {
        let Some(anchor) = self.anchors.get(&b) else {
            return (0, 0.0);
        };
        if let Some(i) = list.index_now(e, anchor.key) {
            return (i, anchor.offset.0);
        }
        let tops = self.tops.get(&b).map_or(&[][..], Vec::as_slice);
        let Some(at) = tops.iter().position(|(k, _)| *k == anchor.key) else {
            return (0, 0.0);
        };
        let near = tops[at..].iter().chain(tops[..at].iter().rev());
        for (k, y) in near {
            if let Some(i) = list.index_now(e, *k) {
                return (i, *y);
            }
        }
        (0, 0.0)
    }
}
