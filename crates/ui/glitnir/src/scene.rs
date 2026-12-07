//! The scene: one root's layers as a tree, their stacking, and the commit that turns changes into damage.
//!
//! A root's scene holds frame layers (the root's own surface), window layers (a window's rectangle on its frame's
//! surface) and child nodes (a child frame's surface, with its windows and nested children under it). Every
//! rectangle is in the root's device pixels. The host changes the scene at any time; a commit compares it with the
//! last committed scene and returns the scene damage:
//!
//! - each frame's (or child frame's) own damage, clipped to its layer and moved into the root's coordinates;
//! - a scroll operation: its window layer's rectangle (P1 composes a scroll as damage);
//! - the old and the new bounds, shadow included, of every layer that moved, resized, appeared, disappeared, changed
//!   chrome or changed place in the stacking; all of them when the root's scale changed.
//!
//! Comparing with the committed scene, rather than logging changes, makes a hide and a show of a layer within one
//! commit cancel. Ids are unique within a root, whatever their kind.
//!
//! A window layer right under the root's frame layer may be its own output ([`Scene::set_output`]): the shell shows
//! it on a surface of its own, over the frame's.  Its rectangle is then snapped outward to the device rows and
//! columns a subsurface can be placed on ([`crate::snap::outward`]).  The commit routes the scene damage in that
//! rectangle to the output, in the output's coordinates ([`crate::committed::OutputFrame`]); the frame keeps the rest,
//! and the part of the snapped rectangle outside the window (the overlap with its neighbours) goes to both.  A
//! full-window scroll of an own output is a scroll distance and its exposed rows, not damage over the window, plus
//! the corner squares of any window card ([`Card`]) in it, where they are and where the scroll took them: the
//! output's buffer keeps its rows, and the corners composed into them move with the content.

use crate::committed::{Committed, OutputFrame};
use crate::damage::{Damage, Frames};
use crate::decor::{Anchor, Anchors, Label, Sprites};
pub use crate::edge::Edge;
use crate::geom::Rect;
use crate::minimap::Minimap;
use crate::prim::Prim;
use crate::stack::Stack;
use crate::status::{GLITNIR_E_ARG, GLITNIR_E_STATE};
use kvardi::Px;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

/// Every root's scene.
pub type Scenes = BTreeMap<u64, Scene>;

/// The most window layers of one root that are their own outputs at once.
pub const MAX_OUTPUTS: usize = 4;

/// An own output's rectangle: the window's R snapped outward at the root's SCALE (root device px).
fn snapped(r: Rect, scale: f64) -> Rect {
    let s120 = crate::snap::s120_of(scale);
    crate::snap::stable_rect(crate::snap::outward(r, s120), 0, 0, s120)
}

/// `part` (a part of `rect`) holds `rect`'s columns from its first row.
fn from_top(part: Rect, rect: Rect) -> bool {
    !part.is_empty() && part.x == rect.x && part.w == rect.w && part.y == rect.y
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// A frame's surface (the root's own).
    Frame,
    /// A window's rectangle on its frame's surface.
    Window,
    /// A child frame's surface, with its windows and nested child frames under it.
    Child,
}

impl Kind {
    /// The C value: 1 frame, 2 window, 3 child node.
    pub fn from_c(k: u32) -> Option<Kind> {
        match k {
            1 => Some(Kind::Frame),
            2 => Some(Kind::Window),
            3 => Some(Kind::Child),
            _ => None,
        }
    }
}

/// One layer as the host describes it.  Layout equals `GlitnirLayerDesc`.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LayerDesc {
    pub id: u64,
    /// 0 for a root's frame layer.
    pub parent: u64,
    /// [`Kind::from_c`].
    pub kind: u32,
    /// Root device px.
    pub rect: Rect,
    pub scale: f64,
    pub visible: u8,
}

/// A layer's chrome, device px; colours premultiplied ARGB in Cairo's order.  Layout equals `GlitnirChrome`.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Chrome {
    pub radius_px: f32,
    /// The CSS blur radius (σ = blur / 2).
    pub blur_px: f32,
    pub offset_x: f32,
    pub offset_y: f32,
    pub spread_px: f32,
    pub shadow_opacity: f32,
    pub shadow_argb: u32,
    pub border_px: f32,
    pub border_argb: u32,
    /// The edge ring just outside the rounded rectangle, `ring_px` wide (0, or a 0 colour: none), as a card's.
    pub ring_px: f32,
    pub ring_argb: u32,
}

/// Clamp to i32 for a pixel coordinate.
fn px(v: f64) -> i64 {
    v.clamp(i32::MIN as f64, i32::MAX as f64) as i64
}

impl Chrome {
    pub fn has_shadow(&self) -> bool {
        self.shadow_opacity > 0.0
    }

    /// The ring's width in whole device px, 0 without a ring.
    pub fn ring(&self) -> u32 {
        if self.ring_argb == 0 {
            0
        } else {
            crate::compose::whole(self.ring_px)
        }
    }

    /// The shadow image of a layer at RECT: the layer grown by the spread and the blur's reach, then offset, rounded
    /// outward (the image [`crate::shadow::ShadowTiles`] draws).  Empty without a shadow.
    pub fn shadow_rect(&self, rect: Rect) -> Rect {
        if rect.is_empty() || !self.has_shadow() {
            return Rect::default();
        }
        let spread = self.spread_px.round() as i64;
        let reach = crate::shadow::reach(self.blur_px) as i64;
        let pad = reach + spread;
        let w = (rect.w as i64 + 2 * spread).max(0) + 2 * reach;
        let h = (rect.h as i64 + 2 * spread).max(0) + 2 * reach;
        let x = (rect.x as i64 - pad) as f64 + self.offset_x as f64;
        let y = (rect.y as i64 - pad) as f64 + self.offset_y as f64;
        let (x0, y0) = (px(x.floor()), px(y.floor()));
        let (x1, y1) = (px((x + w as f64).ceil()), px((y + h as f64).ceil()));
        let side = |a: i64, b: i64| (b - a).min(i32::MAX as i64) as i32;
        Rect::new(
            Px(x0 as i32),
            Px(y0 as i32),
            Px(side(x0, x1)),
            Px(side(y0, y1)),
        )
    }
}

/// A window layer's card: outside its rounded rectangle (the chrome's radius), its four corner squares show what lies
/// beneath the window instead of the window; around it, in the gap, the chrome's shadow and an edge ring.  Colours
/// are premultiplied ARGB in Cairo's order.  Rust only: the glue sets it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Card {
    pub beneath_argb: u32,
    /// The edge ring just outside the rounded rectangle (0: none), `ring_px` device px wide.
    pub ring_argb: u32,
    pub ring_px: u32,
    /// Where the shadow and the ring never draw: the other windows' rectangles (root device px), so the card's
    /// chrome never takes pixels from their text.
    pub keep_out: Arc<[Rect]>,
    /// A card group's dividers (root device px, inside the card's rectangle): painted `fill_argb` over the frame,
    /// so the windows of the group read as one card ([`card_group`]).  Empty for a card of one window.
    pub fill: Arc<[Rect]>,
    pub fill_argb: u32,
}

/// What a [`Block`] draws.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BlockKind {
    /// A ring just inside the block's rectangle with rounded corners, the corners outside the rounded path carved in
    /// the colour beneath.
    #[default]
    Ring,
    /// Only the bottom side: a hairline on the rectangle's last pixel rows, its full width, no corners.
    Rule,
    /// The whole rectangle filled in the line's colour, square (a selected row's accent bar: its x0..x1 the bar's
    /// width).
    Bar,
    /// A panel inside a card (the notebook's output under its hairline): its rectangle filled in `fill_argb` with
    /// rounded corners, `ring_argb` a border around it, `top_argb` a hairline along its top between the corners.
    Inner,
    /// A selection under its rows' glyphs: the rows draw its fill themselves (their default background, by the
    /// host), so the block is what lies outside its rounded rectangle on its rows, in the colour beneath: the corners
    /// outside the rounded path, and the rows before the rectangle's left and past its right, across the layer.
    Row,
}

/// A block of rows inside a window ([`Scene::set_blocks`]), drawn OVER the frame's pixels: a ring inside its rectangle
/// (or a rule along its bottom), never a fill, so the rows' own text, tints and boxes stay; outside the rounded path
/// the ring's four corner squares show the colour beneath the block, so a fill the rows give themselves reads as
/// rounded.  A side cut off by scrolling is open: no line and no corners there.  Colours are premultiplied ARGB.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Block {
    /// Root device px.
    pub rect: Rect,
    pub kind: BlockKind,
    /// The outer edge's corner radius, device px (clamped to half the shorter side).
    pub radius_px: u32,
    /// The line's width, device px, and its colour (0: none).
    pub ring_px: u32,
    pub ring_argb: u32,
    /// What lies beneath the block (opaque): what the corners show outside the rounded path.
    pub beneath_argb: u32,
    pub open_top: bool,
    pub open_bottom: bool,
    /// A ring's inset from the rectangle's top and bottom, device px: the band between shows the colour beneath, so
    /// cards on adjacent rows stand apart. None on an open side.
    pub gap_px: u32,
    /// A ring's shadow (premultiplied, 0: none): a CSS blur of `shadow_blur_px`, `shadow_y_px` down, outside the ring's
    /// rounded edge only, never over its rows; none past an open side.
    pub shadow_argb: u32,
    pub shadow_blur_px: u32,
    pub shadow_y_px: i32,
    /// The shadow's line, `ring_px` wide just outside the ring's edge (premultiplied, 0: none).
    pub halo_argb: u32,
    /// A second ring, `ring_px` wide just outside the ring's edge, over the shadow's line (premultiplied, 0: none): the
    /// focus ring inside, the border step outside.
    pub outer_argb: u32,
    /// An inner panel's fill (premultiplied, 0: none), rounded by `radius_px`, over the rows.
    pub fill_argb: u32,
    /// An inner panel's hairline along its top, `ring_px` thick between the corners (premultiplied, 0: none); none on
    /// an open top.
    pub top_argb: u32,
}

