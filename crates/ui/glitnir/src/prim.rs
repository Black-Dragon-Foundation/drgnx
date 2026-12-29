//! Chrome primitives (design §6.3; Task 15's approved case): the only things chrome is made of.
//!
//! Quads with a radius, a two-stop gradient quad (the tab strip's fade), rings, shadows, sprites (icon masks from the
//! A8 atlas, tinted), text runs, filled paths (a canvas's shapes, [`crate::path`]) and clips (a clip narrows what the
//! prims up to its end may draw: a stack, not a buffer). Every primitive carries a stable id per chrome element part, so a commit diffs by
//! id and a GPU presenter resubmits. There is no primitive that carries pixels: the one host raster is the glyph masks
//! in the atlases; icon masks are Glitnir's own raster ([`crate::icon`]). Colours are premultiplied ARGB, Cairo's order.
//!
//! [`compose`] draws a list in order, source-over, into a premultiplied ARGB buffer (the CPU presenter); each primitive
//! is clipped to the strip or band it belongs to, so nothing draws outside it. The shapes have their own file (`shape`).
//! Naglfar draws the same list.

use crate::atlas::{AtlasSlot, Atlases, GlyphId, PAGE};
use crate::geom::Rect;
use crate::masks::{Held, Place, Texels};
use crate::path::Path;
use crate::shape;
use crate::text::TextRun;
use kvardi::Px;
use std::borrow::Cow;
use std::sync::Arc;

/// A gradient's direction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Axis {
    /// Left to right.
    H,
    /// Top to bottom.
    V,
}

/// One chrome primitive. Rects are device px of the target; radii and widths device px.
#[derive(Clone, Debug, PartialEq)]
pub enum Prim {
    Quad {
        id: u64,
        rect: Rect,
        radius: f32,
        fill: u32,
    },
    /// Two stops at positions 0..1 along `axis`, interpolated premultiplied.
    GradQuad {
        id: u64,
        rect: Rect,
        radius: f32,
        axis: Axis,
        stops: [(f32, u32); 2],
    },
    /// A ring `width` px wide just inside `rect`'s rounded edge.
    Ring {
        id: u64,
        rect: Rect,
        radius: f32,
        width: u32,
        argb: u32,
    },
    /// A soft shadow of the rounded `rect`, grown by `spread`, blurred by `blur` (CSS: σ = blur / 2), offset.
    Shadow {
        id: u64,
        rect: Rect,
        radius: f32,
        blur: f32,
        offset: (f32, f32),
        spread: f32,
        argb: u32,
    },
    /// An icon mask (A8 atlas, `key.font` = [`crate::atlas::ICON_FONT`]) with its top-left at `at`, tinted.
    Sprite {
        id: u64,
        at: (i32, i32),
        key: GlyphId,
        tint: u32,
    },
    Text {
        id: u64,
        run: TextRun,
    },
    /// A filled path (a canvas's shape): each pixel covered by its share inside the outline.
    Path {
        id: u64,
        path: Arc<Path>,
        fill: u32,
    },
    /// The prims after it, up to its [`Prim::Unclip`], draw only inside `rect` (and inside every clip still open).
    Clip {
        id: u64,
        rect: Rect,
    },
    /// The end of the last open [`Prim::Clip`].
    Unclip {
        id: u64,
    },
}

/// The kinds a scene may hold: nothing else exists (§6.3 rule 1).
pub const KINDS: [&str; 9] = [
    "quad",
    "grad-quad",
    "ring",
    "shadow",
    "sprite",
    "text",
    "path",
    "clip",
    "unclip",
];

impl Prim {
    pub fn id(&self) -> u64 {
        match self {
            Prim::Quad { id, .. }
            | Prim::GradQuad { id, .. }
            | Prim::Ring { id, .. }
            | Prim::Shadow { id, .. }
            | Prim::Sprite { id, .. }
            | Prim::Text { id, .. }
            | Prim::Path { id, .. }
            | Prim::Clip { id, .. }
            | Prim::Unclip { id } => *id,
        }
    }

