//! The vertical layout and the edges' routes: the y of each row, the lanes through the gaps of the rows an edge
//! crosses, the ports where a row has no free slot, and the bands with the curves between rows.

use std::collections::{BTreeMap, BTreeSet};

use super::{Band, Edge, Lane, Port, Row, Seg};

/// The space between two rows (a band).
const BAND: u32 = 6;
/// A collapsed layer's thin row.
const COLLAPSED_H: u32 = 5;

/// A node placed in a row: x from the left, its size.
pub(super) struct Item<K> {
    pub id: K,
    pub x: u32,
    pub w: u32,
    pub h: u32,
}

/// A row being built.
pub(super) struct RowB<K> {
    pub layer: u8,
    pub line: u32,
    pub collapsed: bool,
    pub items: Vec<Item<K>>,
}

impl<K> RowB<K> {
    pub(super) fn thin(layer: u8) -> RowB<K> {
        RowB {
            layer,
            line: 0,
            collapsed: true,
            items: Vec::new(),
        }
    }
}

/// What the routing gives back.
pub(super) struct Routed<K> {
    pub rows: Vec<Row>,
    pub lanes: Vec<Lane<K>>,
    pub ports: Vec<Port<K>>,
    pub bands: Vec<Band<K>>,
    pub height: u32,
}

/// A gap of a row: the free stretch `[start, end)` between two nodes (or an edge of the map).
struct Gap {
    start: u32,
    end: u32,
}

/// Edges of one kind from one source share a lane in each row they cross.
type Key<K> = (K, u8);

/// The edge's ends, the top one first: (top, its row, bottom, its row).
fn span<'a, K: Ord>(row_of: &BTreeMap<K, usize>, e: &'a Edge<K>) -> (&'a K, usize, &'a K, usize) {
    let (ra, rb) = (row_of[&e.from], row_of[&e.to]);
    if ra <= rb {
        (&e.from, ra, &e.to, rb)
    } else {
        (&e.to, rb, &e.from, ra)
    }
}

