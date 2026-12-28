//! One picture painted into its target, straight into the memory that the compositor reads (docs/develop/render-plan.md,
//! "In the editor").
//!
//! [`Parts::of`] cuts the target into what is written there, each pixel once at most: the panes that a scroll moved and what
//! the target owes come from the source ([`crate::pool`]), and the damage is painted. [`paint`] does it. There is one place
//! that decides who paints the list of damaged rectangles ([`rects`]): today the caller's thread, one after the other.
//!
//! **No hidden work.** A part gets only the items that touch it, and nothing that lies below an opaque item over all of the
//! part: not the items, and not the background. A large part that is mostly below one opaque item (a pane on its card, whose
//! corners are round) is cut in two for it.

use crate::committed::{Committed, PrimLayer};
use crate::geom::{Rect, disjoint};
use crate::layer::Move;
use crate::pool::{Canvas, Source};
use crate::prim::{Item, Prim, Target, Work, draw, touching};
use kvardi::Px;

/// What draws a damaged part of a list on the GPU: its prims into the target of that part; false when it did not.
pub type GpuDraw<'a> = dyn FnMut(&[Prim], &mut Target) -> bool + 'a;

/// A part smaller than this is not cut for an opaque item that covers only some of it.
const WORTH_A_CUT: u64 = 64 * 64;

/// What a picture writes into its target. No two rectangles overlap.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Parts {
    /// Copied from the source, from as many rows above (negative: below) as the second value says.
    pub moved: Vec<(Rect, i32)>,
    /// Copied from the source, from the same place.
    pub owed: Vec<Rect>,
    /// Painted from the scenes.
    pub painted: Vec<Rect>,
    /// What differs from the source when it is done: for the compositor, and for what the other buffers owe. All of a pane
    /// that moved is in it.
    pub changed: Vec<Rect>,
}

impl Parts {
    /// The parts of a picture with these MOVES and then this DAMAGE, for CANVAS. Moves of two bands that overlap have no
    /// order that a copy of the source could keep: such bands are painted.
    pub fn of(canvas: &Canvas<'_>, moves: &[Move], damage: &[Rect]) -> Parts {
        let all = Rect::new(Px(0), Px(0), Px(canvas.target.w), Px(canvas.target.h));
        if canvas.source.is_none() {
            return Parts {
                painted: vec![all],
                changed: vec![all],
                ..Parts::default()
            };
        }
        let mut moves: Vec<Move> = moves
            .iter()
            .map(|m| Move {
                band: m.band.intersect(&all),
                dy: m.dy,
            })
            .filter(|m| !m.band.is_empty() && m.dy.0 != 0)
            .collect();
        let bands: Vec<Rect> = moves.iter().map(|m| m.band).collect();
        let apart = |(n, b): (usize, &Rect)| bands[..n].iter().all(|o| o.intersect(b).is_empty());
        let mut damage = damage.to_vec();
        if !bands.iter().enumerate().all(apart) {
            damage.extend_from_slice(&bands);
            moves.clear();
        }
        let exposed = moves.iter().map(Move::exposed);
        let painted = disjoint(damage.iter().map(|d| d.intersect(&all)).chain(exposed));
        let moved = moves
            .iter()
            .flat_map(|m| {
                let kept = without(vec![m.kept()], &painted);
                kept.into_iter().map(|r| (r, m.dy.0))
            })
            .collect();
        let owed = match canvas.owed {
            Some(owed) => disjoint(owed.iter().map(|r| r.intersect(&all))),
            None => vec![all],
        };
        Parts {
            moved,
            owed: without(without(owed, &bands), &painted),
            changed: disjoint(bands.iter().chain(&painted).copied()),
            painted,
        }
    }
}

/// RECTS without what HOLES cover of them.
fn without(mut rects: Vec<Rect>, holes: &[Rect]) -> Vec<Rect> {
    rects.retain(|r| !r.is_empty());
    for hole in holes {
        rects = rects.iter().flat_map(|r| r.minus(hole)).collect();
    }
    rects
}

/// Write PARTS into CANVAS: the copies from its source, then SCENES (bottom first) over BG in the damaged parts. The answer
/// is what it cost, and the parts in which the mask of a glyph was missing: the next picture must paint them again.
pub fn paint(
    parts: &Parts,
    scenes: &[&Committed],
    bg: u32,
    canvas: &mut Canvas<'_>,
    gpu: Option<&mut GpuDraw<'_>>,
) -> (Work, Vec<Rect>) {
    let t = &mut canvas.target;
    let (mut moved_px, mut copied_bytes) = (0, 0);
    if let Some(source) = canvas.source {
        for (r, dy) in &parts.moved {
            copy(source, *r, *dy, t);
            moved_px += r.area();
        }
        for r in &parts.owed {
            copy(source, *r, 0, t);
            copied_bytes += r.area() * 4;
        }
    }
    let (mut work, missing) = rects(&parts.painted, scenes, bg, t, gpu);
    work.moved_px += moved_px;
    work.copied_bytes += copied_bytes;
    (work, missing)
}

