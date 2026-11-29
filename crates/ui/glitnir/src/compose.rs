//! Compose: a root's committed scene into an output buffer, within the damage.
//!
//! The host hands the output (a target: its pixels and where they sit in the root's device pixels), the rectangles to
//! compose (the damage) and the layers' pixels (sources: each frame's retained surface, by layer id). Within the
//! rectangles the committed layers are drawn bottom to top:
//!
//! - a frame or child-node layer without chrome is copied;
//! - a chromed layer's shadow (the nine-slice tiles of [`crate::shadow`]) goes over what lies below; then the layer is
//!   copied, except its four corner squares, which go through the corner mask OVER what lies below, with the border
//!   ring along the rounded path when the layer has a border;
//! - a window layer adds nothing of its own: its pixels are its frame's (P1 composes a scroll as damage, so a window
//!   has no offset of its own), copied with the frame; but the label sprites ([`crate::decor`]) of the window go over
//!   them, clipped to the label's clip, in the layer's place in the paint order;
//! - a window layer with a card ([`crate::scene::Card`]) then draws, OVER the frame's pixels and the labels: in the
//!   gap around the window (outside its rectangle, inside the frame, never inside a rectangle the card keeps out: the
//!   other windows), its chrome's shadow and then its edge ring, a band just outside the rounded rectangle; and in
//!   its four corner squares, outside the rounded rectangle of the chrome's radius, what lies beneath the window (the
//!   card's colour with the shadow and the ring over it) through what the disc leaves of each pixel.  The rest of the
//!   window is the plain copy.  On an own output the corners are composed into its buffer with the rest; the scene
//!   damages them when the output scrolls.  A card group's card (one card around several windows,
//!   [`crate::scene::card_group`]) also paints its dividers, the frame's pixels between the windows, in its fill.
//!
//! A layer without a source is not drawn, so the target keeps its pixels there, as it does where no layer lies. The
//! shadow beneath a layer's copied part is skipped. A pixel's value depends only on the scene and the sources, never
//! on how the rectangles cut it, so composing the damage equals composing everything wherever the damage covers what
//! changed.
//!
//! A layer with a backdrop ([`Extras`]) has the blurred picture of what lies beneath it under its pixels: the copy
//! becomes the blur's row with the layer OVER it, in the same pass, and the corner squares take that through their mask.
//!
//! [`compose_committed`] composes a commit's snapshot with a caller-owned [`Composer`] and takes no lock, so the
//! host's thread can go on drawing while another thread composes.

use crate::blur::Backdrop;
use crate::committed::Committed;
use crate::decor::{Label, Sprites};
use crate::ffi::{GLITNIR_E_ARG, GLITNIR_E_STATE};
use crate::geom::Rect;
use crate::kernels::{
    Kernels, Mask, Pixels, PixelsMut, RingCoverage, clamp_radius, corner_coverage,
    outside_coverage, ring_coverage,
};
use crate::scene::{Kind, Placed};
use crate::shadow::{ShadowCache, ShadowSpec, ShadowTiles};
use crate::stats::StatsEntry;
use kvardi::Px;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard};
use stund::Instant;

/// One layer's pixels, borrowed for one call.  Layout equals `GlitnirSource`.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct Source {
    /// The layer (a frame or child node) whose surface this is; its first pixel is the layer's top-left.
    pub layer: u64,
    /// Premultiplied ARGB32, `height` rows of `stride` bytes.
    pub pixels: *const u8,
    pub stride: i32,
    pub width: i32,
    pub height: i32,
    pub scale: f64,
}

/// The output, borrowed for one call.  Layout equals `GlitnirTarget`.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct Target {
    /// Premultiplied ARGB32, `height` rows of `stride` bytes.
    pub pixels: *mut u8,
    pub stride: i32,
    pub width: i32,
    pub height: i32,
    /// The first pixel's place in the root's device pixels.
    pub origin_x: i32,
    pub origin_y: i32,
    pub scale: f64,
}

/// A layer's pixels: row `r` starts at `data[r * stride]`.
pub struct SourceView<'a> {
    pub layer: u64,
    pub data: &'a [u32],
    pub stride: usize,
    pub width: i32,
    pub height: i32,
    pub scale: f64,
}

/// The output: row `r` starts at `data[r * stride]`; `rect` is where it lies in the root's device pixels.
pub struct TargetView<'a> {
    pub data: &'a mut [u32],
    pub stride: usize,
    pub rect: Rect,
    pub scale: f64,
}

/// What a compose draws beyond the scene.
#[derive(Clone, Copy, Default)]
pub struct Extras<'a> {
    /// A blurred backdrop and the layer it lies under. The image's region is the layer's rectangle in the image's source.
    pub backdrop: Option<(&'a Backdrop, u64)>,
}

impl Extras<'_> {
    /// Nothing beyond the scene.
    pub const NONE: Extras<'static> = Extras { backdrop: None };

    /// The backdrop of layer `p`, and what takes a root px to its source's coordinates.
    fn beneath(&self, p: &Placed) -> Option<Beneath<'_>> {
        let (image, _) = self.backdrop.filter(|(_, l)| *l == p.id)?;
        let r = image.region()?;
        Some(Beneath {
            image,
            shift: (r.x - p.rect.x, r.y - p.rect.y),
        })
    }
}

/// A layer's backdrop, for drawing it.
#[derive(Clone, Copy)]
struct Beneath<'a> {
    image: &'a Backdrop,
    shift: (i32, i32),
}

impl Beneath<'_> {
    /// Root row `y` across `q`, from the image into `out`.
    fn row(&self, y: i32, q: Rect, out: &mut [u32]) {
        self.image.sample_row(
            y + self.shift.1,
            q.x + self.shift.0,
            &mut out[..q.w as usize],
        );
    }
}

/// The stride in pixels and the slice length (up to the last row's last pixel) of a strided buffer.
/// `GLITNIR_E_ARG` for a negative size, or a stride that is not whole pixels or is shorter than a row.
pub(crate) fn layout(stride: i32, width: i32, height: i32) -> Result<(usize, usize), i32> {
    if width < 0 || height < 0 || stride < 0 || stride % 4 != 0 || stride / 4 < width {
        return Err(GLITNIR_E_ARG);
    }
    let s = (stride / 4) as usize;
    let len = if width == 0 || height == 0 {
        0
    } else {
        s * (height as usize - 1) + width as usize
    };
    Ok((s, len))
}

impl Source {
    /// The pixels as a view.  `GLITNIR_E_ARG` for a bad layout, or null or misaligned pixels.
    ///
    /// # Safety
    /// `pixels` must be readable as the struct describes for `'a`, and not written meanwhile.
    pub unsafe fn view<'a>(&self) -> Result<SourceView<'a>, i32> {
        let (stride, len) = layout(self.stride, self.width, self.height)?;
        let data: &[u32] = if len == 0 {
            &[]
        } else {
            let p = self.pixels.cast::<u32>();
            if p.is_null() || !p.is_aligned() {
                return Err(GLITNIR_E_ARG);
            }
            // SAFETY: non-null and aligned; the caller promises LEN readable pixels.
            unsafe { std::slice::from_raw_parts(p, len) }
        };
        Ok(SourceView {
            layer: self.layer,
            data,
            stride,
            width: self.width,
            height: self.height,
            scale: self.scale,
        })
    }
}

impl Target {
    /// The pixels as a view.  `GLITNIR_E_ARG` for a bad layout, or null or misaligned pixels.
    ///
    /// # Safety
    /// `pixels` must be writable as the struct describes for `'a`, and overlap no source.
    pub unsafe fn view<'a>(&self) -> Result<TargetView<'a>, i32> {
        let (stride, len) = layout(self.stride, self.width, self.height)?;
        let data: &mut [u32] = if len == 0 {
            &mut []
        } else {
            let p = self.pixels.cast::<u32>();
            if p.is_null() || !p.is_aligned() {
                return Err(GLITNIR_E_ARG);
            }
            // SAFETY: non-null and aligned; the caller promises LEN writable pixels that nothing else reads.
            unsafe { std::slice::from_raw_parts_mut(p, len) }
        };
        Ok(TargetView {
            data,
            stride,
            rect: Rect::new(
                Px(self.origin_x),
                Px(self.origin_y),
                Px(self.width),
                Px(self.height),
            ),
            scale: self.scale,
        })
    }
}