impl Block {
    /// What the block draws within (root px): its rectangle, and around a ring the shadow and the line outside it.
    pub fn bounds(&self) -> Rect {
        if self.kind == BlockKind::Row {
            // its rows across the layer, which clips them
            const REACH: i32 = 1 << 20;
            return Rect::new(
                Px(self.rect.x - REACH),
                Px(self.rect.y),
                Px(self.rect.w + 2 * REACH),
                Px(self.rect.h),
            );
        }
        let m = if self.kind != BlockKind::Ring {
            0
        } else {
            let line = if self.halo_argb != 0 || self.outer_argb != 0 {
                self.ring_px.min(1 << 12) as i32
            } else {
                0
            };
            let shadow = if self.shadow_argb != 0 {
                crate::shadow::reach(self.shadow_blur_px.min(1 << 12) as f32) as i32
                    + self.shadow_y_px.unsigned_abs().min(1 << 12) as i32
            } else {
                0
            };
            line.max(shadow)
        };
        Rect::new(
            Px(self.rect.x - m),
            Px(self.rect.y - m),
            Px(self.rect.w + 2 * m),
            Px(self.rect.h + 2 * m),
        )
    }
}

/// The parts of the scene the blocks, edges, minimap and chrome primitives of a window layer at P draw (root px, clipped to its
/// rectangle).
pub fn block_patches(p: &Placed) -> Vec<Rect> {
    p.blocks
        .iter()
        .map(Block::bounds)
        .chain(p.edges.iter().map(crate::edge::bounds))
        .chain(p.minimap.iter().map(|m| m.rect))
        .chain(p.prims.iter().map(Prim::bounds))
        .map(|r| r.intersect(&p.rect))
        .filter(|r| !r.is_empty())
        .collect()
}

/// The widest divider a card group fills, in device px: windows further apart are separate cards.
pub const CARD_GROUP_GAP: i32 = 32;

/// The card around the windows at OUTERS (root device px), when they tile a rectangle as one column or one row with
/// dividers of at most [`CARD_GROUP_GAP`] px between them and no window of OTHERS inside it: the rectangle and the
/// dividers it fills.  `None` for one window, or windows that tile no rectangle (they stay separate cards).
pub fn card_group(outers: &[Rect], others: &[Rect]) -> Option<(Rect, Vec<Rect>)> {
    let first = *outers.first()?;
    if outers.len() < 2 || outers.iter().any(Rect::is_empty) {
        return None;
    }
    // a column: one left edge and width; a row: one top edge and height
    let column = outers.iter().all(|r| r.x == first.x && r.w == first.w);
    if !column && !outers.iter().all(|r| r.y == first.y && r.h == first.h) {
        return None;
    }
    let mut v = outers.to_vec();
    v.sort_by_key(|r| if column { r.y } else { r.x });
    let mut fill = Vec::new();
    for p in v.windows(2) {
        let (a, b) = (p[0], p[1]);
        let gap = if column {
            b.y - (a.y + a.h)
        } else {
            b.x - (a.x + a.w)
        };
        if !(0..=CARD_GROUP_GAP).contains(&gap) {
            return None;
        }
        if gap > 0 {
            fill.push(if column {
                Rect::new(Px(a.x), Px(a.y + a.h), Px(a.w), Px(gap))
            } else {
                Rect::new(Px(a.x + a.w), Px(a.y), Px(gap), Px(a.h))
            });
        }
    }
    let rect = v.iter().fold(first, |acc, r| acc.bounds(r));
    if others.iter().any(|o| !o.intersect(&rect).is_empty()) {
        return None;
    }
    Some((rect, fill))
}

impl Card {
    /// The ring's width, 0 without a ring.
    pub fn ring(&self) -> u32 {
        if self.ring_argb == 0 { 0 } else { self.ring_px }
    }
}

/// The corner radius (whole device px, the chrome's, clamped to half the shorter side) and the four r×r corner squares
/// (top-left, top-right, bottom-left, bottom-right; root device px) of a window layer with a card.  `None` for any
/// other layer, or a radius of 0.
pub fn card_corners(p: &Placed) -> Option<(u32, [Rect; 4])> {
    p.card.as_ref()?;
    if p.kind != Kind::Window || p.rect.is_empty() {
        return None;
    }
    let radius = crate::compose::whole(p.chrome.map_or(0.0, |c| c.radius_px));
    let r = crate::kernels::clamp_radius(p.rect.w as usize, p.rect.h as usize, radius);
    if r == 0 {
        return None;
    }
    let Rect { x, y, w, h } = p.rect;
    let ri = r as i32;
    Some((
        r,
        [
            Rect::new(Px(x), Px(y), Px(ri), Px(ri)),
            Rect::new(Px(x + w - ri), Px(y), Px(ri), Px(ri)),
            Rect::new(Px(x), Px(y + h - ri), Px(ri), Px(ri)),
            Rect::new(Px(x + w - ri), Px(y + h - ri), Px(ri), Px(ri)),
        ],
    ))
}

/// The parts of ROOT's window cards (their corner squares, and their shadow and ring outside the window) that meet the
/// own output at RECT whose content moved by SCROLL, in the output's coordinates: where each of NEW's is now, and where
/// the scroll took each of OLD's, the last commit's (the output's buffer keeps its rows, and with them the card's
/// pixels they were composed with, even when the card changed in this commit).  Empty without a card.
fn scrolled_corners(
    new: &[Placed],
    old: &[Placed],
    root: u64,
    rect: Rect,
    scroll: i32,
) -> Vec<Rect> {
    let view = Rect::new(Px(0), Px(0), Px(rect.w), Px(rect.h));
    let parts = |placed: &[Placed]| -> Vec<Rect> {
        placed
            .iter()
            .filter(|p| p.parent == root)
            .flat_map(|p| {
                let mut v = card_patches(p);
                v.extend(block_patches(p));
                v
            })
            .map(|sq| sq.intersect(&rect).translate(Px(-rect.x), Px(-rect.y)))
            .filter(|r| !r.is_empty())
            .collect()
    };
    let here = parts(new);
    let before: Vec<Rect> = parts(old)
        .into_iter()
        .filter(|r| !here.contains(r))
        .collect();
    let moved = here
        .iter()
        .chain(&before)
        .map(|r| r.translate(Px(0), Px(scroll)).intersect(&view))
        .filter(|r| !r.is_empty())
        .collect::<Vec<_>>();
    here.into_iter().chain(moved).collect()
}

/// The pixels a layer at RECT with CHROME can touch: its rectangle, its shadow image and its ring.
pub fn bounds(rect: Rect, chrome: Option<&Chrome>) -> Rect {
    match chrome {
        Some(c) if !rect.is_empty() => {
            let b = rect.bounds(&c.shadow_rect(rect));
            match c.ring().min(i32::MAX as u32 / 4) as i32 {
                0 => b,
                w => b.bounds(&Rect::new(
                    Px(rect.x - w),
                    Px(rect.y - w),
                    Px(rect.w + 2 * w),
                    Px(rect.h + 2 * w),
                )),
            }
        }
        _ => rect,
    }
}

/// [`bounds`] of a layer that may have a card: its ring too.
pub fn card_bounds(rect: Rect, chrome: Option<&Chrome>, card: Option<&Card>) -> Rect {
    let b = bounds(rect, chrome);
    match card.map(Card::ring) {
        Some(w) if w > 0 && !rect.is_empty() => {
            let w = w.min(i32::MAX as u32 / 4) as i32;
            b.bounds(&Rect::new(
                Px(rect.x - w),
                Px(rect.y - w),
                Px(rect.w + 2 * w),
                Px(rect.h + 2 * w),
            ))
        }
        _ => b,
    }
}

/// The parts of the scene a window card at P draws: its corner squares, and its bounds outside its rectangle (the
/// shadow and the ring).  Empty without a card.
fn card_patches(p: &Placed) -> Vec<Rect> {
    if p.card.is_none() || p.kind != Kind::Window {
        return Vec::new();
    }
    let mut out: Vec<Rect> = crate::compose::subtract(p.bounds, p.rect).collect();
    if let Some((_, squares)) = card_corners(p) {
        out.extend(squares);
    }
    // a group's dividers
    if let Some(card) = &p.card {
        out.extend(
            card.fill
                .iter()
                .map(|f| f.intersect(&p.rect))
                .filter(|f| !f.is_empty()),
        );
    }
    out
}

/// What a window card's change from O to N damages, both at one rectangle and scale: where either draws, or, when only
/// the rectangles it keeps out changed, those that are in one list and not the other (where the shadow and the ring
/// come or go).
fn card_change(o: &Placed, n: &Placed) -> Vec<Rect> {
    if let (Some(a), Some(b)) = (&o.card, &n.card)
        && o.chrome == n.chrome
        && (Card {
            keep_out: Arc::clone(&b.keep_out),
            ..a.clone()
        }) == *b
    {
        let only = |x: &[Rect], y: &[Rect]| -> Vec<Rect> {
            x.iter()
                .filter(|r| !y.contains(r))
                .map(|r| r.intersect(&n.bounds))
                .collect()
        };
        let mut out = only(&a.keep_out, &b.keep_out);
        out.extend(only(&b.keep_out, &a.keep_out));
        return out;
    }
    let mut out = card_patches(o);
    out.extend(card_patches(n));
    out
}

