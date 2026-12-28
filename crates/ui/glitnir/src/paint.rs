//! One picture painted into its target, straight into the memory that the compositor reads (docs/develop/render-plan.md,
//! "In the editor").
//!
//! [`Parts::of`] cuts the target into what is written there, each pixel once at most: the panes that a scroll moved and what
//! the target owes come from the source ([`crate::pool`]), and the damage is painted. [`paint`] does it, in **bands** on
//! several threads when the work is large ([`Painters`]):
//!
//! 1. The caller's thread finds what each damaged rectangle shows (its items, bottom first) and takes hold of the glyph masks
//!    ([`crate::masks`]).
//! 2. The target is cut into bands from edge to edge, of about the same work each. A band has its rows as a slice of its own.
//! 3. The threads take one band after the other, the caller too ([`saman::crew::Crew`]). A band copies and paints what is in
//!    its rows. The pixels are those of one band alone, bit for bit, wherever the cuts are.
//!
//! **No hidden work.** A part gets only the items that touch it, and nothing that lies below an opaque item over all of the
//! part: not the items, and not the background. A large part that is mostly below one opaque item (a pane on its card, whose
//! corners are round) is cut in two for it.

use crate::committed::{Committed, PrimLayer};
use crate::geom::{Rect, disjoint};
use crate::layer::Move;
use crate::masks::Held;
use crate::pool::{Canvas, Source};
use crate::prim::{Item, Prim, Target, Work, draw, touching};
use kvardi::Px;
use saman::crew::{Crew, Panicked, caught};
use std::ops::Range;
use std::sync::Arc;

mod bands;

/// What draws a damaged part of a list on the GPU: its prims into the target of that part; false when it did not.
pub type GpuDraw<'a> = dyn FnMut(&[Prim], &mut Target) -> bool + 'a;

/// A part smaller than this is not cut for an opaque item that covers only some of it.
const WORTH_A_CUT: u64 = 64 * 64;

/// The most threads that paint one picture. At 4K four threads take three quarters of the time off, and four more only a
/// small part of the rest.
const MOST: usize = 4;

/// The work that is worth a thread, in pixels that are filled or copied: about 0.4 to 0.7 ms of a processor core. Drawing takes
/// no core from another program for less: what is under two of these stays on the raster thread.
///
/// The work of a page of source text, as [`bands::cut`] counts it in the editor, and its threads:
/// - 1080p: 4.2 to 4.7 million, one;
/// - 1440p: 7.4 to 7.9 million, two;
/// - 4K: 16.6 to 17.5 million, four.
///
/// When the count of the work changes, measure these again (the editor's test `a_small_page_has_one_painter`).
const SHARE: u64 = 3 * 1024 * 1024;

/// Told of each band that a thread takes, on that thread, before it paints: its rows.
type AtBand = Arc<dyn Fn(Range<i32>) + Send + Sync>;

/// How many threads paint a picture.
#[derive(Clone)]
pub struct Painters {
    most: usize,
    /// The work for which there is one thread more.
    share: u64,
    at_band: Option<AtBand>,
}

impl Painters {
    /// For this machine: at most [`MOST`], and at most half of its cores. So a small laptop keeps cores for its compositor,
    /// and a picture never waits for the slowest cores alone (a slow one takes fewer bands).
    pub fn of_machine() -> Painters {
        let cores = std::thread::available_parallelism().map_or(1, std::num::NonZero::get);
        Painters::for_cores(cores)
    }

    fn for_cores(cores: usize) -> Painters {
        Painters::up_to((cores / 2).min(MOST))
    }

    /// At most N threads, and fewer for a picture with less work.
    pub fn up_to(n: usize) -> Painters {
        Painters {
            most: n.max(1),
            share: SHARE,
            at_band: None,
        }
    }

    /// N threads for every picture that has anything to write: for a test.
    pub fn exactly(n: usize) -> Painters {
        Painters {
            share: 1,
            ..Painters::up_to(n)
        }
    }