impl SourceView<'_> {
    /// The pixels from root px (Q.x, Q.y), the source's first pixel being root px ORIGIN.
    fn at(&self, q: Rect, origin: (i32, i32)) -> Pixels<'_> {
        let off = (q.y - origin.1) as usize * self.stride + (q.x - origin.0) as usize;
        Pixels {
            data: &self.data[off..],
            stride: self.stride,
        }
    }
}

impl TargetView<'_> {
    /// The pixels from root px (Q.x, Q.y).
    fn at(&mut self, q: Rect) -> PixelsMut<'_> {
        let off = (q.y - self.rect.y) as usize * self.stride + (q.x - self.rect.x) as usize;
        PixelsMut {
            data: &mut self.data[off..],
            stride: self.stride,
        }
    }
}

/// A − B: up to four rectangles (the rows above and below B, then the columns beside it), empty ones dropped.
pub(crate) fn subtract(a: Rect, b: Rect) -> impl Iterator<Item = Rect> {
    let i = a.intersect(&b);
    let parts = if i.is_empty() {
        [a, Rect::default(), Rect::default(), Rect::default()]
    } else {
        let (a_right, a_bottom) = (a.x + a.w, a.y + a.h);
        let (i_right, i_bottom) = (i.x + i.w, i.y + i.h);
        [
            Rect::new(Px(a.x), Px(a.y), Px(a.w), Px(i.y - a.y)),
            Rect::new(Px(a.x), Px(i_bottom), Px(a.w), Px(a_bottom - i_bottom)),
            Rect::new(Px(a.x), Px(i.y), Px(i.x - a.x), Px(i.h)),
            Rect::new(Px(i_right), Px(i.y), Px(a_right - i_right), Px(i.h)),
        ]
    };
    parts.into_iter().filter(|r| !r.is_empty())
}

/// CLIPS within WITHIN, cut into rectangles that do not overlap (so nothing is composed twice).
fn disjoint(clips: &[Rect], within: Rect) -> Vec<Rect> {
    let mut out: Vec<Rect> = Vec::new();
    for c in clips {
        let mut parts = vec![c.intersect(&within)];
        for o in &out {
            parts = parts.iter().flat_map(|p| subtract(*p, *o)).collect();
        }
        out.extend(parts.into_iter().filter(|r| !r.is_empty()));
    }
    out
}

/// A length in whole device px (0 for a negative or non-finite one).
pub(crate) fn whole(v: f32) -> u32 {
    if v.is_finite() && v > 0.0 {
        v.round() as u32
    } else {
        0
    }
}

/// A premultiplied colour times an opacity (pixman's x·a/255, rounded).  The macOS shell colours its shadow image
/// with it too.
pub fn with_opacity(argb: u32, opacity: f32) -> u32 {
    let a = (opacity.clamp(0.0, 1.0) * 255.0).round() as u32;
    let mul = |x: u32| {
        let t = x * a + 0x80;
        ((t >> 8) + t) >> 8
    };
    (0..4).fold(0, |acc, k| acc | (mul((argb >> (8 * k)) & 0xff) << (8 * k)))
}

/// How a layer's corner squares are drawn.
enum Corners {
    /// Square corners: the whole layer is copied.
    Square,
    /// Through the disc's coverage.
    Round(Arc<[u8]>),
    /// Through the inner path's coverage, then the border colour along the ring.
    Bordered(Arc<RingCoverage>, u32),
}

struct Shadow {
    tiles: Arc<ShadowTiles>,
    /// The layer's size, which the tiles are read for.
    size: (u32, u32),
    /// The shadow image, root px.
    image: Rect,
}

/// One layer, ready to draw within any rectangle.
struct Plan {
    /// Root px of the source's first pixel.
    origin: (i32, i32),
    /// The parts copied: the middle columns, then the left and right strips between the corner squares.
    copied: [Rect; 3],
    /// The corner squares (root px) and their quadrant's place in the 2r×2r masks.
    corner_at: [(Rect, usize, usize); 4],
    /// The masks' side, 2r.
    side: usize,
    corners: Corners,
    shadow: Option<Shadow>,
    /// The chrome's edge ring, just outside the layer's rounded rectangle.
    ring: Option<CardRing>,
}

impl Plan {
    fn new(p: &Placed, src: &SourceView, scale: f64, shadows: &mut ShadowCache) -> Plan {
        // what the source covers of the layer
        let (x, y) = (p.rect.x, p.rect.y);
        let (w, h) = (p.rect.w.min(src.width), p.rect.h.min(src.height));
        let c = p.chrome.unwrap_or_default();
        let radius = whole(c.radius_px);
        let r = if w <= 0 || h <= 0 {
            0
        } else {
            clamp_radius(w as usize, h as usize, radius)
        };
        let border = whole(c.border_px);
        let corners = match (r, border) {
            (0, _) => Corners::Square,
            (_, 0) => Corners::Round(corner_coverage(r)),
            _ => Corners::Bordered(ring_coverage(r, border), c.border_argb),
        };
        let (r, ru) = (r as i32, r as usize);
        let shadow = (c.has_shadow() && !p.rect.is_empty()).then(|| {
            let size = (p.rect.w as u32, p.rect.h as u32);
            let spec = ShadowSpec {
                radius: radius as f32,
                blur: c.blur_px,
                spread: c.spread_px,
                colour: with_opacity(c.shadow_argb, c.shadow_opacity),
                scale,
            };
            let tiles = shadows.get(size.0, size.1, &spec);
            let (iw, ih) = tiles.image_size(size.0, size.1);
            // a fractional offset rounds to the nearest pixel, inside the bounds the scene damages
            let image = Rect::new(
                Px(x - tiles.pad() + c.offset_x.round() as i32),
                Px(y - tiles.pad() + c.offset_y.round() as i32),
                Px(iw as i32),
                Px(ih as i32),
            );
            Shadow { tiles, size, image }
        });
        let rw = c.ring().min(1 << 12);
        let ring = (rw > 0 && !p.rect.is_empty())
            .then(|| CardRing::around(p.rect, r.max(0) as u32, rw, c.ring_argb));
        Plan {
            origin: (x, y),
            copied: [
                Rect::new(Px(x + r), Px(y), Px(w - 2 * r), Px(h)),
                Rect::new(Px(x), Px(y + r), Px(r), Px(h - 2 * r)),
                Rect::new(Px(x + w - r), Px(y + r), Px(r), Px(h - 2 * r)),
            ],
            corner_at: [
                (Rect::new(Px(x), Px(y), Px(r), Px(r)), 0, 0),
                (Rect::new(Px(x + w - r), Px(y), Px(r), Px(r)), ru, 0),
                (Rect::new(Px(x), Px(y + h - r), Px(r), Px(r)), 0, ru),
                (
                    Rect::new(Px(x + w - r), Px(y + h - r), Px(r), Px(r)),
                    ru,
                    ru,
                ),
            ],
            side: 2 * ru,
            corners,
            shadow,
            ring,
        }
    }

