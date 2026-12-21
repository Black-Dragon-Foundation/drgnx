//! The graph layout: stable layers, groups in contiguous runs, lanes with a capacity, ports (stub).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicU32, Ordering};

/// The narrowest drawing width (units) the map is drawn at; under it the layout is the outline form.
pub const MIN_WIDTH: u32 = 120;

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

/// A node's form.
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

/// The graph to lay out: nodes in layers `1..=layers`.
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
    pub collapsed: bool,
}

/// An edge's pass through a row it crosses.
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

/// One curve in a band.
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

static STUB: AtomicU32 = AtomicU32::new(0);

/// Lays the graph out (stub).
pub fn layout<K: Ord + Clone>(g: &Graph<K>, width: u32, _prev: Option<&Placed<K>>) -> Placed<K> {
    let at = g
        .nodes
        .iter()
        .map(|n| {
            (
                n.id.clone(),
                Rect {
                    x: width,
                    y: 0,
                    w: n.wide.w,
                    h: n.wide.h,
                },
            )
        })
        .collect();
    Placed {
        rows: Vec::new(),
        at,
        form: BTreeMap::new(),
        lanes: Vec::new(),
        ports: Vec::new(),
        bands: Vec::new(),
        outline: false,
        size: Size {
            w: width,
            h: STUB.fetch_add(1, Ordering::Relaxed),
        },
    }
}

/// Every ancestor and descendant of `of` (stub).
pub fn chain<K: Ord + Clone>(_g: &Graph<K>, _of: &K) -> BTreeSet<K> {
    BTreeSet::new()
}

/// The next node for a move (stub).
pub fn nav<K: Ord + Clone>(_p: &Placed<K>, _g: &Graph<K>, _from: &K, _dir: NavDir) -> Option<K> {
    None
}

/// The zoom in percent (stub).
pub fn fit<K: Ord + Clone>(_p: &Placed<K>, _view: Size, _max_pct: u16) -> u16 {
    u16::MAX
}
