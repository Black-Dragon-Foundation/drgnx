//! Exact damage: the old and the new bounds of every item that changed, came or went (a shadow's reach included, as
//! its bounds say), inside the frame; a rectangle another one holds is dropped. An item that came and went back between
//! two frames is equal to its old self, so it damages nothing.
//!
//! After a scroll ([`Move`]) the picture's pixels in a band stand DY rows from where they were painted, those of every
//! layer. So in a band each item is compared with its old self moved by DY:
//! - An item that went with the text is right already: only what a clip let through before and not now differs.
//! - An item that stayed (the card, a notice) is right where it is the same from row to row. Its uneven parts
//!   ([`Prim::uneven`]) are damage, at the old place and at the new one.
//! - Any other item is damage, at its old place moved by DY and at its new place.
//!
//! What an opaque quad above the item covers at both places is no damage: a card's shadow is under the whole pane.

use std::collections::BTreeMap;

use glitnir::geom::Rect;
use glitnir::layer::Move;
use glitnir::prim::Prim;
use kvardi::Px;

/// What differs between two frames of a layer.
#[derive(Default)]
pub(crate) struct Diff {
    pub damage: Vec<Rect>,
    /// An item changed, came, went or moved, whether it damages anything or not.
    pub changed: bool,
}

/// An item, its place in the drawing order, and the part of the frame that the clips open around it let through.
#[derive(Clone, Copy)]
struct Item<'a> {
    prim: &'a Prim,
    at: usize,
    clip: Rect,
}

impl Item<'_> {
    /// Where the item may draw.
    fn reach(&self) -> Rect {
        self.prim.bounds().intersect(&self.clip)
    }
}

/// PRIMS with their clips, inside FULL.
fn items(prims: &[Prim], full: Rect) -> Vec<Item<'_>> {
    let mut open: Vec<Rect> = Vec::new();
    let mut clip = full;
    let mut out = Vec::with_capacity(prims.len());
    for (at, prim) in prims.iter().enumerate() {
        match prim {
            Prim::Clip { rect, .. } => {
                open.push(clip);
                clip = clip.intersect(rect);
            }
            Prim::Unclip { .. } => clip = open.pop().unwrap_or(full),
            _ => {}
        }
        out.push(Item { prim, at, clip });
    }
    out
}

/// The damage from OLD to NEW inside FULL, after MOVES moved the picture (their bands do not overlap); with no OLD (a
/// first frame), all of FULL.
pub(crate) fn diff(old: Option<&[Prim]>, new: &[Prim], full: Rect, moves: &[Move]) -> Diff {
    let Some(old) = old else {
        return Diff {
            damage: Some(full).filter(|f| !f.is_empty()).into_iter().collect(),
            changed: true,
        };
    };
    let (old, new) = (items(old, full), items(new, full));
    // an id names its items in order (a canvas's shapes past its last id share it)
    let mut by_id: BTreeMap<u64, (Vec<Item>, Vec<Item>)> = BTreeMap::new();
    for o in &old {
        by_id.entry(o.prim.id()).or_default().0.push(*o);
    }
    for n in &new {
        by_id.entry(n.prim.id()).or_default().1.push(*n);
    }
    let mut changed = false;
    let mut rects = Vec::new();
    for (os, ns) in by_id.values() {
        let prims = os.iter().map(|o| o.prim).eq(ns.iter().map(|n| n.prim));
        if !prims {
            changed = true;
            rects.extend(os.iter().chain(ns).map(|i| i.prim.bounds()));
        } else {
            // a clip that changed shows more or less of an item that did not
            for (o, n) in os.iter().zip(ns).filter(|(o, n)| o.clip != n.clip) {
                rects.extend(only_one(o.reach(), n.reach()));
            }
        }
    }
    for m in moves {
        rects = rects.iter().flat_map(|r| r.minus(&m.band)).collect();
    }
    for m in moves {
        rects.extend(in_band(&by_id, m));
    }
    let mut out: Vec<Rect> = Vec::new();
    for r in rects {
        let r = r.intersect(&full);
        if r.is_empty() || out.iter().any(|k| holds(k, &r)) {
            continue;
        }
        out.retain(|k| !holds(&r, k));
        out.push(r);
    }
    Diff {
        damage: out,
        changed,
    }
}