    /// Draw the layer within CLIP (inside the target), over BENEATH when it has a backdrop.
    fn draw(
        &self,
        k: &Kernels,
        t: &mut TargetView,
        src: &SourceView,
        clip: Rect,
        beneath: Option<Beneath>,
    ) {
        if let Some(s) = &self.shadow {
            let mut parts = vec![s.image.intersect(&clip)];
            for cut in &self.copied {
                parts = parts.iter().flat_map(|a| subtract(*a, *cut)).collect();
            }
            for q in parts.into_iter().filter(|q| !q.is_empty()) {
                let from = ((q.x - s.image.x) as u32, (q.y - s.image.y) as u32);
                let span = (q.w as usize, q.h as usize);
                s.tiles.composite(k, &mut t.at(q), s.size, from, span);
            }
        }
        // the ring outside the rounded rectangle, over the shadow; the corners below keep their outside as it is
        if let Some(ring) = &self.ring {
            let mut parts = vec![clip];
            for cut in &self.copied {
                parts = parts.iter().flat_map(|a| subtract(*a, *cut)).collect();
            }
            for q in parts.into_iter().filter(|q| !q.is_empty()) {
                ring.draw(k, &mut t.at(q), q);
            }
        }
        for cut in &self.copied {
            let q = cut.intersect(&clip);
            if q.is_empty() {
                continue;
            }
            let (w, h) = (q.w as usize, q.h as usize);
            let Some(b) = beneath else {
                k.copy(&mut t.at(q), &src.at(q, self.origin), w, h);
                continue;
            };
            // row by row, so that a row is in the cache when the layer goes over it
            for y in q.y..q.y + q.h {
                let row = Rect::new(Px(q.x), Px(y), Px(q.w), Px(1));
                b.row(y, q, t.at(row).data);
                k.over(&mut t.at(row), &src.at(row, self.origin), w, 1);
            }
        }
        let (inside, ring, colour): (&[u8], Option<&[u8]>, u32) = match &self.corners {
            Corners::Square => return,
            Corners::Round(m) => (&m[..], None, 0),
            Corners::Bordered(c, colour) => (&c.inner[..], Some(&c.ring[..]), *colour),
        };
        let n = self.side;
        for &(at, mx, my) in &self.corner_at {
            let q = at.intersect(&clip);
            if q.is_empty() {
                continue;
            }
            let off = (my + (q.y - at.y) as usize) * n + mx + (q.x - at.x) as usize;
            let (w, h) = (q.w as usize, q.h as usize);
            let mut dst = t.at(q);
            let mask = Mask {
                data: &inside[off..],
                stride: n,
            };
            match beneath {
                None => k.mask_over(&mut dst, &src.at(q, self.origin), &mask, w, h, 255),
                Some(b) => {
                    let mut px = vec![0u32; w * h];
                    for (i, row) in px.chunks_exact_mut(w).enumerate() {
                        b.row(q.y + i as i32, q, row);
                    }
                    let mut fused = PixelsMut {
                        data: &mut px,
                        stride: w,
                    };
                    k.over(&mut fused, &src.at(q, self.origin), w, h);
                    let fused = Pixels {
                        data: &px,
                        stride: w,
                    };
                    k.mask_over(&mut dst, &fused, &mask, w, h, 255);
                }
            }
            if let Some(ring) = ring {
                let mask = Mask {
                    data: &ring[off..],
                    stride: n,
                };
                k.solid_over(&mut dst, colour, &mask, w, h);
            }
        }
    }
}

/// Compose SCENE (a committed scene's layers in paint order) into T within CLIPS (root px), from SOURCES; the number
/// of layers drawn.  `GLITNIR_E_STATE`, with nothing drawn, when a source's scale is not the target's.
pub fn compose(
    k: &Kernels,
    scene: &[Placed],
    t: &mut TargetView,
    clips: &[Rect],
    sources: &[SourceView],
    shadows: &mut ShadowCache,
) -> Result<u32, i32> {
    compose_with(k, scene, &[], t, clips, sources, shadows, &Sprites::new())
}

/// Draw LABEL's sprite within PIECES (disjoint, inside the target).  A sprite replaced or evicted since the label was
/// placed is skipped; the next commit damages the label.  (A snapshot's sprites are those its labels were placed
/// from.)
fn draw_label(k: &Kernels, t: &mut TargetView, pieces: &[Rect], l: &Label, sprites: &Sprites) {
    let Some(sp) = sprites.lookup(l.sprite) else {
        return;
    };
    if sp.generation() != l.generation {
        return;
    }
    let vis = l.visible();
    for c in pieces {
        let q = vis.intersect(c);
        if q.is_empty() {
            continue;
        }
        let off = (q.y - l.rect.y) as usize * sp.w as usize + (q.x - l.rect.x) as usize;
        let src = Pixels {
            data: &sp.px[off..],
            stride: sp.w as usize,
        };
        k.over(&mut t.at(q), &src, q.w as usize, q.h as usize);
    }
}

/// [`compose`] with the labels (from [`crate::scene::Scene::labels`]) and the sprite cache they draw from.
#[allow(clippy::too_many_arguments)]
pub fn compose_with(
    k: &Kernels,
    scene: &[Placed],
    labels: &[Label],
    t: &mut TargetView,
    clips: &[Rect],
    sources: &[SourceView],
    shadows: &mut ShadowCache,
    sprites: &Sprites,
) -> Result<u32, i32> {
    let x = Extras::NONE;
    compose_layers(k, scene, labels, t, clips, sources, shadows, sprites, &x)
}

/// [`compose_with`] with X drawn too.
#[allow(clippy::too_many_arguments)]
fn compose_layers(
    k: &Kernels,
    scene: &[Placed],
    labels: &[Label],
    t: &mut TargetView,
    clips: &[Rect],
    sources: &[SourceView],
    shadows: &mut ShadowCache,
    sprites: &Sprites,
    x: &Extras,
) -> Result<u32, i32> {
    if sources.iter().any(|s| s.scale != t.scale) {
        return Err(GLITNIR_E_STATE);
    }
    let pieces = disjoint(clips, t.rect);
    let mut drawn = 0u32;
    for p in scene {
        let source = sources.iter().find(|s| s.layer == p.id);
        if let Some(src) = source.filter(|_| {
            p.kind != Kind::Window && pieces.iter().any(|c| !c.intersect(&p.bounds).is_empty())
        }) {
            let plan = Plan::new(p, src, t.scale, shadows);
            let beneath = x.beneath(p);
            for c in &pieces {
                plan.draw(k, t, src, *c, beneath);
            }
            drawn = drawn.saturating_add(1);
        }
        // a layer's labels go over its pixels (a window layer's pixels are its frame's, drawn before it)
        for l in labels.iter().filter(|l| l.layer == p.id) {
            draw_label(k, t, &pieces, l, sprites);
        }
        // a window's blocks go over its frame's pixels and the labels, inside the window, when that frame is drawn here
        if !(p.blocks.is_empty() && p.edges.is_empty())
            && p.kind == Kind::Window
            && sources.iter().any(|s| s.layer == p.parent)
            && let Some(frame) = scene.iter().find(|q| q.id == p.parent).map(|q| q.rect)
        {
            let area = p.rect.intersect(&frame);
            for b in p.blocks.iter() {
                for c in &pieces {
                    draw_block(k, t, b, c.intersect(&area), shadows);
                }
            }
            // its edges over its blocks
            for e in p.edges.iter() {
                for c in &pieces {
                    draw_edge(k, t, e, c.intersect(&area));
                }
            }
        }
        // a window card goes over its frame's pixels and the labels, when that frame is drawn here
        if let Some(card) = &p.card
            && p.kind == Kind::Window
            && touches_card(p, &pieces)
            && sources.iter().any(|s| s.layer == p.parent)
            && let Some(frame) = scene.iter().find(|q| q.id == p.parent).map(|q| q.rect)
        {
            let plan = CardPlan::new(p, card, t.scale, shadows);
            let (below, above) = neighbours(scene, p, &pieces, t.scale, shadows);
            for c in &pieces {
                plan.draw(k, t, card, c.intersect(&frame), (&below, &above));
            }
        }
        // a window's minimap goes over everything else of it, inside the window, when its frame is drawn here
        if let Some(m) = &p.minimap
            && p.kind == Kind::Window
            && sources.iter().any(|s| s.layer == p.parent)
            && let Some(frame) = scene.iter().find(|q| q.id == p.parent).map(|q| q.rect)
        {
            let area = m.shown().intersect(&p.rect).intersect(&frame);
            for c in &pieces {
                draw_minimap(k, t, m, c.intersect(&area));
            }
        }
        // a window's chrome primitives (the workbench's bands) over all of it, inside the window
        if !p.prims.is_empty()
            && p.kind == Kind::Window
            && sources.iter().any(|s| s.layer == p.parent)
            && let Some(frame) = scene.iter().find(|q| q.id == p.parent).map(|q| q.rect)
        {
            let area = p.rect.intersect(&frame);
            let mut pt = crate::prim::Target {
                px: &mut *t.data,
                w: t.rect.w,
                h: t.rect.h,
                stride: t.stride,
                origin: (t.rect.x, t.rect.y),
            };
            crate::atlas::with_shared(|a| {
                for c in &pieces {
                    crate::prim::compose(&p.prims, a, c.intersect(&area), &mut pt);
                }
            });
        }
    }
    Ok(drawn)
}