#[derive(Debug, Clone, PartialEq)]
struct Layer {
    kind: Kind,
    rect: Rect,
    scale: f64,
    visible: bool,
    chrome: Option<Chrome>,
    card: Option<Card>,
    /// A window layer's blocks.
    blocks: Arc<[Block]>,
    /// A window layer's edges.
    edges: Arc<[Edge]>,
    /// A window layer's minimap.
    minimap: Option<Arc<Minimap>>,
    /// A window layer's chrome primitives.
    prims: Arc<[Prim]>,
    /// A window layer that is its own output.
    own: bool,
}

/// A layer of a committed scene.
#[derive(Debug, Clone, PartialEq)]
pub struct Placed {
    pub id: u64,
    pub parent: u64,
    pub kind: Kind,
    pub rect: Rect,
    pub scale: f64,
    pub chrome: Option<Chrome>,
    /// A window layer's card ([`Scene::set_card`]).
    pub card: Option<Card>,
    /// A window layer's blocks ([`Scene::set_blocks`]).
    pub blocks: Arc<[Block]>,
    /// A window layer's edges ([`Scene::set_edges`]).
    pub edges: Arc<[Edge]>,
    /// A window layer's minimap ([`Scene::set_minimap`]).
    pub minimap: Option<Arc<Minimap>>,
    /// A window layer's chrome primitives ([`Scene::set_prims`]): the workbench's bands over its windows.
    pub prims: Arc<[Prim]>,
    /// [`bounds`] of the rectangle and chrome, with a card's ring.
    pub bounds: Rect,
}

impl Placed {
    fn looks_same(&self, o: &Placed) -> bool {
        self.kind == o.kind
            && self.rect == o.rect
            && self.scale == o.scale
            && self.chrome == o.chrome
            && self.card == o.card
            && self.blocks == o.blocks
            && self.edges == o.edges
            && self.minimap == o.minimap
            && self.prims == o.prims
    }
}

/// One root's scene: the layers now, their stacking, and the committed scene.
#[derive(Debug, Default)]
pub struct Scene {
    layers: BTreeMap<u64, Layer>,
    stack: Stack,
    /// Layers whose place in the stacking changed since the last commit.
    restacked: BTreeSet<u64>,
    /// The committed scene, with its labels.
    snapshot: Arc<Committed>,
    listed: Vec<u64>,
    /// Each layer's label anchors, layer-local.
    anchors: BTreeMap<u64, Anchors>,
}

impl Scene {
    /// Add or change a layer.  A new layer, or one under a new parent, goes on top of its parent's children.
    /// `GLITNIR_E_ARG` for an unknown kind, id 0, a scale that is not positive, or a parent under the layer.
    pub fn upsert(&mut self, d: &LayerDesc) -> Result<(), i32> {
        let kind = Kind::from_c(d.kind).ok_or(GLITNIR_E_ARG)?;
        let scale_ok = d.scale.is_finite() && d.scale > 0.0;
        if d.id == 0 || !scale_ok || self.stack.would_cycle(d.id, d.parent) {
            return Err(GLITNIR_E_ARG);
        }
        let had = self.stack.parent_of(d.id);
        if had != Some(d.parent) {
            self.stack.place_top(d.id, d.parent);
            if had.is_some() {
                self.mark_restacked(d.id);
            }
        }
        let (chrome, card, blocks, edges, minimap, prims, own) = self.layers.get(&d.id).map_or(
            (
                None,
                None,
                Arc::from([]),
                Arc::from([]),
                None,
                Arc::from([]),
                false,
            ),
            |l| {
                (
                    l.chrome,
                    l.card.clone(),
                    Arc::clone(&l.blocks),
                    Arc::clone(&l.edges),
                    l.minimap.clone(),
                    Arc::clone(&l.prims),
                    l.own,
                )
            },
        );
        let window = kind == Kind::Window;
        self.layers.insert(
            d.id,
            Layer {
                kind,
                rect: d.rect,
                scale: d.scale,
                visible: d.visible != 0,
                chrome,
                card: card.filter(|_| window),
                blocks: if window { blocks } else { Arc::from([]) },
                edges: if window { edges } else { Arc::from([]) },
                minimap: minimap.filter(|_| window),
                prims: if window { prims } else { Arc::from([]) },
                own: own && window,
            },
        );
        Ok(())
    }

    /// Make window layer ID its own output (OWN), or a part of its frame's again.  It is an output at a commit only
    /// while it is visible and right under the root's frame layer.  `GLITNIR_E_ARG` for an unknown id or a layer that
    /// is not a window; `GLITNIR_E_STATE` for a window past [`MAX_OUTPUTS`].
    pub fn set_output(&mut self, id: u64, own: bool) -> Result<(), i32> {
        match self.layers.get(&id) {
            Some(l) if l.kind == Kind::Window => {}
            _ => return Err(GLITNIR_E_ARG),
        }
        let others = self
            .layers
            .iter()
            .filter(|(i, l)| **i != id && l.own)
            .count();
        if own && others >= MAX_OUTPUTS {
            return Err(GLITNIR_E_STATE);
        }
        if let Some(l) = self.layers.get_mut(&id) {
            l.own = own;
        }
        Ok(())
    }

    /// WINDOW's pixels in AREA moved by DY on ROOT's frame, EXPOSED left stale; D is the frame's damage.  When WINDOW
    /// is a visible own output right under ROOT's frame layer and AREA holds its rectangle's columns from its first row
    /// (its last rows may lie below AREA: a partly visible last row is drawn again, not moved), the move is its scroll
    /// ([`Damage::scroll_own`], which damages the rows AREA leaves out); otherwise both rectangles are damaged and the
    /// window's layer is damaged at the commit, as for any window.
    pub fn scroll(
        &self,
        root: u64,
        d: &mut Damage,
        window: u64,
        area: Rect,
        dy: i32,
        exposed: Rect,
    ) {
        let root_scale = self.layers.get(&root).map(|l| l.scale);
        match (self.layers.get(&window), root_scale) {
            (Some(l), Some(scale))
                if l.own
                    && l.visible
                    && self.stack.parent_of(window) == Some(root)
                    && !l.rect.is_empty()
                    && from_top(area.intersect(&l.rect), l.rect) =>
            {
                d.scroll_own(window, area, dy, exposed, l.rect, snapped(l.rect, scale))
            }
            _ => {
                d.scroll(area, exposed);
                d.scrolled(window);
            }
        }
    }

    /// Remove ID and every layer under it (an unknown id is no change).
    pub fn remove(&mut self, id: u64) {
        for c in self.stack.remove_subtree(id) {
            self.layers.remove(&c);
            self.anchors.remove(&c);
            self.restacked.remove(&c);
        }
    }

    /// Set (or, with `None`, clear) ID's chrome.  `GLITNIR_E_ARG` for an unknown id.
    pub fn set_chrome(&mut self, id: u64, chrome: Option<Chrome>) -> Result<(), i32> {
        self.layers.get_mut(&id).ok_or(GLITNIR_E_ARG)?.chrome = chrome;
        Ok(())
    }

    /// Set (or, with `None`, clear) window layer ID's card.  `GLITNIR_E_ARG` for an unknown id or a layer that is not
    /// a window.
    pub fn set_card(&mut self, id: u64, card: Option<Card>) -> Result<(), i32> {
        match self.layers.get_mut(&id) {
            Some(l) if l.kind == Kind::Window => {
                l.card = card;
                Ok(())
            }
            _ => Err(GLITNIR_E_ARG),
        }
    }

    /// Set window layer ID's blocks (empty: none).  `GLITNIR_E_ARG` for an unknown id or a layer that is not a window.
    pub fn set_blocks(&mut self, id: u64, blocks: Arc<[Block]>) -> Result<(), i32> {
        match self.layers.get_mut(&id) {
            Some(l) if l.kind == Kind::Window => {
                l.blocks = blocks;
                Ok(())
            }
            _ => Err(GLITNIR_E_ARG),
        }
    }

    /// Set window layer ID's minimap (none: no minimap).  `GLITNIR_E_ARG` for an unknown id or a layer that is not a
    /// window.
    pub fn set_minimap(&mut self, id: u64, minimap: Option<Arc<Minimap>>) -> Result<(), i32> {
        match self.layers.get_mut(&id) {
            Some(l) if l.kind == Kind::Window => {
                l.minimap = minimap;
                Ok(())
            }
            _ => Err(GLITNIR_E_ARG),
        }
    }

    /// Set window layer ID's chrome primitives (empty: none), drawn over everything else of it with the process's
    /// atlases.  `GLITNIR_E_ARG` for an unknown id or a layer that is not a window.
    pub fn set_prims(&mut self, id: u64, prims: Arc<[Prim]>) -> Result<(), i32> {
        match self.layers.get_mut(&id) {
            Some(l) if l.kind == Kind::Window => {
                l.prims = prims;
                Ok(())
            }
            _ => Err(GLITNIR_E_ARG),
        }
    }

    /// Set window layer ID's edges (empty: none).  `GLITNIR_E_ARG` for an unknown id or a layer that is not a window.
    pub fn set_edges(&mut self, id: u64, edges: Arc<[Edge]>) -> Result<(), i32> {
        match self.layers.get_mut(&id) {
            Some(l) if l.kind == Kind::Window => {
                l.edges = edges;
                Ok(())
            }
            _ => Err(GLITNIR_E_ARG),
        }
    }

    /// Record anchor A on LAYER (`GLITNIR_E_ARG` for an unknown layer).
    pub fn decor_put(&mut self, layer: u64, a: &Anchor) -> Result<(), i32> {
        self.known(layer)?;
        self.anchors.entry(layer).or_default().put(a);
        Ok(())
    }

