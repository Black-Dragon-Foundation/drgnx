//! The graph layout (docs/develop/ui.md, "Graph layout"): stable layers, groups in contiguous runs, lanes with a
//! capacity, ports, bands. It knows nothing of what a node is: a caller gives layers, groups, two sizes per node and
//! edges with a kind tag, and gets rectangles, rows, lanes and bands back, all in units (the caller's grid).
//!
//! 1. The layer is the node's own; layers run `1..=layers` from the top, and a collapsed layer is one thin row.
//! 2. A layer's nodes sit in runs, one run for each group in the order of the group keys (the nodes with no group
//!    last), and wrap into lines of at most the width. A layer that needs a second line takes the narrow size for all
//!    its nodes.
//! 3. Inside a group the order of the previous layout holds, and a node that is new comes after the old ones, ordered
//!    by the mean centre of what it links to in the layers above. So adding a node moves nothing in the other layers,
//!    and taking it out again gives the first layout back.
//! 4. An edge that is longer than one row takes a lane in each row it crosses, in a free slot of a gap: a gap of `g`
//!    units holds `g - 1` lanes. Edges of one kind from one source share a lane. A row with no free slot left bundles
//!    the edge into a port on its target.
//! 5. Bands hold the curves between consecutive rows; an arc inside one row is in the band above it.
//! 6. The map is drawn from [`MIN_WIDTH`] units up, with every node inside the width and no port; otherwise the
//!    caller shows the outline ([`Placed::outline`]). The height is not part of the rule: the map scrolls.
//!
//! The layout is a pure function of its input (`prev` only seeds the order). The caller keys it by the version of the
//! store the graph comes from and lays out once for each version.

mod nav;
mod route;

use std::collections::{BTreeMap, BTreeSet};

pub use nav::{chain, fit, nav};
use route::{Item, RowB};

/// The narrowest drawing width (units) the map is drawn at; under it the layout is the outline form.
pub const MIN_WIDTH: u32 = 120;
/// The space between two nodes of a line.
const GAP: u32 = 3;

/// A size in units.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Size {
    pub w: u32,
    pub h: u32,
}

/// A rectangle in units: `y` from the map's top.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rect {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
}

/// A node's form: its layer takes the narrow size when it needs a second line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Form {
    Wide,
    Narrow,
}

/// One node of the graph.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Node<K> {
    pub id: K,
    pub layer: u8,
    /// The run it belongs to inside its layer.
    pub group: Option<K>,
    pub wide: Size,
    pub narrow: Size,
}

/// One edge; `kind` is the caller's own tag.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Edge<K> {
    pub from: K,
    pub to: K,
    pub kind: u8,
}

/// The graph to lay out: nodes in layers `1..=layers`. A node outside them is not placed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Graph<K: Ord + Clone> {
    pub layers: u8,
    pub nodes: Vec<Node<K>>,
    pub edges: Vec<Edge<K>>,
    pub collapsed: BTreeSet<u8>,
}

/// One row: a line of a layer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    pub layer: u8,
    pub line: u32,
    pub y: u32,
    pub h: u32,
    /// A collapsed layer's thin row.
    pub collapsed: bool,
}

/// An edge's pass through a row it crosses: a segment at `x`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Lane<K> {
    pub row: u32,
    pub x: u32,
    pub from: K,
    pub to: K,
    pub kind: u8,
}

/// Edges bundled for want of lanes: a marker on the target's top edge.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Port<K> {
    pub target: K,
    pub parents: Vec<K>,
}

/// One curve in a band: from `x0` on the band's top to `x1` on its bottom, or an arc between two nodes of the row
/// below (`arc`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Seg<K> {
    pub from: K,
    pub to: K,
    pub kind: u8,
    pub x0: u32,
    pub x1: u32,
    pub arc: bool,
}

/// The band above row `row`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Band<K> {
    pub row: u32,
    pub y: u32,
    pub h: u32,
    pub segs: Vec<Seg<K>>,
}

/// A placed graph.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Placed<K: Ord + Clone> {
    pub rows: Vec<Row>,
    pub at: BTreeMap<K, Rect>,
    pub form: BTreeMap<K, Form>,
    pub lanes: Vec<Lane<K>>,
    pub ports: Vec<Port<K>>,
    pub bands: Vec<Band<K>>,
    /// The map does not fit: the caller shows the outline form.
    pub outline: bool,
    pub size: Size,
}

/// A move of the selection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NavDir {
    Up,
    Down,
    Next,
    Prev,
}