/// R of T from SOURCE, DY rows above it.
fn copy(source: Source<'_>, r: Rect, dy: i32, t: &mut Target) {
    let (x, w) = (r.x as usize, r.w as usize);
    for y in r.y..r.y + r.h {
        let from = (y - dy) as usize * source.stride + x;
        let to = y as usize * t.stride + x;
        t.px[to..to + w].copy_from_slice(&source.px[from..from + w]);
    }
}

/// Paint SCENES (bottom first) over BG in RECTS, which do not overlap: what it cost, and the parts with a missing glyph.
/// GPU, when given, draws each part of a list first (its prims, and a target of that part, the pixels painted under it in
/// place); where it answers false the CPU draws the part. The GPU's parts count in the pixels composed only.
pub fn rects(
    rects: &[Rect],
    scenes: &[&Committed],
    bg: u32,
    t: &mut Target,
    mut gpu: Option<&mut GpuDraw<'_>>,
) -> (Work, Vec<Rect>) {
    let (mut work, mut missing) = (Work::default(), Vec::new());
    let mut todo = rects.to_vec();
    while let Some(part) = todo.pop() {
        let lists = lists_in(scenes, part);
        let from = match cover(&lists, part) {
            Some((r, _)) if r != part => {
                todo.push(r);
                todo.extend(part.minus(&r));
                continue;
            }
            found => found.map(|(_, at)| at),
        };
        work.composed_px += part.area();
        if from.is_none() {
            work.laid_px += part.area();
            fill(t, part, bg);
        }
        let (first, above) = from.unwrap_or_default();
        for (n, (l, items)) in lists.iter().enumerate().skip(first) {
            let items = if n == first { &items[above..] } else { items };
            let part = part.intersect(&l.rect);
            // the whole list is right for the GPU too: what it draws below the opaque item is hidden
            if let Some(g) = gpu.as_mut()
                && g(&l.prims, &mut sub(t, part))
            {
                continue;
            }
            let mut cost = Work::default();
            crate::atlas::with_shared(|a| {
                for i in items {
                    draw(&l.prims, i, a, t, &mut cost);
                }
            });
            if cost.missing > 0 {
                missing.push(part);
            }
            work += cost;
        }
    }
    (work, missing)
}

/// A list of a scene, and the items of it that touch a part.
type Touched<'a> = (&'a PrimLayer, Vec<Item>);

/// The lists of SCENES that touch PART, bottom first.
fn lists_in<'a>(scenes: &[&'a Committed], part: Rect) -> Vec<Touched<'a>> {
    scenes
        .iter()
        .flat_map(|s| &s.layers)
        .map(|l| (l, touching(&l.prims, part.intersect(&l.rect))))
        .filter(|(_, items)| !items.is_empty())
        .collect()
}

/// The uppermost opaque item over all of PART, or over half of it when the part is large: what it covers, and its place
/// (list, item). Nothing below it shows there.
fn cover(lists: &[Touched<'_>], part: Rect) -> Option<(Rect, (usize, usize))> {
    for (n, (l, items)) in lists.iter().enumerate().rev() {
        for (i, item) in items.iter().enumerate().rev() {
            for c in l.prims[item.at].covers() {
                let r = c.intersect(&item.clip).intersect(&part);
                if r == part || (part.area() >= WORTH_A_CUT && 2 * r.area() >= part.area()) {
                    return Some((r, (n, i)));
                }
            }
        }
    }
    None
}

fn fill(t: &mut Target, r: Rect, colour: u32) {
    for y in r.y..r.y + r.h {
        let at = y as usize * t.stride + r.x as usize;
        t.px[at..at + r.w as usize].fill(colour);
    }
}

/// The part R of T as a target of its own.
fn sub<'a>(t: &'a mut Target<'_>, r: Rect) -> Target<'a> {
    let start = r.y as usize * t.stride + r.x as usize;
    Target {
        px: &mut t.px[start..],
        w: r.w,
        h: r.h,
        stride: t.stride,
        origin: (r.x, r.y),
    }
}