    /// Drop LAYER's anchors whose glyph meets EXTENT.
    pub fn decor_drop_extent(&mut self, layer: u64, extent: Rect) -> Result<(), i32> {
        self.known(layer)?;
        if let Some(a) = self.anchors.get_mut(&layer) {
            a.drop_extent(extent);
        }
        Ok(())
    }

    /// Drop LAYER's anchors whose glyph lies wholly in R.
    pub fn decor_drop_rect(&mut self, layer: u64, r: Rect) -> Result<(), i32> {
        self.known(layer)?;
        if let Some(a) = self.anchors.get_mut(&layer) {
            a.drop_rect(r);
        }
        Ok(())
    }

    /// Drop LAYER's anchors (0: every layer's).
    pub fn decor_drop_all(&mut self, layer: u64) -> Result<(), i32> {
        if layer == 0 {
            self.anchors.clear();
            return Ok(());
        }
        self.known(layer)?;
        self.anchors.remove(&layer);
        Ok(())
    }

    /// Move LAYER's anchors in BAND by DY; those that leave the band or the layer go.
    pub fn decor_scroll(&mut self, layer: u64, band: Rect, dy: i32) -> Result<(), i32> {
        self.known(layer)?;
        let extent = self.layers.get(&layer).map_or(Rect::default(), |l| {
            Rect::new(Px(0), Px(0), Px(l.rect.w), Px(l.rect.h))
        });
        if let Some(a) = self.anchors.get_mut(&layer) {
            a.scroll(band, dy, extent);
        }
        Ok(())
    }

    /// The labels of the committed scene, in paint order within each layer.
    pub fn labels(&self) -> &[Label] {
        &self.snapshot.labels
    }

    /// The committed scene as a snapshot that later changes leave alone.
    pub fn snapshot(&self) -> Arc<Committed> {
        Arc::clone(&self.snapshot)
    }

    /// The labels the visible layers of PLACED have now: a window layer's, or a frame layer's where the frame's windows
    /// have no layers of their own (the native shell's).
    fn placed_labels(&self, placed: &[Placed], sprites: &Sprites) -> Vec<Label> {
        let mut out = Vec::new();
        for p in placed {
            if let Some(a) = self.anchors.get(&p.id) {
                crate::decor::place(p.id, p.rect, a.as_slice(), sprites, &mut out);
            }
        }
        out
    }

    fn known(&self, id: u64) -> Result<(), i32> {
        if self.layers.contains_key(&id) {
            Ok(())
        } else {
            Err(GLITNIR_E_ARG)
        }
    }

    fn mark_restacked(&mut self, id: u64) {
        self.restacked.extend(self.stack.subtree(id));
    }

    /// PARENT's children (0: the top level), bottom to top, whatever their kind.
    pub fn children(&self, parent: u64) -> &[u64] {
        self.stack.children(parent)
    }

    /// Raise ID to the top of its siblings.
    pub fn raise(&mut self, id: u64) -> Result<(), i32> {
        self.known(id)?;
        if self.stack.raise(id) {
            self.mark_restacked(id);
        }
        Ok(())
    }

    /// Lower ID to the bottom of its siblings.
    pub fn lower(&mut self, id: u64) -> Result<(), i32> {
        self.known(id)?;
        if self.stack.lower(id) {
            self.mark_restacked(id);
        }
        Ok(())
    }

    /// Move ID, with everything under it, to the top of PARENT's children (0: the top level).
    pub fn reparent(&mut self, id: u64, parent: u64) -> Result<(), i32> {
        self.known(id)?;
        if self.stack.would_cycle(id, parent) {
            return Err(GLITNIR_E_ARG);
        }
        self.stack.place_top(id, parent);
        self.mark_restacked(id);
        Ok(())
    }

    /// The child nodes, hidden ones included, bottom to top: depth first, so a nested child sits right above its
    /// parent and below the parent's upper siblings.  Valid until the next call.
    pub fn list(&mut self) -> &[u64] {
        self.listed.clear();
        let mut todo: Vec<u64> = self.stack.children(0).iter().rev().copied().collect();
        while let Some(id) = todo.pop() {
            if self.layers.get(&id).is_some_and(|l| l.kind == Kind::Child) {
                self.listed.push(id);
            }
            todo.extend(self.stack.children(id).iter().rev());
        }
        &self.listed
    }

    /// The visible layers now, in paint order: depth first, bottom to top; under each layer its windows, then its
    /// child nodes in stacking order.
    fn placed(&self) -> Vec<Placed> {
        let mut out = Vec::new();
        self.walk(0, &mut out);
        out
    }

    fn walk(&self, parent: u64, out: &mut Vec<Placed>) {
        for windows in [true, false] {
            for &id in self.stack.children(parent) {
                let Some(l) = self.layers.get(&id) else {
                    continue;
                };
                if !l.visible || (l.kind == Kind::Window) != windows {
                    continue;
                }
                out.push(Placed {
                    id,
                    parent,
                    kind: l.kind,
                    rect: l.rect,
                    scale: l.scale,
                    chrome: l.chrome,
                    card: l.card.clone(),
                    blocks: Arc::clone(&l.blocks),
                    edges: Arc::clone(&l.edges),
                    minimap: l.minimap.clone(),
                    prims: Arc::clone(&l.prims),
                    bounds: card_bounds(l.rect, l.chrome.as_ref(), l.card.as_ref()),
                });
                self.walk(id, out);
            }
        }
    }

    /// The committed scene's visible layers in paint order.
    pub fn committed(&self) -> &[Placed] {
        &self.snapshot.layers
    }

    /// Commit ROOT's scene: take its frames' damage from FRAMES, damage what changed since the last commit, clipped
    /// to the root's frame layer, and return it (ROOT's committed damage, kept in FRAMES until the next commit).
    pub fn commit<'a>(&mut self, root: u64, frames: &'a mut Frames) -> &'a [Rect] {
        self.commit_with(root, frames, &Arc::new(Sprites::new()))
    }

    /// [`Scene::commit`] with the sprite cache the labels are placed from: a label that appeared, moved, changed
    /// sprite or went adds its old and new sprite bounds to the damage.  The new snapshot keeps SPRITES; every placed
    /// label's sprite counts as used.
    pub fn commit_with<'a>(
        &mut self,
        root: u64,
        frames: &'a mut Frames,
        sprites: &Arc<Sprites>,
    ) -> &'a [Rect] {
        let new = self.placed();
        let new_labels = self.placed_labels(&new, sprites);
        for l in &new_labels {
            sprites.get(l.sprite);
        }
        let old_labels = Arc::clone(&self.snapshot.labels);
        let old = self.snapshot.layers.as_slice();
        let mut out: Vec<Rect> = Vec::new();
        let mut outputs: Vec<OutputFrame> = Vec::new();
        {
            let new_by: BTreeMap<u64, &Placed> = new.iter().map(|p| (p.id, p)).collect();
            let old_by: BTreeMap<u64, &Placed> = old.iter().map(|p| (p.id, p)).collect();
            let mut offsets: BTreeMap<u64, i32> = BTreeMap::new();
            // Layer damage: a frame's own, in its coordinates.  A hidden layer's is dropped.
            for (&id, l) in &self.layers {
                if l.kind == Kind::Window {
                    continue;
                }
                let Some((rects, scrolls, moved)) = frames.get_mut(&id).map(Damage::drain) else {
                    continue;
                };
                offsets.extend(moved);
                let Some(p) = new_by.get(&id) else {
                    continue;
                };
                let local = Rect::new(Px(0), Px(0), Px(p.rect.w), Px(p.rect.h));
                out.extend(
                    rects
                        .iter()
                        .map(|r| r.intersect(&local).translate(Px(p.rect.x), Px(p.rect.y))),
                );
                out.extend(scrolls.iter().filter_map(|w| new_by.get(w)).map(|w| w.rect));
            }
            if !self.layers.contains_key(&root)
                && let Some(d) = frames.get_mut(&root)
            {
                out.extend(d.drain().0);
            }
            // Geometry, chrome, visibility and stacking: old and new bounds.
            let scale = |by: &BTreeMap<u64, &Placed>| by.get(&root).map(|p| p.scale);
            let rescaled = matches!((scale(&old_by), scale(&new_by)), (Some(a), Some(b)) if a != b);
            let ids: BTreeSet<u64> = old_by.keys().chain(new_by.keys()).copied().collect();
            for id in ids {
                let (o, n) = (old_by.get(&id), new_by.get(&id));
                let changed = match (o, n) {
                    (Some(o), Some(n)) => {
                        rescaled || !o.looks_same(n) || self.restacked.contains(&id)
                    }
                    _ => true,
                };
                if !changed {
                    continue;
                }
                match (o, n) {
                    // a window card that only changed its card or chrome, or its place in the stack: where the card
                    // draws, not the window, whose inside shows its frame's pixels in any order
                    (Some(o), Some(n))
                        if !rescaled
                            && o.kind == Kind::Window
                            && n.kind == Kind::Window
                            && o.rect == n.rect
                            && o.scale == n.scale
                            && (o.card.is_some() || n.card.is_some()) =>
                    {
                        if self.restacked.contains(&id) {
                            out.extend(card_patches(o));
                            out.extend(card_patches(n));
                        } else {
                            out.extend(card_change(o, n));
                        }
                        if o.blocks != n.blocks
                            || o.edges != n.edges
                            || o.minimap != n.minimap
                            || o.prims != n.prims
                        {
                            out.extend(block_patches(o));
                            out.extend(block_patches(n));
                        }
                    }
                    // a window that only changed its blocks: where they draw, old and new
                    (Some(o), Some(n))
                        if !rescaled
                            && o.kind == Kind::Window
                            && n.kind == Kind::Window
                            && o.rect == n.rect
                            && o.scale == n.scale
                            && o.chrome == n.chrome
                            && !self.restacked.contains(&id) =>
                    {
                        out.extend(block_patches(o));
                        out.extend(block_patches(n));
                    }
                    _ => {
                        out.extend(o.map(|p| p.bounds));
                        out.extend(n.map(|p| p.bounds));
                    }
                }
            }
            // Labels: the sprite bounds of every label that is not the same in both.
            let (new_l, old_l) = (&new_labels, &*old_labels);
            out.extend(
                new_l
                    .iter()
                    .filter(|l| !old_l.contains(l))
                    .map(Label::visible),
            );
            out.extend(
                old_l
                    .iter()
                    .filter(|l| !new_l.contains(l))
                    .map(Label::visible),
            );
            let clip = new_by.get(&root).map(|p| p.rect);
            if let Some(clip) = clip {
                for r in &mut out {
                    *r = r.intersect(&clip);
                }
            }
            // Own outputs: the damage in each snapped rectangle, in its coordinates; the whole of a new one, a moved
            // one, or every one at a new scale.
            let scale = new_by.get(&root).map_or(0.0, |p| p.scale);
            let mut windows: Vec<Rect> = Vec::new();
            for p in new.iter().filter(|p| {
                scale > 0.0
                    && p.kind == Kind::Window
                    && p.parent == root
                    && self.layers.get(&p.id).is_some_and(|l| l.own)
            }) {
                let rect = snapped(p.rect, scale);
                let before = self.snapshot.outputs.iter().find(|o| o.layer == p.id);
                let full = rescaled || before.is_none_or(|o| o.rect != rect);
                let mut damage: Vec<Rect> = if full {
                    vec![Rect::new(Px(0), Px(0), Px(rect.w), Px(rect.h))]
                } else {
                    out.iter()
                        .map(|r| r.intersect(&rect))
                        .filter(|r| !r.is_empty())
                        .map(|r| r.translate(Px(-rect.x), Px(-rect.y)))
                        .collect()
                };
                let scroll = if full {
                    0
                } else {
                    offsets.get(&p.id).copied().unwrap_or(0)
                };
                if scroll != 0 {
                    damage.extend(scrolled_corners(&new, old, root, rect, scroll));
                }
                windows.push(p.rect);
                outputs.push(OutputFrame {
                    layer: p.id,
                    rect,
                    scroll,
                    damage,
                    full,
                });
            }
            // An output that went or moved: the frame shows its old rectangle again.
            for o in &self.snapshot.outputs {
                if outputs
                    .iter()
                    .find(|n| n.layer == o.layer)
                    .is_none_or(|n| n.rect != o.rect)
                {
                    out.push(clip.map_or(o.rect, |c| o.rect.intersect(&c)));
                }
            }
            // The frame's damage: all but the own outputs' windows (their overlap stays).
            for w in &windows {
                out = out
                    .iter()
                    .flat_map(|r| crate::compose::subtract(*r, *w))
                    .collect();
            }
        }
        let labels = if new_labels == *old_labels {
            old_labels
        } else {
            Arc::new(new_labels)
        };
        self.snapshot = Arc::new(Committed {
            root,
            layers: new,
            labels,
            sprites: Arc::clone(sprites),
            outputs,
        });
        self.restacked.clear();
        let d = frames.entry(root).or_default();
        for r in out {
            d.add(r);
        }
        d.commit()
    }
}