/// Lays the graph out in WIDTH units. PREV, the layout of the same graph before, seeds the order inside the groups.
pub fn layout<K: Ord + Clone>(g: &Graph<K>, width: u32, prev: Option<&Placed<K>>) -> Placed<K> {
    let drawn = drawn_edges(g);
    let rank: BTreeMap<&K, u64> = prev
        .map(|p| {
            p.at.iter()
                .map(|(k, r)| (k, (u64::from(r.y) << 32) | u64::from(r.x)))
                .collect()
        })
        .unwrap_or_default();
    let mut centre: BTreeMap<K, u32> = BTreeMap::new();
    let mut rows: Vec<RowB<K>> = Vec::new();
    let mut form: BTreeMap<K, Form> = BTreeMap::new();
    for layer in 1..=g.layers {
        if g.collapsed.contains(&layer) {
            rows.push(RowB::thin(layer));
            continue;
        }
        let mut members: Vec<&Node<K>> = g.nodes.iter().filter(|n| n.layer == layer).collect();
        members.sort_by_cached_key(|n| {
            let (cls, at) = match rank.get(&n.id) {
                Some(&r) => (0u8, r),
                None => (
                    1,
                    mean_centre(&n.id, &drawn, &centre).map_or(u64::MAX, u64::from),
                ),
            };
            ((n.group.is_none(), n.group.clone()), cls, at, n.id.clone())
        });
        members.dedup_by(|a, b| a.id == b.id);
        if members.is_empty() {
            continue;
        }
        let wide: Vec<Size> = members.iter().map(|n| n.wide).collect();
        let mut lines = pack(&wide, width);
        let mut f = Form::Wide;
        if lines.len() > 1 {
            let narrow: Vec<Size> = members.iter().map(|n| n.narrow).collect();
            lines = pack(&narrow, width);
            f = Form::Narrow;
        }
        for (line, items) in lines.into_iter().enumerate() {
            let items: Vec<Item<K>> = items
                .into_iter()
                .map(|(i, x, size)| Item {
                    id: members[i].id.clone(),
                    x,
                    w: size.w,
                    h: size.h,
                })
                .collect();
            for it in &items {
                centre.insert(it.id.clone(), it.x + it.w / 2);
                form.insert(it.id.clone(), f);
            }
            rows.push(RowB {
                layer,
                line: line as u32,
                collapsed: false,
                items,
            });
        }
    }
    let routed = route::route(&rows, &drawn, width);
    let mut at = BTreeMap::new();
    for (row, y) in rows.iter().zip(&routed.rows) {
        for it in &row.items {
            at.insert(
                it.id.clone(),
                Rect {
                    x: it.x,
                    y: y.y,
                    w: it.w,
                    h: it.h,
                },
            );
        }
    }
    let widest = at.values().map(|r| r.w).max().unwrap_or(0);
    let outline = width < MIN_WIDTH || widest > width || !routed.ports.is_empty();
    Placed {
        rows: routed.rows,
        at,
        form,
        lanes: routed.lanes,
        ports: routed.ports,
        bands: routed.bands,
        outline,
        size: Size {
            w: width,
            h: routed.height,
        },
    }
}

/// The mean centre of what NODE links to that is already placed.
fn mean_centre<K: Ord + Clone>(
    node: &K,
    edges: &[Edge<K>],
    centre: &BTreeMap<K, u32>,
) -> Option<u32> {
    let (mut sum, mut n) = (0u64, 0u64);
    for e in edges {
        let other = if &e.from == node {
            &e.to
        } else if &e.to == node {
            &e.from
        } else {
            continue;
        };
        if let Some(&c) = centre.get(other) {
            sum += u64::from(c);
            n += 1;
        }
    }
    (n > 0).then(|| u32::try_from(sum / n).unwrap_or(u32::MAX))
}

/// Lines of `(index, x, size)`: each size after the one before with a gap, a new line when the width is passed.
fn pack(sizes: &[Size], width: u32) -> Vec<Vec<(usize, u32, Size)>> {
    let mut lines: Vec<Vec<(usize, u32, Size)>> = Vec::new();
    let mut used = 0u32;
    for (i, &s) in sizes.iter().enumerate() {
        if lines.is_empty() || (used > 0 && used + GAP + s.w > width) {
            lines.push(Vec::new());
            used = 0;
        }
        let x = if used == 0 { 0 } else { used + GAP };
        if let Some(line) = lines.last_mut() {
            line.push((i, x, s));
        }
        used = x + s.w;
    }
    lines
}

/// The edges to draw: those between known nodes, each through a collapsed layer joined to the shown node on the
/// other side (the edges of the same kind that leave the collapsed nodes).
fn drawn_edges<K: Ord + Clone>(g: &Graph<K>) -> Vec<Edge<K>> {
    let layer_of: BTreeMap<&K, u8> = g.nodes.iter().map(|n| (&n.id, n.layer)).collect();
    let folded = |k: &K| layer_of.get(k).is_some_and(|l| g.collapsed.contains(l));
    let edges: BTreeSet<&Edge<K>> = g
        .edges
        .iter()
        .filter(|e| layer_of.contains_key(&e.from) && layer_of.contains_key(&e.to))
        .collect();
    let mut fwd: BTreeMap<&K, Vec<&Edge<K>>> = BTreeMap::new();
    for e in &edges {
        fwd.entry(&e.from).or_default().push(e);
    }
    let mut out: BTreeSet<Edge<K>> = BTreeSet::new();
    for e in &edges {
        if folded(&e.from) {
            continue;
        }
        if !folded(&e.to) {
            out.insert((*e).clone());
            continue;
        }
        let mut seen: BTreeSet<&K> = BTreeSet::new();
        let mut todo = vec![&e.to];
        while let Some(c) = todo.pop() {
            for n in fwd
                .get(c)
                .into_iter()
                .flatten()
                .filter(|n| n.kind == e.kind)
            {
                if !seen.insert(&n.to) {
                    continue;
                }
                if folded(&n.to) {
                    todo.push(&n.to);
                } else if n.to != e.from {
                    out.insert(Edge {
                        from: e.from.clone(),
                        to: n.to.clone(),
                        kind: e.kind,
                    });
                }
            }
        }
    }
    out.into_iter().collect()
}