/// Fill Q (inside the target) with COLOUR over what is there.
fn fill_over(k: &Kernels, t: &mut TargetView, q: Rect, colour: u32) {
    if q.is_empty() || colour == 0 {
        return;
    }
    let row = vec![0xffu8; q.w as usize];
    let mask = Mask {
        data: &row,
        stride: 0,
    };
    k.solid_over(&mut t.at(q), colour, &mask, q.w as usize, q.h as usize);
}

/// Minimap M within CLIP (its shown part, root px): the surface, its shades, the tiles over them, the labels (each over
/// its backing), then the bands with their outlines.
fn draw_minimap(k: &Kernels, t: &mut TargetView, m: &crate::minimap::Minimap, clip: Rect) {
    if clip.is_empty() {
        return;
    }
    fill_over(k, t, clip, m.fill_argb);
    for b in m.shades.iter() {
        fill_over(k, t, b.rect.intersect(&clip), b.fill_argb);
    }
    let w = m.rect.w.max(0) as usize;
    for tile in m.tiles.iter() {
        let at = Rect::new(Px(m.rect.x), Px(tile.y), Px(m.rect.w), Px(tile.h as i32));
        let q = at.intersect(&clip);
        if q.is_empty() || tile.px.len() < w * tile.h as usize {
            continue;
        }
        let off = (q.y - at.y) as usize * w + (q.x - at.x) as usize;
        let src = Pixels {
            data: &tile.px[off..],
            stride: w,
        };
        k.over(&mut t.at(q), &src, q.w as usize, q.h as usize);
    }
    for l in m.labels.iter() {
        let at = Rect::new(Px(l.x), Px(l.y), Px(l.w as i32), Px(l.h as i32));
        let q = at.intersect(&clip);
        if q.is_empty() || l.px.len() < (l.w * l.h) as usize {
            continue;
        }
        fill_over(k, t, q, l.back_argb);
        let off = (q.y - at.y) as usize * l.w as usize + (q.x - at.x) as usize;
        let src = Pixels {
            data: &l.px[off..],
            stride: l.w as usize,
        };
        k.over(&mut t.at(q), &src, q.w as usize, q.h as usize);
    }
    for b in m.bands.iter() {
        fill_over(k, t, b.rect.intersect(&clip), b.fill_argb);
        if b.line_argb != 0 && !b.rect.is_empty() {
            let r = b.rect;
            for side in [
                Rect::new(Px(r.x), Px(r.y), Px(r.w), Px(1)),
                Rect::new(Px(r.x), Px(r.y + r.h - 1), Px(r.w), Px(1)),
                Rect::new(Px(r.x), Px(r.y + 1), Px(1), Px(r.h - 2)),
                Rect::new(Px(r.x + r.w - 1), Px(r.y + 1), Px(1), Px(r.h - 2)),
            ] {
                fill_over(k, t, side.intersect(&clip), b.line_argb);
            }
        }
    }
}

/// The other cards of card P's frame whose chrome reaches one of P's corner squares within PIECES, below P and above it
/// in SCENE's paint order: what a corner shows of the gap has their shadows in it too.  None while no corner is drawn.
fn neighbours(
    scene: &[Placed],
    p: &Placed,
    pieces: &[Rect],
    scale: f64,
    shadows: &mut ShadowCache,
) -> (Vec<CardPlan>, Vec<CardPlan>) {
    let (mut below, mut above) = (Vec::new(), Vec::new());
    let Some((_, squares)) = crate::scene::card_corners(p) else {
        return (below, above);
    };
    let drawn: Vec<Rect> = squares
        .iter()
        .flat_map(|s| pieces.iter().map(|c| s.intersect(c)))
        .filter(|r| !r.is_empty())
        .collect();
    if drawn.is_empty() {
        return (below, above);
    }
    let mut past = false;
    for q in scene {
        if q.id == p.id {
            past = true;
            continue;
        }
        let Some(card) = &q.card else {
            continue;
        };
        if q.kind != Kind::Window
            || q.parent != p.parent
            || !drawn.iter().any(|d| !d.intersect(&q.bounds).is_empty())
        {
            continue;
        }
        let plan = CardPlan::new(q, card, scale, shadows);
        if past {
            above.push(plan);
        } else {
            below.push(plan);
        }
    }
    (below, above)
}

/// Whether any of PIECES meets what window card P draws: its bounds outside its rectangle, or a corner square.  Typing
/// inside a card window meets neither.
fn touches_card(p: &Placed, pieces: &[Rect]) -> bool {
    let corners = crate::scene::card_corners(p);
    pieces.iter().any(|c| {
        let q = c.intersect(&p.bounds);
        !q.is_empty()
            && (q.intersect(&p.rect) != q
                || corners.is_some_and(|(_, sq)| sq.iter().any(|s| !s.intersect(&q).is_empty()))
                || p.card
                    .as_ref()
                    .is_some_and(|k| k.fill.iter().any(|f| !f.intersect(&q).is_empty())))
    })
}

#[cfg(test)]
thread_local! {
    /// The pixels window cards drew on this thread: the tests' way to see that typing composes no card pixel.
    static CARD_PX: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Count `q`'s pixels as drawn by a card (tests only).
fn card_drew(_q: Rect) {
    #[cfg(test)]
    CARD_PX.with(|n| n.set(n.get() + _q.area()));
}

/// The pixels of a mask quadrant: the square SQ's part Q, the quadrant at (MX, MY) of a mask N px a row.
fn quadrant<'a>(m: &'a [u8], n: usize, (mx, my): (usize, usize), sq: Rect, q: Rect) -> Mask<'a> {
    let off = (my + (q.y - sq.y) as usize) * n + mx + (q.x - sq.x) as usize;
    Mask {
        data: &m[off..],
        stride: n,
    }
}

/// A card's edge ring, ready to draw.
struct CardRing {
    colour: u32,
    /// The ring's corners: the band between the radius r and r + w, 2(r + w) px a side.
    cov: Arc<RingCoverage>,
    /// r + w.
    side: usize,
    /// The (r + w)-squares at the four corners (top-left, top-right, bottom-left, bottom-right; root px), each holding a
    /// quarter of the band: their inner r×r part lies in the window's corner square.
    squares: [Rect; 4],
    /// The straight parts just outside the window: top, bottom, left, right.
    strips: [Rect; 4],
}

impl CardRing {
    /// The ring `w` px wide just outside RECT (root px) with corners of radius `r`, in COLOUR.
    fn around(rect: Rect, r: u32, w: u32, colour: u32) -> CardRing {
        let (ri, wi) = (r as i32, w as i32);
        let s = ri + wi;
        let Rect { x, y, w: rw, h: rh } = rect;
        CardRing {
            colour,
            cov: ring_coverage(r + w, w),
            side: s as usize,
            squares: [
                Rect::new(Px(x - wi), Px(y - wi), Px(s), Px(s)),
                Rect::new(Px(x + rw - ri), Px(y - wi), Px(s), Px(s)),
                Rect::new(Px(x - wi), Px(y + rh - ri), Px(s), Px(s)),
                Rect::new(Px(x + rw - ri), Px(y + rh - ri), Px(s), Px(s)),
            ],
            strips: [
                Rect::new(Px(x + ri), Px(y - wi), Px(rw - 2 * ri), Px(wi)),
                Rect::new(Px(x + ri), Px(y + rh), Px(rw - 2 * ri), Px(wi)),
                Rect::new(Px(x - wi), Px(y + ri), Px(wi), Px(rh - 2 * ri)),
                Rect::new(Px(x + rw), Px(y + ri), Px(wi), Px(rh - 2 * ri)),
            ],
        }
    }