    /// Where the primitive may draw (device px): its rect, a shadow's reach, a sprite's square, a run's clip.
    pub fn bounds(&self) -> Rect {
        match self {
            Prim::Quad { rect, .. } | Prim::GradQuad { rect, .. } | Prim::Ring { rect, .. } => {
                *rect
            }
            Prim::Shadow {
                rect,
                blur,
                offset,
                spread,
                ..
            } => {
                let reach = (3.0 * (blur / 2.0).max(0.5)).ceil() as i32 + spread.ceil() as i32;
                let r = rect.translate(Px(offset.0.round() as i32), Px(offset.1.round() as i32));
                Rect::new(
                    Px(r.x - reach),
                    Px(r.y - reach),
                    Px(r.w + 2 * reach),
                    Px(r.h + 2 * reach),
                )
            }
            Prim::Sprite { at, key, .. } => Rect::new(
                Px(at.0),
                Px(at.1),
                Px(key.size_px as i32),
                Px(key.size_px as i32),
            ),
            Prim::Text { run, .. } => run.clip,
            Prim::Path { path, .. } => crate::path::bounds(path),
            // a clip draws nothing of its own
            Prim::Clip { .. } | Prim::Unclip { .. } => Rect::default(),
        }
    }

    /// The parts of the primitive (device px) in which it is not the same from one row to the next. A part with no height is
    /// an edge between two rows. When the pixels below the primitive move up or down and it does not, only these parts are
    /// not right any more, at the old place and at the new one.
    pub fn uneven(&self) -> Vec<Rect> {
        match self {
            Prim::Quad { rect, radius, .. }
            | Prim::GradQuad {
                rect,
                radius,
                axis: Axis::H,
                ..
            } => ends(*rect, shape::corner(*rect, *radius), 0),
            Prim::Ring {
                rect,
                radius,
                width,
                ..
            } => match shape::ring_corner(*rect, *radius, *width) {
                Some(k) => ends(*rect, k, i32::try_from(*width).unwrap_or(i32::MAX)),
                None => vec![*rect],
            },
            Prim::Clip { .. } | Prim::Unclip { .. } => Vec::new(),
            Prim::GradQuad { .. }
            | Prim::Shadow { .. }
            | Prim::Sprite { .. }
            | Prim::Text { .. }
            | Prim::Path { .. } => vec![self.bounds()],
        }
    }

    /// What an opaque quad covers whole (device px): its rectangle without the squares at its corners. Nothing that is
    /// drawn before it shows there. Any other primitive covers nothing.
    pub fn covers(&self) -> Vec<Rect> {
        match self {
            Prim::Quad {
                rect, radius, fill, ..
            } if fill >> 24 == 0xff => {
                let k = shape::corner(*rect, *radius);
                if k == 0 {
                    return vec![*rect];
                }
                let Rect { x, y, w, h } = *rect;
                [
                    Rect::new(Px(x), Px(y + k), Px(w), Px(h - 2 * k)),
                    Rect::new(Px(x + k), Px(y), Px(w - 2 * k), Px(h)),
                ]
                .into_iter()
                .filter(|r| !r.is_empty())
                .collect()
            }
            _ => Vec::new(),
        }
    }

    /// The primitive moved by (DX, DY) device px (a floating layer's items in its own coordinates).
    pub fn translated(&self, dx: i32, dy: i32) -> Prim {
        let mv = |r: &Rect| r.translate(Px(dx), Px(dy));
        let mut p = self.clone();
        match &mut p {
            Prim::Quad { rect, .. }
            | Prim::GradQuad { rect, .. }
            | Prim::Ring { rect, .. }
            | Prim::Shadow { rect, .. }
            | Prim::Clip { rect, .. } => *rect = mv(rect),
            Prim::Sprite { at, .. } => *at = (at.0 + dx, at.1 + dy),
            Prim::Text { run, .. } => {
                run.x += dx;
                run.baseline += dy;
                run.clip = mv(&run.clip);
            }
            Prim::Path { path, .. } => *path = Arc::new(path.translated(dx as f32, dy as f32)),
            Prim::Unclip { .. } => {}
        }
        p
    }

    pub fn kind(&self) -> &'static str {
        match self {
            Prim::Quad { .. } => KINDS[0],
            Prim::GradQuad { .. } => KINDS[1],
            Prim::Ring { .. } => KINDS[2],
            Prim::Shadow { .. } => KINDS[3],
            Prim::Sprite { .. } => KINDS[4],
            Prim::Text { .. } => KINDS[5],
            Prim::Path { .. } => KINDS[6],
            Prim::Clip { .. } => KINDS[7],
            Prim::Unclip { .. } => KINDS[8],
        }
    }
}