/// What M's band shows wrong after the move, the exposed rows left out.
fn in_band(by_id: &BTreeMap<u64, (Vec<Item>, Vec<Item>)>, m: &Move) -> Vec<Rect> {
    let kept = m.kept();
    // the opaque surfaces that did not move: what they cover at the old place and at the new one
    let mut covers: Vec<(usize, usize, Rect)> = Vec::new();
    for (o, n) in by_id.values().flat_map(|(os, ns)| pairs(os, ns)) {
        if let (Some(o), Some(n)) = (o, n)
            && o.prim == n.prim
        {
            let clip = n.clip.intersect(&o.clip);
            for c in n.prim.covers() {
                let c = c.intersect(&clip);
                let c = c.intersect(&moved(c, m)).intersect(&kept);
                if !c.is_empty() {
                    covers.push((o.at, n.at, c));
                }
            }
        }
    }
    let mut out = Vec::new();
    for (o, n) in by_id.values().flat_map(|(os, ns)| pairs(os, ns)) {
        let mut wrong = one_item(o, n, m);
        for w in &mut wrong {
            *w = w.intersect(&kept);
        }
        // an item that is not in one of the frames is under no cover there
        let under = |at: usize, i: Option<&Item>| i.is_none_or(|i| i.at < at);
        for (oat, nat, c) in &covers {
            if under(*oat, o) && under(*nat, n) {
                wrong = wrong.iter().flat_map(|w| w.minus(c)).collect();
            }
        }
        out.extend(wrong);
    }
    out
}

/// The items of one id, OS in the old frame and NS in the new one, in pairs.
fn pairs<'a, 'p>(
    os: &'a [Item<'p>],
    ns: &'a [Item<'p>],
) -> impl Iterator<Item = (Option<&'a Item<'p>>, Option<&'a Item<'p>>)> {
    (0..os.len().max(ns.len())).map(|i| (os.get(i), ns.get(i)))
}

/// Where the item that was O and is N differs from the picture after M.
fn one_item(o: Option<&Item>, n: Option<&Item>, m: &Move) -> Vec<Rect> {
    if let (Some(o), Some(n)) = (o, n) {
        if let (Some(was), Some(is)) = same_paint(o.prim, n.prim, m) {
            let was = moved(was.intersect(&o.clip), m);
            return only_one(was, is.intersect(&n.clip));
        }
        if o.prim == n.prim && o.clip == n.clip {
            let clip = stretched(n.clip, m);
            let mut out: Vec<Rect> = n
                .prim
                .uneven()
                .into_iter()
                .map(|u| stretched(u, m).intersect(&clip))
                .collect();
            let reach = stretched(n.prim.bounds(), m);
            let edges = only_one(n.clip, moved(n.clip, m));
            out.extend(edges.iter().map(|e| e.intersect(&reach)));
            return out;
        }
    }
    let was = o.map(|o| moved(o.reach(), m));
    was.into_iter().chain(n.map(Item::reach)).collect()
}

/// The part that each of O and N draws in, when both draw the same colours there: at each pixel of N the colour that O has
/// at the pixel that M moves to it. `None` when the colours are others.
fn same_paint(o: &Prim, n: &Prim, m: &Move) -> (Option<Rect>, Option<Rect>) {
    let dy = m.dy.0;
    let same = match (o, n) {
        // one colour, wherever the quad is
        (
            Prim::Quad {
                radius: a, fill: c, ..
            },
            Prim::Quad {
                radius: b, fill: d, ..
            },
        ) if *a <= 0.0 && *b <= 0.0 => c == d,
        (Prim::Text { run: a, .. }, Prim::Text { run: b, .. }) => {
            // the clip decides where an ellipsis begins, and else only what is let through
            let clip = a.ellipsis.is_none() || moved(a.clip, m) == b.clip;
            a.x == b.x
                && a.baseline + dy == b.baseline
                && a.color == b.color
                && a.ellipsis == b.ellipsis
                && clip
                && a.glyphs == b.glyphs
        }
        // a path's points are not whole pixels: it is painted again
        (Prim::Path { .. }, _) => false,
        _ => o.kind() == n.kind() && o.translated(0, dy) == *n,
    };
    if same {
        (Some(o.bounds()), Some(n.bounds()))
    } else {
        (None, None)
    }
}

/// R as M moves it.
fn moved(r: Rect, m: &Move) -> Rect {
    r.translate(Px(0), m.dy)
}

/// R at its place and as M moves it, and what lies between.
fn stretched(r: Rect, m: &Move) -> Rect {
    let dy = m.dy.0;
    Rect::new(Px(r.x), Px(r.y + dy.min(0)), Px(r.w), Px(r.h + dy.abs()))
}

/// What one of A and B covers and the other does not.
fn only_one(a: Rect, b: Rect) -> Vec<Rect> {
    a.minus(&b).chain(b.minus(&a)).collect()
}

/// Whether OUTER holds INNER whole.
fn holds(outer: &Rect, inner: &Rect) -> bool {
    inner.x >= outer.x
        && inner.y >= outer.y
        && i64::from(inner.x) + i64::from(inner.w) <= i64::from(outer.x) + i64::from(outer.w)
        && i64::from(inner.y) + i64::from(inner.h) <= i64::from(outer.y) + i64::from(outer.h)
}