    /// Draw the ring within Q into DST, whose first pixel is root px Q's top-left.
    fn draw(&self, k: &Kernels, dst: &mut PixelsMut, q: Rect) {
        for s in &self.strips {
            let p = s.intersect(&q);
            if p.is_empty() {
                continue;
            }
            // the straight parts are covered whole: one row of 255, read for every row
            let full = vec![255u8; p.w as usize];
            let mask = Mask {
                data: &full,
                stride: 0,
            };
            let at = (p.y - q.y) as usize * dst.stride + (p.x - q.x) as usize;
            let stride = dst.stride;
            let mut d = PixelsMut {
                data: &mut dst.data[at..],
                stride,
            };
            k.solid_over(&mut d, self.colour, &mask, p.w as usize, p.h as usize);
        }
        let n = 2 * self.side;
        for (i, sq) in self.squares.iter().enumerate() {
            let p = sq.intersect(&q);
            if p.is_empty() {
                continue;
            }
            let quad = ((i % 2) * self.side, (i / 2) * self.side);
            let mask = quadrant(&self.cov.ring, n, quad, *sq, p);
            let at = (p.y - q.y) as usize * dst.stride + (p.x - q.x) as usize;
            let stride = dst.stride;
            let mut d = PixelsMut {
                data: &mut dst.data[at..],
                stride,
            };
            k.solid_over(&mut d, self.colour, &mask, p.w as usize, p.h as usize);
        }
    }
}

/// Rectangle Q (root px, inside the target) filled whole in ARGB.
fn solid_rect(k: &Kernels, t: &mut TargetView, q: Rect, argb: u32) {
    if q.is_empty() {
        return;
    }
    let full = vec![255u8; q.w as usize];
    let mask = Mask {
        data: &full,
        stride: 0,
    };
    k.solid_over(&mut t.at(q), argb, &mask, q.w as usize, q.h as usize);
}

/// Inner block B within CLIP (root px, inside the target, the window and B's rectangle): a panel inside a card.  Its
/// rectangle is filled (corners rounded by the radius, over the rows), then a border ring around it, then a hairline
/// along its top between the corners.  An open side lies past the rectangle (by the radius), so its corners, border
/// and hairline fall outside it and are not drawn.  The fill and the hairline are translucent when their colours are:
/// the rows' own text and fill show through.
fn draw_inner(k: &Kernels, t: &mut TargetView, b: &crate::scene::Block, clip: Rect) {
    let rect = b.rect;
    let w = b.ring_px.min(1 << 12) as i32;
    let wu = w as u32;
    let r0 = if b.ring_argb != 0 {
        b.radius_px.max(wu)
    } else {
        b.radius_px
    };
    let (top, bottom) = (
        if b.open_top { r0 as i32 + w } else { 0 },
        if b.open_bottom { r0 as i32 + w } else { 0 },
    );
    let ext = Rect::new(
        Px(rect.x),
        Px(rect.y - top),
        Px(rect.w),
        Px(rect.h + top + bottom),
    );
    let r = clamp_radius(ext.w as usize, ext.h as usize, r0);
    let ri = r as i32;
    if b.fill_argb != 0 {
        // the straight parts: the middle band whole, the top and bottom bands between the corners
        for q in [
            Rect::new(Px(ext.x), Px(ext.y + ri), Px(ext.w), Px(ext.h - 2 * ri)),
            Rect::new(Px(ext.x + ri), Px(ext.y), Px(ext.w - 2 * ri), Px(ri)),
            Rect::new(
                Px(ext.x + ri),
                Px(ext.y + ext.h - ri),
                Px(ext.w - 2 * ri),
                Px(ri),
            ),
        ] {
            solid_rect(k, t, q.intersect(&clip), b.fill_argb);
        }
        if r > 0 {
            let inside = corner_coverage(r);
            let (n, ru) = (2 * r as usize, r as usize);
            let squares = [
                Rect::new(Px(ext.x), Px(ext.y), Px(ri), Px(ri)),
                Rect::new(Px(ext.x + ext.w - ri), Px(ext.y), Px(ri), Px(ri)),
                Rect::new(Px(ext.x), Px(ext.y + ext.h - ri), Px(ri), Px(ri)),
                Rect::new(
                    Px(ext.x + ext.w - ri),
                    Px(ext.y + ext.h - ri),
                    Px(ri),
                    Px(ri),
                ),
            ];
            for (i, sq) in squares.iter().enumerate() {
                let q = sq.intersect(&clip);
                if q.is_empty() {
                    continue;
                }
                let mask = quadrant(&inside, n, ((i % 2) * ru, (i / 2) * ru), *sq, q);
                k.solid_over(&mut t.at(q), b.fill_argb, &mask, q.w as usize, q.h as usize);
            }
        }
    }
    if b.ring_argb != 0 && ext.w >= 2 * w && ext.h >= 2 * w {
        // the border: a card's ring around the rectangle w px in, so its outer edge is the rectangle's
        let inner = Rect::new(
            Px(ext.x + w),
            Px(ext.y + w),
            Px(ext.w - 2 * w),
            Px(ext.h - 2 * w),
        );
        let ring = CardRing::around(inner, r.max(wu) - wu, wu, b.ring_argb);
        let mut dst = t.at(clip);
        ring.draw(k, &mut dst, clip);
    }
    if b.top_argb != 0 && !b.open_top {
        let line = Rect::new(Px(rect.x + ri), Px(rect.y), Px(rect.w - 2 * ri), Px(w));
        solid_rect(k, t, line.intersect(&clip), b.top_argb);
    }
}