    /// These painters, with one thread for every picture.
    pub fn alone(&self) -> Painters {
        Painters {
            most: 1,
            ..self.clone()
        }
    }

    /// F is told of each band that a thread takes, on that thread, before it paints: for a test, which can hold a thread
    /// there.
    pub fn at_band(self, f: impl Fn(Range<i32>) + Send + Sync + 'static) -> Painters {
        Painters {
            at_band: Some(Arc::new(f)),
            ..self
        }
    }
}

/// Who paints a picture.
pub enum By<'a> {
    Painters(&'a Painters),
    /// The GPU, list by list, from this thread. Where it answers false the CPU draws the part.
    Gpu(&'a mut GpuDraw<'a>),
}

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
///
/// A panic, in any band and on any thread, ends the picture: the answer comes when no thread writes into CANVAS any more,
/// and what is in it then is no picture.
pub fn paint(
    parts: &Parts,
    scenes: &[&Committed],
    bg: u32,
    canvas: &mut Canvas<'_>,
    by: By<'_>,
) -> Result<(Work, Vec<Rect>), Panicked> {
    // for what this thread does by itself; the crew catches what happens in a band
    caught(|| {
        let picture = Picture {
            source: canvas.source.map(|s| (s, parts)),
            ..Picture::of(&parts.painted, scenes, bg)
        };
        let t = &mut canvas.target;
        let (threads, bands) = match by {
            By::Gpu(gpu) => (1, vec![picture.band(t, Some(gpu))]),
            By::Painters(p) => {
                let (threads, ends) = bands::cut(&picture, t.h, p);
                let paint = |mut band: Target<'_>| {
                    if let Some(told) = &p.at_band {
                        told(band.origin.1..band.origin.1 + band.h);
                    }
                    picture.band(&mut band, None)
                };
                (
                    threads.min(ends.len()),
                    Crew::shared().each(threads, t.bands(&ends), paint)?,
                )
            }
        };
        let (mut work, mut missing) = (Work::default(), Vec::new());
        work.bands = bands.len() as u64;
        work.threads = threads as u64;
        work.looked_up = picture.held.looked_up;
        for (cost, gaps) in bands {
            work += cost;
            missing.extend(gaps);
        }
        Ok((work, missing))
    })
    .flatten()
}

/// R of T from SOURCE, DY rows above it.
fn copy(source: Source<'_>, r: Rect, dy: i32, t: &mut Target) {
    let (x, w) = (r.x as usize, r.w as usize);
    for y in r.y..r.y + r.h {
        let from = (y - dy) as usize * source.stride + x;
        let to = place(t, r.x, y);
        t.px[to..to + w].copy_from_slice(&source.px[from..from + w]);
    }
}

/// Paint SCENES (bottom first) over BG in RECTS, which do not overlap, all of it on this thread: what it cost, and the parts
/// with a missing glyph. GPU, when given, draws each part of a list first (its prims, and a target of that part, the pixels
/// painted under it in place); where it answers false the CPU draws the part. The GPU's parts count in the pixels composed
/// only.
pub fn rects(
    rects: &[Rect],
    scenes: &[&Committed],
    bg: u32,
    t: &mut Target,
    gpu: Option<&mut GpuDraw<'_>>,
) -> (Work, Vec<Rect>) {
    Picture::of(rects, scenes, bg).band(t, gpu)
}

/// A list of a scene, and the items of it that touch a part.
type Touched<'a> = (&'a PrimLayer, Vec<Item>);

/// A damaged part, and what shows in it.
struct Piece<'a> {
    part: Rect,
    /// The background shows.
    ground: bool,
    /// Bottom first, from the uppermost item on that covers all of the part.
    lists: Vec<Touched<'a>>,
}

/// All that a band needs: threads share it, and none of them changes it.
struct Picture<'a> {
    /// Where the parts that are copied come from.
    source: Option<(Source<'a>, &'a Parts)>,
    pieces: Vec<Piece<'a>>,
    held: Held,
    bg: u32,
}