/// Run `f` on ROOT's scene; `GLITNIR_E_STATE` when ROOT has none.
pub fn with<R>(root: u64, f: impl FnOnce(&mut Scene) -> Result<R, i32>) -> Result<R, i32> {
    let mut st = crate::state();
    st.scenes.get_mut(&root).ok_or(GLITNIR_E_STATE).and_then(f)
}

/// Set (or clear) window layer LAYER's card in ROOT's scene ([`Scene::set_card`]); `GLITNIR_E_STATE` when ROOT has
/// none.
pub fn set_card(root: u64, layer: u64, card: Option<Card>) -> Result<(), i32> {
    with(root, |s| s.set_card(layer, card))
}

/// Set window layer LAYER's minimap in ROOT's scene ([`Scene::set_minimap`]); `GLITNIR_E_STATE` when ROOT has no
/// scene.
pub fn set_minimap(root: u64, layer: u64, minimap: Option<Arc<Minimap>>) -> Result<(), i32> {
    with(root, |s| s.set_minimap(layer, minimap))
}

/// Set window layer LAYER's blocks in ROOT's scene ([`Scene::set_blocks`]); `GLITNIR_E_STATE` when ROOT has no scene.
pub fn set_blocks(root: u64, layer: u64, blocks: Arc<[Block]>) -> Result<(), i32> {
    with(root, |s| s.set_blocks(layer, blocks))
}

/// Set window layer LAYER's chrome primitives in ROOT's scene ([`Scene::set_prims`]); `GLITNIR_E_STATE` when ROOT has
/// no scene.
pub fn set_prims(root: u64, layer: u64, prims: Arc<[Prim]>) -> Result<(), i32> {
    with(root, |s| s.set_prims(layer, prims))
}

/// Set window layer LAYER's edges in ROOT's scene ([`Scene::set_edges`]); `GLITNIR_E_STATE` when ROOT has no scene.
pub fn set_edges(root: u64, layer: u64, edges: Arc<[Edge]>) -> Result<(), i32> {
    with(root, |s| s.set_edges(layer, edges))
}

/// ROOT's committed scene as its last commit left it; `None` when ROOT has no scene.
pub fn committed(root: u64) -> Option<Arc<Committed>> {
    crate::state().scenes.get(&root).map(Scene::snapshot)
}

/// Give ROOT a scene (an existing one is kept).
pub fn root_new(root: u64) {
    crate::state().scenes.entry(root).or_default();
}