/// Block B within CLIP (root px, inside the target and the window): a rule's bottom line; a ring's gap bands (its
/// rectangle's top and bottom `gap_px` rows) in the colour beneath, its corners outside its rounded path in that
/// colour, then the ring just inside the rectangle less the gap.  An open side lies past the rectangle (by the radius),
/// so its corners and its line fall outside it and are not drawn, and it has no gap. A ring's shadow, the shadow's line
/// and its outer ring go outside its rounded edge, in the gap or past the rectangle (within [`Block::bounds`]), never
/// past an open side.
fn draw_block(
    k: &Kernels,
    t: &mut TargetView,
    b: &crate::scene::Block,
    clip: Rect,
    shadows: &mut ShadowCache,
) {
    let rect = b.rect;
    let bounds = b.bounds();
    // where the shadow and its line may draw: the bounds, cut at an open side
    let (top_y, bottom_y) = (
        if b.open_top { rect.y } else { bounds.y },
        if b.open_bottom {
            rect.y + rect.h
        } else {
            bounds.y + bounds.h
        },
    );
    let outer = clip.intersect(&Rect::new(
        Px(bounds.x),
        Px(top_y),
        Px(bounds.w),
        Px(bottom_y - top_y),
    ));
    if b.kind == crate::scene::BlockKind::Row {
        draw_row(k, t, b, clip);
        return;
    }
    let clip = clip.intersect(&rect);
    let w = b.ring_px.min(1 << 12) as i32;
    let ring_kind = b.kind == crate::scene::BlockKind::Ring;
    let any = b.ring_argb != 0
        || (ring_kind && (b.shadow_argb != 0 || b.halo_argb != 0 || b.outer_argb != 0))
        || b.fill_argb != 0
        || b.top_argb != 0;
    if clip.is_empty() || !any || w == 0 {
        return;
    }
    let solid = solid_rect;
    if b.kind == crate::scene::BlockKind::Rule {
        let line = Rect::new(Px(rect.x), Px(rect.y + rect.h - w), Px(rect.w), Px(w));
        solid(k, t, line.intersect(&clip), b.ring_argb);
        return;
    }
    if b.kind == crate::scene::BlockKind::Bar {
        solid(k, t, clip, b.ring_argb);
        return;
    }
    if b.kind == crate::scene::BlockKind::Inner {
        draw_inner(k, t, b, clip);
        return;
    }
    // the gap: the bands above and below the ring in the colour beneath
    let gap = (b.gap_px.min(1 << 12) as i32).min(rect.h);
    let (gap_top, gap_bottom) = (
        if b.open_top { 0 } else { gap },
        if b.open_bottom { 0 } else { gap },
    );
    if gap_top > 0 {
        let band = Rect::new(Px(rect.x), Px(rect.y), Px(rect.w), Px(gap_top));
        solid(k, t, band.intersect(&clip), b.beneath_argb);
    }
    if gap_bottom > 0 {
        let band = Rect::new(
            Px(rect.x),
            Px(rect.y + rect.h - gap_bottom),
            Px(rect.w),
            Px(gap_bottom),
        );
        solid(k, t, band.intersect(&clip), b.beneath_argb);
    }
    let rect = Rect::new(
        Px(rect.x),
        Px(rect.y + gap_top),
        Px(rect.w),
        Px((rect.h - gap_top - gap_bottom).max(0)),
    );
    let wu = w as u32;
    let r0 = b.radius_px.max(wu);
    let (top, bottom) = (
        if b.open_top { r0 as i32 + w } else { 0 },
        if b.open_bottom { r0 as i32 + w } else { 0 },
    );
    let ext = Rect::new(
        Px(rect.x),
        Px(rect.y - top),
        Px(rect.w),
        Px(rect.h + top + bottom),
    );
    if ext.w < 2 * w || ext.h < 2 * w {
        return;
    }
    let r = clamp_radius(ext.w as usize, ext.h as usize, r0).max(wu);
    let ri = r as i32;
    // the corners: the colour beneath, outside the rounded path only
    let outside = outside_coverage(r);
    let (n, ru) = (2 * r as usize, r as usize);
    let squares = [
        Rect::new(Px(ext.x), Px(ext.y), Px(ri), Px(ri)),
        Rect::new(Px(ext.x + ext.w - ri), Px(ext.y), Px(ri), Px(ri)),
        Rect::new(Px(ext.x), Px(ext.y + ext.h - ri), Px(ri), Px(ri)),
        Rect::new(
            Px(ext.x + ext.w - ri),
            Px(ext.y + ext.h - ri),
            Px(ri),
            Px(ri),
        ),
    ];
    for (i, sq) in squares.iter().enumerate() {
        let q = sq.intersect(&clip);
        if q.is_empty() {
            continue;
        }
        let mask = quadrant(&outside, n, ((i % 2) * ru, (i / 2) * ru), *sq, q);
        k.solid_over(
            &mut t.at(q),
            b.beneath_argb,
            &mask,
            q.w as usize,
            q.h as usize,
        );
    }
    // the shadow, outside the rounded edge only, then its line just outside the edge
    if b.shadow_argb != 0 && !outer.is_empty() {
        block_shadow(k, t, b, ext, r, outer, shadows);
    }
    if b.halo_argb != 0 && !outer.is_empty() {
        let halo = CardRing::around(ext, r, wu, b.halo_argb);
        let mut dst = t.at(outer);
        halo.draw(k, &mut dst, outer);
    }
    // the outer ring, the same place
    if b.outer_argb != 0 && !outer.is_empty() {
        let ring = CardRing::around(ext, r, wu, b.outer_argb);
        let mut dst = t.at(outer);
        ring.draw(k, &mut dst, outer);
    }
    if b.ring_argb == 0 {
        return;
    }
    // the ring: a card's ring around the rectangle w px in, so its outer edge is the rectangle's, radius r
    let inner = Rect::new(
        Px(ext.x + w),
        Px(ext.y + w),
        Px(ext.w - 2 * w),
        Px(ext.h - 2 * w),
    );
    let ring = CardRing::around(inner, r - wu, wu, b.ring_argb);
    let mut dst = t.at(clip);
    ring.draw(k, &mut dst, clip);
}

/// Row block B within CLIP (the layer's, root px): on its rows, the colour beneath before its rectangle's left and
/// past its right, and in its corners outside the rounded path; none at an open side.  The rows inside are the host's,
/// which draws their default background in the block's fill.
fn draw_row(k: &Kernels, t: &mut TargetView, b: &crate::scene::Block, clip: Rect) {
    let rect = b.rect;
    let band = clip.intersect(&Rect::new(Px(clip.x), Px(rect.y), Px(clip.w), Px(rect.h)));
    if band.is_empty() {
        return;
    }
    let right = rect.x + rect.w;
    let before = Rect::new(Px(band.x), Px(band.y), Px(rect.x - band.x), Px(band.h));
    let past = Rect::new(
        Px(right),
        Px(band.y),
        Px(band.x + band.w - right),
        Px(band.h),
    );
    solid_rect(k, t, before.intersect(&band), b.beneath_argb);
    solid_rect(k, t, past.intersect(&band), b.beneath_argb);
    if b.radius_px == 0 {
        return;
    }
    // an open side lies past the rectangle (by the radius): its corners fall outside it
    let (top, bottom) = (
        if b.open_top { b.radius_px as i32 } else { 0 },
        if b.open_bottom { b.radius_px as i32 } else { 0 },
    );
    let ext = Rect::new(
        Px(rect.x),
        Px(rect.y - top),
        Px(rect.w),
        Px(rect.h + top + bottom),
    );
    if ext.w <= 0 || ext.h <= 0 {
        return;
    }
    let r = clamp_radius(ext.w as usize, ext.h as usize, b.radius_px);
    if r == 0 {
        return;
    }
    let clip = clip.intersect(&rect);
    let ri = r as i32;
    let outside = outside_coverage(r);
    let (n, ru) = (2 * r as usize, r as usize);
    let squares = [
        Rect::new(Px(ext.x), Px(ext.y), Px(ri), Px(ri)),
        Rect::new(Px(ext.x + ext.w - ri), Px(ext.y), Px(ri), Px(ri)),
        Rect::new(Px(ext.x), Px(ext.y + ext.h - ri), Px(ri), Px(ri)),
        Rect::new(
            Px(ext.x + ext.w - ri),
            Px(ext.y + ext.h - ri),
            Px(ri),
            Px(ri),
        ),
    ];
    for (i, sq) in squares.iter().enumerate() {
        let q = sq.intersect(&clip);
        if q.is_empty() {
            continue;
        }
        let mask = quadrant(&outside, n, ((i % 2) * ru, (i / 2) * ru), *sq, q);
        k.solid_over(
            &mut t.at(q),
            b.beneath_argb,
            &mask,
            q.w as usize,
            q.h as usize,
        );
    }
}

/// Block B's shadow within CLIP: the blurred rounded rectangle CARD (radius R) moved down by its offset, outside CARD's
/// rounded edge only (in CARD's corner squares, through the coverage outside the rounded path).
fn block_shadow(
    k: &Kernels,
    t: &mut TargetView,
    b: &crate::scene::Block,
    card: Rect,
    r: u32,
    clip: Rect,
    shadows: &mut ShadowCache,
) {
    let size = (card.w as u32, card.h as u32);
    let spec = ShadowSpec {
        radius: r as f32,
        blur: b.shadow_blur_px.min(1 << 12) as f32,
        spread: 0.0,
        colour: b.shadow_argb,
        scale: t.scale,
    };
    let tiles = shadows.get(size.0, size.1, &spec);
    let (iw, ih) = tiles.image_size(size.0, size.1);
    let image = Rect::new(
        Px(card.x - tiles.pad()),
        Px(card.y - tiles.pad() + b.shadow_y_px.clamp(-(1 << 12), 1 << 12)),
        Px(iw as i32),
        Px(ih as i32),
    );
    let q = image.intersect(&clip);
    if q.is_empty() {
        return;
    }
    let outside = outside_coverage(r);
    let (n, ri) = (2 * r as usize, r as i32);
    // a corner square's place in the 2r x 2r mask along one axis, or None in the straight part
    let local = |v: i32, at: i32, len: i32| {
        if v < at + ri {
            Some((v - at) as usize)
        } else if v >= at + len - ri {
            Some((ri + v - (at + len - ri)) as usize)
        } else {
            None
        }
    };
    let mut cov = vec![0u8; q.w as usize];
    for y in q.y..q.y + q.h {
        tiles.coverage_row(
            size.0,
            size.1,
            (y - image.y) as u32,
            (q.x - image.x) as u32,
            &mut cov,
        );
        if y >= card.y && y < card.y + card.h {
            let ly = local(y, card.y, card.h);
            for (x, c) in (q.x..).zip(cov.iter_mut()) {
                if x < card.x || x >= card.x + card.w {
                    continue;
                }
                *c = match (local(x, card.x, card.w), ly) {
                    (Some(lx), Some(ly)) => {
                        ((*c as u32 * outside[ly * n + lx] as u32 + 127) / 255) as u8
                    }
                    _ => 0,
                };
            }
        }
        let mask = Mask {
            data: &cov,
            stride: q.w as usize,
        };
        k.solid_over(
            &mut t.at(Rect::new(Px(q.x), Px(y), Px(q.w), Px(1))),
            tiles.colour(),
            &mask,
            q.w as usize,
            1,
        );
    }
}