impl<'a> Picture<'a> {
    /// SCENES (bottom first) over BG in RECTS, with nothing to copy. The atlases are locked for a moment.
    fn of(rects: &[Rect], scenes: &[&'a Committed], bg: u32) -> Picture<'a> {
        let mut pieces = Vec::new();
        let mut todo = rects.to_vec();
        while let Some(part) = todo.pop() {
            let mut lists = lists_in(scenes, part);
            let ground = match cover(&lists, part) {
                Some((r, _)) if r != part => {
                    todo.push(r);
                    todo.extend(part.minus(&r));
                    continue;
                }
                Some((_, (list, item))) => {
                    lists.drain(..list);
                    lists[0].1.drain(..item);
                    false
                }
                None => true,
            };
            pieces.push(Piece {
                part,
                ground,
                lists,
            });
        }
        let mut items: Vec<(&[Prim], &mut [Item])> = pieces
            .iter_mut()
            .flat_map(|p| &mut p.lists)
            .map(|(l, items)| (&*l.prims, &mut items[..]))
            .collect();
        let held = if items.is_empty() {
            Held::default()
        } else {
            crate::atlas::with_shared(|a| Held::of(a, &mut items))
        };
        Picture {
            source: None,
            pieces,
            held,
            bg,
        }
    }

    /// What of the picture is in T, into it: what it cost, and the parts with a missing glyph.
    fn band(&self, t: &mut Target, mut gpu: Option<&mut GpuDraw<'_>>) -> (Work, Vec<Rect>) {
        let (mut work, mut missing) = (Work::default(), Vec::new());
        let here = t.area();
        if let Some((source, parts)) = self.source {
            for (r, dy) in &parts.moved {
                let r = r.intersect(&here);
                copy(source, r, *dy, t);
                work.moved_px += r.area();
            }
            for r in &parts.owed {
                let r = r.intersect(&here);
                copy(source, r, 0, t);
                work.copied_bytes += r.area() * 4;
            }
        }
        for piece in &self.pieces {
            let part = piece.part.intersect(&here);
            if part.is_empty() {
                continue;
            }
            work.composed_px += part.area();
            if piece.ground {
                work.laid_px += part.area();
                fill(t, part, self.bg);
            }
            for (l, items) in &piece.lists {
                let part = part.intersect(&l.rect);
                // the whole list is right for the GPU too: what it draws below the opaque item is hidden
                if let Some(g) = gpu.as_mut()
                    && g(&l.prims, &mut sub(t, part))
                {
                    continue;
                }
                let mut gap = false;
                for i in items {
                    if i.area.intersect(&here).is_empty() {
                        continue;
                    }
                    let mut cost = Work::default();
                    draw(&l.prims, i, &self.held, t, &mut cost);
                    gap |= cost.missing > 0;
                    if i.area.y < here.y {
                        // the band with its first row counts it
                        (cost.items, cost.glyphs, cost.missing) = (0, 0, 0);
                        cost.again = 1;
                    }
                    work += cost;
                }
                if gap {
                    missing.push(part);
                }
            }
        }
        (work, missing)
    }
}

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

/// Where the pixel (X, Y) of T is.
fn place(t: &Target, x: i32, y: i32) -> usize {
    (y - t.origin.1) as usize * t.stride + (x - t.origin.0) as usize
}

fn fill(t: &mut Target, r: Rect, colour: u32) {
    for y in r.y..r.y + r.h {
        let at = place(t, r.x, y);
        t.px[at..at + r.w as usize].fill(colour);
    }
}

/// The part R of T as a target of its own.
fn sub<'a>(t: &'a mut Target<'_>, r: Rect) -> Target<'a> {
    let start = place(t, r.x, r.y);
    Target {
        px: &mut t.px[start..],
        w: r.w,
        h: r.h,
        stride: t.stride,
        origin: (r.x, r.y),
    }
}