/// Drop ROOT's scene; its commits fall back to its own damage.
pub fn root_drop(root: u64) {
    crate::state().scenes.remove(&root);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rng::XorShift;
    use crate::shadow::{ShadowCache, ShadowSpec};
    use kvardi::Px;

    const ROOT: u64 = 1;

    fn desc(id: u64, parent: u64, kind: u32, rect: Rect, scale: f64, visible: bool) -> LayerDesc {
        LayerDesc {
            id,
            parent,
            kind,
            rect,
            scale,
            visible: visible as u8,
        }
    }

    /// A scene with the root's frame layer at W×H, committed once.
    fn scene(w: i32, h: i32, scale: f64) -> (Scene, Frames) {
        let (mut s, mut f) = (Scene::default(), Frames::new());
        s.upsert(&desc(
            ROOT,
            0,
            1,
            Rect::new(Px(0), Px(0), Px(w), Px(h)),
            scale,
            true,
        ))
        .unwrap();
        s.commit(ROOT, &mut f);
        (s, f)
    }

    fn child(s: &mut Scene, id: u64, parent: u64, rect: Rect) {
        s.upsert(&desc(id, parent, 3, rect, 1.0, true)).unwrap();
    }

    fn commit(s: &mut Scene, f: &mut Frames) -> Vec<Rect> {
        s.commit(ROOT, f).to_vec()
    }

    fn covered(damage: &[Rect], x: i32, y: i32) -> bool {
        damage.iter().any(|r| r.contains(Px(x), Px(y)))
    }

    /// Every pixel of R is in DAMAGE.
    fn covers(damage: &[Rect], r: Rect) -> bool {
        (r.y..r.y + r.h.max(0)).all(|y| (r.x..r.x + r.w.max(0)).all(|x| covered(damage, x, y)))
    }

    fn shadow() -> Chrome {
        Chrome {
            radius_px: 16.0,
            blur_px: 32.0,
            offset_x: 0.0,
            offset_y: 12.0,
            spread_px: 0.0,
            shadow_opacity: 0.35,
            shadow_argb: crate::testkit::argb(mot::Token::Gap),
            border_px: 2.0,
            border_argb: crate::testkit::argb(mot::Token::Subtle),
            ring_px: 0.0,
            ring_argb: 0,
        }
    }

    #[test]
    fn commit_damage_covers_old_and_new_bounds() {
        const N: i32 = 160;
        let root = Rect::new(Px(0), Px(0), Px(N), Px(N));
        for seed in 1..=100u64 {
            let mut g = XorShift::new(seed);
            let (mut s, mut f) = scene(N, N, 1.0);
            let rnd = |g: &mut XorShift| {
                Rect::new(
                    Px(g.below(N as u32) as i32 - 20),
                    Px(g.below(N as u32) as i32 - 20),
                    Px(g.below(60) as i32),
                    Px(g.below(60) as i32),
                )
            };
            // (rect, visible, chrome) per child id 10..14
            let mut model: Vec<(Rect, bool, Option<Chrome>)> = Vec::new();
            for i in 0..4u64 {
                let r = rnd(&mut g);
                child(&mut s, 10 + i, ROOT, r);
                model.push((r, true, None));
            }
            commit(&mut s, &mut f);
            for _round in 0..4 {
                let before = model.clone();
                for (i, m) in model.iter_mut().enumerate() {
                    let id = 10 + i as u64;
                    match g.below(5) {
                        0 => m.0 = rnd(&mut g),
                        1 => m.1 = !m.1,
                        2 => {
                            let mut c = shadow();
                            c.blur_px = g.below(20) as f32;
                            c.offset_x = g.below(9) as f32 - 4.5;
                            m.2 = Some(c);
                            s.set_chrome(id, m.2).unwrap();
                        }
                        _ => {}
                    }
                    s.upsert(&desc(id, ROOT, 3, m.0, 1.0, m.1)).unwrap();
                }
                let d = commit(&mut s, &mut f);
                for (o, n) in before.iter().zip(&model) {
                    if o == n {
                        continue;
                    }
                    for (r, vis, c) in [o, n] {
                        if *vis {
                            let b = bounds(*r, c.as_ref()).intersect(&root);
                            assert!(covers(&d, b), "seed {seed}: {b:?} not in {d:?}");
                        }
                    }
                }
                assert!(d.iter().all(|r| root.intersect(r) == *r), "seed {seed}");
            }
            // nothing changed: nothing damaged
            assert!(commit(&mut s, &mut f).is_empty(), "seed {seed}");
        }
        // a child frame's own damage lands at its place; a scroll damages its window layer
        let (mut s, mut f) = scene(800, 600, 1.0);
        child(
            &mut s,
            10,
            ROOT,
            Rect::new(Px(100), Px(50), Px(200), Px(100)),
        );
        s.upsert(&desc(
            11,
            10,
            2,
            Rect::new(Px(104), Px(54), Px(192), Px(80)),
            1.0,
            true,
        ))
        .unwrap();
        commit(&mut s, &mut f);
        let fd = f.entry(10).or_default();
        fd.add(Rect::new(Px(0), Px(0), Px(5), Px(5)));
        fd.add(Rect::new(Px(190), Px(90), Px(50), Px(50)));
        fd.scrolled(11);
        let d = commit(&mut s, &mut f);
        assert!(covers(&d, Rect::new(Px(100), Px(50), Px(5), Px(5))));
        assert!(covers(&d, Rect::new(Px(290), Px(140), Px(10), Px(10))));
        assert!(covers(&d, Rect::new(Px(104), Px(54), Px(192), Px(80))));
        assert!(!covered(&d, 300, 150), "clipped to the child: {d:?}");
    }

    #[test]
    fn shadow_extent_is_in_the_damage() {
        let (mut s, mut f) = scene(800, 600, 2.0);
        let r = Rect::new(Px(200), Px(150), Px(300), Px(200));
        let c = shadow();
        s.upsert(&desc(10, ROOT, 3, r, 2.0, true)).unwrap();
        s.set_chrome(10, Some(c)).unwrap();
        // the image the shadow tiles draw: pad above and left of the layer, then the offset
        let tiles = ShadowCache::new().get(
            r.w as u32,
            r.h as u32,
            &ShadowSpec {
                radius: c.radius_px,
                blur: c.blur_px,
                spread: c.spread_px,
                colour: c.shadow_argb,
                scale: 2.0,
            },
        );
        let (iw, ih) = tiles.image_size(r.w as u32, r.h as u32);
        let image = Rect::new(
            Px(r.x - tiles.pad()),
            Px(r.y - tiles.pad() + c.offset_y as i32),
            Px(iw as i32),
            Px(ih as i32),
        );
        assert_eq!(c.shadow_rect(r), image);
        let d = commit(&mut s, &mut f);
        assert!(covers(&d, image) && covers(&d, r), "{d:?}");
        let b = r.bounds(&image);
        assert!(d.iter().all(|x| b.intersect(x) == *x), "{d:?} past {b:?}");
        // re-chromed: the shadow's extent again
        s.set_chrome(
            10,
            Some(Chrome {
                shadow_opacity: 0.6,
                ..c
            }),
        )
        .unwrap();
        assert!(covers(&commit(&mut s, &mut f), image));
        // moved: old and new shadows
        s.upsert(&desc(10, ROOT, 3, r.translate(Px(40), Px(0)), 2.0, true))
            .unwrap();
        let d = commit(&mut s, &mut f);
        assert!(covers(&d, image) && covers(&d, image.translate(Px(40), Px(0))));
        // a fractional offset rounds outward
        let mut half = c;
        half.offset_x = 0.5;
        let h = half.shadow_rect(r);
        assert_eq!((h.x, h.w), (image.x, image.w + 1));
        // no shadow: the rectangle only
        assert_eq!(bounds(r, Some(&Chrome::default())), r);
    }

    #[test]
    fn hide_then_show_in_one_commit_cancels() {
        let (mut s, mut f) = scene(800, 600, 1.0);
        let r = Rect::new(Px(10), Px(10), Px(100), Px(40));
        child(&mut s, 10, ROOT, r);
        s.set_chrome(10, Some(shadow())).unwrap();
        assert!(!commit(&mut s, &mut f).is_empty());
        s.upsert(&desc(10, ROOT, 3, r, 1.0, false)).unwrap();
        s.upsert(&desc(10, ROOT, 3, r, 1.0, true)).unwrap();
        assert!(commit(&mut s, &mut f).is_empty());
        // showing raises: already on top, nothing moves
        s.raise(10).unwrap();
        assert!(commit(&mut s, &mut f).is_empty());
        // a hide alone damages the bounds; so does the show after it
        let b = bounds(r, Some(&shadow())).intersect(&Rect::new(Px(0), Px(0), Px(800), Px(600)));
        s.upsert(&desc(10, ROOT, 3, r, 1.0, false)).unwrap();
        assert!(covers(&commit(&mut s, &mut f), b));
        s.upsert(&desc(10, ROOT, 3, r, 1.0, true)).unwrap();
        assert!(covers(&commit(&mut s, &mut f), b));
    }

    #[test]
    fn raise_lower_order() {
        for seed in 1..=200u64 {
            let mut g = XorShift::new(seed);
            let (mut s, _) = scene(800, 600, 1.0);
            let mut model: Vec<u64> = Vec::new();
            for _ in 0..300 {
                let id = 10 + g.below(8) as u64;
                let known = model.contains(&id);
                match g.below(4) {
                    _ if !known => {
                        child(&mut s, id, ROOT, Rect::new(Px(0), Px(0), Px(10), Px(10)));
                        model.push(id);
                    }
                    0 => {
                        s.raise(id).unwrap();
                        model.retain(|&x| x != id);
                        model.push(id);
                    }
                    1 => {
                        s.lower(id).unwrap();
                        model.retain(|&x| x != id);
                        model.insert(0, id);
                    }
                    2 => {
                        s.remove(id);
                        model.retain(|&x| x != id);
                    }
                    _ => {
                        // a change of geometry keeps the place
                        child(&mut s, id, ROOT, Rect::new(Px(5), Px(5), Px(20), Px(20)));
                    }
                }
                assert_eq!(s.list(), model.as_slice(), "seed {seed}");
            }
        }
        let (mut s, _) = scene(800, 600, 1.0);
        assert_eq!(s.raise(99), Err(GLITNIR_E_ARG));
        assert_eq!(s.lower(99), Err(GLITNIR_E_ARG));
    }

    #[test]
    fn reparent_moves_the_subtree() {
        let (mut s, mut f) = scene(800, 600, 1.0);
        let (a, b, c, w) = (10, 20, 30, 31);
        let (ra, rc) = (
            Rect::new(Px(10), Px(10), Px(100), Px(100)),
            Rect::new(Px(20), Px(20), Px(30), Px(30)),
        );
        child(&mut s, a, ROOT, ra);
        child(&mut s, b, ROOT, Rect::new(Px(50), Px(50), Px(100), Px(100)));
        child(&mut s, c, a, rc);
        s.upsert(&desc(
            w,
            c,
            2,
            Rect::new(Px(22), Px(22), Px(26), Px(26)),
            1.0,
            true,
        ))
        .unwrap();
        commit(&mut s, &mut f);
        assert_eq!(s.list(), &[a, c, b]);
        s.reparent(a, b).unwrap();
        assert_eq!(s.list(), &[b, a, c]);
        let ids: Vec<u64> = s.placed().iter().map(|p| p.id).collect();
        assert_eq!(ids, vec![ROOT, b, a, c, w]);
        let d = commit(&mut s, &mut f);
        assert!(covers(&d, ra) && covers(&d, rc), "{d:?}");
        // under its own subtree: refused, nothing changes
        assert_eq!(s.reparent(b, c), Err(GLITNIR_E_ARG));
        assert_eq!(
            s.upsert(&desc(
                b,
                w,
                3,
                Rect::new(Px(0), Px(0), Px(1), Px(1)),
                1.0,
                true
            )),
            Err(GLITNIR_E_ARG)
        );
        assert_eq!(s.list(), &[b, a, c]);
        // an upsert under a new parent reparents
        child(&mut s, c, ROOT, rc);
        assert_eq!(s.list(), &[b, a, c]);
        s.reparent(a, ROOT).unwrap();
        assert_eq!(s.list(), &[b, c, a]);
        assert!(covers(&commit(&mut s, &mut f), ra));
    }

    #[test]
    fn nested_child_stacks_inside_its_parent() {
        let (mut s, mut f) = scene(800, 600, 1.0);
        let (a, b, c, d, w) = (10, 20, 30, 40, 11);
        child(&mut s, a, ROOT, Rect::new(Px(0), Px(0), Px(300), Px(300)));
        child(
            &mut s,
            b,
            ROOT,
            Rect::new(Px(100), Px(100), Px(300), Px(300)),
        );
        child(&mut s, c, a, Rect::new(Px(10), Px(10), Px(50), Px(50)));
        assert_eq!(s.list(), &[a, c, b]);
        s.raise(c).unwrap();
        assert_eq!(s.list(), &[a, c, b], "C stays inside A, below B");
        s.raise(a).unwrap();
        assert_eq!(s.list(), &[b, a, c]);
        child(&mut s, d, a, Rect::new(Px(20), Px(20), Px(50), Px(50)));
        assert_eq!(s.list(), &[b, a, c, d]);
        s.lower(c).unwrap();
        assert_eq!(s.list(), &[b, a, c, d]);
        s.lower(d).unwrap();
        assert_eq!(s.list(), &[b, a, d, c]);
        // A's window paints above A and below A's children, whenever it came
        s.upsert(&desc(
            w,
            a,
            2,
            Rect::new(Px(2), Px(2), Px(290), Px(290)),
            1.0,
            true,
        ))
        .unwrap();
        commit(&mut s, &mut f);
        let ids: Vec<u64> = s.committed().iter().map(|p| p.id).collect();
        assert_eq!(ids, vec![ROOT, b, a, w, d, c]);
        // a hidden parent hides its subtree from the paint, not from the stacking
        s.upsert(&desc(
            a,
            ROOT,
            3,
            Rect::new(Px(0), Px(0), Px(300), Px(300)),
            1.0,
            false,
        ))
        .unwrap();
        commit(&mut s, &mut f);
        let ids: Vec<u64> = s.committed().iter().map(|p| p.id).collect();
        assert_eq!(ids, vec![ROOT, b]);
        assert_eq!(s.list(), &[b, a, d, c]);
    }

    #[test]
    fn removed_layer_has_no_damage_source() {
        let (mut s, mut f) = scene(800, 600, 1.0);
        let (c, n) = (10, 20);
        let r = Rect::new(Px(100), Px(100), Px(50), Px(50));
        child(&mut s, c, ROOT, r);
        child(&mut s, n, c, Rect::new(Px(110), Px(110), Px(10), Px(10)));
        commit(&mut s, &mut f);
        f.entry(c)
            .or_default()
            .add(Rect::new(Px(0), Px(0), Px(10), Px(10)));
        s.remove(c);
        assert!(s.list().is_empty(), "the subtree went too");
        assert_eq!(s.set_chrome(n, None), Err(GLITNIR_E_ARG));
        assert!(covers(&commit(&mut s, &mut f), r));
        // the frame still draws (it is alive, e.g. on its way to another root): nothing reaches this root
        f.entry(c)
            .or_default()
            .add(Rect::new(Px(0), Px(0), Px(10), Px(10)));
        f.entry(c).or_default().scrolled(n);
        assert!(commit(&mut s, &mut f).is_empty());
        assert!(s.committed().iter().all(|p| p.id == ROOT));
        // and its damage is still the frame's own
        assert!(!f.entry(c).or_default().is_empty());
    }

    /// A window layer id as a host may tag it (high bit set).
    const WIN: u64 = (1 << 63) | 7;

    /// An 800x600 root at SCALE with window WIN at R, its own output, committed once.
    fn own(scale: f64, r: Rect) -> (Scene, Frames) {
        let (mut s, mut f) = scene(800, 600, scale);
        s.upsert(&desc(WIN, ROOT, 2, r, scale, true)).unwrap();
        s.set_output(WIN, true).unwrap();
        commit(&mut s, &mut f);
        (s, f)
    }

    fn output(s: &Scene) -> OutputFrame {
        s.snapshot
            .outputs
            .iter()
            .find(|o| o.layer == WIN)
            .cloned()
            .unwrap()
    }

    /// WIN's run, as `damage::scroll` reports it.
    fn run(s: &Scene, f: &mut Frames, area: Rect, dy: i32, exposed: Rect) {
        s.scroll(ROOT, f.entry(ROOT).or_default(), WIN, area, dy, exposed);
    }

    fn add(f: &mut Frames, r: Rect) {
        f.entry(ROOT).or_default().add(r);
    }

    /// No rectangle of D meets R.
    fn misses(d: &[Rect], r: Rect) -> bool {
        d.iter().all(|x| x.intersect(&r).is_empty())
    }

    #[test]
    fn own_output_takes_its_window_damage() {
        let r = Rect::new(Px(10), Px(20), Px(400), Px(300));
        let (mut s, mut f) = own(1.0, r);
        let o = output(&s);
        assert!(o.full);
        assert_eq!(
            (o.rect, o.damage),
            (r, vec![Rect::new(Px(0), Px(0), Px(400), Px(300))])
        );
        // inside the window: the output's, in its coordinates; outside: the frame's
        add(&mut f, Rect::new(Px(50), Px(50), Px(10), Px(10)));
        add(&mut f, Rect::new(Px(600), Px(500), Px(10), Px(10)));
        let d = commit(&mut s, &mut f);
        let o = output(&s);
        assert_eq!((o.full, o.scroll), (false, 0));
        assert_eq!(o.damage, vec![Rect::new(Px(40), Px(30), Px(10), Px(10))]);
        assert!(
            covers(&d, Rect::new(Px(600), Px(500), Px(10), Px(10))) && misses(&d, r),
            "{d:?}"
        );
        // across the window's edge: split
        add(&mut f, Rect::new(Px(400), Px(100), Px(20), Px(10)));
        let d = commit(&mut s, &mut f);
        assert_eq!(
            output(&s).damage,
            vec![Rect::new(Px(390), Px(80), Px(10), Px(10))]
        );
        assert!(
            covers(&d, Rect::new(Px(410), Px(100), Px(10), Px(10))) && misses(&d, r),
            "{d:?}"
        );
        // nothing changed: nothing on either
        assert!(commit(&mut s, &mut f).is_empty() && output(&s).damage.is_empty());
        // a new scale: drawn whole again
        s.upsert(&desc(
            ROOT,
            0,
            1,
            Rect::new(Px(0), Px(0), Px(800), Px(600)),
            2.0,
            true,
        ))
        .unwrap();
        commit(&mut s, &mut f);
        assert!(output(&s).full);
        // a window under a child frame is never an output; a hidden one is none while hidden
        let (mut s, mut f) = own(1.0, r);
        child(
            &mut s,
            30,
            ROOT,
            Rect::new(Px(500), Px(0), Px(200), Px(200)),
        );
        s.upsert(&desc(
            31,
            30,
            2,
            Rect::new(Px(510), Px(10), Px(100), Px(100)),
            1.0,
            true,
        ))
        .unwrap();
        s.set_output(31, true).unwrap();
        s.upsert(&desc(WIN, ROOT, 2, r, 1.0, false)).unwrap();
        commit(&mut s, &mut f);
        assert!(s.snapshot.outputs.is_empty());
        s.upsert(&desc(WIN, ROOT, 2, r, 1.0, true)).unwrap();
        commit(&mut s, &mut f);
        assert!(output(&s).full);
        assert_eq!(s.snapshot.outputs.len(), 1);
    }

    #[test]
    fn own_output_scroll_is_an_offset() {
        let r = Rect::new(Px(10), Px(20), Px(400), Px(300));
        let (mut s, mut f) = own(1.0, r);
        // drawn before the scroll: it moves with the pixels
        add(&mut f, Rect::new(Px(50), Px(100), Px(10), Px(10)));
        // the content moves up 40 rows, the whole window
        run(
            &s,
            &mut f,
            r,
            -40,
            Rect::new(Px(10), Px(280), Px(400), Px(40)),
        );
        let d = commit(&mut s, &mut f);
        let o = output(&s);
        assert_eq!((o.scroll, o.full), (-40, false));
        assert!(
            covers(&o.damage, Rect::new(Px(0), Px(260), Px(400), Px(40))),
            "{:?}",
            o.damage
        );
        assert!(
            covers(&o.damage, Rect::new(Px(40), Px(40), Px(10), Px(10))),
            "{:?}",
            o.damage
        );
        // the rows that only moved are not damage
        assert!(!covered(&o.damage, 200, 100) && !covered(&o.damage, 45, 85));
        assert!(misses(&d, r), "{d:?}");
        // runs in one commit add up; rows exposed by the first move with the second
        run(
            &s,
            &mut f,
            r,
            -10,
            Rect::new(Px(10), Px(310), Px(400), Px(10)),
        );
        run(
            &s,
            &mut f,
            r,
            25,
            Rect::new(Px(10), Px(20), Px(400), Px(25)),
        );
        commit(&mut s, &mut f);
        let o = output(&s);
        assert_eq!(o.scroll, 15);
        assert!(
            covers(&o.damage, Rect::new(Px(0), Px(0), Px(400), Px(25))),
            "{:?}",
            o.damage
        );
        assert!(!covered(&o.damage, 0, 295), "{:?}", o.damage);
        // a run wider than the window: the frame takes the columns beside it
        let wide = Rect::new(Px(0), Px(20), Px(420), Px(300));
        run(
            &s,
            &mut f,
            wide,
            -20,
            Rect::new(Px(0), Px(300), Px(420), Px(20)),
        );
        let d = commit(&mut s, &mut f);
        assert_eq!(output(&s).scroll, -20);
        assert!(
            covers(&d, Rect::new(Px(0), Px(20), Px(10), Px(300)))
                && covers(&d, Rect::new(Px(410), Px(20), Px(10), Px(300)))
        );
        assert!(misses(&d, r), "{d:?}");
        assert!(covers(
            &output(&s).damage,
            Rect::new(Px(0), Px(280), Px(400), Px(20))
        ));
    }

    #[test]
    fn scroll_above_a_partial_last_row_is_an_offset() {
        let r = Rect::new(Px(10), Px(20), Px(400), Px(300));
        let (mut s, mut f) = own(1.0, r);
        // the run stops 10 rows above the window's bottom (a partly visible last row is drawn again)
        let (area, exposed) = (
            Rect::new(Px(10), Px(20), Px(400), Px(290)),
            Rect::new(Px(10), Px(270), Px(400), Px(40)),
        );
        run(&s, &mut f, area, -40, exposed);
        commit(&mut s, &mut f);
        let o = output(&s);
        assert_eq!((o.scroll, o.full), (-40, false));
        // the exposed rows and the rows below the run are damage; the rows that only moved are not
        let below = Rect::new(Px(0), Px(250), Px(400), Px(50));
        assert!(covers(&o.damage, below), "{:?}", o.damage);
        assert!(!covered(&o.damage, 200, 100), "{:?}", o.damage);
    }

    #[test]
    fn partial_scroll_stays_damage() {
        let r = Rect::new(Px(10), Px(20), Px(400), Px(300));
        let (mut s, mut f) = own(1.0, r);
        // rows 100..220 move up 20: a run inside the window
        let area = Rect::new(Px(10), Px(100), Px(400), Px(120));
        run(
            &s,
            &mut f,
            area,
            -20,
            Rect::new(Px(10), Px(200), Px(400), Px(20)),
        );
        let d = commit(&mut s, &mut f);
        let o = output(&s);
        assert_eq!((o.scroll, o.full), (0, false));
        assert!(
            covers(&o.damage, area.translate(Px(-10), Px(-20))),
            "{:?}",
            o.damage
        );
        assert!(misses(&d, r), "{d:?}");
        // a full-window run of a window that is no output is damage too
        s.set_output(WIN, false).unwrap();
        commit(&mut s, &mut f);
        run(
            &s,
            &mut f,
            r,
            -40,
            Rect::new(Px(10), Px(280), Px(400), Px(40)),
        );
        let d = commit(&mut s, &mut f);
        assert!(covers(&d, r) && s.snapshot.outputs.is_empty(), "{d:?}");
    }

    #[test]
    fn overlap_damage_goes_to_both_outputs() {
        // at 1.5 the window's left and top edges fall between the rows and columns a subsurface can take
        let r = Rect::new(Px(31), Px(31), Px(301), Px(151));
        let (mut s, mut f) = own(1.5, r);
        let o = output(&s);
        assert_eq!(o.rect, Rect::new(Px(30), Px(30), Px(302), Px(152)));
        // a pixel of the neighbour the snapped rectangle covers, and one of the window
        add(&mut f, Rect::new(Px(30), Px(100), Px(1), Px(1)));
        add(&mut f, Rect::new(Px(100), Px(100), Px(5), Px(5)));
        let d = commit(&mut s, &mut f);
        let o = output(&s);
        assert!(
            covered(&o.damage, 0, 70) && covered(&d, 30, 100),
            "{d:?} {o:?}"
        );
        assert!(
            covers(&o.damage, Rect::new(Px(70), Px(70), Px(5), Px(5))) && !covered(&d, 100, 100)
        );
        // the frame's damage stops at the window, not at the snapped rectangle
        assert!(misses(&d, r), "{d:?}");
        // a full-window scroll moves the overlap with the view though its pixels stayed: it is damage
        run(
            &s,
            &mut f,
            r,
            -10,
            Rect::new(Px(31), Px(172), Px(301), Px(10)),
        );
        let d = commit(&mut s, &mut f);
        let o = output(&s);
        assert_eq!(o.scroll, -10);
        assert!(
            covers(&o.damage, Rect::new(Px(0), Px(0), Px(1), Px(152))),
            "{:?}",
            o.damage
        );
        assert!(
            covers(&o.damage, Rect::new(Px(0), Px(0), Px(302), Px(1))),
            "{:?}",
            o.damage
        );
        assert!(
            covers(&o.damage, Rect::new(Px(1), Px(142), Px(301), Px(10))),
            "{:?}",
            o.damage
        );
        assert!(!covered(&o.damage, 100, 50) && misses(&d, r), "{d:?} {o:?}");
    }

    #[test]
    fn demote_damages_the_window_rect_on_the_frame() {
        let r = Rect::new(Px(31), Px(31), Px(301), Px(151));
        let (mut s, mut f) = own(1.5, r);
        let snapped = output(&s).rect;
        assert!(commit(&mut s, &mut f).is_empty());
        s.set_output(WIN, false).unwrap();
        let d = commit(&mut s, &mut f);
        assert!(s.snapshot.outputs.is_empty());
        assert!(covers(&d, snapped), "{d:?}");
        assert!(commit(&mut s, &mut f).is_empty());
        // a removed output: the same
        s.set_output(WIN, true).unwrap();
        commit(&mut s, &mut f);
        assert!(output(&s).full);
        s.remove(WIN);
        assert!(covers(&commit(&mut s, &mut f), snapped));
        // a resized one starts over, and the frame gets back what it no longer covers
        s.upsert(&desc(WIN, ROOT, 2, r, 1.5, true)).unwrap();
        s.set_output(WIN, true).unwrap();
        commit(&mut s, &mut f);
        s.upsert(&desc(
            WIN,
            ROOT,
            2,
            Rect::new(Px(31), Px(31), Px(301), Px(100)),
            1.5,
            true,
        ))
        .unwrap();
        let d = commit(&mut s, &mut f);
        let o = output(&s);
        assert_eq!(
            (o.full, o.rect),
            (true, Rect::new(Px(30), Px(30), Px(302), Px(101)))
        );
        assert!(
            covers(&d, Rect::new(Px(30), Px(131), Px(302), Px(51))),
            "{d:?}"
        );
    }

    #[test]
    fn scale_change_damages_everything() {
        let (mut s, mut f) = scene(800, 600, 1.0);
        child(
            &mut s,
            10,
            ROOT,
            Rect::new(Px(100), Px(100), Px(50), Px(50)),
        );
        commit(&mut s, &mut f);
        assert!(commit(&mut s, &mut f).is_empty());
        let all = Rect::new(Px(0), Px(0), Px(800), Px(600));
        s.upsert(&desc(ROOT, 0, 1, all, 2.0, true)).unwrap();
        let d = commit(&mut s, &mut f);
        assert!(covers(&d, all), "{d:?}");
        assert!(commit(&mut s, &mut f).is_empty());
        // a child's scale alone damages the child
        s.upsert(&desc(
            10,
            ROOT,
            3,
            Rect::new(Px(100), Px(100), Px(50), Px(50)),
            2.0,
            true,
        ))
        .unwrap();
        let d = commit(&mut s, &mut f);
        assert!(covers(&d, Rect::new(Px(100), Px(100), Px(50), Px(50))) && !covered(&d, 0, 0));
    }

    /// Windows that tile a rectangle as a column or a row, with dividers between them, are one card: its rectangle and
    /// the dividers it fills.  Anything else is no group (the windows stay separate cards).
    #[test]
    fn card_group_tiles_a_column_or_a_row() {
        let top = Rect::new(Px(0), Px(0), Px(100), Px(40));
        let mid = Rect::new(Px(0), Px(46), Px(100), Px(30));
        let low = Rect::new(Px(0), Px(82), Px(100), Px(18));
        // a column, in any order: the dividers between the windows
        assert_eq!(
            card_group(&[low, top, mid], &[]),
            Some((
                Rect::new(Px(0), Px(0), Px(100), Px(100)),
                vec![
                    Rect::new(Px(0), Px(40), Px(100), Px(6)),
                    Rect::new(Px(0), Px(76), Px(100), Px(6))
                ]
            ))
        );
        // a row; windows that touch need no divider
        let (a, b) = (
            Rect::new(Px(10), Px(5), Px(30), Px(50)),
            Rect::new(Px(40), Px(5), Px(20), Px(50)),
        );
        assert_eq!(
            card_group(&[a, b], &[]),
            Some((Rect::new(Px(10), Px(5), Px(50), Px(50)), vec![]))
        );
        // one window is a plain card
        assert_eq!(card_group(&[top], &[]), None);
        // not a rectangle: a different width, an overlap, a gap wider than a divider
        assert_eq!(
            card_group(&[top, Rect::new(Px(0), Px(46), Px(90), Px(30))], &[]),
            None
        );
        assert_eq!(
            card_group(&[top, Rect::new(Px(0), Px(30), Px(100), Px(30))], &[]),
            None
        );
        assert_eq!(
            card_group(
                &[
                    top,
                    Rect::new(Px(0), Px(40 + CARD_GROUP_GAP + 1), Px(100), Px(30))
                ],
                &[]
            ),
            None
        );
        // another window inside the rectangle breaks it
        assert_eq!(
            card_group(&[top, mid], &[Rect::new(Px(20), Px(41), Px(10), Px(4))]),
            None
        );
        // one beside it does not
        assert!(card_group(&[top, mid], &[Rect::new(Px(106), Px(0), Px(50), Px(76))]).is_some());
    }

    /// A group's fill changes damage the dividers it fills.
    #[test]
    fn card_fill_change_damages_the_dividers() {
        let (mut s, mut f) = scene(200, 150, 1.0);
        let win = (1u64 << 63) | 3;
        let rect = Rect::new(Px(10), Px(10), Px(100), Px(100));
        s.upsert(&desc(win, ROOT, 2, rect, 1.0, true)).unwrap();
        s.set_chrome(
            win,
            Some(Chrome {
                radius_px: 8.0,
                ..Chrome::default()
            }),
        )
        .unwrap();
        s.set_card(win, Some(Card::default())).unwrap();
        commit(&mut s, &mut f);
        let divider = Rect::new(Px(10), Px(50), Px(100), Px(6));
        s.set_card(
            win,
            Some(Card {
                fill_argb: crate::testkit::argb(mot::Token::Panel),
                fill: vec![divider].into(),
                ..Card::default()
            }),
        )
        .unwrap();
        let d = commit(&mut s, &mut f);
        assert!(covers(&d, divider), "{d:?}");
    }
}