/// The uneven parts of a shape in R whose corners are K x K squares: those, and the DEEP rows at its top and its bottom.
fn ends(r: Rect, k: i32, deep: i32) -> Vec<Rect> {
    if 2 * i64::from(k.max(deep)) >= i64::from(r.w.min(r.h)) {
        return vec![r];
    }
    let Rect { x, y, w, h } = r;
    let mut out = vec![
        Rect::new(Px(x), Px(y), Px(w), Px(deep)),
        Rect::new(Px(x), Px(y + h - deep), Px(w), Px(deep)),
    ];
    if k > deep {
        for (x, y) in [
            (x, y),
            (x + w - k, y),
            (x, y + h - k),
            (x + w - k, y + h - k),
        ] {
            out.push(Rect::new(Px(x), Px(y), Px(k), Px(k)));
        }
    }
    out
}

/// A target: premultiplied ARGB rows of `stride` words, its top-left at `origin` in the prims' coordinates.
pub struct Target<'a> {
    pub px: &'a mut [u32],
    pub w: i32,
    pub h: i32,
    pub stride: usize,
    pub origin: (i32, i32),
}

impl Target<'_> {
    /// The target cut below the rows ENDS (counted from its first one, each larger than the one before it; the last one is
    /// its height): bands from edge to edge, the first one at the top. Each band has its rows as a slice of its own, so two
    /// bands can never share one, whichever threads have them.
    pub(crate) fn bands(&mut self, ends: &[i32]) -> Vec<Target<'_>> {
        let (w, stride, origin) = (self.w, self.stride, self.origin);
        let mut rest = &mut *self.px;
        let mut top = 0;
        let mut out = Vec::with_capacity(ends.len());
        for &end in ends {
            let h = end - top;
            // the last row of a target may end before its stride does
            let words = (h as usize * stride).min(rest.len());
            let (px, below) = std::mem::take(&mut rest).split_at_mut(words);
            rest = below;
            out.push(Target {
                px,
                w,
                h,
                stride,
                origin: (origin.0, origin.1 + top),
            });
            top = end;
        }
        out
    }

    /// Where the target is, in the prims' coordinates.
    pub(crate) fn area(&self) -> Rect {
        Rect::new(Px(self.origin.0), Px(self.origin.1), Px(self.w), Px(self.h))
    }
}

/// What a compose cost: counts, never times, so that a test can hold them on any machine. What a picture has to do is the
/// same for each number of bands; what the cuts between them add is in `again` (and in a few more colours in `shape_px`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Work {
    /// Pixels of the damage that were composed.
    pub composed_px: u64,
    /// Colours worked out for a shape (a coverage, a shadow's strength, a gradient's stop); a pixel that a row fill
    /// covers is none.
    pub shape_px: u64,
    /// Primitives that were drawn, each once per damaged rectangle.
    pub items: u64,
    /// Masks asked for: glyphs and icons.
    pub glyphs: u64,
    /// Glyphs that were left out, because their mask is not in the atlas (its page was cleared since the text was laid
    /// out). A glyph that has no mask is none.
    pub missing: u64,
    /// Bytes of the picture copied on its way to the screen.
    pub copied_bytes: u64,
    pub moved_px: u64,
    /// Pixels in the areas of the primitives that were drawn, and of the fill below them: more than `composed_px` by what
    /// lies over something else.
    pub laid_px: u64,
    /// The bands that the picture was painted in ([`crate::paint::paint`]).
    pub bands: u64,
    /// The most threads that could take a band.
    pub threads: u64,
    /// Primitives that a band drew the rest of: the cut above the band went through them.
    pub again: u64,
    /// Masks of text that were looked up for the picture, because the places that the layout found are not good any more.
    pub looked_up: u64,
}

impl std::ops::AddAssign for Work {
    fn add_assign(&mut self, o: Work) {
        self.composed_px += o.composed_px;
        self.shape_px += o.shape_px;
        self.items += o.items;
        self.glyphs += o.glyphs;
        self.missing += o.missing;
        self.copied_bytes += o.copied_bytes;
        self.moved_px += o.moved_px;
        self.laid_px += o.laid_px;
        self.bands += o.bands;
        self.threads = self.threads.max(o.threads);
        self.again += o.again;
        self.looked_up += o.looked_up;
    }
}