/// Edge E within CLIP (root px, inside the target and the window), anti-aliased in its colour.
fn draw_edge(k: &Kernels, t: &mut TargetView, e: &crate::edge::Edge, clip: Rect) {
    let q = crate::edge::bounds(e).intersect(&clip);
    if q.is_empty() || e.argb == 0 {
        return;
    }
    let cov = crate::edge::coverage(e, q);
    let mask = Mask {
        data: &cov,
        stride: q.w as usize,
    };
    k.solid_over(&mut t.at(q), e.argb, &mask, q.w as usize, q.h as usize);
}

/// A window card, ready to draw within any rectangle.
struct CardPlan {
    rect: Rect,
    /// The corner radius (clamped) and the four corner squares.
    corners: Option<(u32, [Rect; 4])>,
    /// The chrome's shadow, in the gap and in the corners outside the rounded rectangle.
    shadow: Option<Shadow>,
    ring: Option<CardRing>,
    /// A group's dividers (inside the rectangle) and their colour.
    fill: Vec<Rect>,
    fill_argb: u32,
}

impl CardPlan {
    fn new(
        p: &Placed,
        card: &crate::scene::Card,
        scale: f64,
        shadows: &mut ShadowCache,
    ) -> CardPlan {
        let rect = p.rect;
        let c = p.chrome.unwrap_or_default();
        // the radius the corners have, clamped to half the shorter side: the shadow and the ring take it too
        let corners = crate::scene::card_corners(p);
        let r = corners.map_or(0, |(r, _)| r);
        let shadow = (c.has_shadow() && !rect.is_empty()).then(|| {
            let size = (rect.w as u32, rect.h as u32);
            let spec = ShadowSpec {
                radius: r as f32,
                blur: c.blur_px,
                spread: c.spread_px,
                colour: with_opacity(c.shadow_argb, c.shadow_opacity),
                scale,
            };
            let tiles = shadows.get(size.0, size.1, &spec);
            let (iw, ih) = tiles.image_size(size.0, size.1);
            let image = Rect::new(
                Px(rect.x - tiles.pad() + c.offset_x.round() as i32),
                Px(rect.y - tiles.pad() + c.offset_y.round() as i32),
                Px(iw as i32),
                Px(ih as i32),
            );
            Shadow { tiles, size, image }
        });
        let w = card.ring().min(1 << 12);
        let ring =
            (w > 0 && !rect.is_empty()).then(|| CardRing::around(rect, r, w, card.ring_argb));
        CardPlan {
            rect,
            corners,
            shadow,
            ring,
            fill: card
                .fill
                .iter()
                .map(|f| f.intersect(&rect))
                .filter(|f| !f.is_empty())
                .collect(),
            fill_argb: card.fill_argb,
        }
    }

    /// The shadow within Q into DST, whose first pixel is root px Q's top-left.
    fn shadow(&self, k: &Kernels, dst: &mut PixelsMut, q: Rect) {
        let Some(s) = &self.shadow else {
            return;
        };
        let p = s.image.intersect(&q);
        if p.is_empty() {
            return;
        }
        let at = (p.y - q.y) as usize * dst.stride + (p.x - q.x) as usize;
        let stride = dst.stride;
        let mut d = PixelsMut {
            data: &mut dst.data[at..],
            stride,
        };
        let from = ((p.x - s.image.x) as u32, (p.y - s.image.y) as u32);
        s.tiles
            .composite(k, &mut d, s.size, from, (p.w as usize, p.h as usize));
    }

    /// The shadow and the ring within Q into DST, Q's pixels row by row, but not inside the window: in the gap, where
    /// they draw.
    fn chrome_outside(&self, k: &Kernels, dst: &mut [u32], q: Rect) {
        for part in subtract(q, self.rect) {
            let at = (part.y - q.y) as usize * q.w as usize + (part.x - q.x) as usize;
            let mut d = PixelsMut {
                data: &mut dst[at..],
                stride: q.w as usize,
            };
            self.shadow(k, &mut d, part);
            if let Some(ring) = &self.ring {
                ring.draw(k, &mut d, part);
            }
        }
    }

    /// Draw the card within CLIP (inside the target and the frame).  A corner shows the gap as it is beside it: the
    /// colour beneath, then the chrome of the frame's other cards BELOW it in paint order, its own, and theirs ABOVE
    /// it (each card keeps its chrome out of the others' windows, so none of it lies in the corner's square itself).
    fn draw(
        &self,
        k: &Kernels,
        t: &mut TargetView,
        card: &crate::scene::Card,
        clip: Rect,
        (below, above): (&[CardPlan], &[CardPlan]),
    ) {
        if clip.is_empty() {
            return;
        }
        // in the gap: the shadow, then the ring, OVER the frame, never inside another window
        if self.shadow.is_some() || self.ring.is_some() {
            let mut parts: Vec<Rect> = subtract(clip, self.rect).collect();
            for keep in card.keep_out.iter() {
                parts = parts.iter().flat_map(|a| subtract(*a, *keep)).collect();
            }
            for q in parts {
                let mut dst = t.at(q);
                self.shadow(k, &mut dst, q);
                if let Some(ring) = &self.ring {
                    ring.draw(k, &mut dst, q);
                }
                card_drew(q);
            }
        }
        // a group's dividers: its fill over the frame, before the corners (a short window's corner may reach one)
        for f in &self.fill {
            let q = f.intersect(&clip);
            if q.is_empty() {
                continue;
            }
            let full = vec![255u8; q.w as usize];
            let mask = Mask {
                data: &full,
                stride: 0,
            };
            k.solid_over(
                &mut t.at(q),
                self.fill_argb,
                &mask,
                q.w as usize,
                q.h as usize,
            );
            card_drew(q);
        }
        // the corners: what lies beneath the window (the gap with its shadow and ring), through what the disc leaves
        // of each pixel, so a pixel is gap·(1 − c) + window·c
        let Some((r, squares)) = self.corners else {
            return;
        };
        let outside = outside_coverage(r);
        let (n, ru) = (2 * r as usize, r as usize);
        let rich =
            self.shadow.is_some() || self.ring.is_some() || !below.is_empty() || !above.is_empty();
        for (i, sq) in squares.iter().enumerate() {
            let q = sq.intersect(&clip);
            if q.is_empty() {
                continue;
            }
            let mask = quadrant(&outside, n, ((i % 2) * ru, (i / 2) * ru), *sq, q);
            let (w, h) = (q.w as usize, q.h as usize);
            if rich {
                let mut px = vec![card.beneath_argb; w * h];
                for o in below {
                    o.chrome_outside(k, &mut px, q);
                }
                let mut gap = PixelsMut {
                    data: &mut px,
                    stride: w,
                };
                self.shadow(k, &mut gap, q);
                if let Some(ring) = &self.ring {
                    ring.draw(k, &mut gap, q);
                }
                for o in above {
                    o.chrome_outside(k, &mut px, q);
                }
                let gap = Pixels {
                    data: &px,
                    stride: w,
                };
                k.mask_over(&mut t.at(q), &gap, &mask, w, h, 255);
            } else {
                k.solid_over(&mut t.at(q), card.beneath_argb, &mask, w, h);
            }
            card_drew(q);
        }
    }
}