pub(super) fn route<K: Ord + Clone>(rows: &[RowB<K>], drawn: &[Edge<K>], width: u32) -> Routed<K> {
    let mut row_of: BTreeMap<K, usize> = BTreeMap::new();
    let mut centre: BTreeMap<K, u32> = BTreeMap::new();
    for (i, r) in rows.iter().enumerate() {
        for it in &r.items {
            row_of.insert(it.id.clone(), i);
            centre.insert(it.id.clone(), it.x + it.w / 2);
        }
    }
    let edges: Vec<&Edge<K>> = drawn
        .iter()
        .filter(|e| row_of.contains_key(&e.from) && row_of.contains_key(&e.to))
        .collect();
    let arc_in_first = edges
        .iter()
        .any(|e| row_of[&e.from] == 0 && row_of[&e.to] == 0);

    // vertical: a band between rows (and above the first, when an arc needs it)
    let mut y = if arc_in_first { BAND } else { 0 };
    let mut out_rows: Vec<Row> = Vec::with_capacity(rows.len());
    for (i, r) in rows.iter().enumerate() {
        if i > 0 {
            y += BAND;
        }
        let h = if r.collapsed {
            COLLAPSED_H
        } else {
            r.items.iter().map(|it| it.h).max().unwrap_or(0)
        };
        out_rows.push(Row {
            layer: r.layer,
            line: r.line,
            y,
            h,
            collapsed: r.collapsed,
        });
        y += h;
    }
    let height = y;

    // each row's gaps and free slots
    let gaps: Vec<Vec<Gap>> = rows
        .iter()
        .map(|r| {
            let mut spans: Vec<(u32, u32)> = r.items.iter().map(|it| (it.x, it.x + it.w)).collect();
            spans.sort_unstable();
            let mut out = Vec::new();
            let mut at = 0u32;
            for (s, e) in spans {
                if s > at {
                    out.push(Gap { start: at, end: s });
                }
                at = at.max(e);
            }
            if width > at {
                out.push(Gap {
                    start: at,
                    end: width,
                });
            }
            out
        })
        .collect();
    let mut taken: Vec<BTreeSet<u32>> = vec![BTreeSet::new(); rows.len()];

    let key = |e: &Edge<K>| -> Key<K> { (e.from.clone(), e.kind) };
    let mut bundles: BTreeMap<Key<K>, BTreeSet<usize>> = BTreeMap::new();
    for &e in &edges {
        let (_, ra, _, rb) = span(&row_of, e);
        bundles.entry(key(e)).or_default().extend(ra + 1..rb);
    }
    // a bundle's lane wants to be over its source
    let mut order: Vec<(usize, u32, &Key<K>)> = bundles
        .iter()
        .filter_map(|(k, rs)| rs.iter().next().map(|&first| (first, centre[&k.0], k)))
        .collect();
    order.sort();
    let mut slot: BTreeMap<(Key<K>, usize), Option<u32>> = BTreeMap::new();
    for (_, target, k) in order {
        for &r in &bundles[k] {
            let mut best: Option<(u32, u32)> = None;
            for g in &gaps[r] {
                // free slots g.start+1 ..= g.end-1, nearest to the target
                let (lo, hi) = (g.start + 1, g.end.saturating_sub(1));
                if lo > hi {
                    continue;
                }
                let c = target.clamp(lo, hi);
                let cand = (0..=(hi - lo))
                    .flat_map(|d| [c.checked_sub(d), c.checked_add(d)])
                    .flatten()
                    .find(|x| (lo..=hi).contains(x) && !taken[r].contains(x));
                if let Some(x) = cand {
                    let dd = x.abs_diff(target);
                    if best.is_none_or(|b| (dd, x) < b) {
                        best = Some((dd, x));
                    }
                }
            }
            if let Some((_, x)) = best {
                taken[r].insert(x);
            }
            slot.insert((k.clone(), r), best.map(|b| b.1));
        }
    }

    // lanes, ports, segments
    let mut lanes = Vec::new();
    let mut ported: BTreeMap<K, BTreeSet<K>> = BTreeMap::new();
    let mut segs: Vec<Vec<Seg<K>>> = vec![Vec::new(); rows.len()];
    for &e in &edges {
        let (top, rt, bot, rb) = span(&row_of, e);
        if rt == rb {
            segs[rt].push(Seg {
                from: e.from.clone(),
                to: e.to.clone(),
                kind: e.kind,
                x0: centre[top],
                x1: centre[bot],
                arc: true,
            });
            continue;
        }
        let k = key(e);
        let xs: Vec<Option<u32>> = (rt + 1..rb)
            .map(|r| slot.get(&(k.clone(), r)).copied().flatten())
            .collect();
        if xs.iter().any(Option::is_none) {
            ported
                .entry(e.to.clone())
                .or_default()
                .insert(e.from.clone());
            continue;
        }
        let xs: Vec<u32> = xs.into_iter().flatten().collect();
        for (i, &x) in xs.iter().enumerate() {
            lanes.push(Lane {
                row: u32::try_from(rt + 1 + i).unwrap_or(u32::MAX),
                x,
                from: e.from.clone(),
                to: e.to.clone(),
                kind: e.kind,
            });
        }
        let mut pts = vec![centre[top]];
        pts.extend(&xs);
        pts.push(centre[bot]);
        for (i, w) in pts.windows(2).enumerate() {
            segs[rt + 1 + i].push(Seg {
                from: e.from.clone(),
                to: e.to.clone(),
                kind: e.kind,
                x0: w[0],
                x1: w[1],
                arc: false,
            });
        }
    }
    lanes.sort_by(|a, b| {
        (a.row, a.x, &a.from, &a.to, a.kind).cmp(&(b.row, b.x, &b.from, &b.to, b.kind))
    });
    let ports: Vec<Port<K>> = ported
        .into_iter()
        .map(|(target, parents)| Port {
            target,
            parents: parents.into_iter().collect(),
        })
        .collect();

    let mut bands = Vec::new();
    for (r, mut list) in segs.into_iter().enumerate() {
        if r == 0 && !arc_in_first {
            continue;
        }
        list.sort_by(|a, b| {
            (a.x0, a.x1, &a.from, &a.to, a.kind).cmp(&(b.x0, b.x1, &b.from, &b.to, b.kind))
        });
        let top = if r == 0 {
            0
        } else {
            out_rows[r - 1].y + out_rows[r - 1].h
        };
        bands.push(Band {
            row: u32::try_from(r).unwrap_or(u32::MAX),
            y: top,
            h: out_rows[r].y - top,
            segs: list,
        });
    }
    Routed {
        rows: out_rows,
        lanes,
        ports,
        bands,
        height,
    }
}