/// Source-over of premultiplied SRC scaled by COV (0..=255) onto DST.
#[inline]
pub fn over(dst: u32, src: u32, cov: u32) -> u32 {
    if cov == 0 {
        return dst;
    }
    let s = |c: u32| ((src >> c) & 0xff) * cov / 255;
    let (sa, sr, sg, sb) = (s(24), s(16), s(8), s(0));
    let inv = 255 - sa;
    let d = |c: u32, sv: u32| (sv + ((dst >> c) & 0xff) * inv / 255).min(255);
    (d(24, sa) << 24) | (d(16, sr) << 16) | (d(8, sg) << 8) | d(0, sb)
}

/// Source-over of premultiplied SRC onto DST with a coverage per channel (an LCD texel, `0x00RRGGBB`): each colour
/// channel is covered by its own subpixel, the alpha by their mean.
#[inline]
pub fn over_lcd(dst: u32, src: u32, cov: u32) -> u32 {
    if cov == 0 {
        return dst;
    }
    let sa = (src >> 24) & 0xff;
    let ch = |c: u32| {
        let k = (cov >> c) & 0xff;
        let s = ((src >> c) & 0xff) * k / 255;
        let inv = 255 - sa * k / 255;
        (s + ((dst >> c) & 0xff) * inv / 255).min(255)
    };
    let k = (((cov >> 16) & 0xff) + ((cov >> 8) & 0xff) + (cov & 0xff)) / 3;
    let a = sa * k / 255;
    let alpha = (a + ((dst >> 24) & 0xff) * (255 - a) / 255).min(255);
    (alpha << 24) | (ch(16) << 16) | (ch(8) << 8) | ch(0)
}

/// Compose PRIMS into T in order, every primitive clipped to CLIP (the strip's or band's rect) and to the clips open
/// around it (a [`Prim::Clip`] narrows the clip until its [`Prim::Unclip`]). A primitive that reaches no pixel of its clip
/// costs nothing. The answer is what the rest cost.
pub fn compose(prims: &[Prim], atlases: &mut Atlases, clip: Rect, t: &mut Target) -> Work {
    let mut work = Work::default();
    let mut items = touching(prims, clip.intersect(&t.area()));
    let held = Held::of(atlases, &mut [(prims, &mut items)]);
    for item in &items {
        draw(prims, item, &held, t, &mut work);
    }
    work
}

/// A primitive that touches a part: it can be drawn without the ones before it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Item {
    /// Its place in its list.
    pub(crate) at: usize,
    /// The part, cut to the clips that are open around it.
    pub(crate) clip: Rect,
    /// What it can draw in: its bounds in `clip`.
    pub(crate) area: Rect,
    /// Its masks were looked up again: which of the held places are its own ([`Held`]).
    pub(crate) found: Option<usize>,
}

/// The primitives of PRIMS that may draw in PART, in order.
pub(crate) fn touching(prims: &[Prim], part: Rect) -> Vec<Item> {
    let mut out = Vec::new();
    if part.is_empty() {
        return out;
    }
    let mut stack: Vec<Rect> = Vec::new();
    let mut clip = part;
    for (at, p) in prims.iter().enumerate() {
        match p {
            Prim::Clip { rect, .. } => {
                stack.push(clip);
                clip = clip.intersect(rect);
            }
            Prim::Unclip { .. } => clip = stack.pop().unwrap_or(part),
            _ => {
                let area = p.bounds().intersect(&clip);
                if !area.is_empty() {
                    out.push(Item {
                        at,
                        clip,
                        area,
                        found: None,
                    });
                }
            }
        }
    }
    out
}