/// Window card `id` of `scene` (one root's committed scene) drawn alone, for a shell that shows each card on a layer
/// of its own over the frame's pixels: what the compositor draws over them (the shadow and ring in the gap, a group's
/// fill, the corners showing the gap through what the disc leaves), on a transparent image instead, so the image put
/// over the frame is the composed card.  Returns the card's bounds (root px) and its premultiplied ARGB pixels, row by
/// row; `None` when `id` is no window card or its bounds are empty.
pub fn card_overlay(scene: &[Placed], id: u64, scale: f64) -> Option<(Rect, Vec<u32>)> {
    let p = scene.iter().find(|q| q.id == id)?;
    let card = p.card.as_ref().filter(|_| p.kind == Kind::Window)?;
    let b = p.bounds;
    if b.is_empty() {
        return None;
    }
    let mut data = vec![0u32; b.w as usize * b.h as usize];
    let mut t = TargetView {
        data: &mut data,
        stride: b.w as usize,
        rect: b,
        scale,
    };
    let mut shadows = ShadowCache::new();
    let plan = CardPlan::new(p, card, scale, &mut shadows);
    let (below, above) = neighbours(scene, p, &[b], scale, &mut shadows);
    plan.draw(crate::kernels::kernels(), &mut t, card, b, (&below, &above));
    Some((b, data))
}

/// A window's blocks drawn alone over `clip` (its text area, root px), for a shell that shows them on a layer of its
/// own over the frame's pixels: on a transparent image, what compose draws over the rows (a ring and its corners in the
/// colour beneath, or a rule), so the image put over the frame is the composed blocks.  Its premultiplied ARGB pixels,
/// row by row; empty for an empty `clip`.
pub fn block_overlay(clip: Rect, blocks: &[crate::scene::Block], scale: f64) -> Vec<u32> {
    if clip.is_empty() {
        return Vec::new();
    }
    let mut data = vec![0u32; clip.w as usize * clip.h as usize];
    let mut t = TargetView {
        data: &mut data,
        stride: clip.w as usize,
        rect: clip,
        scale,
    };
    let mut shadows = ShadowCache::new();
    for b in blocks {
        draw_block(crate::kernels::kernels(), &mut t, b, clip, &mut shadows);
    }
    data
}

/// A window's edges drawn alone over `clip` (its text area, root px), for a shell that shows them on a layer of its
/// own over the frame's pixels: on a transparent image, what compose draws for them over the rows, so the image put
/// over the frame is the composed edges.  Its premultiplied ARGB pixels, row by row; empty for an empty `clip`.
pub fn edge_overlay(clip: Rect, edges: &[crate::edge::Edge], scale: f64) -> Vec<u32> {
    if clip.is_empty() {
        return Vec::new();
    }
    let mut data = vec![0u32; clip.w as usize * clip.h as usize];
    let mut t = TargetView {
        data: &mut data,
        stride: clip.w as usize,
        rect: clip,
        scale,
    };
    for e in edges {
        draw_edge(crate::kernels::kernels(), &mut t, e, clip);
    }
    data
}

/// A root's composes since its last frame-time record.
#[derive(Debug, Default, Clone, Copy)]
struct Tally {
    ns: u64,
    layers: u32,
}

/// What composing keeps between calls: the shadow tiles, and each root's composes since its last frame-time record.
/// The thread that composes owns it; the C ABI has one for the process.
#[derive(Default)]
pub struct Composer {
    shadows: Option<ShadowCache>,
    tallies: BTreeMap<u64, Tally>,
    /// A gate at the start of each compose, so tests can hold a compose in progress until they release it (at most 5 s).
    #[cfg(test)]
    gate: Option<std::sync::mpsc::Receiver<()>>,
}

impl Composer {
    pub const fn new() -> Composer {
        Composer {
            shadows: None,
            tallies: BTreeMap::new(),
            #[cfg(test)]
            gate: None,
        }
    }

    /// Fill ROOT's entry from its composes since its last record, which are then forgotten: compose times when the
    /// entry has none (the summed time, ending at the draw's end), the layers drawn when it has none.
    pub fn fill_stats(&mut self, root: u64, e: &mut StatsEntry) {
        let Some(t) = self.tallies.remove(&root) else {
            return;
        };
        if e.t_compose_start_ns == 0 && e.t_compose_end_ns == 0 && t.ns > 0 {
            let end = if e.t_draw_end_ns > t.ns {
                e.t_draw_end_ns
            } else {
                t.ns + 1
            };
            e.t_compose_start_ns = end - t.ns;
            e.t_compose_end_ns = end;
        }
        if e.layers == 0 {
            e.layers = t.layers;
        }
    }

    /// Forget ROOT's composes (the root is gone).
    pub fn forget(&mut self, root: u64) {
        self.tallies.remove(&root);
    }
}

impl std::fmt::Debug for Composer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Composer")
            .field("shadows", &self.shadows.as_ref().map(ShadowCache::len))
            .field("tallies", &self.tallies)
            .finish()
    }
}

// A composer moves to the thread that composes.
const _: fn() = || {
    fn sendable<T: Send>() {}
    sendable::<Composer>();
};

/// Compose snapshot C into T within CLIPS (root px), from SOURCES, with K's shadow tiles; the number of layers drawn.
/// That number and the time taken go to K's tally for C's root.  `GLITNIR_E_STATE`, with nothing drawn, when a
/// source's scale is not the target's.  It takes no lock, so any thread may compose a snapshot while the host goes on
/// changing the scene.
pub fn compose_committed(
    c: &Committed,
    k: &mut Composer,
    t: &mut TargetView,
    clips: &[Rect],
    sources: &[SourceView],
) -> Result<u32, i32> {
    compose_committed_with(c, k, t, clips, sources, &Extras::NONE)
}

/// [`compose_committed`] with X drawn too.
pub fn compose_committed_with(
    c: &Committed,
    k: &mut Composer,
    t: &mut TargetView,
    clips: &[Rect],
    sources: &[SourceView],
    x: &Extras,
) -> Result<u32, i32> {
    let start = Instant::now();
    #[cfg(test)]
    if let Some(g) = &k.gate {
        let _gate_timed_out_or_opened = g.recv_timeout(std::time::Duration::from_secs(5));
    }
    let shadows = k.shadows.get_or_insert_with(ShadowCache::new);
    let layers = compose_layers(
        crate::kernels::kernels(),
        &c.layers,
        &c.labels,
        t,
        clips,
        sources,
        shadows,
        &c.sprites,
        x,
    )?;
    let tally = k.tallies.entry(c.root).or_default();
    let ns = u64::try_from(start.elapsed().as_nanos()).unwrap_or(u64::MAX);
    tally.ns = tally.ns.saturating_add(ns);
    tally.layers = tally.layers.saturating_add(layers);
    Ok(layers)
}

/// The C ABI's composer: the host composes on its main thread.
static PROCESS: Mutex<Composer> = Mutex::new(Composer::new());

fn process() -> MutexGuard<'static, Composer> {
    saman::lock(&PROCESS)
}

/// Compose ROOT's committed scene (`glitnir_compose`) with the C ABI's composer.  `GLITNIR_E_STATE` when ROOT has no
/// scene.
pub fn compose_root(
    root: u64,
    t: &mut TargetView,
    clips: &[Rect],
    sources: &[SourceView],
) -> Result<(), i32> {
    compose_root_with(root, t, clips, sources, &Extras::NONE)
}

/// [`compose_root`] with X drawn too.
pub fn compose_root_with(
    root: u64,
    t: &mut TargetView,
    clips: &[Rect],
    sources: &[SourceView],
    x: &Extras,
) -> Result<(), i32> {
    let c = crate::scene::committed(root).ok_or(GLITNIR_E_STATE)?;
    compose_committed_with(&c, &mut process(), t, clips, sources, x).map(|_| ())
}

/// [`Composer::fill_stats`] from the C ABI's composer (`glitnir_stats_record`).
pub fn fill_stats(root: u64, e: &mut StatsEntry) {
    process().fill_stats(root, e);
}

/// Forget ROOT's composes in the C ABI's composer (the root is gone).
pub fn forget(root: u64) {
    process().forget(root);
}

#[cfg(test)]
mod tests;
