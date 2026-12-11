//! Exact damage: the old and the new bounds of every item that changed, came or went (a shadow's reach included, as
//! its bounds say), inside the frame; a rectangle another one holds is dropped. An item that came and went back between
//! two frames is equal to its old self, so it damages nothing.

use std::collections::{BTreeMap, BTreeSet};

use glitnir::geom::Rect;
use glitnir::prim::Prim;

/// The damage from OLD to NEW inside FULL; with no OLD (a first frame), all of FULL.
pub(crate) fn diff(old: Option<&[Prim]>, new: &[Prim], full: Rect) -> Vec<Rect> {
    let Some(old) = old else {
        return if full.is_empty() {
            Vec::new()
        } else {
            vec![full]
        };
    };
    // an id names its items in order (a canvas's shapes past its last id share it)
    let by_id = |ps: &[Prim]| -> BTreeMap<u64, Vec<Prim>> {
        let mut m: BTreeMap<u64, Vec<Prim>> = BTreeMap::new();
        for p in ps {
            m.entry(p.id()).or_default().push(p.clone());
        }
        m
    };
    let (o, n) = (by_id(old), by_id(new));
    let ids: BTreeSet<u64> = o.keys().chain(n.keys()).copied().collect();
    let mut rects = Vec::new();
    for id in ids {
        let (a, b) = (o.get(&id), n.get(&id));
        if a != b {
            rects.extend(a.into_iter().flatten().map(Prim::bounds));
            rects.extend(b.into_iter().flatten().map(Prim::bounds));
        }
    }
    let rects: Vec<Rect> = rects
        .into_iter()
        .map(|r| r.intersect(&full))
        .filter(|r| !r.is_empty())
        .collect();
    let mut out: Vec<Rect> = Vec::new();
    for r in rects {
        if out.iter().any(|k| holds(k, &r)) {
            continue;
        }
        out.retain(|k| !holds(&r, k));
        out.push(r);
    }
    out
}

/// Whether OUTER holds INNER whole.
fn holds(outer: &Rect, inner: &Rect) -> bool {
    inner.x >= outer.x
        && inner.y >= outer.y
        && i64::from(inner.x) + i64::from(inner.w) <= i64::from(outer.x) + i64::from(outer.w)
        && i64::from(inner.y) + i64::from(inner.h) <= i64::from(outer.y) + i64::from(outer.h)
}