/// Draw ITEM of PRIMS into T, as far as it is in T, with the masks HELD; WORK takes the cost.
pub(crate) fn draw(prims: &[Prim], item: &Item, held: &Held, t: &mut Target, work: &mut Work) {
    let p = &prims[item.at];
    let area = item.area.intersect(&t.area());
    work.items += 1;
    work.laid_px += area.area();
    match p {
        Prim::Quad {
            rect, radius, fill, ..
        } => shape::quad(t, area, *rect, *radius, *fill, work),
        Prim::GradQuad {
            rect,
            radius,
            axis,
            stops,
            ..
        } => shape::gradient(t, area, *rect, *radius, *axis, *stops, work),
        Prim::Ring {
            rect,
            radius,
            width,
            argb,
            ..
        } => shape::ring(t, area, *rect, *radius, *width, *argb, work),
        Prim::Shadow {
            rect,
            radius,
            blur,
            offset,
            spread,
            argb,
            ..
        } => {
            let shadow = shape::Shadow {
                rect: rect.translate(Px(offset.0.round() as i32), Px(offset.1.round() as i32)),
                radius: *radius,
                spread: *spread,
                sigma: (blur / 2.0).max(0.5),
                argb: *argb,
            };
            // a card is its shadow and then its surface: the next primitive, drawn inside the same clip
            let cover = match prims.get(item.at + 1) {
                Some(Prim::Quad {
                    rect, radius, fill, ..
                }) if fill >> 24 == 0xff => Some((*rect, *radius)),
                _ => None,
            };
            shape::shadow(t, area, &shadow, cover, work);
        }
        Prim::Sprite { at, tint, .. } => {
            let place = held.places(item, None).first();
            // it stands at its top-left corner, whatever its bearings are
            let pen = match place {
                Some(Place::At(s)) => (at.0 - s.bearing_x, at.1 + s.bearing_y),
                _ => *at,
            };
            glyph(t, area, pen, place, held, *tint, work);
        }
        Prim::Text { run, .. } => {
            let places = held.places(item, Some(&run.masks));
            let glyphs = run.visible();
            // a run that is cut ends with its ellipsis, whose place comes after those of all its glyphs
            let cut = matches!(glyphs, Cow::Owned(_)).then(|| glyphs.len() - 1);
            for (n, g) in glyphs.iter().enumerate() {
                let place = places.get(if cut == Some(n) { run.glyphs.len() } else { n });
                let pen = (run.x + g.x, run.baseline);
                glyph(t, area, pen, place, held, run.color, work);
            }
        }
        Prim::Path { path, fill, .. } => {
            let cov = crate::path::fill_coverage(path, area);
            for (n, row) in cov.chunks_exact(area.w.max(1) as usize).enumerate() {
                let y = area.y + n as i32;
                each_px(t, (area.x, y), row, |p, c| over(p, *fill, u32::from(c)));
            }
        }
        Prim::Clip { .. } | Prim::Unclip { .. } => {}
    }
}

/// The mask at PLACE, its pen at PEN, into T inside CLIP (a part of T). COLOUR tints it; a colour glyph keeps its own.
fn glyph(
    t: &mut Target,
    clip: Rect,
    pen: (i32, i32),
    place: Option<&Place>,
    held: &Held,
    colour: u32,
    work: &mut Work,
) {
    work.glyphs += 1;
    let s = match place {
        Some(Place::At(s)) => s,
        Some(Place::Blank) => return,
        Some(Place::Missing) | None => {
            work.missing += 1;
            return;
        }
    };
    match held.page(s) {
        Some(Texels::A8(page)) => mask(t, clip, pen, s, page, |p, c| over(p, colour, u32::from(c))),
        Some(Texels::Bgra(page)) => mask(t, clip, pen, s, page, |p, c| over(p, c, 255)),
        // coverage per subpixel (an opaque layer's text only: `stafr::lcd`)
        Some(Texels::Lcd(page)) => mask(t, clip, pen, s, page, |p, c| over_lcd(p, colour, c.0)),
        None => work.missing += 1,
    }
}

/// The mask S of PAGE, its pen at PEN, into T inside CLIP: each pixel becomes what LAY makes of it and of its texel.
fn mask<T: Copy>(
    t: &mut Target,
    clip: Rect,
    pen: (i32, i32),
    s: &AtlasSlot,
    page: &[T],
    lay: impl Fn(u32, T) -> u32,
) {
    let (x, y) = (pen.0 + s.bearing_x, pen.1 - s.bearing_y);
    let r = Rect::new(Px(x), Px(y), Px(s.w as i32), Px(s.h as i32)).intersect(&clip);
    if r.is_empty() {
        return;
    }
    for row in r.y..r.y + r.h {
        let from = (s.y + (row - y) as u32) * PAGE + s.x + (r.x - x) as u32;
        let texels = &page[from as usize..from as usize + r.w as usize];
        each_px(t, (r.x, row), texels, &lay);
    }
}

/// The pixels of T from (X, Y) on, one for each of OF: each becomes what LAY makes of it and of its value.
fn each_px<T: Copy>(t: &mut Target, (x, y): (i32, i32), of: &[T], lay: impl Fn(u32, T) -> u32) {
    let at = (y - t.origin.1) as usize * t.stride + (x - t.origin.0) as usize;
    for (p, v) in t.px[at..at + of.len()].iter_mut().zip(of) {
        *p = lay(*p, *v);
    }
}
